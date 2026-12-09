//! Where people's files live: the data folder's disk (default), or an S3-compatible bucket that
//! rclone mounts on `ARTCRAFT_STORAGE_DIR`. The mount is the legacy deployment mode (recipes
//! before buckets were managed in the Storages page, docs/storage.md) and still works: the server
//! never talks to the bucket, it reads and writes files in that folder like anywhere else, so
//! ownership, shares, trash and WebDAV keep their rules. What the setting adds is a guard: with
//! `ARTCRAFT_STORAGE=s3` the server refuses to run while no FUSE filesystem is mounted on the
//! folder, because writing into the empty folder underneath would quietly fill the host's disk
//! instead of the bucket.

use std::fs;
use std::path::Path;

use artcraft_cloud_types::StorageInfo;

use crate::config::Config;
use crate::error::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    Local,
    S3,
}

impl StorageKind {
    pub fn parse(value: Option<&str>) -> Result<Self, Error> {
        match value.map(str::trim).filter(|v| !v.is_empty()) {
            None | Some("local") => Ok(Self::Local),
            Some("s3") => Ok(Self::S3),
            Some(_) => Err(Error::Invalid(
                "ARTCRAFT_STORAGE must be local or s3".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::S3 => "s3",
        }
    }
}

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub point: String,
    pub fs_type: String,
}

/// `\040` and friends: the kernel escapes spaces, tabs, newlines and backslashes in mount points.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(u8::is_ascii_digit)
        {
            if let Ok(value) = u8::from_str_radix(&field[i + 1..i + 4], 8) {
                out.push(value);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let point = before.split(' ').nth(4)?;
            let fs_type = after.split(' ').next()?;
            Some(Mount {
                point: unescape(point),
                fs_type: fs_type.to_string(),
            })
        })
        .collect()
}

/// The newest mount on exactly `dir`: when a mount is made again on top of an old one, as
/// happens after rclone restarts, the last line is the one in effect.
pub fn mount_at(mounts: &[Mount], dir: &str) -> Option<Mount> {
    mounts.iter().rev().find(|m| m.point == dir).cloned()
}

/// `Ok(fs type)` when the storage folder is an FUSE mount that answers, else what is wrong.
fn check_mounted(dir: &Path, mountinfo: &str) -> Result<String, String> {
    let real = fs::canonicalize(dir).map_err(|err| {
        format!(
            "the storage folder {} does not answer ({err}); is the bucket mount running?",
            dir.display()
        )
    })?;
    let mounts = parse_mountinfo(mountinfo);
    match mount_at(&mounts, &real.to_string_lossy()) {
        Some(mount) if mount.fs_type.starts_with("fuse") => Ok(mount.fs_type),
        Some(mount) => Err(format!(
            "{} is a {} mount, not the S3 bucket; is the bucket mount running?",
            real.display(),
            mount.fs_type
        )),
        None => Err(format!(
            "nothing is mounted on {}; is the bucket mount running?",
            real.display()
        )),
    }
}

/// `Ok(())` when files can go where they should: always for local storage; for S3 only while
/// the bucket is mounted.
pub fn check(config: &Config) -> Result<(), String> {
    status(config).problem.map_or(Ok(()), Err)
}

/// What the admin page shows, and what `check` decides on.
pub fn status(config: &Config) -> StorageInfo {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    status_with(config, &mountinfo)
}

/// `status` with the mount table given as text (tests).
pub fn status_with(config: &Config, mountinfo: &str) -> StorageInfo {
    let mut info = StorageInfo {
        kind: config.storage_kind.as_str().into(),
        label: config.storage_label.clone(),
        ok: true,
        problem: None,
        fs_type: None,
        free_bytes: None,
    };
    match config.storage_kind {
        StorageKind::Local => {
            info.free_bytes = fs2::available_space(&config.storage_dir).ok();
        }
        // A bucket has no free space the server could trust: the mount reports a made-up
        // petabyte. `free_bytes` stays empty, so nothing is shown rather than that number.
        StorageKind::S3 => match check_mounted(&config.storage_dir, mountinfo) {
            Ok(fs_type) => info.fs_type = Some(fs_type),
            Err(problem) => {
                info.ok = false;
                info.problem = Some(problem);
            }
        },
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
24 30 0:22 / /sys rw,nosuid shared:7 - sysfs sysfs rw
585 561 0:61 / /storage rw,nosuid,nodev,relatime shared:299 - fuse.rclone s3:bucket/pfx rw,user_id=0,group_id=0,allow_other
590 561 8:1 /opt/artcraft/storage /with\\040space rw,relatime - ext4 /dev/vda1 rw
";

    #[test]
    fn mountinfo_is_parsed() {
        let mounts = parse_mountinfo(TABLE);
        assert_eq!(mounts.len(), 3);
        assert_eq!(
            mount_at(&mounts, "/storage").unwrap().fs_type,
            "fuse.rclone"
        );
        assert_eq!(mount_at(&mounts, "/with space").unwrap().fs_type, "ext4");
        assert!(mount_at(&mounts, "/nope").is_none());
    }

    #[test]
    fn the_newest_mount_on_a_folder_wins() {
        let table = format!("{TABLE}700 561 8:1 /x /storage rw - ext4 /dev/vda1 rw\n");
        assert_eq!(
            mount_at(&parse_mountinfo(&table), "/storage")
                .unwrap()
                .fs_type,
            "ext4"
        );
    }

    #[test]
    fn kind_is_parsed() {
        assert_eq!(StorageKind::parse(None).unwrap(), StorageKind::Local);
        assert_eq!(StorageKind::parse(Some("")).unwrap(), StorageKind::Local);
        assert_eq!(StorageKind::parse(Some("s3")).unwrap(), StorageKind::S3);
        assert!(StorageKind::parse(Some("gcs")).is_err());
    }

    #[test]
    fn s3_needs_a_fuse_mount_on_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::for_tests(dir.path());
        config.storage_kind = StorageKind::S3;
        let real = fs::canonicalize(dir.path()).unwrap();
        let point = real.to_string_lossy().replace(' ', "\\040");
        // Nothing mounted on it: refused, and no free space is claimed.
        let info = status_with(&config, TABLE);
        assert!(!info.ok && info.free_bytes.is_none());
        assert!(info.problem.unwrap().contains("nothing is mounted"));
        // A plain disk mount is not the bucket either.
        let disk = format!("1 0 8:1 / {point} rw - ext4 /dev/vda1 rw\n");
        assert!(status_with(&config, &disk)
            .problem
            .unwrap()
            .contains("ext4"));
        // The rclone mount is.
        let fuse = format!("1 0 0:61 / {point} rw - fuse.rclone s3:b rw\n");
        let info = status_with(&config, &fuse);
        assert!(
            info.ok && info.fs_type.as_deref() == Some("fuse.rclone") && info.free_bytes.is_none()
        );
    }

    #[test]
    fn local_storage_reports_free_space() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::for_tests(dir.path());
        let info = status_with(&config, "");
        assert!(info.ok && info.kind == "local" && info.free_bytes.is_some_and(|free| free > 0));
    }
}
