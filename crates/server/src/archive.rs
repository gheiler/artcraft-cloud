//! Folders and selections downloaded as one zip, written while it is read.
//!
//! The archive is never held in memory or on disk: a worker thread walks the tree, compresses
//! each file with deflate (already compressed formats are stored as they are) and hands 64 KiB
//! chunks to the HTTP body through a channel of four. When the browser stops reading, the next
//! send fails and the worker stops, so a cancelled download frees its thread at once. Memory is
//! those few chunks plus about 100 bytes per entry for the zip's directory.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use tokio::sync::mpsc::Sender;

use crate::error::Error;

/// Most entries (files and folders) in one archive: the zip directory lives in memory.
pub const MAX_ENTRIES: u64 = 100_000;
/// Archives written at the same moment; more would starve the server of threads and CPU.
pub const MAX_CONCURRENT: usize = 3;

const CHUNK: usize = 64 * 1024;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// One of the [`MAX_CONCURRENT`] archive slots; given back when dropped.
pub struct Slot(());

impl Slot {
    pub fn take() -> Option<Slot> {
        let mut current = ACTIVE.load(Ordering::SeqCst);
        loop {
            if current >= MAX_CONCURRENT {
                return None;
            }
            match ACTIVE.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(Slot(())),
                Err(now) => current = now,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Archives being written right now.
#[cfg(test)]
pub fn active() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

/// A file or folder that goes into the archive.
#[derive(Debug, Clone)]
pub struct Item {
    /// The name inside the zip, `/`-separated; folders end with `/`.
    pub archive: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
}

/// Visit `root` (a file or a folder on disk) and everything inside it, in name order, as `name`
/// in the archive. Links and half-written uploads are left out.
pub fn walk(
    root: &Path,
    name: &str,
    visit: &mut dyn FnMut(Item) -> Result<(), Error>,
) -> Result<(), Error> {
    let meta = fs::symlink_metadata(root)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if !meta.is_dir() {
        return visit(Item {
            archive: name.to_string(),
            path: root.to_path_buf(),
            is_dir: false,
            size: meta.len(),
            modified: secs(&meta),
        });
    }
    visit(Item {
        archive: format!("{name}/"),
        path: root.to_path_buf(),
        is_dir: true,
        size: 0,
        modified: secs(&meta),
    })?;
    let mut children: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let child = entry.file_name().to_string_lossy().to_string();
        if child.ends_with(".artcraft-partial") {
            continue;
        }
        children.push((child, entry.path()));
    }
    children.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    for (child, path) in children {
        walk(&path, &format!("{name}/{child}"), visit)?;
    }
    Ok(())
}

fn secs(meta: &fs::Metadata) -> i64 {
    crate::paths::modified_secs(meta)
}

/// Formats a zip stores as they are: deflating them again costs CPU and saves nothing.
pub fn already_compressed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    matches!(
        ext,
        "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "rar"
            | "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "avif"
            | "heic"
            | "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "opus"
            | "flac"
            | "mp4"
            | "m4v"
            | "mov"
            | "mkv"
            | "webm"
            | "avi"
            | "pdf"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "epub"
            | "jar"
            | "apk"
            | "woff"
            | "woff2"
    )
}

/// A zip timestamp (DOS date and time; the server does not know the local zone, so UTC) from Unix
/// seconds. The format starts in 1980 and ends in 2107.
pub fn dos_time(secs: i64) -> (u16, u16) {
    let secs = secs.clamp(315_532_800, 4_354_819_199);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | day as u16;
    let time = (((rest / 3600) as u16) << 11)
        | ((((rest % 3600) / 60) as u16) << 5)
        | ((rest % 60) / 2) as u16;
    (date, time)
}

/// Sends what is written to it, in chunks, to the HTTP body. A closed body is a broken pipe.
pub struct ChannelWriter {
    tx: Sender<Result<Bytes, io::Error>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    pub fn new(tx: Sender<Result<Bytes, io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(CHUNK),
        }
    }

