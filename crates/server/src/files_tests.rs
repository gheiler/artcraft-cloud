//! Folder upload, bulk actions, stars and zip downloads.

use std::io::Read;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::{json, Env};
use artcraft_cloud_types::files::{BulkResult, ZipInfo};
use artcraft_cloud_types::{DirListing, FileEntry};

fn multipart(name: &str, data: &[u8]) -> (String, Vec<u8>) {
    let boundary = "----artcrafttest";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn upload(
    env: &Env,
    dir: &str,
    name: &str,
    data: &[u8],
    parents: bool,
) -> (StatusCode, Vec<u8>) {
    let (content_type, body) = multipart(name, data);
    let mut uri = format!("/api/files/upload?path={}", dir.replace(' ', "%20"));
    if parents {
        uri.push_str("&parents=1");
    }
    let (status, _, out) = env
        .call(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body))
                .unwrap(),
        )
        .await;
    (status, out)
}

async fn list(env: &Env, dir: &str) -> DirListing {
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri(format!("/api/files?path={dir}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    json(&body)
}

async fn bulk(env: &Env, body: serde_json::Value) -> (StatusCode, BulkResult) {
    let (status, _, out) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/bulk")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
    let result = if status == StatusCode::OK {
        json(&out)
    } else {
        BulkResult::default()
    };
    (status, result)
}

fn names(listing: &DirListing) -> Vec<String> {
    listing.entries.iter().map(|e| e.name.clone()).collect()
}

#[tokio::test]
async fn folder_uploads_keep_their_structure_and_never_overwrite() {
    let env = Env::boot().await;
    let (status, body) = upload(&env, "Photos/2026/Trip", "a.jpg", b"one", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let first: FileEntry = json(&body);
    assert_eq!(
        (first.name.as_str(), first.path.as_str()),
        ("a.jpg", "Photos/2026/Trip/a.jpg")
    );

    // The same name again is kept next to the first, not written over it.
    let (_, body) = upload(&env, "Photos/2026/Trip", "a.jpg", b"two", true).await;
    let second: FileEntry = json(&body);
    assert_eq!(second.name, "a (1).jpg");
    let (_, body) = upload(&env, "Photos/2026/Trip", "a.jpg", b"three", true).await;
    assert_eq!(json::<FileEntry>(&body).name, "a (2).jpg");
    let (_, _, content) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=Photos/2026/Trip/a.jpg")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(content, b"one");

    // A name without an extension, and a dotfile.
    upload(&env, "", "README", b"x", false).await;
    let (_, body) = upload(&env, "", "README", b"y", false).await;
    assert_eq!(json::<FileEntry>(&body).name, "README (1)");
    upload(&env, "", ".env", b"x", false).await;
    let (_, body) = upload(&env, "", ".env", b"y", false).await;
    assert_eq!(json::<FileEntry>(&body).name, ".env (1)");

    // Without `parents` a missing folder is still an error; a path that escapes never works.
    let (status, _) = upload(&env, "Nope/Deeper", "a.txt", b"x", false).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = upload(&env, "../escape", "a.txt", b"x", true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A file in the way of a folder is refused.
    let (status, _) = upload(&env, "README/inside", "a.txt", b"x", true).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Empty folders are made with mkdir + parents, and again without error.
    for _ in 0..2 {
        let (status, _, _) = env
            .call(
                Request::builder()
                    .method("POST")
                    .uri("/api/files/mkdir?parents=1")
                    .body(Body::from(r#"{"path":"Empty/Inner"}"#))
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let listing = list(&env, "Empty").await;
    assert_eq!(names(&listing), vec!["Inner"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_uploads_into_one_new_folder_all_land() {
    let env = std::sync::Arc::new(Env::boot().await);
    for round in 0..5 {
        let mut jobs = Vec::new();
        for n in 0..6 {
            let env = env.clone();
            jobs.push(tokio::spawn(async move {
                let (status, body) = upload(
                    &env,
                    &format!("Race{round}/a/b"),
                    &format!("f{n}.txt"),
                    b"x",
                    true,
                )
                .await;
                (status, String::from_utf8_lossy(&body).to_string())
            }));
        }
        for job in jobs {
            let (status, body) = job.await.unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(
            list(&env, &format!("Race{round}/a/b")).await.entries.len(),
            6
        );
    }
}

#[tokio::test]
async fn bulk_actions_report_each_failure_and_stars_follow_moves() {
    let env = Env::boot().await;
    for (dir, name) in [
        ("", "a.txt"),
        ("", "b.txt"),
        ("", "c.txt"),
        ("Dest", "b.txt"),
    ] {
        let (status, _) = upload(&env, dir, name, name.as_bytes(), true).await;
        assert_eq!(status, StatusCode::OK);
    }
    // Star two files; the listing says which.
    let (status, result) = bulk(
        &env,
        serde_json::json!({"op": "star", "paths": ["a.txt", "b.txt", "missing.txt"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result.done, 2);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].path, "missing.txt");
    let top = list(&env, "").await;
    let mut starred = top.starred.clone();
    starred.sort();
    assert_eq!(starred, vec!["a.txt".to_string(), "b.txt".to_string()]);

    // Move: b.txt clashes with Dest/b.txt, the others go through.
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "move", "paths": ["a.txt", "b.txt", "c.txt"], "to_dir": "Dest"}),
    )
    .await;
    assert_eq!(result.done, 2);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].path, "b.txt");
    assert_eq!(result.failed[0].error, "already exists");
    assert_eq!(names(&list(&env, "").await), vec!["Dest", "b.txt"]);
    let dest = list(&env, "Dest").await;
    assert_eq!(names(&dest), vec!["a.txt", "b.txt", "c.txt"]);
    assert_eq!(
        dest.starred,
        vec!["Dest/a.txt".to_string()],
        "a star moves with its file"
    );
    assert_eq!(list(&env, "").await.starred, vec!["b.txt".to_string()]);

    // Moving to where it already is changes nothing and is not an error. Moving a folder into
    // itself is reported.
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "move", "paths": ["Dest/a.txt"], "to_dir": "Dest"}),
    )
    .await;
    assert_eq!((result.done, result.failed.len()), (1, 0));
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "move", "paths": ["Dest"], "to_dir": "Dest"}),
    )
    .await;
    assert_eq!(result.failed.len(), 1, "a folder cannot go into itself");
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "move", "paths": ["Dest"], "to_dir": ""}),
    )
    .await;
    assert_eq!(
        (result.done, result.failed.len()),
        (1, 0),
        "already in the top folder"
    );
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "move", "paths": ["Dest"], "to_dir": "Dest/sub"}),
    )
    .await;
    assert_eq!(result.failed.len(), 1);

    // A folder's rename carries the stars inside it.
    bulk(&env, serde_json::json!({"op": "star", "paths": ["Dest"]})).await;
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/rename")
                .body(Body::from(r#"{"path":"Dest","name":"Moved"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let top = list(&env, "").await;
    assert!(
        top.starred.contains(&"Moved".to_string()) && top.starred.contains(&"b.txt".to_string())
    );
    assert_eq!(
        list(&env, "Moved").await.starred,
        vec!["Moved/a.txt".to_string()]
    );

    // Unstar, then trash: trashed files are no longer starred, and a later file of the same name
    // does not inherit the star.
    bulk(
        &env,
        serde_json::json!({"op": "unstar", "paths": ["b.txt"]}),
    )
    .await;
    assert!(!list(&env, "").await.starred.contains(&"b.txt".to_string()));
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "trash", "paths": ["Moved", "b.txt", "ghost"]}),
    )
    .await;
    assert_eq!((result.done, result.failed.len()), (2, 1));
    assert!(names(&list(&env, "").await).is_empty());
    upload(&env, "Moved", "a.txt", b"new", true).await;
    assert!(list(&env, "Moved").await.starred.is_empty());
    let (_, _, trash) = env
        .call(
            Request::builder()
                .uri("/api/trash")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(
        json::<Vec<artcraft_cloud_types::TrashEntry>>(&trash).len(),
        2
    );

    // Bad requests.
    assert_eq!(
        bulk(&env, serde_json::json!({"op": "explode", "paths": ["x"]}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        bulk(&env, serde_json::json!({"op": "trash", "paths": []}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        bulk(&env, serde_json::json!({"op": "move", "paths": ["x"]}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (_, result) = bulk(
        &env,
        serde_json::json!({"op": "trash", "paths": ["../etc", ""]}),
    )
    .await;
    assert_eq!((result.done, result.failed.len()), (0, 2));
}

#[tokio::test]
async fn other_people_cannot_reach_my_files_through_bulk_or_zip() {
    let env = Env::boot().await;
    upload(&env, "", "secret.txt", b"mine", false).await;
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
    let call = |method: &str, uri: &str, body: &str| {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap();
        req.headers_mut()
            .insert(header::COOKIE, eve.parse().unwrap());
        req.headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        req
    };
    let (_, _, out) = env
        .call(call(
            "POST",
            "/api/files/bulk",
            r#"{"op":"trash","paths":["secret.txt"]}"#,
        ))
        .await;
    assert_eq!(json::<BulkResult>(&out).done, 0);
    let (status, _, _) = env
        .call(call("GET", "/api/files/zip?name=secret.txt", ""))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // And without signing in at all.
    let mut anon = Request::builder()
        .uri("/api/files/zip")
        .body(Body::empty())
        .unwrap();
    anon.headers_mut()
        .insert(header::COOKIE, "artcraft_session=nope".parse().unwrap());
    let (status, _, _) = env.call(anon).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(names(&list(&env, "").await), vec!["secret.txt"]);
}

fn read_zip(bytes: &[u8]) -> Vec<(String, Vec<u8>, bool, zip::CompressionMethod)> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("a valid zip");
    let mut out = Vec::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).expect("entry");
        let mut data = Vec::new();
        file.read_to_end(&mut data).expect("crc checks out");
        out.push((
            file.name().to_string(),
            data,
            file.is_dir(),
            file.compression(),
        ));
    }
    out
}

#[tokio::test]
async fn folders_and_selections_download_as_a_streamed_zip() {
    let env = Env::boot().await;
    let big: Vec<u8> = (0..400_000u32)
        .flat_map(|n| format!("line {n}\n").into_bytes())
        .collect();
    for (dir, name, data) in [
        ("Reports/2026", "q3 – Übersicht.txt", &big[..]),
        ("Reports/2026", "report.docx", b"PK-not-really-but-stored"),
        ("Reports", "top.txt", b"top"),
    ] {
        let (status, body) = upload(&env, dir, name, data, true).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{name}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/files/mkdir?parents=1")
            .body(Body::from(r#"{"path":"Reports/Empty"}"#))
            .unwrap(),
    )
    .await;
    upload(&env, "", "loose.txt", b"loose", false).await;

    // The size first.
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/zip?path=&name=Reports&info=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let info: ZipInfo = json(&body);
    assert_eq!(
        (info.files, info.folders, info.name.as_str()),
        (3, 3, "Reports.zip")
    );
    assert_eq!(info.bytes, big.len() as u64 + 24 + 3);

    // One folder: the archive holds the folder itself, empty folders included.
    let (status, headers, body) = env
        .call(
            Request::builder()
                .uri("/api/files/zip?path=&name=Reports")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/zip"
    );
    assert!(
        headers.get(header::CONTENT_LENGTH).is_none(),
        "it is streamed, not measured first"
    );
    let disposition = headers
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        disposition.starts_with("attachment;") && disposition.contains("Reports.zip"),
        "{disposition}"
    );
    assert!(
        body.len() < big.len() / 3,
        "text is deflated: {} bytes",
        body.len()
    );
    let entries = read_zip(&body);
    let listed: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        listed,
        vec![
            "Reports/",
            "Reports/2026/",
            "Reports/2026/q3 – Übersicht.txt",
            "Reports/2026/report.docx",
            "Reports/Empty/",
            "Reports/top.txt"
        ]
    );
    assert_eq!(entries[2].1, big);
    assert_eq!(entries[2].3, zip::CompressionMethod::Deflated);
    assert_eq!(entries[3].1, b"PK-not-really-but-stored");
    assert_eq!(
        entries[3].3,
        zip::CompressionMethod::Stored,
        "a docx is already compressed"
    );
    assert!(entries[1].2 && entries[4].2, "folders are folder entries");

    // A selection of a file and a folder, from the top: no folder around them.
    let (_, headers, body) = env
        .call(
            Request::builder()
                .uri("/api/files/zip?path=&name=loose.txt&name=Reports")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(headers
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("My files.zip"));
    let listed: Vec<String> = read_zip(&body).into_iter().map(|e| e.0).collect();
    assert_eq!(listed.first().map(String::as_str), Some("loose.txt"));
    assert!(listed.contains(&"Reports/top.txt".to_string()));

    // A whole folder by its own path; a folder inside a folder.
    let (_, headers, body) = env
        .call(
            Request::builder()
                .uri("/api/files/zip?path=Reports")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(headers
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("Reports.zip"));
    let listed: Vec<String> = read_zip(&body).into_iter().map(|e| e.0).collect();
    assert_eq!(
        listed,
        vec![
            "2026/",
            "2026/q3 – Übersicht.txt",
            "2026/report.docx",
            "Empty/",
            "top.txt"
        ]
    );

    // Escapes and missing names are refused before anything is streamed.
    for uri in [
        "/api/files/zip?name=..",
        "/api/files/zip?path=..&name=x",
        "/api/files/zip?name=a/b",
        "/api/files/zip?name=missing",
    ] {
        let (status, _, _) = env
            .call(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{uri}: {status}"
        );
    }
}

#[tokio::test]
async fn a_cancelled_zip_stops_its_worker() {
    let env = Env::boot().await;
    let big: Vec<u8> = (0..600_000u32)
        .flat_map(|n| format!("{:x}\n", n.wrapping_mul(2_654_435_761)).into_bytes())
        .collect();
    upload(&env, "Big", "data.txt", &big, true).await;
    let before = crate::archive::active();
    let mut req = Request::builder()
        .uri("/api/files/zip?name=Big")
        .body(Body::empty())
        .unwrap();
    req.headers_mut()
        .insert(header::COOKIE, env.cookie.parse().unwrap());
    req.headers_mut()
        .insert("x-requested-with", "artcraft".parse().unwrap());
    let response = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    // Read a little, then walk away like a browser that cancelled the download.
    let first = body.frame().await.unwrap().unwrap();
    assert!(first.into_data().map(|d| !d.is_empty()).unwrap_or(false));
    drop(body);
    for _ in 0..100 {
        if crate::archive::active() == before {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the zip worker kept running after the download was cancelled");
}
