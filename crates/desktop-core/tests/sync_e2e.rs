//! The two-way sync engine against a real artcraftCloud server running in this process.

mod common;

use std::time::Duration;

use artcraft_cloud_desktop_core::dav::DavClient;
use artcraft_cloud_desktop_core::sync::{pairs_for, sync_pair, PassReport, StateDb, SyncError};
use common::*;

async fn sync_all(
    client: &DavClient,
    db: &StateDb,
    root: &std::path::Path,
    folders: &[String],
) -> Result<PassReport, SyncError> {
    let mut total = PassReport::default();
    for pair in pairs_for(root, folders) {
        total.merge(sync_pair(client, db, &pair, &|_| {}).await?);
    }
    Ok(total)
}

fn conflict_copies(root: &std::path::Path, dir: &str, stem: &str) -> Vec<String> {
    tree(&root.join(dir))
        .into_iter()
        .filter(|p| p.starts_with(&format!("{stem} (conflict ")))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_way_sync_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = new_server(&tmp.path().join("server")).await;
    let app_password = create_app_password(&srv.server.url(), &srv.admin_password).await;
    let client = DavClient::new(&srv.server.url(), "admin", &app_password).unwrap();
    client
        .probe()
        .await
        .expect("app password signs in to /dav/");
    assert!(matches!(
        DavClient::new(&srv.server.url(), "admin", "wrong")
            .unwrap()
            .probe()
            .await,
        Err(artcraft_cloud_desktop_core::dav::DavError::Unauthorized)
    ));
    let remote = Remote(client.clone());
    let local = tmp.path().join("local");
    let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();

    // Initial sync: both sides have something the other lacks.
    remote.put("Docs/a.txt", "remote a").await;
    remote.put("top.txt", "remote top").await;
    write(&local, "Docs/b.txt", "local b");
    write(&local, "local-only.txt", "local only");
    write(&local, "Café & Ünïcode #1.txt", "unicode");
    write(&local, ".DS_Store", "junk");
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(read(&local, "Docs/a.txt").as_deref(), Some("remote a"));
    assert_eq!(read(&local, "top.txt").as_deref(), Some("remote top"));
    assert_eq!(remote.get("Docs/b.txt").await.as_deref(), Some("local b"));
    assert_eq!(
        remote.get("local-only.txt").await.as_deref(),
        Some("local only")
    );
    assert_eq!(
        remote.get("Café & Ünïcode #1.txt").await.as_deref(),
        Some("unicode")
    );
    assert!(
        !remote.exists(".DS_Store").await,
        "OS clutter is not uploaded"
    );
    assert!(
        !tree(&local).iter().any(|p| p.contains(".~acsync-")),
        "no partial files left"
    );

    // Nothing changed: nothing to do.
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.changes(), 0, "{r:?}");

    // Local create, edit, delete, new empty folder.
    write(&local, "new.txt", "new");
    write(&local, "top.txt", "top edited locally");
    std::fs::remove_file(local.join("Docs/a.txt")).unwrap();
    std::fs::create_dir_all(local.join("Empty dir")).unwrap();
    let trash_before = trash_count(&srv.data);
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(
        (r.uploaded, r.deleted_remote, r.created_dirs),
        (2, 1, 1),
        "{r:?}"
    );
    assert_eq!(remote.get("new.txt").await.as_deref(), Some("new"));
    assert_eq!(
        remote.get("top.txt").await.as_deref(),
        Some("top edited locally")
    );
    assert!(!remote.exists("Docs/a.txt").await);
    assert!(remote.exists("Empty dir").await);
    assert!(
        trash_count(&srv.data) > trash_before,
        "a delete from the desktop goes to the server's trash"
    );

    // Remote create, edit, delete, new nested folder.
    remote.put("remote-new.txt", "from the web").await;
    remote.put("new.txt", "new, edited on the web").await;
    client.delete("local-only.txt", false).await.unwrap();
    remote.put("R/S/deep.txt", "deep").await;
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(
        read(&local, "remote-new.txt").as_deref(),
        Some("from the web")
    );
    assert_eq!(
        read(&local, "new.txt").as_deref(),
        Some("new, edited on the web")
    );
    assert_eq!(read(&local, "local-only.txt"), None);
    assert_eq!(read(&local, "R/S/deep.txt").as_deref(), Some("deep"));

    // Both sides changed the same file: keep both, everywhere.
    write(&local, "top.txt", "local edit");
    remote.put("top.txt", "remote edit, longer").await;
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.conflicts.len(), 1, "{r:?}");
    assert_eq!(
        read(&local, "top.txt").as_deref(),
        Some("remote edit, longer")
    );
    let copies = conflict_copies(&local, "", "top");
    assert_eq!(copies.len(), 1, "{:?}", tree(&local));
    assert!(copies[0].ends_with(").txt"), "{copies:?}");
    assert_eq!(read(&local, &copies[0]).as_deref(), Some("local edit"));
    assert_eq!(remote.get(&copies[0]).await.as_deref(), Some("local edit"));
    assert_eq!(
        remote.get("top.txt").await.as_deref(),
        Some("remote edit, longer")
    );
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.changes(), 0, "settled after the conflict: {r:?}");

    // Same edit on both sides is not a conflict.
    write(&local, "same.txt", "same");
    remote.put("same.txt", "same").await;
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.conflicts.is_empty(), "{r:?}");

    // An edit that keeps the size is still an edit (content hash), a touch is not.
    std::thread::sleep(Duration::from_millis(20));
    write(&local, "new.txt", "NEW, EDITED ON THE WEB");
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.uploaded, 1, "{r:?}");
    assert_eq!(
        remote.get("new.txt").await.as_deref(),
        Some("NEW, EDITED ON THE WEB")
    );
    std::thread::sleep(Duration::from_millis(20));
    write(&local, "new.txt", "NEW, EDITED ON THE WEB");
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.changes(), 0, "rewritten with the same content: {r:?}");

    // Edit vs delete: the edit wins on both sides.
    write(&local, "remote-new.txt", "edited here, deleted there");
    client.delete("remote-new.txt", false).await.unwrap();
    std::fs::remove_file(local.join("same.txt")).unwrap();
    remote.put("same.txt", "edited there, deleted here").await;
    sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(
        remote.get("remote-new.txt").await.as_deref(),
        Some("edited here, deleted there")
    );
    assert_eq!(
        read(&local, "same.txt").as_deref(),
        Some("edited there, deleted here")
    );

    // Whole folders deleted on one side.
    std::fs::remove_dir_all(local.join("R")).unwrap();
    client.delete("Docs", true).await.unwrap();
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(!remote.exists("R").await, "{:?}", remote.files("").await);
    assert!(!local.join("Docs").exists(), "{:?}", tree(&local));

    // A folder deleted on the server while a new file was added to it here: the file survives.
    remote.put("Keep/old.txt", "old").await;
    sync_all(&client, &db, &local, &[]).await.unwrap();
    write(&local, "Keep/added-offline.txt", "mine");
    client.delete("Keep", true).await.unwrap();
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(
        remote.get("Keep/added-offline.txt").await.as_deref(),
        Some("mine")
    );
    assert_eq!(read(&local, "Keep/old.txt"), None);

    // Converged: both sides list the same files.
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert_eq!(r.changes(), 0, "{r:?}");
    let local_files: Vec<String> = tree(&local)
        .into_iter()
        .filter(|p| !p.ends_with(".DS_Store"))
        .collect();
    assert_eq!(local_files, remote.files("").await);

    srv.server.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_then_both_sides_edit_then_reconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("server");
    let srv = new_server(&data).await;
    let app_password = create_app_password(&srv.server.url(), &srv.admin_password).await;
    let local = tmp.path().join("local");
    let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
    let client = DavClient::new(&srv.server.url(), "admin", &app_password).unwrap();
    let remote = Remote(client.clone());
    remote.put("a.txt", "a v1").await;
    remote.put("b.txt", "b v1").await;
    remote.put("e.txt", "e v1").await;
    sync_all(&client, &db, &local, &[]).await.unwrap();

    // The server goes away (laptop on a train). Local work goes on.
    srv.server.stop().await.unwrap();
    write(&local, "a.txt", "a edited offline");
    write(&local, "c.txt", "created offline");
    std::fs::remove_file(local.join("b.txt")).unwrap();
    let before = tree(&local);
    let err = sync_all(&client, &db, &local, &[]).await.unwrap_err();
    assert!(matches!(err, SyncError::Offline(_)), "{err:?}");
    assert_eq!(tree(&local), before, "an offline pass changes nothing");
    assert_eq!(read(&local, "a.txt").as_deref(), Some("a edited offline"));

    // Back online (same data, another port); meanwhile someone edited on the server too.
    let server = start_server(&data, "unused-after-first-start-1").await;
    let client = DavClient::new(&server.url(), "admin", &app_password).unwrap();
    let remote = Remote(client.clone());
    remote.put("a.txt", "a edited on the server").await;
    remote.put("d.txt", "created on the server").await;
    remote.put("e.txt", "e v2").await;
    let r = sync_all(&client, &db, &local, &[]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.conflicts.len(), 1, "{r:?}");
    assert_eq!(
        remote.get("c.txt").await.as_deref(),
        Some("created offline")
    );
    assert!(!remote.exists("b.txt").await);
    assert_eq!(
        read(&local, "d.txt").as_deref(),
        Some("created on the server")
    );
    assert_eq!(read(&local, "e.txt").as_deref(), Some("e v2"));
    assert_eq!(
        read(&local, "a.txt").as_deref(),
        Some("a edited on the server")
    );
    let copies = conflict_copies(&local, "", "a");
    assert_eq!(copies.len(), 1);
    assert_eq!(
        read(&local, &copies[0]).as_deref(),
        Some("a edited offline")
    );
    assert_eq!(
        remote.get(&copies[0]).await.as_deref(),
        Some("a edited offline")
    );

    // A missing local folder (unplugged drive) is not read as "delete everything".
    std::fs::rename(&local, tmp.path().join("moved")).unwrap();
    let err = sync_all(&client, &db, &local, &[]).await.unwrap_err();
    assert!(matches!(err, SyncError::Local(_)), "{err:?}");
    assert!(remote.exists("a.txt").await && remote.exists("c.txt").await);
    server.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_chosen_folders_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = new_server(&tmp.path().join("server")).await;
    let app_password = create_app_password(&srv.server.url(), &srv.admin_password).await;
    let client = DavClient::new(&srv.server.url(), "admin", &app_password).unwrap();
    let remote = Remote(client.clone());
    remote.put("Photos/p.jpg", "photo").await;
    remote.put("Work/Clients/c.txt", "client").await;
    remote.put("Work/internal.txt", "internal").await;
    remote.put("Private/secret.txt", "secret").await;
    remote.put("root.txt", "root").await;
    let local = tmp.path().join("local");
    let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
    let folders = vec![
        "Photos".to_string(),
        "Work/Clients".to_string(),
        "New Folder".to_string(),
    ];
    let r = sync_all(&client, &db, &local, &folders).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(
        tree(&local),
        vec![
            "New Folder/",
            "Photos/",
            "Photos/p.jpg",
            "Work/",
            "Work/Clients/",
            "Work/Clients/c.txt"
        ]
    );
    assert!(
        remote.exists("New Folder").await,
        "a chosen folder that is missing is created"
    );
    write(&local, "Photos/new.jpg", "new photo");
    write(&local, "not-synced.txt", "outside the chosen folders");
    sync_all(&client, &db, &local, &folders).await.unwrap();
    assert_eq!(
        remote.get("Photos/new.jpg").await.as_deref(),
        Some("new photo")
    );
    assert!(!remote.exists("not-synced.txt").await);
    assert!(
        remote.exists("Private/secret.txt").await,
        "unchosen folders are left alone"
    );
    srv.server.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_sync_follows_local_changes_and_commands() {
    use artcraft_cloud_desktop_core::sync::{SyncConfig, SyncHandle, SyncStatus};
    let tmp = tempfile::tempdir().unwrap();
    let srv = new_server(&tmp.path().join("server")).await;
    let app_password = create_app_password(&srv.server.url(), &srv.admin_password).await;
    let local = tmp.path().join("local");
    let db = std::sync::Arc::new(StateDb::open(&tmp.path().join("state.sqlite")).unwrap());
    let handle = SyncHandle::spawn(
        &tokio::runtime::Handle::current(),
        SyncConfig {
            server_url: srv.server.url(),
            username: "admin".into(),
            password: app_password.clone(),
            local_folder: local.clone(),
            folders: vec![],
            poll: Duration::from_secs(3600),
            start_paused: false,
        },
        db,
    )
    .unwrap();
    let mut status = handle.subscribe();
    let idle = |s: &SyncStatus| matches!(s, SyncStatus::Idle { .. });
    tokio::time::timeout(Duration::from_secs(20), status.wait_for(idle))
        .await
        .unwrap()
        .unwrap();

    // A file saved in the folder is uploaded without pressing anything (file watcher).
    let remote = Remote(DavClient::new(&srv.server.url(), "admin", &app_password).unwrap());
    write(&local, "watched.txt", "saved locally");
    let mut uploaded = false;
    for _ in 0..200 {
        if remote.get("watched.txt").await.as_deref() == Some("saved locally") {
            uploaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(uploaded, "the watcher started a pass");

    // Server changes come down on "Sync now" (the timer is an hour here).
    remote.put("from-web.txt", "web").await;
    handle.sync_now();
    let mut downloaded = false;
    for _ in 0..200 {
        if read(&local, "from-web.txt").as_deref() == Some("web") {
            downloaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(downloaded);

    handle.pause();
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|s| *s == SyncStatus::Paused),
    )
    .await
    .unwrap()
    .unwrap();
    write(&local, "while-paused.txt", "x");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !remote.exists("while-paused.txt").await,
        "paused means paused"
    );
    handle.resume();
    let mut resumed = false;
    for _ in 0..200 {
        if remote.exists("while-paused.txt").await {
            resumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(resumed);

    // Offline shows as Offline, not as an error.
    srv.server.stop().await.unwrap();
    handle.sync_now();
    tokio::time::timeout(
        Duration::from_secs(20),
        status.wait_for(|s| matches!(s, SyncStatus::Offline(_))),
    )
    .await
    .unwrap()
    .unwrap();
    handle.stop().await;
}
