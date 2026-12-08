//! What the My files page shares beyond one component: the selection, the stars, the transfers
//! in progress, and the plain functions behind them (paths of an uploaded folder, ranges of
//! selected rows, progress). Kept free of the browser so the rules are unit-tested.

use std::collections::BTreeSet;

use leptos::prelude::*;

/// Direction of a transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Upload,
    Download,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running,
    Done,
    /// Some files did not go through (the errors are listed).
    Failed(String),
    Cancelled,
    /// The browser took over, with its own progress (a download too big to hold in memory).
    Handed,
}

/// A file that is moving right now.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub name: String,
    pub loaded: f64,
    pub total: f64,
}

/// One upload (a drop, a folder, a few files) or one download, shown as one row of the panel.
#[derive(Clone, Copy)]
pub struct Batch {
    pub id: u32,
    pub kind: Kind,
    pub title: RwSignal<String>,
    pub state: RwSignal<State>,
    pub files_total: RwSignal<usize>,
    pub files_done: RwSignal<usize>,
    pub bytes_total: RwSignal<f64>,
    pub bytes_loaded: RwSignal<f64>,
    /// The size is not known ahead (a zip is built while it is read).
    pub indeterminate: RwSignal<bool>,
    pub active: RwSignal<Vec<Active>>,
    pub errors: RwSignal<Vec<String>>,
}

#[derive(Clone, Copy)]
pub struct FilesState {
    /// Paths selected in the table (My files only).
    pub selected: RwSignal<BTreeSet<String>>,
    /// Paths starred in the folder on screen.
    pub starred: RwSignal<BTreeSet<String>>,
    /// The paths on screen, in order, after the filter: what select all selects.
    pub visible: RwSignal<Vec<String>>,
    /// The last row whose box was ticked, the start of a shift-click range.
    pub anchor: RwSignal<Option<String>>,
    /// Files are being dragged over the window.
    pub dragging: RwSignal<bool>,
    pub batches: RwSignal<Vec<Batch>>,
    pub panel_open: RwSignal<bool>,
    pub next_id: RwSignal<u32>,
}

thread_local! {
    static STATE: std::cell::Cell<Option<FilesState>> = const { std::cell::Cell::new(None) };
}

/// Create the state (once, from `App`, so no page owns it).
pub fn init() {
    STATE.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(FilesState {
                selected: RwSignal::new(BTreeSet::new()),
                starred: RwSignal::new(BTreeSet::new()),
                visible: RwSignal::new(Vec::new()),
                anchor: RwSignal::new(None),
                dragging: RwSignal::new(false),
                batches: RwSignal::new(Vec::new()),
                panel_open: RwSignal::new(true),
                next_id: RwSignal::new(1),
            }));
        }
    });
}

pub fn files() -> FilesState {
    STATE
        .with(|slot| slot.get())
        .expect("App creates the files state first")
}

impl FilesState {
    pub fn new_batch(&self, kind: Kind, title: String, files: usize, bytes: f64) -> Batch {
        let id = self.next_id.get_untracked();
        self.next_id.set(id + 1);
        let batch = Batch {
            id,
            kind,
            title: RwSignal::new(title),
            state: RwSignal::new(State::Running),
            files_total: RwSignal::new(files),
            files_done: RwSignal::new(0),
            bytes_total: RwSignal::new(bytes),
            bytes_loaded: RwSignal::new(0.0),
            indeterminate: RwSignal::new(false),
            active: RwSignal::new(Vec::new()),
            errors: RwSignal::new(Vec::new()),
        };
        self.batches.update(|list| list.push(batch));
        self.panel_open.set(true);
        batch
    }

    pub fn clear_selection(&self) {
        self.selected.update(|set| set.clear());
        self.anchor.set(None);
    }

    pub fn select_all(&self) {
        let all: BTreeSet<String> = self.visible.get_untracked().into_iter().collect();
        self.selected.set(all);
    }

    /// Tick or untick one row; with `range` (shift held) every row from the last ticked one.
    pub fn toggle(&self, path: &str, on: bool, range: bool) {
        let order = self.visible.get_untracked();
        let anchor = self.anchor.get_untracked();
        self.selected.update(|set| {
            let paths = match (range, anchor.as_deref()) {
                (true, Some(from)) => select_range(&order, from, path),
                _ => vec![path.to_string()],
            };
            for p in paths {
                if on {
                    set.insert(p);
                } else {
                    set.remove(&p);
                }
            }
        });
        self.anchor.set(Some(path.to_string()));
    }
}

