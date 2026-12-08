//! Trash retention and restore, Recent, Starred, usage, and WebDAV deletes.

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use base64::Engine;
use tower::ServiceExt;

use super::{json, Env};
use artcraft_cloud_types::files::Usage;
use artcraft_cloud_types::{FileEntry, TrashEntry};

fn put(env: &Env, path: &str, data: &[u8]) -> std::path::PathBuf {
    let home = env.state.store.home(1);
    let target = home.join(path);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, data).unwrap();
    target
}

fn set_mtime(path: &std::path::Path, secs_ago: u64) {
    let time = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

async fn get<T: serde::de::DeserializeOwned>(env: &Env, uri: &str) -> T {
    let (status, _, body) = env
        .call(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{uri}: {}",
        String::from_utf8_lossy(&body)
    );
    json(&body)
}

async fn post(env: &Env, uri: &str, body: &str) -> StatusCode {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .body(Body::from(body.to_string()))
        .unwrap();
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    env.call(req).await.0
}

#[tokio::test]
async fn recent_lists_the_newest_files_across_folders() {
    let env = Env::boot().await;
    let old = put(&env, "a/old.txt", b"o");
    let mid = put(&env, "a/b/mid.txt", b"mm");
    let new = put(&env, "new.txt", b"nnn");
    put(&env, "ignored.txt.artcraft-partial", b"x");
    std::fs::create_dir_all(env.state.store.home(1).join("empty-dir")).unwrap();
    set_mtime(&old, 5000);
    set_mtime(&mid, 3000);
    set_mtime(&new, 10);
    let list: Vec<FileEntry> = get(&env, "/api/files/recent").await;
    let paths: Vec<_> = list.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        ["new.txt", "a/b/mid.txt", "a/old.txt"],
        "newest first, no folders, no partial uploads"
    );
    assert_eq!(list[1].size, 2);
    let two: Vec<FileEntry> = get(&env, "/api/files/recent?limit=2").await;
    assert_eq!(two.len(), 2);
    assert_eq!(two[0].path, "new.txt");
}

#[tokio::test]
async fn starred_lists_everything_starred_and_forgets_what_is_gone() {
    let env = Env::boot().await;
    put(&env, "docs/plan.txt", b"p");
    put(&env, "top.txt", b"t");
    std::fs::create_dir_all(env.state.store.home(1).join("Photos")).unwrap();
    assert_eq!(
        post(
            &env,
            "/api/files/bulk",
            r#"{"op":"star","paths":["docs/plan.txt","top.txt","Photos"]}"#
        )
        .await,
        StatusCode::OK
    );
    let list: Vec<FileEntry> = get(&env, "/api/files/starred").await;
    let names: Vec<_> = list.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        names,
        ["Photos", "docs/plan.txt", "top.txt"],
        "folders first, then by name"
    );
    // Removed from outside: it drops out of the list and its star is forgotten.
    std::fs::remove_file(env.state.store.home(1).join("top.txt")).unwrap();
    let list: Vec<FileEntry> = get(&env, "/api/files/starred").await;
    assert_eq!(list.len(), 2);
    assert_eq!(
        env.state
            .db
            .all_starred(1, crate::db::LOCAL_STORAGE_ID)
            .unwrap()
            .len(),
        2
    );
    // Trashing unstars.
    assert_eq!(
        post(
            &env,
            "/api/files/bulk",
            r#"{"op":"trash","paths":["docs"]}"#
        )
        .await,
        StatusCode::OK
    );
    let list: Vec<FileEntry> = get(&env, "/api/files/starred").await;
    assert_eq!(
        list.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        ["Photos"]
    );
}

