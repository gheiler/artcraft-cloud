//! Keeps the chosen folders in sync in the background: a pass at start, after local changes
//! (file watcher, debounced), every `poll` seconds for server changes, and on "Sync now".

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::engine::{sync_pair, Pair, PassReport, Progress, SyncError};
use super::state::StateDb;
use crate::dav::DavClient;

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub server_url: String,
    pub username: String,
    pub password: String,
    pub local_folder: PathBuf,
    /// Remote folders to sync; empty for everything.
    pub folders: Vec<String>,
    pub poll: Duration,
    pub start_paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Starting,
    Idle {
        /// Local time of the last finished pass (`14:03`).
        last_sync: String,
        /// Files that could not be synced in the last pass.
        problems: usize,
    },
    Syncing {
        done: usize,
        total: usize,
    },
    Paused,
    Offline(String),
    Error(String),
    Stopped,
}

impl SyncStatus {
    /// For the tray menu and tooltip.
    pub fn label(&self) -> String {
        match self {
            SyncStatus::Starting => "Starting…".into(),
            SyncStatus::Idle {
                last_sync,
                problems: 0,
            } => format!("Up to date (synced {last_sync})"),
            SyncStatus::Idle {
                last_sync,
                problems,
            } => {
                format!("Synced {last_sync}, {problems} file(s) could not sync")
            }
            SyncStatus::Syncing { total: 0, .. } => "Syncing…".into(),
            SyncStatus::Syncing { done, total } => {
                format!("Syncing {} of {total} files", (done + 1).min(*total))
            }
            SyncStatus::Paused => "Paused".into(),
            SyncStatus::Offline(_) => "Offline, will retry".into(),
            SyncStatus::Error(msg) => format!("Error: {msg}"),
            SyncStatus::Stopped => "Off".into(),
        }
    }
}

/// The pairs for a sync folder and the chosen server folders.
pub fn pairs_for(local_folder: &Path, folders: &[String]) -> Vec<Pair> {
    let mut folders: Vec<String> = folders
        .iter()
        .map(|f| f.trim().trim_matches('/').to_string())
        .filter(|f| !f.is_empty())
        .collect();
    folders.sort();
    folders.dedup();
    // A folder inside another chosen folder is already covered by it.
    let picked: Vec<String> = folders
        .iter()
        .filter(|f| {
            !folders.iter().any(|o| {
                o != *f && f.starts_with(o.as_str()) && f.as_bytes().get(o.len()) == Some(&b'/')
            })
        })
        .cloned()
        .collect();
    if picked.is_empty() {
        return vec![Pair::new("", local_folder.to_path_buf())];
    }
    picked
        .iter()
        .map(|f| {
            let local = f
                .split('/')
                .fold(local_folder.to_path_buf(), |p, s| p.join(s));
            Pair::new(f, local)
        })
        .collect()
}

enum Cmd {
    SyncNow,
    Pause,
    Resume,
}

pub struct SyncHandle {
    status: watch::Receiver<SyncStatus>,
    cmd: mpsc::UnboundedSender<Cmd>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
    conflicts: Arc<Mutex<Vec<String>>>,
}

impl SyncHandle {
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        config: SyncConfig,
        db: Arc<StateDb>,
    ) -> Result<Self, String> {
        let client = DavClient::new(&config.server_url, &config.username, &config.password)?;
        std::fs::create_dir_all(&config.local_folder)
            .map_err(|e| format!("cannot create {}: {e}", config.local_folder.display()))?;
        let (status_tx, status) = watch::channel(SyncStatus::Starting);
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = tokio::sync::oneshot::channel();
        let conflicts = Arc::new(Mutex::new(Vec::new()));
        let task = rt.spawn(run(
            client,
            config,
            db,
            status_tx,
            cmd_rx,
            stop_rx,
            conflicts.clone(),
        ));
        Ok(Self {
            status,
            cmd,
            stop: Some(stop),
            task,
            conflicts,
        })
    }

    pub fn status(&self) -> SyncStatus {
        self.status.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<SyncStatus> {
        self.status.clone()
    }
    /// Conflict copies made since the app started, newest last.
    pub fn conflicts(&self) -> Vec<String> {
        self.conflicts.lock().map(|c| c.clone()).unwrap_or_default()
    }
    pub fn sync_now(&self) {
        let _ = self.cmd.send(Cmd::SyncNow);
    }
    pub fn pause(&self) {
        let _ = self.cmd.send(Cmd::Pause);
    }
    pub fn resume(&self) {
        let _ = self.cmd.send(Cmd::Resume);
    }
    /// Stop after the file being synced right now; the rest waits for the next start.
    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(30), &mut self.task).await;
        self.task.abort();
    }
}