/// The rows between `from` and `to` in `order`, both included, in either direction. A row that is
/// no longer shown gives just `to`.
pub fn select_range(order: &[String], from: &str, to: &str) -> Vec<String> {
    let (Some(a), Some(b)) = (
        order.iter().position(|p| p == from),
        order.iter().position(|p| p == to),
    ) else {
        return vec![to.to_string()];
    };
    order[a.min(b)..=a.max(b)].to_vec()
}

/// `a` and `b` as a folder path (`""` is the top).
pub fn join_path(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}/{b}"),
    }
}

/// The folder part of `Folder/Sub/file.txt` (what `webkitRelativePath` holds): `Folder/Sub`.
pub fn folder_of(relative: &str) -> String {
    match relative.rfind('/') {
        Some(at) => relative[..at].to_string(),
        None => String::new(),
    }
}

/// The folders that need creating by themselves: those with no file below them (a file's folder
/// is created with the file).
pub fn empty_dirs(dirs: &[String], file_dirs: &[String]) -> Vec<String> {
    dirs.iter()
        .filter(|dir| {
            !file_dirs
                .iter()
                .any(|f| f == *dir || f.starts_with(&format!("{dir}/")))
        })
        .cloned()
        .collect()
}

/// 0–100, whole percent; 0 for an unknown total.
pub fn percent(loaded: f64, total: f64) -> u32 {
    if total <= 0.0 {
        return 0;
    }
    ((loaded / total) * 100.0).clamp(0.0, 100.0) as u32
}

/// `1.4 MB` / `812 KB` / `3.20 GB`.
pub fn size_label(size: f64) -> String {
    let size = size.max(0.0);
    if size < 1024.0 {
        format!("{} B", size as u64)
    } else if size < 1024.0 * 1024.0 {
        format!("{} KB", (size / 1024.0) as u64)
    } else if size < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", size / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", size / 1024.0 / 1024.0 / 1024.0)
    }
}

/// The names to put in the title of a transfer: `a.txt`, or `a.txt, b.txt`, or `3 files`.
pub fn short_list(names: &[String]) -> Option<String> {
    match names {
        [one] => Some(one.clone()),
        [a, b] => Some(format!("{a}, {b}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn shift_click_selects_the_rows_between_in_either_direction() {
        let order = rows(&["a", "b", "c", "d", "e"]);
        assert_eq!(select_range(&order, "b", "d"), rows(&["b", "c", "d"]));
        assert_eq!(select_range(&order, "d", "b"), rows(&["b", "c", "d"]));
        assert_eq!(select_range(&order, "c", "c"), rows(&["c"]));
        assert_eq!(
            select_range(&order, "gone", "c"),
            rows(&["c"]),
            "the anchor was filtered out"
        );
    }

    #[test]
    fn folder_paths_join_and_split() {
        assert_eq!(join_path("", "Photos"), "Photos");
        assert_eq!(join_path("Docs", ""), "Docs");
        assert_eq!(join_path("Docs", "Photos/2026"), "Docs/Photos/2026");
        assert_eq!(folder_of("Photos/2026/a.jpg"), "Photos/2026");
        assert_eq!(folder_of("a.jpg"), "");
    }

    #[test]
    fn only_folders_without_files_are_made_alone() {
        let dirs = rows(&["P", "P/2026", "P/Empty", "P/Empty/Deeper", "Q"]);
        let file_dirs = rows(&["P/2026", "P/2026"]);
        assert_eq!(
            empty_dirs(&dirs, &file_dirs),
            rows(&["P/Empty", "P/Empty/Deeper", "Q"])
        );
        assert_eq!(
            empty_dirs(&rows(&["Pa"]), &rows(&["P/x"])),
            rows(&["Pa"]),
            "a name that merely starts alike"
        );
    }

    #[test]
    fn progress_is_clamped_and_sizes_read_naturally() {
        assert_eq!(percent(50.0, 200.0), 25);
        assert_eq!(percent(300.0, 200.0), 100);
        assert_eq!(percent(5.0, 0.0), 0);
        assert_eq!(size_label(512.0), "512 B");
        assert_eq!(size_label(2048.0), "2 KB");
        assert_eq!(size_label(5.0 * 1024.0 * 1024.0), "5.0 MB");
        assert_eq!(size_label(3.5 * 1024.0 * 1024.0 * 1024.0), "3.50 GB");
        assert_eq!(short_list(&rows(&["a"])), Some("a".into()));
        assert_eq!(short_list(&rows(&["a", "b", "c"])), None);
    }
}