#[tokio::test]
async fn usage_counts_files_and_the_trash_apart() {
    let env = Env::boot().await;
    put(&env, "a.bin", &[0u8; 1000]);
    put(&env, "d/b.bin", &[0u8; 500]);
    put(&env, "d/e/c.bin", &[0u8; 24]);
    let usage: Usage = get(&env, "/api/files/usage").await;
    assert_eq!(
        (usage.used, usage.files, usage.folders, usage.trash),
        (1524, 3, 2, 0)
    );
    assert!(usage.available.is_some_and(|free| free > 0));
    assert_eq!(
        post(&env, "/api/files/bulk", r#"{"op":"trash","paths":["d"]}"#).await,
        StatusCode::OK
    );
    let usage: Usage = get(&env, "/api/files/usage").await;
    assert_eq!(
        (usage.used, usage.files, usage.folders, usage.trash),
        (1000, 1, 0, 524)
    );
}

#[tokio::test]
async fn other_people_see_only_their_own_recent_starred_and_usage() {
    let env = Env::boot().await;
    put(&env, "secret.txt", b"mine");
    post(
        &env,
        "/api/files/bulk",
        r#"{"op":"star","paths":["secret.txt"]}"#,
    )
    .await;
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/users")
                .body(Body::from(
                    r#"{"username":"eve","password":"eve-password-1","role":"user"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let eve = env.login("eve", "eve-password-1").await;
    for uri in ["/api/files/recent", "/api/files/starred"] {
        let mut req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        req.headers_mut()
            .insert(header::COOKIE, eve.parse().unwrap());
        let (status, _, body) = env.call(req).await;
        assert_eq!(
            (status, body.as_slice()),
            (StatusCode::OK, b"[]".as_slice()),
            "{uri}"
        );
    }
    let mut req = Request::builder()
        .uri("/api/files/usage")
        .body(Body::empty())
        .unwrap();
    req.headers_mut()
        .insert(header::COOKIE, eve.parse().unwrap());
    let (_, _, body) = env.call(req).await;
    assert_eq!(json::<Usage>(&body).used, 0);
}

#[tokio::test]
async fn the_trash_says_when_it_empties_and_the_cleanup_removes_only_what_expired() {
    let env = Env::boot().await;
    put(&env, "old.txt", b"old");
    put(&env, "fresh.txt", b"fresh");
    post(
        &env,
        "/api/files/bulk",
        r#"{"op":"trash","paths":["old.txt","fresh.txt"]}"#,
    )
    .await;
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row.expires_at, row.deleted_at + 30 * 86_400);
    }
    // Make `old.txt` 31 days old, `fresh.txt` 29.
    let old_id = rows
        .iter()
        .find(|r| r.name == "old.txt")
        .unwrap()
        .id
        .clone();
    let fresh_id = rows
        .iter()
        .find(|r| r.name == "fresh.txt")
        .unwrap()
        .id
        .clone();
    let now = crate::paths::now_secs();
    env.state
        .db
        .with_conn(|c| {
            c.execute(
                "UPDATE trash SET deleted_at = ?1 WHERE id = ?2",
                rusqlite::params![now - 31 * 86_400, old_id],
            )?;
            c.execute(
                "UPDATE trash SET deleted_at = ?1 WHERE id = ?2",
                rusqlite::params![now - 29 * 86_400, fresh_id],
            )?;
            Ok(())
        })
        .unwrap();
    let removed = env.state.store.purge_expired(now - 30 * 86_400).unwrap();
    assert_eq!(removed, 1);
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    assert_eq!(
        rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["fresh.txt"]
    );
    assert!(
        !env.state.store.trash_root.join("1").join(&old_id).exists(),
        "the files are gone from the disk too"
    );
    assert!(env
        .state
        .store
        .trash_root
        .join("1")
        .join(&fresh_id)
        .exists());
}

#[tokio::test]
async fn a_trash_that_never_empties_has_no_expiry() {
    let env = Env::boot_with(|c| c.trash_days = 0).await;
    put(&env, "a.txt", b"a");
    post(
        &env,
        "/api/files/bulk",
        r#"{"op":"trash","paths":["a.txt"]}"#,
    )
    .await;
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    assert_eq!(rows[0].expires_at, 0);
}

#[tokio::test]
async fn restore_puts_it_back_even_when_the_name_was_taken_meanwhile() {
    let env = Env::boot().await;
    put(&env, "docs/report.txt", b"first");
    post(
        &env,
        "/api/files/bulk",
        r#"{"op":"trash","paths":["docs/report.txt"]}"#,
    )
    .await;
    put(&env, "docs/report.txt", b"second");
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    let mut req = Request::builder()
        .method("POST")
        .uri(format!("/api/trash/{}/restore", rows[0].id))
        .body(Body::empty())
        .unwrap();
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let (status, _, body) = env.call(req).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let restored: FileEntry = json(&body);
    assert_eq!(restored.path, "docs/report (1).txt");
    let home = env.state.store.home(1);
    assert_eq!(
        std::fs::read(home.join("docs/report.txt")).unwrap(),
        b"second",
        "what is there is not touched"
    );
    assert_eq!(
        std::fs::read(home.join("docs/report (1).txt")).unwrap(),
        b"first"
    );
    assert!(get::<Vec<TrashEntry>>(&env, "/api/trash").await.is_empty());
}

#[tokio::test]
async fn webdav_deletes_go_to_the_trash_and_can_be_restored() {
    let env = Env::boot().await;
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:admin-password-test")
    );
    let dav = |method: &str, uri: &str, extra: &[(&str, &str)], body: &'static [u8]| {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(uri)
            .header(header::AUTHORIZATION, &auth);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        req.body(Body::from(body)).unwrap()
    };
    let send = |req: Request<Body>| {
        let app = env.app.clone();
        async move { app.oneshot(req).await.unwrap().status() }
    };
    assert_eq!(
        send(dav("MKCOL", "/dav/Work", &[], b"")).await,
        StatusCode::CREATED
    );
    assert_eq!(
        send(dav("PUT", "/dav/Work/a.txt", &[], b"alpha")).await,
        StatusCode::CREATED
    );
    assert_eq!(
        send(dav("PUT", "/dav/b.txt", &[], b"beta")).await,
        StatusCode::CREATED
    );

    // DELETE of a file and of a folder: gone from the drive, present in the trash.
    assert_eq!(
        send(dav("DELETE", "/dav/b.txt", &[], b"")).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(dav("DELETE", "/dav/Work", &[], b"")).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(dav("GET", "/dav/b.txt", &[], b"")).await,
        StatusCode::NOT_FOUND
    );
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    let mut names: Vec<_> = rows
        .iter()
        .map(|r| (r.original_path.as_str(), r.is_dir))
        .collect();
    names.sort();
    assert_eq!(names, [("Work", true), ("b.txt", false)]);
    assert!(rows.iter().all(|r| r.expires_at > r.deleted_at));

    // MOVE onto an existing file with Overwrite: T puts the replaced file in the trash too.
    assert_eq!(
        send(dav("PUT", "/dav/x.txt", &[], b"x1")).await,
        StatusCode::CREATED
    );
    assert_eq!(
        send(dav("PUT", "/dav/y.txt", &[], b"y1")).await,
        StatusCode::CREATED
    );
    let moved = send(dav(
        "MOVE",
        "/dav/x.txt",
        &[("destination", "/dav/y.txt"), ("overwrite", "T")],
        b"",
    ))
    .await;
    assert!(moved.is_success(), "{moved}");
    let rows: Vec<TrashEntry> = get(&env, "/api/trash").await;
    assert!(
        rows.iter().any(|r| r.original_path == "y.txt"),
        "the overwritten file is recoverable"
    );

    // And a restore through the API brings the deleted folder back for WebDAV.
    let work = rows.iter().find(|r| r.original_path == "Work").unwrap();
    assert_eq!(
        post(&env, &format!("/api/trash/{}/restore", work.id), "").await,
        StatusCode::OK
    );
    assert_eq!(
        send(dav("GET", "/dav/Work/a.txt", &[], b"")).await,
        StatusCode::OK
    );
}