impl Drop for SyncHandle {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn run(
    client: DavClient,
    config: SyncConfig,
    db: Arc<StateDb>,
    status: watch::Sender<SyncStatus>,
    mut cmd: mpsc::UnboundedReceiver<Cmd>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    conflicts: Arc<Mutex<Vec<String>>>,
) {
    let pairs = pairs_for(&config.local_folder, &config.folders);
    let (fs_tx, mut fs_rx) = mpsc::unbounded_channel::<()>();
    // Keep the watcher alive for the loop; without one (unsupported filesystem) polling still works.
    let _watcher = watch_folder(&config.local_folder, fs_tx);
    let mut paused = config.start_paused;
    let mut run_now = !paused;
    let mut offline = false;
    if paused {
        let _ = status.send(SyncStatus::Paused);
    }
    loop {
        if run_now && !paused {
            let progress_status = status.clone();
            let progress = move |p: Progress| {
                let _ = progress_status.send(SyncStatus::Syncing {
                    done: p.done,
                    total: p.total,
                });
            };
            let _ = status.send(SyncStatus::Syncing { done: 0, total: 0 });
            let mut report = PassReport::default();
            let mut failure = None;
            for pair in &pairs {
                let pass = tokio::select! {
                    result = sync_pair(&client, &db, pair, &progress) => result,
                    _ = &mut stop => {
                        let _ = status.send(SyncStatus::Stopped);
                        return;
                    }
                };
                match pass {
                    Ok(r) => report.merge(r),
                    Err(err) => {
                        failure = Some(err);
                        break;
                    }
                }
            }
            if !report.conflicts.is_empty() {
                if let Ok(mut list) = conflicts.lock() {
                    list.extend(report.conflicts.iter().cloned());
                }
            }
            offline = matches!(failure, Some(SyncError::Offline(_)));
            let next = match failure {
                None => SyncStatus::Idle {
                    last_sync: chrono::Local::now().format("%H:%M").to_string(),
                    problems: report.errors.len(),
                },
                Some(SyncError::Offline(msg)) => SyncStatus::Offline(msg),
                Some(SyncError::Unauthorized) => SyncStatus::Error(
                    "the server did not accept the username or app password".into(),
                ),
                Some(err) => SyncStatus::Error(err.to_string()),
            };
            // Our own local writes show up as file events; drain them before publishing Idle so
            // a save made right after Idle is observed cannot be discarded.
            let wrote_local = report.downloaded > 0
                || report.deleted_local > 0
                || report.created_dirs > 0
                || !report.conflicts.is_empty();
            if wrote_local {
                while fs_rx.try_recv().is_ok() {}
            }
            tracing::info!(changes = report.changes(), errors = report.errors.len(), status = ?next, "sync pass");
            let _ = status.send(next);
        }
        run_now = false;
        let wait = if offline {
            Duration::from_secs(15).min(config.poll)
        } else {
            config.poll
        };
        tokio::select! {
            _ = &mut stop => break,
            c = cmd.recv() => match c {
                Some(Cmd::SyncNow) => run_now = true,
                Some(Cmd::Pause) => {
                    paused = true;
                    let _ = status.send(SyncStatus::Paused);
                }
                Some(Cmd::Resume) => {
                    paused = false;
                    while fs_rx.try_recv().is_ok() {}
                    run_now = true;
                }
                None => break,
            },
            Some(()) = fs_rx.recv(), if !paused => {
                // Let a burst of saves settle before syncing, while still reacting to commands.
                tokio::select! {
                    _ = &mut stop => break,
                    c = cmd.recv() => match c {
                        Some(Cmd::SyncNow) => run_now = true,
                        Some(Cmd::Pause) => {
                            paused = true;
                            let _ = status.send(SyncStatus::Paused);
                        }
                        Some(Cmd::Resume) => {
                            paused = false;
                            while fs_rx.try_recv().is_ok() {}
                            run_now = true;
                        }
                        None => break,
                    },
                    _ = tokio::time::sleep(Duration::from_millis(800)) => {
                        while fs_rx.try_recv().is_ok() {}
                        run_now = true;
                    }
                }
            }
            _ = tokio::time::sleep(wait) => run_now = true,
        }
    }
    let _ = status.send(SyncStatus::Stopped);
}

fn watch_folder(
    folder: &Path,
    tx: mpsc::UnboundedSender<()>,
) -> Option<notify::RecommendedWatcher> {
    use notify::Watcher;
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if event.kind.is_access() {
            return;
        }
        let relevant = event.need_rescan()
            || event.paths.iter().any(|p| {
                !p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(super::engine::is_ignored)
            });
        if relevant {
            let _ = tx.send(());
        }
    })
    .map_err(|e| tracing::warn!(error = %e, "no file watcher; checking by timer only"))
    .ok()?;
    watcher
        .watch(folder, notify::RecursiveMode::Recursive)
        .map_err(|e| tracing::warn!(error = %e, "no file watcher; checking by timer only"))
        .ok()?;
    Some(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs() {
        let root = Path::new("/sync");
        assert_eq!(
            pairs_for(root, &[]),
            vec![Pair::new("", root.to_path_buf())]
        );
        let p = pairs_for(
            root,
            &[
                "/Photos/".into(),
                "Work/Clients".into(),
                "Photos/2026".into(),
                "Photos".into(),
            ],
        );
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].remote_root, "Photos");
        assert_eq!(p[0].local_root, root.join("Photos"));
        assert_eq!(p[1].remote_root, "Work/Clients");
        assert_eq!(p[1].local_root, root.join("Work").join("Clients"));
    }

    #[test]
    fn labels() {
        assert_eq!(
            SyncStatus::Syncing { done: 0, total: 3 }.label(),
            "Syncing 1 of 3 files"
        );
        assert_eq!(SyncStatus::Paused.label(), "Paused");
        assert!(SyncStatus::Offline("x".into())
            .label()
            .starts_with("Offline"));
    }
}