    fn send(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK)));
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the download was cancelled"))
    }

    /// Send the rest.
    pub fn finish(mut self) -> io::Result<()> {
        self.send()
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= CHUNK {
            self.send()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
/// Name is UTF-8 (bit 11); sizes and CRC follow the data (bit 3).
const FLAGS_FILE: u16 = 0x0808;
const FLAGS_DIR: u16 = 0x0800;
const MAX32: u64 = 0xFFFF_FFFF;
/// A file this big is announced as zip64 up front: deflate never grows data past a few percent.
const ZIP64_FROM: u64 = 3 << 30;

struct Entry {
    name: String,
    dir: bool,
    stored: bool,
    zip64: bool,
    crc: u32,
    comp: u64,
    size: u64,
    offset: u64,
    date: u16,
    time: u16,
}

struct Counting<W: Write> {
    out: W,
    n: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.out.write(data)?;
        self.n += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn u16le(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn u32le(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn u64le(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Write the archive of `items` to `out`. `zip64_from` is the file size from which an entry is
/// written in the zip64 form (the real limit, except in tests).
pub fn write_zip<W: Write>(out: W, items: &[Item]) -> io::Result<W> {
    write_zip_with(out, items, ZIP64_FROM)
}

pub fn write_zip_with<W: Write>(out: W, items: &[Item], zip64_from: u64) -> io::Result<W> {
    let mut out = Counting { out, n: 0 };
    let mut entries: Vec<Entry> = Vec::with_capacity(items.len());
    let mut buffer = vec![0u8; 32 * 1024];
    for item in items {
        let (date, time) = dos_time(item.modified);
        let mut entry = Entry {
            name: item.archive.clone(),
            dir: item.is_dir,
            stored: item.is_dir || already_compressed(&item.archive),
            zip64: !item.is_dir && item.size >= zip64_from,
            crc: 0,
            comp: 0,
            size: 0,
            offset: out.n,
            date,
            time,
        };
        let mut file = None;
        if !item.is_dir {
            match fs::File::open(&item.path) {
                Ok(f) => file = Some(f),
                // A file deleted since the walk is left out rather than ending the whole archive.
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            }
        }
        // Local header: sizes and CRC come after the data, in a data descriptor.
        let mut head = Vec::with_capacity(64 + entry.name.len());
        u32le(&mut head, LOCAL);
        u16le(&mut head, if entry.zip64 { 45 } else { 20 });
        u16le(&mut head, if entry.dir { FLAGS_DIR } else { FLAGS_FILE });
        u16le(&mut head, if entry.stored { 0 } else { 8 });
        u16le(&mut head, entry.time);
        u16le(&mut head, entry.date);
        u32le(&mut head, 0);
        let (sizes, extra) = if entry.zip64 {
            (MAX32 as u32, 20u16)
        } else {
            (0, 0)
        };
        u32le(&mut head, sizes);
        u32le(&mut head, sizes);
        u16le(&mut head, entry.name.len() as u16);
        u16le(&mut head, extra);
        head.extend_from_slice(entry.name.as_bytes());
        if entry.zip64 {
            u16le(&mut head, 1);
            u16le(&mut head, 16);
            u64le(&mut head, 0);
            u64le(&mut head, 0);
        }
        out.write_all(&head)?;
        if let Some(mut file) = file {
            let mut crc = crc32fast::Hasher::new();
            let before = out.n;
            if entry.stored {
                loop {
                    let n = file.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    crc.update(&buffer[..n]);
                    out.write_all(&buffer[..n])?;
                    entry.size += n as u64;
                }
            } else {
                let mut deflate = DeflateEncoder::new(&mut out, Compression::fast());
                loop {
                    let n = file.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    crc.update(&buffer[..n]);
                    deflate.write_all(&buffer[..n])?;
                    entry.size += n as u64;
                }
                deflate.finish()?;
            }
            entry.comp = out.n - before;
            entry.crc = crc.finalize();
            if !entry.zip64 && (entry.size >= MAX32 || entry.comp >= MAX32) {
                return Err(io::Error::other("a file grew while it was being archived"));
            }
            let mut tail = Vec::with_capacity(24);
            u32le(&mut tail, DESCRIPTOR);
            u32le(&mut tail, entry.crc);
            if entry.zip64 {
                u64le(&mut tail, entry.comp);
                u64le(&mut tail, entry.size);
            } else {
                u32le(&mut tail, entry.comp as u32);
                u32le(&mut tail, entry.size as u32);
            }
            out.write_all(&tail)?;
        }
        entries.push(entry);
    }
    // Central directory.
    let central_start = out.n;
    for entry in &entries {
        let mut extra = Vec::new();
        let field = |value: u64, force: bool, out: &mut Vec<u8>| -> u32 {
            if force || value >= MAX32 {
                u64le(out, value);
                MAX32 as u32
            } else {
                value as u32
            }
        };
        let size32 = field(entry.size, entry.zip64, &mut extra);
        let comp32 = field(entry.comp, entry.zip64, &mut extra);
        let offset32 = field(entry.offset, false, &mut extra);
        let needs64 = !extra.is_empty();
        let mut rec = Vec::with_capacity(64 + entry.name.len());
        u32le(&mut rec, CENTRAL);
        u16le(&mut rec, (3 << 8) | 45);
        u16le(&mut rec, if needs64 { 45 } else { 20 });
        u16le(&mut rec, if entry.dir { FLAGS_DIR } else { FLAGS_FILE });
        u16le(&mut rec, if entry.stored { 0 } else { 8 });
        u16le(&mut rec, entry.time);
        u16le(&mut rec, entry.date);
        u32le(&mut rec, entry.crc);
        u32le(&mut rec, comp32);
        u32le(&mut rec, size32);
        u16le(&mut rec, entry.name.len() as u16);
        u16le(&mut rec, if needs64 { extra.len() as u16 + 4 } else { 0 });
        u16le(&mut rec, 0);
        u16le(&mut rec, 0);
        u16le(&mut rec, 0);
        u32le(
            &mut rec,
            if entry.dir {
                (0o040755 << 16) | 0x10
            } else {
                0o100644 << 16
            },
        );
        u32le(&mut rec, offset32);
        rec.extend_from_slice(entry.name.as_bytes());
        if needs64 {
            u16le(&mut rec, 1);
            u16le(&mut rec, extra.len() as u16);
            rec.extend_from_slice(&extra);
        }
        out.write_all(&rec)?;
    }
    let central_size = out.n - central_start;
    let count = entries.len() as u64;
    let big = count >= 0xFFFF || central_start >= MAX32 || central_size >= MAX32;
    let mut end = Vec::with_capacity(128);
    if big {
        let end64_at = out.n;
        u32le(&mut end, END64);
        u64le(&mut end, 44);
        u16le(&mut end, 45);
        u16le(&mut end, 45);
        u32le(&mut end, 0);
        u32le(&mut end, 0);
        u64le(&mut end, count);
        u64le(&mut end, count);
        u64le(&mut end, central_size);
        u64le(&mut end, central_start);
        u32le(&mut end, LOCATOR64);
        u32le(&mut end, 0);
        u64le(&mut end, end64_at);
        u32le(&mut end, 1);
    }
    u32le(&mut end, END);
    u16le(&mut end, 0);
    u16le(&mut end, 0);
    let count16 = if big { 0xFFFF } else { count as u16 };
    u16le(&mut end, count16);
    u16le(&mut end, count16);
    u32le(
        &mut end,
        if big {
            MAX32 as u32
        } else {
            central_size as u32
        },
    );
    u32le(
        &mut end,
        if big {
            MAX32 as u32
        } else {
            central_start as u32
        },
    );
    u16le(&mut end, 0);
    out.write_all(&end)?;
    out.flush()?;
    Ok(out.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_times_are_the_right_date() {
        let split = |(date, time): (u16, u16)| {
            (
                1980 + (date >> 9),
                (date >> 5) & 15,
                date & 31,
                time >> 11,
                (time >> 5) & 63,
                (time & 31) * 2,
            )
        };
        // 2025-12-04 00:00:00 UTC + 1h 1m 1s
        assert_eq!(
            split(dos_time(1_764_806_400 + 3_661)),
            (2025, 12, 4, 1, 1, 0)
        );
        assert_eq!(split(dos_time(951_782_400)), (2000, 2, 29, 0, 0, 0)); // a leap day
        assert_eq!(split(dos_time(0)).0, 1980, "before 1980 clamps");
    }

    #[test]
    fn compressed_formats_are_stored() {
        assert!(already_compressed("Report.DOCX"));
        assert!(already_compressed("a/b/photo.jpeg"));
        assert!(!already_compressed("notes.txt"));
        assert!(!already_compressed("noextension"));
    }

    fn tree() -> (tempfile::TempDir, Vec<Item>) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/a.txt"), "alpha ".repeat(5000)).unwrap();
        fs::write(dir.path().join("b.png"), [7u8; 300]).unwrap();
        fs::write(dir.path().join("empty.txt"), "").unwrap();
        let mut items = Vec::new();
        walk(dir.path(), "root", &mut |item| {
            items.push(item);
            Ok(())
        })
        .unwrap();
        (dir, items)
    }

    fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).expect("a valid zip");
        (0..zip.len())
            .map(|i| {
                let mut file = zip.by_index(i).unwrap();
                let mut data = Vec::new();
                file.read_to_end(&mut data).expect("crc matches");
                (file.name().to_string(), data)
            })
            .collect()
    }

    #[test]
    fn the_zip_reads_back_in_both_forms() {
        let (_dir, items) = tree();
        for zip64_from in [ZIP64_FROM, 0] {
            let bytes = write_zip_with(Vec::new(), &items, zip64_from).unwrap();
            let got = entries(&bytes);
            let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(
                names,
                vec![
                    "root/",
                    "root/b.png",
                    "root/empty.txt",
                    "root/sub/",
                    "root/sub/a.txt"
                ],
                "zip64_from {zip64_from}"
            );
            assert_eq!(got[1].1, vec![7u8; 300]);
            assert!(got[2].1.is_empty());
            assert_eq!(got[4].1, "alpha ".repeat(5000).into_bytes());
            if let Ok(path) = std::env::var("ARTCRAFT_KEEP_ZIPS") {
                fs::write(format!("{path}/zip64-{}.zip", zip64_from == 0), &bytes).unwrap();
            }
        }
    }

    #[test]
    fn more_than_65535_entries_need_the_zip64_end_record() {
        let items: Vec<Item> = (0..70_000)
            .map(|n| Item {
                archive: format!("d{n}/"),
                path: PathBuf::new(),
                is_dir: true,
                size: 0,
                modified: 1_700_000_000,
            })
            .collect();
        let bytes = write_zip(Vec::new(), &items).unwrap();
        if let Ok(path) = std::env::var("ARTCRAFT_KEEP_ZIPS") {
            fs::write(format!("{path}/many.zip"), &bytes).unwrap();
        }
        let zip = zip::ZipArchive::new(io::Cursor::new(&bytes[..])).expect("a valid zip");
        assert_eq!(zip.len(), 70_000);
    }

    #[test]
    fn a_file_deleted_after_the_walk_is_left_out() {
        let (dir, items) = tree();
        fs::remove_file(dir.path().join("b.png")).unwrap();
        let bytes = write_zip(Vec::new(), &items).unwrap();
        let names: Vec<String> = entries(&bytes).into_iter().map(|(n, _)| n).collect();
        assert!(
            !names.contains(&"root/b.png".to_string())
                && names.contains(&"root/sub/a.txt".to_string())
        );
    }

    #[test]
    fn links_and_partial_uploads_stay_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("real.txt"), "x").unwrap();
        fs::write(dir.path().join("half.bin.artcraft-partial"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join("link.txt")).unwrap();
        let mut names = Vec::new();
        walk(dir.path(), "r", &mut |item| {
            names.push(item.archive);
            Ok(())
        })
        .unwrap();
        assert_eq!(names, vec!["r/", "r/real.txt"]);
    }

    /// A 4.5 GiB sparse file (needs the zip64 sizes). Slow: `cargo test -- --ignored big_file`.
    #[test]
    #[ignore]
    fn big_file_uses_zip64_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeros.bin");
        let file = fs::File::create(&path).unwrap();
        file.set_len(4_500_000_000).unwrap();
        let mut items = Vec::new();
        walk(&path, "zeros.bin", &mut |item| {
            items.push(item);
            Ok(())
        })
        .unwrap();
        let out = fs::File::create(
            std::env::var("ARTCRAFT_KEEP_ZIPS")
                .map(|p| format!("{p}/big.zip"))
                .unwrap_or_else(|_| dir.path().join("big.zip").to_string_lossy().to_string()),
        )
        .unwrap();
        write_zip(io::BufWriter::new(out), &items).unwrap();
    }
}
