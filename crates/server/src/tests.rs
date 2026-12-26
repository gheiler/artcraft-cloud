use std::path::Path;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use base64::Engine;
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::{bootstrap, router, Config};

#[path = "files_tests.rs"]
mod files_tests;
#[path = "library_tests.rs"]
mod library_tests;

struct Env {
    _dir: tempfile::TempDir,
    app: axum::Router,
    cookie: String,
    state: crate::AppState,
}

impl Env {
    async fn boot() -> Self {
        let dir = tempfile::tempdir().expect("temp");
        let config = Config::for_tests(dir.path());
        let boot = bootstrap(&config).expect("bootstrap");
        let state = boot.state.clone();
        let app = router(boot.state);
        let mut env = Self {
            _dir: dir,
            app,
            cookie: String::new(),
            state,
        };
        env.cookie = env.login("admin", "admin-password-test").await;
        env
    }

    /// Like `boot`, with the configuration changed first.
    async fn boot_with(change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("temp");
        let mut config = Config::for_tests(dir.path());
        change(&mut config);
        let boot = bootstrap(&config).expect("bootstrap");
        let state = boot.state.clone();
        let app = router(boot.state);
        let mut env = Self {
            _dir: dir,
            app,
            cookie: String::new(),
            state,
        };
        env.cookie = env.login("admin", "admin-password-test").await;
        env
    }

    async fn login(&self, username: &str, password: &str) -> String {
        let (status, headers, _) = self
            .call(
                Request::builder()
                    .method("POST")
                    .uri("/api/session")
                    .body(Body::from(format!(
                        r#"{{"username":"{username}","password":"{password}"}}"#
                    )))
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "login {username}");
        headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn call(&self, mut req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let method = req.method().clone();
        let path = req.uri().path().to_string();
        let headers = req.headers_mut();
        headers.insert("x-requested-with", "artcraft".parse().unwrap());
        if !self.cookie.is_empty() && !headers.contains_key(header::COOKIE) {
            headers.insert(header::COOKIE, self.cookie.parse().unwrap());
        }
        if !headers.contains_key(header::CONTENT_TYPE)
            && matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
            && !path.contains("/content")
            && !path.ends_with("/upload")
            && path != "/dav"
            && !path.starts_with("/dav/")
        {
            headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        }
        let response = self.app.clone().oneshot(req).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, headers, bytes)
    }
}

fn json<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> T {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(bytes)))
}

#[tokio::test]
async fn auth_sessions_and_admin_users() {
    let env = Env::boot().await;
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let me: artcraft_cloud_types::User = json(&body);
    assert_eq!(me.username, "admin");
    assert_eq!(me.role, "admin");

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/users")
                .body(Body::from(
                    r#"{"username":"ada","password":"ada-password","role":"user"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let ada_cookie = env.login("ada", "ada-password").await;
    let mut req = Request::builder()
        .uri("/api/users")
        .body(Body::empty())
        .unwrap();
    req.headers_mut()
        .insert(header::COOKIE, ada_cookie.parse().unwrap());
    let (status, _, _) = env.call(req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/session")
                .body(Body::from(r#"{"username":"ada","password":"nope-nope"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(String::from_utf8_lossy(&body).contains("invalid"));

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/users")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let users: Vec<artcraft_cloud_types::User> = json(&body);
    assert_eq!(status, StatusCode::OK);
    let ada = users.iter().find(|u| u.username == "ada").unwrap();
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri(format!("/api/users/{}/disable", ada.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/session")
                .body(Body::from(
                    r#"{"username":"ada","password":"ada-password"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn files_etag_trash_and_traversal() {
    let env = Env::boot().await;
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/mkdir")
                .body(Body::from(r#"{"path":"docs"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=docs/note.txt")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let written: artcraft_cloud_types::WriteResult = json(&body);
    assert_eq!(written.path, "docs/note.txt");

    let (status, headers, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=docs/note.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"hello");
    assert!(headers.get(header::ETAG).is_some());

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=docs/note.txt")
                .header(header::IF_MATCH, "\"not-the-etag\"")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from("nope"))
                .unwrap(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let err: artcraft_cloud_types::ErrorBody = json(&body);
    assert_eq!(err.etag.as_deref(), Some(written.etag.as_str()));

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=docs/note.txt")
                .header(header::IF_MATCH, format!("\"{}\"", written.etag))
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from("hello world"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let updated: artcraft_cloud_types::WriteResult = json(&body);
    assert_ne!(updated.etag, written.etag);
    assert!(updated.rev >= 1, "write results expose a revision");
    assert_eq!(
        updated.rev,
        artcraft_cloud_types::rev_from_etag(&updated.etag)
    );

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=docs/note.txt")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from("ignored"))
                .unwrap(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::PRECONDITION_FAILED,
        "overwrite without If-Match: {}",
        String::from_utf8_lossy(&body)
    );

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=docs/note.txt")
                .header(header::IF_MATCH, "*")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from("star"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let starred: artcraft_cloud_types::WriteResult = json(&body);

    let (status, headers, _) = env
        .call(
            Request::builder()
                .method("HEAD")
                .uri("/api/files/content?path=docs/note.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let head_etag = headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_matches('"').to_string());
    assert_eq!(head_etag.as_deref(), Some(starred.etag.as_str()));

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/stat?path=docs/note.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let meta: artcraft_cloud_types::FileEntry = json(&body);
    assert_eq!(meta.path, "docs/note.txt");
    assert_eq!(meta.etag, starred.etag);
    assert_eq!(meta.rev, starred.rev);
    assert_eq!(meta.size, 4);

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/copy")
                .body(Body::from(
                    r#"{"from":"docs/note.txt","to_dir":"docs","name":"copy.txt"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/rename")
                .body(Body::from(
                    r#"{"path":"docs/copy.txt","name":"renamed.txt"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/mkdir")
                .body(Body::from(r#"{"path":"other"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/move")
                .body(Body::from(
                    r#"{"from":"docs/renamed.txt","to_dir":"other"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=other/renamed.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"star");

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/files/delete")
                .body(Body::from(r#"{"path":"other/renamed.txt"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=other/renamed.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/trash")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let trash: Vec<artcraft_cloud_types::TrashEntry> = json(&body);
    assert_eq!(trash.len(), 1);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri(format!("/api/trash/{}/restore", trash[0].id))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=other/renamed.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"star");

    for bad in [
        "/api/files/content?path=../secret",
        "/api/files/content?path=docs/../../etc/passwd",
    ] {
        let (status, _, _) = env
            .call(Request::builder().uri(bad).body(Body::empty()).unwrap())
            .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{bad} -> {status}"
        );
    }
}

#[tokio::test]
async fn sharing_permissions_and_public_links() {
    let env = Env::boot().await;
    env.call(
        Request::builder()
            .method("PUT")
            .uri("/api/files/content?path=secret.txt")
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from("secret"))
            .unwrap(),
    )
    .await;
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/users")
            .body(Body::from(
                r#"{"username":"bea","password":"bea-password"}"#,
            ))
            .unwrap(),
    )
    .await;
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/users")
            .body(Body::from(
                r#"{"username":"cy","password":"cy-password-ok"}"#,
            ))
            .unwrap(),
    )
    .await;

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/shares")
                .body(Body::from(
                    r#"{"path":"secret.txt","grantee":"bea","permission":"view","public":false}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::Share = json(&body);

    let bea = env.login("bea", "bea-password").await;
    let mut read = Request::builder()
        .uri(format!("/api/shares/{}/content", view.id))
        .body(Body::empty())
        .unwrap();
    read.headers_mut()
        .insert(header::COOKIE, bea.parse().unwrap());
    let (status, _, body) = env.call(read).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"secret");

    let mut write = Request::builder()
        .method("PUT")
        .uri(format!("/api/shares/{}/content", view.id))
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from("changed"))
        .unwrap();
    write
        .headers_mut()
        .insert(header::COOKIE, bea.parse().unwrap());
    let (status, _, _) = env.call(write).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/shares")
                .body(Body::from(
                    r#"{"path":"secret.txt","grantee":"cy","permission":"edit","public":false}"#,
                ))
                .unwrap(),
        )
        .await;
    let edit: artcraft_cloud_types::Share = json(&body);
    assert_eq!(status, StatusCode::OK);
    let cy = env.login("cy", "cy-password-ok").await;
    let (_status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=secret.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body, b"secret");
    let mut write = Request::builder()
        .method("PUT")
        .uri(format!("/api/shares/{}/content?path=", edit.id))
        .header(
            header::IF_MATCH,
            format!("\"{}\"", {
                let (_, headers, _) = {
                    let mut read = Request::builder()
                        .uri(format!("/api/shares/{}/content", edit.id))
                        .body(Body::empty())
                        .unwrap();
                    read.headers_mut()
                        .insert(header::COOKIE, cy.parse().unwrap());
                    env.call(read).await
                };
                headers
                    .get(header::ETAG)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .trim_matches('"')
                    .to_string()
            }),
        )
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from("edited"))
        .unwrap();
    write
        .headers_mut()
        .insert(header::COOKIE, cy.parse().unwrap());
    let (status, _, body) = env.call(write).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let _ = status;

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=secret.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"edited");

    let mut stranger = Request::builder()
        .uri(format!("/api/shares/{}/content", edit.id))
        .body(Body::empty())
        .unwrap();
    stranger
        .headers_mut()
        .insert(header::COOKIE, bea.parse().unwrap());
    let (status, _, _) = env.call(stranger).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/shares")
                .body(Body::from(r#"{"path":"secret.txt","permission":"view","public":true,"password":"link-secret","expires_at":4102444800}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let link: artcraft_cloud_types::Share = json(&body);
    let token = link.token.unwrap();
    let mut open = Request::builder()
        .uri(format!("/api/public/{token}"))
        .body(Body::empty())
        .unwrap();
    open.headers_mut().remove(header::COOKIE);
    // call() injects the admin cookie. Build a fresh request through the app.
    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/public/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let view: artcraft_cloud_types::PublicShareView = json(&bytes);
    assert!(view.needs_password);

    let past = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/shares")
                .header("x-requested-with", "artcraft")
                .header(
                    header::COOKIE,
                    env.cookie.parse::<axum::http::HeaderValue>().unwrap(),
                )
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"path":"secret.txt","permission":"view","public":true,"expires_at":10}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(past.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webdav_round_trip() {
    let env = Env::boot().await;
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:admin-password-test")
    );
    let (status, _headers) = env
        .app
        .clone()
        .oneshot(Request::builder().uri("/dav/").body(Body::empty()).unwrap())
        .await
        .unwrap()
        .into_parts_status();
    let _ = status;

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .uri("/dav/")
                .header("depth", "0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().get(header::WWW_AUTHENTICATE).is_some());

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::from_bytes(b"MKCOL").unwrap())
                .uri("/dav/folder")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/dav/folder/a.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::from("dav"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/dav/folder/a.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"dav");

    // A name that starts with "dav" keeps it.
    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/dav/dav-notes.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::from("notes"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=dav-notes.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"notes");

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .uri("/dav/folder/")
                .header(header::AUTHORIZATION, &auth)
                .header("depth", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(xml.contains("a.txt"), "{xml}");

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::from_bytes(b"MOVE").unwrap())
                .uri("/dav/folder/a.txt")
                .header(header::AUTHORIZATION, &auth)
                .header("destination", "http://localhost/dav/moved.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/dav/moved.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"dav");

    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/dav/moved.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/dav/moved.txt")
                .header(header::AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn webdav_options_locks_and_app_passwords() {
    let env = Env::boot().await;
    let account_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:admin-password-test")
    );

    // OPTIONS is public so clients can discover WebDAV (class 2, LOCK).
    let (status, headers, _) = env
        .call(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/dav/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(headers.get("dav").unwrap().to_str().unwrap(), "1,2");
    let allow = headers.get(header::ALLOW).unwrap().to_str().unwrap();
    assert!(allow.contains("LOCK"), "{allow}");
    assert!(allow.contains("PROPFIND"), "{allow}");

    let (status, headers, _) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .uri("/dav/")
                .header("depth", "0")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get(header::WWW_AUTHENTICATE).is_some());

    // Create a file, then a lock, and refuse a PUT without the token.
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::from("one"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let lock_body = r#"<?xml version="1.0"?><d:lockinfo xmlns:d="DAV:"><d:lockscope><d:exclusive/></d:lockscope><d:locktype><d:write/></d:locktype><d:owner><d:href>finder</d:href></d:owner></d:lockinfo>"#;
    let (status, headers, body) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"LOCK").unwrap())
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .header("timeout", "Second-120")
                .header("depth", "0")
                .body(Body::from(lock_body))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let token = headers
        .get("lock-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_matches(['<', '>'])
        .to_string();
    assert!(token.starts_with("opaquelocktoken:"), "{token}");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains(&token), "{xml}");
    assert!(headers.get(header::CONTENT_LENGTH).is_some());

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::from("two"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::LOCKED);

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .header("if", format!("(<{token})"))
                .body(Body::from("two"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"two");
    // Content-Length must match the body (Finder and rclone both check it).
    let (status, headers, _) = env
        .call(
            Request::builder()
                .method(Method::HEAD)
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_LENGTH).unwrap(), "3");

    let (status, _, _) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"UNLOCK").unwrap())
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .header("lock-token", format!("<{token}>"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::from("three"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // GET of a folder is 405; PROPFIND lists it and includes content length and lock support.
    let (status, headers, _) = env
        .call(
            Request::builder()
                .uri("/dav/")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(headers.get(header::ALLOW).is_some());

    let (status, headers, body) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .uri("/dav/")
                .header(header::AUTHORIZATION, &account_auth)
                .header("depth", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(headers.get(header::CONTENT_LENGTH).is_some());
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("locked.txt"), "{xml}");
    assert!(xml.contains("getcontentlength"), "{xml}");
    assert!(xml.contains("supportedlock"), "{xml}");

    // MKCOL of an existing folder is 405.
    let (status, _, _) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"MKCOL").unwrap())
                .uri("/dav/folder-exists")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method(Method::from_bytes(b"MKCOL").unwrap())
                .uri("/dav/folder-exists")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    // A large file keeps its Content-Length on GET.
    let payload = vec![b'A'; 1_048_576];
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/dav/large.bin")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::from(payload.clone()))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, headers, body) = env
        .call(
            Request::builder()
                .uri("/dav/large.bin")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_LENGTH).unwrap(), "1048576");
    assert_eq!(body.len(), 1_048_576);
    assert_eq!(body, payload);

    // App passwords: created once, hashed at rest, work for WebDAV, and stop working when revoked.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/webdav/passwords")
                .body(Body::from(r#"{"name":"Laptop"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let created: artcraft_cloud_types::WebDavPassword = json(&body);
    assert_eq!(created.name, "Laptop");
    let secret = created.password.expect("shown once");
    assert!(secret.starts_with("accw_"), "{secret}");
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/webdav/passwords")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let listed: Vec<artcraft_cloud_types::WebDavPassword> = json(&body);
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].password.is_none(),
        "the secret is not stored or listed again"
    );

    let app_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("admin:{secret}"))
    );
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &app_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"three");

    // A second user cannot use this password, and the account password still works.
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/users")
                .body(Body::from(
                    r#"{"username":"ada","password":"ada-password","role":"user"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert!(status.is_success(), "create ada {status}");
    let ada_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("ada:{secret}"))
    );
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/dav/")
                .header(header::AUTHORIZATION, &ada_auth)
                .header("depth", "0")
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/webdav/passwords/{}", created.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &app_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/dav/locked.txt")
                .header(header::AUTHORIZATION, &account_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"three");

    // A live client sends many requests; only failed sign-ins are rate limited.
    for i in 0..25 {
        let (status, _, _) = env
            .call(
                Request::builder()
                    .method(Method::from_bytes(b"PROPFIND").unwrap())
                    .uri("/dav/")
                    .header(header::AUTHORIZATION, &account_auth)
                    .header("depth", "0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::MULTI_STATUS,
            "successful request {i} must not be throttled"
        );
    }
    let bad = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:wrong-password-xx")
    );
    let mut last = StatusCode::UNAUTHORIZED;
    for _ in 0..25 {
        let (status, _, _) = env
            .call(
                Request::builder()
                    .method(Method::from_bytes(b"PROPFIND").unwrap())
                    .uri("/dav/")
                    .header(header::AUTHORIZATION, &bad)
                    .header("depth", "0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        last = status;
        if status == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }
    assert_eq!(
        last,
        StatusCode::TOO_MANY_REQUESTS,
        "failed sign-ins are still rate limited"
    );
}

trait StatusParts {
    fn into_parts_status(self) -> (StatusCode, axum::http::HeaderMap);
}

impl StatusParts for axum::response::Response {
    fn into_parts_status(self) -> (StatusCode, axum::http::HeaderMap) {
        (self.status(), self.headers().clone())
    }
}

#[test]
fn oidc_configuration_refuses_to_boot() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::for_tests(dir.path());
    config.oidc_issuer = Some("https://idp.example".into());
    assert!(bootstrap(&config).is_err());
}

#[test]
fn home_stays_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::for_tests(dir.path());
    let boot = bootstrap(&config).unwrap();
    assert!(
        Path::new(dir.path()).join("db.sqlite").is_file() || dir.path().join("db.sqlite").exists()
    );
    let _ = boot;
}

#[test]
fn s3_storage_refuses_to_boot_without_a_mounted_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::for_tests(dir.path());
    config.storage_kind = crate::storage::StorageKind::S3;
    config.storage_dir = dir.path().join("storage");
    let err = bootstrap(&config)
        .err()
        .expect("no mount, no start")
        .to_string();
    assert!(err.contains("mount"), "{err}");
    // Nothing was created in the folder that should have been the bucket.
    assert!(!dir.path().join("storage").exists());
}

#[tokio::test]
async fn files_trash_and_scratch_live_in_the_storage_folder() {
    let storage = tempfile::tempdir().unwrap();
    let place = storage.path().to_path_buf();
    let env = Env::boot_with(|config| config.storage_dir = place).await;
    for folder in ["files", "trash", "tmp"] {
        assert!(storage.path().join(folder).is_dir(), "{folder}");
    }
    for folder in ["files", "trash"] {
        assert!(
            !env._dir.path().join(folder).exists(),
            "{folder} must not be in the data folder"
        );
    }
    assert!(env._dir.path().join("db.sqlite").is_file());
    let (status, _, body) = env
        .call(req("PUT", "/api/files/content?path=hello.txt", "hi", None))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = env
        .call(req(
            "POST",
            "/api/files/delete",
            r#"{"path":"hello.txt"}"#,
            None,
        ))
        .await;
    assert!(
        status.is_success(),
        "{status} {}",
        String::from_utf8_lossy(&body)
    );
    let trashed = std::fs::read_dir(storage.path().join("trash"))
        .unwrap()
        .flatten()
        .count();
    assert_eq!(
        trashed, 1,
        "the trash is next to the files, so a delete is a rename in one place"
    );
}

#[tokio::test]
async fn the_legacy_server_wide_storage_endpoint_is_gone() {
    let env = Env::boot().await;
    // Buckets are managed in the Storages page (`/api/admin/storages`); the rclone-era
    // `/api/admin/storage` has no reason to exist any more, for admins and users alike.
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/admin/storage")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

fn req(method: &str, uri: &str, body: &str, cookie: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body.to_string()))
        .unwrap();
    if let Some(cookie) = cookie {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
    }
    req
}

async fn make_user(env: &Env, name: &str, role: &str) -> i64 {
    let (status, _, body) = env
        .call(req(
            "POST",
            "/api/users",
            &format!(r#"{{"username":"{name}","password":"{name}-password","role":"{role}"}}"#),
            None,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    json::<artcraft_cloud_types::User>(&body).id
}

#[tokio::test]
async fn the_first_admin_is_super_and_alone_manages_admins() {
    let env = Env::boot().await;
    let (_, _, body) = env.call(req("GET", "/api/me", "", None)).await;
    let me: artcraft_cloud_types::User = json(&body);
    assert!(me.super_admin, "the bootstrap admin is the super admin");

    let bob = make_user(&env, "bob", "admin").await;
    let carol = make_user(&env, "carol", "user").await;
    let dave = make_user(&env, "dave", "user").await;
    let bob_cookie = env.login("bob", "bob-password").await;
    let carol_cookie = env.login("carol", "carol-password").await;

    // People list works for every admin, super or not (the People tab's first request).
    let (status, _, body) = env
        .call(req("GET", "/api/users", "", Some(&bob_cookie)))
        .await;
    assert_eq!(status, StatusCode::OK);
    let users: Vec<artcraft_cloud_types::User> = json(&body);
    assert_eq!(users.len(), 4);
    assert_eq!(users.iter().filter(|u| u.super_admin).count(), 1);
    assert!(
        !users
            .iter()
            .find(|u| u.username == "bob")
            .unwrap()
            .super_admin
    );

    // A plain admin can create users but not admins, and cannot promote, demote or disable an admin.
    let (status, _, _) = env
        .call(req(
            "POST",
            "/api/users",
            r#"{"username":"erin","password":"erin-password","role":"user"}"#,
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = env
        .call(req(
            "POST",
            "/api/users",
            r#"{"username":"frank","password":"frank-password","role":"admin"}"#,
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{carol}/role"),
            r#"{"role":"admin"}"#,
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{}/role", me.id),
            r#"{"role":"user"}"#,
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{}/disable", me.id),
            "",
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{}/password", me.id),
            r#"{"password":"taken-over-123"}"#,
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // ...but can still disable a regular user.
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{dave}/disable"),
            "",
            Some(&bob_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);

    // A regular user can do none of it.
    let (status, _, _) = env
        .call(req(
            "POST",
            "/api/users",
            r#"{"username":"gus","password":"gus-password"}"#,
            Some(&carol_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{carol}/role"),
            r#"{"role":"admin"}"#,
            Some(&carol_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The super admin promotes and demotes.
    let (status, _, body) = env
        .call(req(
            "POST",
            &format!("/api/users/{carol}/role"),
            r#"{"role":"admin"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json::<artcraft_cloud_types::User>(&body).role, "admin");
    let (status, _, _) = env
        .call(req("GET", "/api/users", "", Some(&carol_cookie)))
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the role change applies to the existing session"
    );
    let (status, _, body) = env
        .call(req(
            "POST",
            &format!("/api/users/{bob}/role"),
            r#"{"role":"user"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json::<artcraft_cloud_types::User>(&body).role, "user");
    let (status, _, _) = env
        .call(req("GET", "/api/users", "", Some(&bob_cookie)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{carol}/role"),
            r#"{"role":"owner"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The super admin cannot be demoted or disabled, not even by itself.
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{}/role", me.id),
            r#"{"role":"user"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/users/{}/disable", me.id),
            "",
            Some(&carol_cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn groups_share_with_every_member() {
    let env = Env::boot().await;
    make_user(&env, "ann", "user").await;
    make_user(&env, "ben", "user").await;
    let ann = env.login("ann", "ann-password").await;
    let ben = env.login("ben", "ben-password").await;

    let (status, _, body) = env
        .call(req("POST", "/api/groups", r#"{"name":"Finance"}"#, None))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let group: artcraft_cloud_types::Group = json(&body);
    let (status, _, _) = env
        .call(req("POST", "/api/groups", r#"{"name":"finance"}"#, None))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, _) = env
        .call(req("POST", "/api/groups", r#"{"name":"Nope"}"#, Some(&ann)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only admins manage groups");
    let (status, _, _) = env
        .call(req(
            "POST",
            &format!("/api/groups/{}/members", group.id),
            r#"{"username":"ann"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Everyone can read the directory for the share picker; it leaves out the caller.
    let (status, _, body) = env.call(req("GET", "/api/directory", "", Some(&ben))).await;
    assert_eq!(status, StatusCode::OK);
    let dir: artcraft_cloud_types::Directory = json(&body);
    assert!(
        dir.users.iter().any(|u| u.username == "ann")
            && !dir.users.iter().any(|u| u.username == "ben")
    );
    assert_eq!(
        dir.groups,
        vec![artcraft_cloud_types::DirectoryGroup {
            name: "Finance".into(),
            members: 1
        }]
    );

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=report.txt")
                .body(Body::from("q4"))
                .unwrap(),
        )
        .await;
    assert!(status.is_success());
    let (status, _, body) = env
        .call(req(
            "POST",
            "/api/shares",
            r#"{"path":"report.txt","permission":"view","public":false,"group":"Finance"}"#,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let share: artcraft_cloud_types::Share = json(&body);
    assert_eq!(share.group.as_deref(), Some("Finance"));

    let (_, _, body) = env
        .call(req("GET", "/api/shares?box=in", "", Some(&ann)))
        .await;
    let incoming: Vec<artcraft_cloud_types::Share> = json(&body);
    assert_eq!(incoming.len(), 1, "a member sees the group share");
    let (status, _, body) = env
        .call(req(
            "GET",
            &format!("/api/shares/{}/content", share.id),
            "",
            Some(&ann),
        ))
        .await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"q4".as_slice())
    );

    let (_, _, body) = env
        .call(req("GET", "/api/shares?box=in", "", Some(&ben)))
        .await;
    assert!(json::<Vec<artcraft_cloud_types::Share>>(&body).is_empty());
    let (status, _, _) = env
        .call(req(
            "GET",
            &format!("/api/shares/{}/content", share.id),
            "",
            Some(&ben),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a non-member cannot read it");

    // Leaving the group ends the access.
    let (status, _, _) = env
        .call(req(
            "DELETE",
            &format!("/api/groups/{}/members/ann", group.id),
            "",
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = env
        .call(req(
            "GET",
            &format!("/api/shares/{}/content", share.id),
            "",
            Some(&ann),
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn app_settings_are_kept_per_user_and_app() {
    let env = Env::boot().await;
    make_user(&env, "ivy", "user").await;
    let ivy = env.login("ivy", "ivy-password").await;
    let (status, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", None))
        .await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"{}".as_slice())
    );
    let prefs = r#"{"wordcraft.ui":"{\"author\":\"GH\"}"}"#;
    let (status, _, _) = env
        .call(req("PUT", "/api/settings/wordcraft", prefs, None))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", None))
        .await;
    assert_eq!(
        json::<serde_json::Value>(&body)["wordcraft.ui"],
        "{\"author\":\"GH\"}"
    );
    let (_, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", Some(&ivy)))
        .await;
    assert_eq!(body, b"{}", "settings are per user");
    let (_, _, body) = env
        .call(req("GET", "/api/settings/gridcraft", "", None))
        .await;
    assert_eq!(body, b"{}", "and per app");
    let (status, _, _) = env
        .call(req("PUT", "/api/settings/notanapp", "{}", None))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = env
        .call(req("PUT", "/api/settings/gridcraft", "[1,2]", None))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let big = format!(
        r#"{{"k":"{}"}}"#,
        "x".repeat(super::http::users::SETTINGS_LIMIT)
    );
    let (status, _, _) = env
        .call(req("PUT", "/api/settings/gridcraft", &big, None))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn preferences_override_every_apps_options() {
    let env = Env::boot().await;
    make_user(&env, "ivy", "user").await;
    let ivy = env.login("ivy", "ivy-password").await;

    // Defaults until something is chosen.
    let (status, _, body) = env.call(req("GET", "/api/preferences", "", None)).await;
    assert_eq!(status, StatusCode::OK);
    let prefs: artcraft_cloud_types::prefs::Preferences = json(&body);
    assert_eq!(prefs, artcraft_cloud_types::prefs::Preferences::default());

    // WordCraft already has options of its own; GridCraft has none yet.
    let word = r#"{"wordcraft.ui":"{\"theme\":\"light\",\"language\":\"fr\",\"author\":\"Old\",\"tab\":\"Insert\"}"}"#;
    env.call(req("PUT", "/api/settings/wordcraft", word, None))
        .await;

    let next = r#"{"theme":"dark","language":"de","author":"Gabriel Heiler","initials":"","units":"centimeters","animations":"off","autosave":true,"junk":1}"#;
    let (status, _, body) = env.call(req("PUT", "/api/preferences", next, None)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let stored: artcraft_cloud_types::prefs::Preferences = json(&body);
    assert_eq!(
        (stored.theme.as_str(), stored.language.as_str()),
        ("dark", "de")
    );

    let app = |body: &[u8], key: &str| -> serde_json::Value {
        let map: serde_json::Value = json(body);
        serde_json::from_str(map[key].as_str().unwrap()).unwrap()
    };
    let (_, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", None))
        .await;
    let ui = app(&body, "wordcraft.ui");
    assert_eq!(ui["theme"], "dark");
    assert_eq!(ui["language"], "de");
    assert_eq!(ui["author"], "Gabriel Heiler");
    assert_eq!(ui["initials"], "GH");
    assert_eq!(ui["editing"]["measurementUnits"], "centimeters");
    assert_eq!(ui["tab"], "Insert", "the app's other options are kept");
    let (_, _, body) = env
        .call(req("GET", "/api/settings/gridcraft", "", None))
        .await;
    assert_eq!(app(&body, "gridcraft.ui")["dark"], true);
    assert_eq!(app(&body, "gridcraft.prefs")["userName"], "Gabriel Heiler");
    let (_, _, body) = env
        .call(req("GET", "/api/settings/figcraft", "", None))
        .await;
    assert_eq!(
        json::<serde_json::Value>(&body)["figcraft.userName"],
        "Gabriel Heiler"
    );

    // An option changed inside an app after that is not overwritten by an unrelated change.
    let word = r#"{"wordcraft.ui":"{\"theme\":\"light\",\"language\":\"de\"}"}"#;
    env.call(req("PUT", "/api/settings/wordcraft", word, None))
        .await;
    let next = next.replace(r#""animations":"off""#, r#""animations":"on""#);
    env.call(req("PUT", "/api/preferences", &next, None)).await;
    let (_, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", None))
        .await;
    let ui = app(&body, "wordcraft.ui");
    assert_eq!(
        (ui["theme"].as_str(), ui["animations"].as_str()),
        (Some("light"), Some("on")),
        "only the changed setting is overridden"
    );

    // Per user, unknown values fall back, and the store is not reachable as an app.
    let (_, _, body) = env
        .call(req("GET", "/api/preferences", "", Some(&ivy)))
        .await;
    assert_eq!(
        json::<artcraft_cloud_types::prefs::Preferences>(&body).theme,
        "system"
    );
    let (_, _, body) = env
        .call(req("GET", "/api/settings/wordcraft", "", Some(&ivy)))
        .await;
    assert_eq!(body, b"{}", "another user's apps are untouched");
    let (_, _, body) = env
        .call(req(
            "PUT",
            "/api/preferences",
            r#"{"theme":"neon","language":"xx"}"#,
            Some(&ivy),
        ))
        .await;
    let odd: artcraft_cloud_types::prefs::Preferences = json(&body);
    assert_eq!(
        (odd.theme.as_str(), odd.language.as_str()),
        ("system", "auto")
    );
    let (status, _, _) = env
        .call(req("GET", "/api/settings/preferences", "", None))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = env.call(req("PUT", "/api/preferences", "[]", None)).await;
    assert!(status.is_client_error());
    let (status, _, _) = env
        .call(req(
            "GET",
            "/api/preferences",
            "",
            Some("artcraft_session=nope"),
        ))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A stand-in for Stalwart's management API and JMAP endpoints, on a real port.
mod fake_stalwart {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::Engine;
    use serde_json::{json, Value};

    pub const ADMIN: (&str, &str) = ("admin@example.test", "stalwart-admin-pw");

    pub struct Acct {
        pub id: String,
        pub name: String,
        pub domain: String,
        pub password: String,
        /// (credential id, secret)
        pub apps: Vec<(String, String)>,
        pub permissions: Value,
    }

    impl Acct {
        pub fn suspended(&self) -> bool {
            self.permissions["disabledPermissions"]["authenticate"] == true
        }
    }

    #[derive(Default)]
    pub struct Fake {
        pub domains: Vec<(String, String)>,
        pub accounts: Vec<Acct>,
        pub api_keys: Vec<String>,
        /// Password updates fail as if the server were down.
        pub fail_updates: bool,
        /// Mailbox sign-ins, by kind of credential.
        pub app_logins: u32,
        pub password_logins: u32,
        next: u32,
    }

    impl Fake {
        pub fn account(&self, name: &str) -> &Acct {
            self.accounts
                .iter()
                .find(|a| a.name == name)
                .expect("account")
        }
    }

    pub type Shared = Arc<Mutex<Fake>>;

    fn basic(headers: &HeaderMap) -> Option<(String, String)> {
        let value = headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Basic ")?;
        let decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(value)
                .ok()?,
        )
        .ok()?;
        let (user, pass) = decoded.split_once(':')?;
        Some((user.to_string(), pass.to_string()))
    }

    fn is_admin(fake: &Fake, headers: &HeaderMap) -> bool {
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        basic(headers).is_some_and(|(u, p)| u == ADMIN.0 && p == ADMIN.1)
            || bearer.is_some_and(|key| fake.api_keys.iter().any(|k| k == key))
    }

    /// The mailbox signing in, as `local@domain`.
    fn user(fake: &mut Fake, headers: &HeaderMap) -> Option<String> {
        let (u, p) = basic(headers)?;
        let (app, password) = fake.accounts.iter().find_map(|a| {
            let dname = &fake.domains.iter().find(|(id, _)| *id == a.domain)?.1;
            (format!("{}@{dname}", a.name) == u && !a.suspended())
                .then(|| (a.apps.iter().any(|(_, s)| *s == p), a.password == p))
        })?;
        if app {
            fake.app_logins += 1;
        } else if password {
            fake.password_logins += 1;
        }
        (app || password).then_some(u)
    }

    async fn account(State(fake): State<Shared>, headers: HeaderMap) -> impl IntoResponse {
        if !is_admin(&fake.lock().unwrap(), &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(json!({"permissions": crate::stalwart::NEEDED, "edition": "community", "locale": "en-US"})).into_response()
    }

    async fn session(State(fake): State<Shared>, headers: HeaderMap) -> impl IntoResponse {
        let mut fake = fake.lock().unwrap();
        let Some(user) = user(&mut fake, &headers) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        Json(json!({
            "username": user,
            "apiUrl": "http://mail.internal:8080/jmap/",
            "downloadUrl": "/jmap/download/{accountId}/{blobId}/{name}?accept={type}",
            "uploadUrl": "/jmap/upload/{accountId}/",
            "eventSourceUrl": "/jmap/eventsource/",
            "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:websocket": {"url": "ws/jmap/ws"}},
            "accounts": {}, "primaryAccounts": {}, "state": "s1"
        }))
        .into_response()
    }

    async fn api(
        State(fake): State<Shared>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let mut fake = fake.lock().unwrap();
        if !is_admin(&fake, &headers) {
            return match user(&mut fake, &headers) {
                Some(user) => Json(json!({"methodResponses": [["Mailbox/get", {"list": [], "who": format!("user:{user}")}, "0"]]})).into_response(),
                None => StatusCode::UNAUTHORIZED.into_response(),
            };
        }
        let mut out = Vec::new();
        for call in body["methodCalls"].as_array().unwrap() {
            let (name, args, tag) = (call[0].as_str().unwrap(), &call[1], call[2].clone());
            let reply = match name {
                "x:Domain/query" => {
                    json!({"ids": fake.domains.iter().map(|d| d.0.clone()).collect::<Vec<_>>()})
                }
                "x:Domain/get" => json!({"list": fake.domains.iter().map(|(id, name)| json!({
                    "id": id, "name": name,
                    "dnsZoneFile": format!("{name}. IN MX 10 mail.{name}.\n{name}. IN TXT \"v=spf1 mx -all\"\nv1._domainkey.{name}. IN TXT (\n \"v=DKIM1; p=AB\"\n \"CD\"\n)\n_dmarc.{name}. IN TXT \"v=DMARC1; p=reject\"\n")
                })).collect::<Vec<_>>()}),
                "x:Domain/set" => {
                    let name = args["create"]["d"]["name"].as_str().unwrap().to_string();
                    fake.next += 1;
                    let id = format!("d{}", fake.next);
                    fake.domains.push((id.clone(), name));
                    json!({"created": {"d": {"id": id}}})
                }
                "x:Account/query" => {
                    let (n, d) = (
                        args["filter"]["name"].as_str().unwrap_or(""),
                        args["filter"]["domainId"].as_str().unwrap_or(""),
                    );
                    json!({"ids": fake.accounts.iter().filter(|a| a.name == n && a.domain == d).map(|a| a.id.clone()).collect::<Vec<_>>()})
                }
                "x:Account/get" => {
                    json!({"list": fake.accounts.iter().filter(|a| args["ids"].as_array().is_none_or(|ids| ids.iter().any(|i| *i == a.id))).map(|a| json!({
                    "id": a.id, "name": a.name, "domainId": a.domain, "permissions": a.permissions,
                    "credentials": {"0": {"@type": "Password", "credentialId": "a", "secret": "****"}, "1": {"@type": "AppPassword", "credentialId": "b", "secret": "****"}}
                })).collect::<Vec<_>>()})
                }
                "x:Account/set" if args.get("create").is_some() => {
                    let a = &args["create"]["u"];
                    assert_eq!(a["@type"], "User");
                    let password = a["credentials"]["0"]["secret"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    assert!(password.len() >= 8);
                    fake.next += 1;
                    let id = format!("a{}", fake.next);
                    fake.accounts.push(Acct {
                        id: id.clone(),
                        name: a["name"].as_str().unwrap().into(),
                        domain: a["domainId"].as_str().unwrap().into(),
                        password,
                        apps: Vec::new(),
                        permissions: json!({"@type": "Inherit"}),
                    });
                    json!({"created": {"u": {"id": id}}})
                }
                "x:Account/set" if args.get("update").is_some() => {
                    if fake.fail_updates {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let (id, patch) = args["update"].as_object().unwrap().iter().next().unwrap();
                    let acct = fake.accounts.iter_mut().find(|a| a.id == *id).unwrap();
                    for (key, value) in patch.as_object().unwrap() {
                        if key == "credentials/0/secret" {
                            acct.password = value.as_str().unwrap().to_string();
                        } else if key == "permissions" {
                            acct.permissions = value.clone();
                        } else if let Some(p) = key.strip_prefix("permissions/disabledPermissions/")
                        {
                            let list = acct.permissions["disabledPermissions"]
                                .as_object_mut()
                                .expect("patches a Merge list");
                            if value.is_null() {
                                list.remove(p);
                            } else {
                                list.insert(p.to_string(), value.clone());
                            }
                        } else {
                            panic!("unexpected patch {key}");
                        }
                    }
                    json!({"updated": {id.clone(): null}})
                }
                "x:Account/set" => {
                    let id = args["destroy"][0].as_str().unwrap().to_string();
                    fake.accounts.retain(|a| a.id != id);
                    json!({"destroyed": [id]})
                }
                "x:AppPassword/set" => {
                    let account = args["accountId"]
                        .as_str()
                        .expect("for a named account")
                        .to_string();
                    fake.next += 1;
                    let n = fake.next;
                    let acct = fake.accounts.iter_mut().find(|a| a.id == account).unwrap();
                    if let Some(ids) = args["destroy"].as_array() {
                        acct.apps.retain(|(id, _)| !ids.iter().any(|i| i == id));
                        json!({"destroyed": ids})
                    } else {
                        assert_eq!(args["create"]["p"]["permissions"]["@type"], "Inherit");
                        let (id, secret) = (format!("ap{n}"), format!("app_secret_{n}"));
                        acct.apps.push((id.clone(), secret.clone()));
                        json!({"created": {"p": {"id": id, "secret": secret}}})
                    }
                }
                "x:ApiKey/set" => {
                    fake.next += 1;
                    let key = format!("API_key_{}", fake.next);
                    fake.api_keys.push(key.clone());
                    json!({"created": {"k": {"id": "k", "secret": key}}})
                }
                other => panic!("unexpected {other}"),
            };
            out.push(json!([name, reply, tag]));
        }
        Json(json!({"methodResponses": out})).into_response()
    }

    /// CalDAV: answers as the mailbox signing in, naming the request and with the server's own
    /// paths in the reply (`/dav/cal/…`, as Stalwart does).
    async fn caldav(
        State(fake): State<Shared>,
        method: axum::http::Method,
        uri: axum::http::Uri,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        let mut fake = fake.lock().unwrap();
        let Some(user) = user(&mut fake, &headers) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let depth = headers
            .get("depth")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        let path = uri.path().to_string();
        let body = format!(
            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>{path}default/</d:href><d:propstat><d:prop><d:displayname>{method} {path} depth={depth} user={user}</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
        );
        (
            StatusCode::MULTI_STATUS,
            [
                ("content-type", "application/xml; charset=utf-8"),
                ("etag", "\"7\""),
            ],
            body,
        )
            .into_response()
    }

    pub async fn start() -> (String, Shared) {
        let shared: Shared = Arc::default();
        let app = Router::new()
            .route("/api/account", get(account))
            .route("/jmap/session", get(session))
            .route("/jmap/", post(api))
            .route("/dav/cal/{*rest}", axum::routing::any(caldav))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, shared)
    }
}

#[tokio::test]
async fn mail_server_domains_mailboxes_and_the_jmap_proxy() {
    let env = Env::boot().await;
    let (url, fake) = fake_stalwart::start().await;
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let as_user = |mut req: Request<Body>, cookie: &str| {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };

    let (status, _, body) = env.call(get("/api/mail/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json::<artcraft_cloud_types::MailConfig>(&body).base_url, "");
    let (status, _, _) = env.call(send("POST", "/api/mail/test", "")).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing configured yet");

    let config = format!(
        r#"{{"base_url":"{url}/","auth":"basic","username":"{}","secret":"{}"}}"#,
        fake_stalwart::ADMIN.0,
        fake_stalwart::ADMIN.1
    );
    let (status, _, body) = env.call(send("PUT", "/api/mail/config", &config)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let saved: artcraft_cloud_types::MailConfig = json(&body);
    assert_eq!(
        (saved.base_url.as_str(), saved.has_secret),
        (url.as_str(), true)
    );
    let (_, _, body) = env.call(get("/api/mail/config")).await;
    assert!(
        !String::from_utf8_lossy(&body).contains(fake_stalwart::ADMIN.1),
        "the secret never goes back"
    );
    for file in ["db.sqlite", "db.sqlite-wal"] {
        let bytes = std::fs::read(env._dir.path().join(file)).unwrap_or_default();
        assert!(
            !bytes
                .windows(fake_stalwart::ADMIN.1.len())
                .any(|w| w == fake_stalwart::ADMIN.1.as_bytes()),
            "sealed at rest ({file})"
        );
    }
    // A new address without a secret keeps the stored one.
    let (status, _, _) = env
        .call(send(
            "PUT",
            "/api/mail/config",
            &format!(
                r#"{{"base_url":"{url}","auth":"basic","username":"{}"}}"#,
                fake_stalwart::ADMIN.0
            ),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = env.call(send("POST", "/api/mail/test", "")).await;
    let test: artcraft_cloud_types::MailTest = json(&body);
    assert!(
        status == StatusCode::OK && test.ok && test.can_manage,
        "{test:?}"
    );
    // The recommended way: the admin login makes an API key once, and only the key is kept.
    let (status, _, body) = env.call(send("PUT", "/api/mail/config", &format!(r#"{{"base_url":"{url}","auth":"basic","username":"{}","create_api_key":true,"public_host":"Mail.Example.test"}}"#, fake_stalwart::ADMIN.0))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let saved: artcraft_cloud_types::MailConfig = json(&body);
    assert_eq!(
        (
            saved.auth.as_str(),
            saved.username.as_str(),
            saved.public_host.as_str()
        ),
        ("bearer", "", "mail.example.test")
    );
    assert_eq!(fake.lock().unwrap().api_keys.len(), 1);
    let (_, _, body) = env.call(send("POST", "/api/mail/test", "")).await;
    assert!(
        json::<artcraft_cloud_types::MailTest>(&body).ok,
        "the API key works"
    );

    let (status, _, body) = env
        .call(send(
            "POST",
            "/api/mail/domains",
            r#"{"name":"Example.TEST"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let domain: artcraft_cloud_types::MailDomain = json(&body);
    assert_eq!(domain.name, "example.test");
    let purposes: Vec<&str> = domain.records.iter().map(|r| r.purpose.as_str()).collect();
    assert_eq!(purposes, ["MX", "SPF", "DKIM", "DMARC"]);
    assert_eq!(domain.records[2].value, "v=DKIM1; p=ABCD");
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/mail/domains",
            r#"{"name":"example.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A user whose address is on a served domain gets a mailbox; another domain gets the email only.
    let (status, _, body) = env.call(send("POST", "/api/users", r#"{"username":"ada","password":"ada-password","email":"Ada@Example.test","create_mailbox":true}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    let ada: artcraft_cloud_types::User = json(&body);
    assert_eq!(
        (ada.email.as_deref(), ada.mailbox),
        (Some("ada@example.test"), true)
    );
    assert_eq!(ada.mail_sync, "synced");
    {
        let fake = fake.lock().unwrap();
        let account = fake.account("ada");
        assert_eq!(
            account.password, "ada-password",
            "the mailbox password is the artcraftCloud password"
        );
        assert_eq!(account.apps.len(), 1, "and the proxy has an app password");
    }
    let (status, _, body) = env.call(send("POST", "/api/users", r#"{"username":"bob","password":"bob-password","email":"bob@elsewhere.org","create_mailbox":true}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    let bob: artcraft_cloud_types::User = json(&body);
    assert_eq!(
        (bob.email.as_deref(), bob.mailbox),
        (Some("bob@elsewhere.org"), false)
    );
    let (status, _, body) = env
        .call(send(
            "PUT",
            &format!("/api/users/{}/email", bob.id),
            r#"{"email":"bob@elsewhere.org","create_mailbox":true}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(String::from_utf8_lossy(&body).contains("does not serve elsewhere.org"));
    let (status, _, _) = env
        .call(send(
            "PUT",
            &format!("/api/users/{}/email", bob.id),
            r#"{"email":"ADA@example.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "emails are unique");
    let (status, _, _) = env
        .call(send(
            "PUT",
            &format!("/api/users/{}/email", ada.id),
            r#"{"email":"ada2@example.test"}"#,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a linked mailbox keeps its address"
    );
    let (_, _, body) = env.call(get("/api/users")).await;
    let users: Vec<artcraft_cloud_types::User> = json(&body);
    assert!(users.iter().any(|u| u.username == "ada"
        && u.mailbox
        && u.email.as_deref() == Some("ada@example.test")));

    // MailCraft: the hook names the mailbox, the token opens the proxy as that mailbox.
    let ada_cookie = env.login("ada", "ada-password").await;
    let bob_cookie = env.login("bob", "bob-password").await;
    let (_, _, body) = env
        .call(as_user(get("/api/mail/mailcraft.js"), &ada_cookie))
        .await;
    let hook = String::from_utf8_lossy(&body).to_string();
    assert!(
        hook.contains("window.mailcraftJmap")
            && hook.contains("\"ada@example.test\"")
            && hook.contains("/jmap/session"),
        "{hook}"
    );
    let (_, _, body) = env
        .call(as_user(get("/api/mail/mailcraft.js"), &bob_cookie))
        .await;
    assert!(String::from_utf8_lossy(&body).contains("no mailbox"));
    let (status, _, _) = env
        .call(as_user(send("POST", "/api/mail/token", ""), &bob_cookie))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, body) = env
        .call(as_user(send("POST", "/api/mail/token", ""), &ada_cookie))
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = json::<serde_json::Value>(&body)["token"]
        .as_str()
        .unwrap()
        .to_string();
    let bearer = |mut req: Request<Body>, token: &str| {
        req.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        req.headers_mut()
            .insert(header::COOKIE, "artcraft_session=none".parse().unwrap());
        req
    };
    let (status, headers, _) = env.call(bearer(get("/jmap/session"), "mc1.1.2.3")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.contains_key(header::WWW_AUTHENTICATE));
    let (status, _, body) = env.call(bearer(get("/jmap/session"), &token)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let session: serde_json::Value = json(&body);
    assert_eq!(
        (session["username"].as_str(), session["apiUrl"].as_str()),
        (Some("ada@example.test"), Some("/jmap/"))
    );
    let logins = {
        let fake = fake.lock().unwrap();
        (fake.app_logins, fake.password_logins)
    };
    assert_eq!(logins, (1, 0), "the proxy signs in with the app password");
    assert!(session["capabilities"]
        .get("urn:ietf:params:jmap:websocket")
        .is_none());
    let (status, _, body) = env
        .call(bearer(
            send("POST", "/jmap/", r#"{"using":[],"methodCalls":[]}"#),
            &token,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("user:ada@example.test"));

    // CalendarCraft: the hook names the calendar home, `/caldav/…` goes on as the mailbox.
    let (_, _, body) = env
        .call(as_user(get("/api/calendar/calendarcraft.js"), &ada_cookie))
        .await;
    let hook = String::from_utf8_lossy(&body).to_string();
    assert!(
        hook.contains("window.calendarcraftHost")
            && hook.contains("\"/caldav/ada%40example.test/\"")
            && hook.contains("/api/calendar/remote"),
        "{hook}"
    );
    let (_, _, body) = env
        .call(as_user(get("/api/calendar/calendarcraft.js"), &bob_cookie))
        .await;
    assert!(
        String::from_utf8_lossy(&body).contains("\"accounts\":[]"),
        "no mailbox, no calendar account"
    );
    let dav = |method: &str, uri: &str, cookie: &str| {
        let mut req = as_user(send(method, uri, "<d:propfind xmlns:d=\"DAV:\"/>"), cookie);
        req.headers_mut()
            .insert("x-requested-with", "artcraft".parse().unwrap());
        req.headers_mut().insert("depth", "1".parse().unwrap());
        req
    };
    let bare = env
        .app
        .clone()
        .oneshot(as_user(
            send("PROPFIND", "/caldav/ada%40example.test/", ""),
            &ada_cookie,
        ))
        .await
        .unwrap();
    assert_eq!(
        bare.status(),
        StatusCode::FORBIDDEN,
        "only the app's own requests"
    );
    let (status, _, _) = env
        .call(dav("PROPFIND", "/caldav/bob%40elsewhere.org/", &bob_cookie))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no mailbox");
    let (status, _, _) = env
        .call(dav(
            "PROPFIND",
            "/caldav/ada%40example.test/",
            "artcraft_session=none",
        ))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let app_logins = fake.lock().unwrap().app_logins;
    let (status, headers, body) = env
        .call(dav("PROPFIND", "/caldav/ada%40example.test/", &ada_cookie))
        .await;
    let text = String::from_utf8_lossy(&body).to_string();
    assert_eq!(status, StatusCode::MULTI_STATUS, "{text}");
    assert!(
        text.contains("<d:href>/caldav/ada%40example.test/default/</d:href>"),
        "paths come back on this origin: {text}"
    );
    // The fake answers only under /dav/cal/ (its path in the reply is rewritten like the hrefs).
    assert!(
        text.contains("PROPFIND /caldav/ada%40example.test/ depth=1 user=ada@example.test"),
        "{text}"
    );
    assert_eq!(
        headers.get("etag").and_then(|v| v.to_str().ok()),
        Some("\"7\"")
    );
    assert_eq!(
        fake.lock().unwrap().app_logins,
        app_logins + 1,
        "with the app password"
    );
    let (status, _, _) = env
        .call(dav("PROPPATCH", "/caldav/ada%40example.test/", &ada_cookie))
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _, _) = env
        .call(dav(
            "GET",
            "/caldav/ada%40example.test/%2e%2e/%2e%2e/jmap/session",
            &ada_cookie,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Other calendar servers: never this machine or a private network.
    let mut remote = dav("PROPFIND", "/api/calendar/remote", &ada_cookie);
    remote.headers_mut().insert(
        "x-calendar-url",
        format!("{url}/dav/cal/ada%40example.test/")
            .parse()
            .unwrap(),
    );
    let (status, _, _) = env.call(remote).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "127.0.0.1 is refused");
    let mut remote = dav("GET", "/api/calendar/remote", &ada_cookie);
    remote
        .headers_mut()
        .insert("x-calendar-url", "file:///etc/passwd".parse().unwrap());
    let (status, _, _) = env.call(remote).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Settings › Account: how to set up another mail app.
    let (_, _, body) = env.call(as_user(get("/api/mail/me"), &ada_cookie)).await;
    let me: artcraft_cloud_types::UserMail = json(&body);
    let client = me.client.expect("client settings");
    assert_eq!(
        (
            client.host.as_str(),
            client.username.as_str(),
            client.imap_port,
            client.smtp_port
        ),
        ("mail.example.test", "ada@example.test", 993, 465)
    );
    assert_eq!(me.password_sync, "synced");

    // A password change reaches the mailbox; the proxy keeps working (it has its own credential).
    let change = |cookie: &str, current: &str, next: &str| {
        as_user(
            send(
                "POST",
                "/api/me/password",
                &format!(r#"{{"current":"{current}","next":"{next}"}}"#),
            ),
            cookie,
        )
    };
    let (status, headers, body) = env
        .call(change(&ada_cookie, "ada-password", "ada-second-pw"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json::<artcraft_cloud_types::PasswordChanged>(&body).mail,
        "synced"
    );
    let ada_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(
        fake.lock().unwrap().account("ada").password,
        "ada-second-pw"
    );
    assert_eq!(
        env.call(bearer(get("/jmap/session"), &token)).await.0,
        StatusCode::OK
    );
    // The mail server is down: the artcraftCloud password changes, the answer says the mailbox
    // did not follow, and the retry brings it in line.
    fake.lock().unwrap().fail_updates = true;
    let (status, headers, body) = env
        .call(change(&ada_cookie, "ada-second-pw", "ada-third-pw"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let changed: artcraft_cloud_types::PasswordChanged = json(&body);
    assert!(
        changed.mail == "failed" && changed.error.is_some(),
        "{changed:?}"
    );
    let ada_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let (_, _, body) = env.call(as_user(get("/api/mail/me"), &ada_cookie)).await;
    assert_eq!(
        json::<artcraft_cloud_types::UserMail>(&body).password_sync,
        "failed"
    );
    assert_eq!(
        fake.lock().unwrap().account("ada").password,
        "ada-second-pw"
    );
    for file in ["db.sqlite", "db.sqlite-wal"] {
        let bytes = std::fs::read(env._dir.path().join(file)).unwrap_or_default();
        assert!(
            !bytes.windows(12).any(|w| w == b"ada-third-pw"),
            "the waiting password is sealed ({file})"
        );
    }
    fake.lock().unwrap().fail_updates = false;
    crate::http::mail::retry_pending(&env.state).await;
    assert_eq!(fake.lock().unwrap().account("ada").password, "ada-third-pw");
    let (_, _, body) = env.call(as_user(get("/api/mail/me"), &ada_cookie)).await;
    assert_eq!(
        json::<artcraft_cloud_types::UserMail>(&body).password_sync,
        "synced"
    );

    // Only options go to the server, never MailCraft's mail.
    let (status, _, _) = env
        .call(as_user(
            send(
                "PUT",
                "/api/settings/mailcraft",
                r#"{"mailcraft.ui.v1":"{}","mailcraft.mailbox.v1":"{\"mail\":1}"}"#,
            ),
            &ada_cookie,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, _, body) = env
        .call(as_user(get("/api/settings/mailcraft"), &ada_cookie))
        .await;
    assert_eq!(
        String::from_utf8_lossy(&body),
        r#"{"mailcraft.ui.v1":"{}"}"#
    );

    // Who may do what.
    let (status, _, _) = env
        .call(as_user(get("/api/mail/config"), &ada_cookie))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(as_user(
            send(
                "PUT",
                &format!("/api/users/{}/email", bob.id),
                r#"{"email":"x@y.org"}"#,
            ),
            &ada_cookie,
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A disabled person keeps the mailbox, but it is suspended on the mail server (other mail apps
    // stop too) and the proxy turns them away, until they are enabled again. An admin's own
    // permission tweak in Stalwart survives both.
    fake.lock()
        .unwrap()
        .accounts
        .iter_mut()
        .find(|a| a.name == "ada")
        .unwrap()
        .permissions = serde_json::json!({"@type": "Merge", "enabledPermissions": {}, "disabledPermissions": {"emailSend": true}});
    let (status, _, body) = env
        .call(send("POST", &format!("/api/users/{}/disable", ada.id), ""))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json::<artcraft_cloud_types::PasswordChanged>(&body).mail,
        "synced"
    );
    assert!(fake.lock().unwrap().account("ada").suspended());
    assert_eq!(
        env.call(bearer(get("/jmap/session"), &token)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, _, body) = env.call(get("/api/users")).await;
    assert!(json::<Vec<artcraft_cloud_types::User>>(&body)
        .iter()
        .any(|u| u.id == ada.id && u.mail_suspended));
    let (status, _, body) = env
        .call(send("POST", &format!("/api/users/{}/enable", ada.id), ""))
        .await;
    assert_eq!(
        (
            status,
            json::<artcraft_cloud_types::PasswordChanged>(&body)
                .mail
                .as_str()
        ),
        (StatusCode::OK, "synced")
    );
    assert_eq!(
        fake.lock().unwrap().account("ada").permissions,
        serde_json::json!({"@type": "Merge", "enabledPermissions": {}, "disabledPermissions": {"emailSend": true}}),
        "only artcraftCloud's suspension is lifted"
    );
    fake.lock()
        .unwrap()
        .accounts
        .iter_mut()
        .find(|a| a.name == "ada")
        .unwrap()
        .permissions = serde_json::json!({"@type": "Inherit"});
    assert_eq!(
        env.call(bearer(get("/jmap/session"), &token)).await.0,
        StatusCode::OK
    );
    // With the mail server down the person is still disabled, and the suspension catches up.
    fake.lock().unwrap().fail_updates = true;
    let (_, _, body) = env
        .call(send("POST", &format!("/api/users/{}/disable", ada.id), ""))
        .await;
    assert_eq!(
        json::<artcraft_cloud_types::PasswordChanged>(&body).mail,
        "failed"
    );
    let (_, _, body) = env.call(get("/api/users")).await;
    assert!(json::<Vec<artcraft_cloud_types::User>>(&body)
        .iter()
        .any(|u| u.id == ada.id
            && u.disabled
            && !u.mail_suspended
            && u.mail_access_error.is_some()));
    fake.lock().unwrap().fail_updates = false;
    crate::http::mail::reconcile_access(&env.state).await;
    assert!(fake.lock().unwrap().account("ada").suspended());
    env.call(send("POST", &format!("/api/users/{}/enable", ada.id), ""))
        .await;
    assert!(!fake.lock().unwrap().account("ada").suspended());
    assert_eq!(
        fake.lock().unwrap().account("ada").permissions,
        serde_json::json!({"@type": "Inherit"})
    );
    assert_eq!(
        env.call(bearer(get("/jmap/../api/account"), &token))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    // Unlink keeps the mailbox on the server; deleting needs the address typed again.
    let (status, _, _) = env
        .call(send(
            "DELETE",
            &format!("/api/users/{}/mailbox", ada.id),
            r#"{"delete":true,"confirm":"nope@example.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, body) = env
        .call(send(
            "DELETE",
            &format!("/api/users/{}/mailbox", ada.id),
            r#"{"delete":false}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json::<artcraft_cloud_types::UserMail>(&body).mailbox, None);
    assert_eq!(
        fake.lock().unwrap().accounts.len(),
        1,
        "unlinked, not deleted"
    );
    assert!(
        fake.lock().unwrap().account("ada").apps.is_empty(),
        "artcraftCloud's app password is revoked"
    );
    let (status, _, _) = env.call(bearer(get("/jmap/session"), &token)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the token no longer opens anything"
    );
    let (status, _, body) = env
        .call(send(
            "PUT",
            &format!("/api/users/{}/email", ada.id),
            r#"{"email":"ada@example.test","create_mailbox":true}"#,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an existing account is not taken over"
    );
    assert!(String::from_utf8_lossy(&body).contains("already exists"));
    // Made without the password at hand: a generated one until bob signs in.
    let (status, _, body) = env
        .call(send(
            "PUT",
            &format!("/api/users/{}/email", bob.id),
            r#"{"email":"bob@example.test","create_mailbox":true}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        json::<artcraft_cloud_types::UserMail>(&body).password_sync,
        "pending"
    );
    assert_eq!(fake.lock().unwrap().accounts.len(), 2);
    assert_ne!(fake.lock().unwrap().account("bob").password, "bob-password");
    env.login("bob", "bob-password").await;
    for _ in 0..100 {
        if fake.lock().unwrap().account("bob").password == "bob-password" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        fake.lock().unwrap().account("bob").password,
        "bob-password",
        "set at sign-in"
    );
    // An admin reset reaches the mailbox too.
    let (status, _, body) = env
        .call(send(
            "POST",
            &format!("/api/users/{}/password", bob.id),
            r#"{"password":"bob-reset-pw"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json::<artcraft_cloud_types::PasswordChanged>(&body).mail,
        "synced"
    );
    assert_eq!(fake.lock().unwrap().account("bob").password, "bob-reset-pw");
    let (status, _, _) = env
        .call(send(
            "DELETE",
            &format!("/api/users/{}/mailbox", bob.id),
            r#"{"delete":true,"confirm":"BOB@example.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fake.lock().unwrap().accounts.len(),
        1,
        "deleted on the server"
    );
}

#[tokio::test]
async fn users_change_their_own_password() {
    let env = Env::boot().await;
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/users")
            .body(Body::from(
                r#"{"username":"ada","password":"ada-password"}"#,
            ))
            .unwrap(),
    )
    .await;
    let first = env.login("ada", "ada-password").await;
    let second = env.login("ada", "ada-password").await;
    let change = |cookie: &str, body: &str| {
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/me/password")
            .body(Body::from(body.to_string()))
            .unwrap();
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };
    let (status, _, _) = env
        .call(change(
            &first,
            r#"{"current":"wrong-password","next":"ada-new-password"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(change(
            &first,
            r#"{"current":"ada-password","next":"short"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = env
        .call(change(
            &first,
            r#"{"current":"ada-password","next":"ada-password"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, headers, body) = env
        .call(change(
            &first,
            r#"{"current":"ada-password","next":"ada-new-password"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json::<artcraft_cloud_types::PasswordChanged>(&body).mail,
        "none"
    );
    let fresh = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let me = |cookie: &str| {
        let mut req = Request::builder()
            .uri("/api/me")
            .body(Body::empty())
            .unwrap();
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };
    assert_eq!(
        env.call(me(&fresh)).await.0,
        StatusCode::OK,
        "this browser stays signed in"
    );
    assert_eq!(
        env.call(me(&second)).await.0,
        StatusCode::UNAUTHORIZED,
        "other sessions end"
    );
    assert_eq!(env.call(me(&first)).await.0, StatusCode::UNAUTHORIZED);
    env.login("ada", "ada-new-password").await;
}

/// A registry and release host on loopback: files by path, swapped while the test runs.
mod fake_registry {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    pub type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    async fn file(
        State(files): State<Files>,
        Path(path): Path<String>,
    ) -> axum::response::Response {
        match files.lock().unwrap().get(&path) {
            Some(bytes) => bytes.clone().into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    pub async fn start() -> (String, Files) {
        let files: Files = Arc::default();
        let app = axum::Router::new()
            .route("/{*path}", axum::routing::get(file))
            .with_state(files.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), files)
    }

    /// A web build that speaks the host contract.
    pub fn zip(version: &str) -> Vec<u8> {
        use std::io::Write;
        let mut out = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("index.html", options).unwrap();
        write!(zip, "<!doctype html><title>DemoCraft {version}</title><script>parent.postMessage('democraft:ready','*') // host=parent</script>").unwrap();
        zip.finish().unwrap();
        out.into_inner()
    }
}

#[tokio::test]
async fn apps_are_added_updated_blocked_and_rolled_back_at_runtime() {
    use crate::registry::{public_key, sign};
    use sha2::{Digest, Sha256};

    let engine = base64::engine::general_purpose::STANDARD;
    let registry_seed = engine.encode([7u8; 32]);
    let app_seed = engine.encode([9u8; 32]);
    let (base, files) = fake_registry::start().await;
    let registry_url = format!("{base}/apps.json");
    let env = Env::boot_with(|config| {
        config.registry = crate::registry::RegistryConfig {
            url: registry_url.clone(),
            keys: vec![public_key(&registry_seed).unwrap()],
            custom_keys: true,
        };
    })
    .await;
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // Two signed releases of an app this artcraftCloud has never heard of.
    let mut versions = Vec::new();
    for version in ["1.0.0", "1.1.0"] {
        let zip = fake_registry::zip(version);
        let sha = hex::encode(Sha256::digest(&zip));
        let asset = format!("democraft-web-{version}.zip");
        let sums = format!("{sha}  {asset}\n");
        let mut files = files.lock().unwrap();
        files.insert(
            format!("democraft/{version}/SHA256SUMS.txt.sig"),
            sign(sums.as_bytes(), &app_seed).unwrap().into_bytes(),
        );
        files.insert(
            format!("democraft/{version}/SHA256SUMS.txt"),
            sums.into_bytes(),
        );
        files.insert(format!("democraft/{version}/{asset}"), zip);
        versions.push(serde_json::json!({"version": version, "tag": format!("v{version}"), "asset": asset, "url": format!("{base}/democraft/{version}/{asset}"), "sha256": sha, "signed": "ed25519", "status": "ok"}));
    }
    let publish = |serial: u64, versions: &[serde_json::Value]| {
        let now = crate::registry::unix_now();
        let registry = serde_json::json!({"schema": 1, "serial": serial, "issued": now, "expires": now + 30 * 86400, "apps": [{
            "id": "democraft", "title": "DemoCraft", "publisher": "Test", "owner": "test", "repo": "democraft", "blurb": "A demo",
            "extensions": ["demo"], "bridge": true, "keys": {"ed25519": [public_key(&app_seed).unwrap()]}, "versions": versions,
        }]});
        let bytes = serde_json::to_vec_pretty(&registry).unwrap();
        let mut files = files.lock().unwrap();
        files.insert(
            "apps.json.sig".into(),
            sign(&bytes, &registry_seed).unwrap().into_bytes(),
        );
        files.insert("apps.json".into(), bytes);
    };
    let admin = |body: &[u8]| -> artcraft_cloud_types::AdminApps { json(body) };
    let wait_for_job = || async {
        for _ in 0..200 {
            let (_, _, body) = env.call(get("/api/admin/apps")).await;
            let view = admin(&body);
            let app = view
                .apps
                .iter()
                .find(|a| a.id == "democraft")
                .cloned()
                .unwrap();
            if app.job.as_ref().is_none_or(|j| j.done) {
                assert!(
                    app.job.as_ref().and_then(|j| j.error.clone()).is_none(),
                    "{:?}",
                    app.job
                );
                return app;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the install did not finish");
    };

    // Nothing is trusted before the registry is fetched: the built-in copy has other keys.
    let (_, _, body) = env.call(get("/api/admin/apps")).await;
    assert_eq!(admin(&body).registry.source, "none");
    publish(5, &versions);
    let (status, _, body) = env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    assert_eq!(status, StatusCode::OK);
    let view = admin(&body);
    assert_eq!(
        (
            view.registry.source.as_str(),
            view.registry.serial,
            view.registry.signature_ok
        ),
        ("network", 5, true)
    );
    let demo = view.apps.iter().find(|a| a.id == "democraft").unwrap();
    assert_eq!(
        (demo.installed.as_deref(), demo.latest.as_deref()),
        (None, Some("1.1.0"))
    );
    let (_, _, body) = env.call(get("/api/catalog")).await;
    assert!(
        json::<Vec<artcraft_cloud_types::AppStatus>>(&body).is_empty(),
        "offered on the Apps page, not in the launcher"
    );
    let (status, _, _) = env.call(get("/apps/democraft/")).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "known, not installed yet"
    );
    let (status, _, _) = env.call(get("/apps/nocraft/")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Add it, then update it, while the server runs.
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/admin/apps/democraft/install",
            r#"{"version":"1.0.0"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let demo = wait_for_job().await;
    assert_eq!(
        (
            demo.installed.as_deref(),
            demo.signature.as_deref(),
            demo.update.as_deref(),
            demo.auto_update
        ),
        (Some("1.0.0"), Some("verified"), Some("1.1.0"), false)
    );
    let (_, _, body) = env.call(get("/api/catalog")).await;
    let catalog: Vec<artcraft_cloud_types::AppStatus> = json(&body);
    assert!(catalog
        .iter()
        .any(|a| a.id == "democraft" && a.installed && a.extensions == ["demo"]));
    let (status, _, body) = env.call(get("/apps/democraft/")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("DemoCraft 1.0.0"));
    // Check now without auto-update does not install the new version.
    env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    let (_, _, body) = env.call(get("/api/admin/apps")).await;
    assert_eq!(
        admin(&body)
            .apps
            .iter()
            .find(|a| a.id == "democraft")
            .unwrap()
            .installed
            .as_deref(),
        Some("1.0.0")
    );
    // Turning auto-update on, then Check now, installs 1.1.0 (the 6-hour loop does the same, and also runs at start).
    let (status, _, body) = env
        .call(send(
            "PUT",
            "/api/admin/apps/democraft/settings",
            r#"{"auto_update":true}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        admin(&body)
            .apps
            .iter()
            .find(|a| a.id == "democraft")
            .unwrap()
            .auto_update
    );
    crate::http::apps::apply_auto_updates(&env.state).await;
    let demo = {
        let mut found = None;
        for _ in 0..200 {
            let (_, _, body) = env.call(get("/api/admin/apps")).await;
            let app = admin(&body)
                .apps
                .iter()
                .find(|a| a.id == "democraft")
                .cloned()
                .unwrap();
            if app.installed.as_deref() == Some("1.1.0") && app.job.as_ref().is_none_or(|j| j.done)
            {
                assert!(
                    app.job.as_ref().and_then(|j| j.error.clone()).is_none(),
                    "{:?}",
                    app.job
                );
                found = Some(app);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        found.expect("auto-update did not install 1.1.0")
    };
    assert_eq!(
        (
            demo.installed.as_deref(),
            demo.previous.as_deref(),
            demo.can_roll_back,
            demo.auto_update
        ),
        (Some("1.1.0"), Some("1.0.0"), true, true)
    );
    let (_, _, body) = env.call(get("/apps/democraft/")).await;
    assert!(String::from_utf8_lossy(&body).contains("DemoCraft 1.1.0"));

    // A release whose checksum the registry does not pin is refused.
    let mut tampered = versions.clone();
    tampered[0]["sha256"] = serde_json::json!("0".repeat(64));
    publish(6, &tampered);
    env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/admin/apps/democraft/install",
            r#"{"version":"1.0.0"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    for _ in 0..200 {
        let (_, _, body) = env.call(get("/api/admin/apps")).await;
        let job = admin(&body)
            .apps
            .into_iter()
            .find(|a| a.id == "democraft")
            .and_then(|a| a.job)
            .unwrap();
        if job.done {
            assert!(
                job.error.is_some_and(|e| e.contains("sha")
                    || e.contains("checksum")
                    || e.contains("SHA")),
                "a wrong checksum fails"
            );
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // The registry blocks 1.1.0 for security: the server goes back to 1.0.0 on the next check.
    let mut blocked = versions.clone();
    blocked[1]["status"] = serde_json::json!("blocked");
    blocked[1]["reason"] = serde_json::json!("leaks documents");
    blocked[1]["security"] = serde_json::json!(true);
    publish(7, &blocked);
    let (_, _, body) = env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    let view = admin(&body);
    let demo = view.apps.iter().find(|a| a.id == "democraft").unwrap();
    assert_eq!(
        (demo.installed.as_deref(), demo.state.as_str()),
        (Some("1.0.0"), "ok")
    );
    let alert = view
        .alerts
        .iter()
        .find(|a| a.app == "democraft")
        .expect("an alert");
    assert_eq!(
        (
            alert.version.as_str(),
            alert.action.as_deref(),
            alert.to.as_deref(),
            alert.reason.as_str()
        ),
        (
            "1.1.0",
            Some("rolled_back"),
            Some("1.0.0"),
            "leaks documents"
        )
    );
    let (_, _, body) = env.call(get("/apps/democraft/")).await;
    assert!(String::from_utf8_lossy(&body).contains("DemoCraft 1.0.0"));
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/admin/apps/democraft/install",
            r#"{"version":"1.1.0"}"#,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a blocked version cannot be installed"
    );
    let (_, _, body) = env
        .call(send("POST", "/api/admin/apps/democraft/dismiss", ""))
        .await;
    assert!(admin(&body).alerts.is_empty());

    // An older registry (a replayed or rolled-back copy) and a badly signed one are refused.
    publish(6, &versions);
    let (_, _, body) = env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    let view = admin(&body);
    assert_eq!(view.registry.serial, 7);
    assert!(view.registry.last_error.is_some());
    publish(8, &versions);
    files.lock().unwrap().insert(
        "apps.json.sig".into(),
        sign(b"something else", &registry_seed)
            .unwrap()
            .into_bytes(),
    );
    let (_, _, body) = env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    assert_eq!(admin(&body).registry.serial, 7);

    // Disabled apps are not served; removed ones leave the catalog.
    let (status, _, _) = env
        .call(send(
            "PUT",
            "/api/admin/apps/democraft/settings",
            r#"{"disabled":true}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env.call(get("/apps/democraft/")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = env
        .call(send("DELETE", "/api/admin/apps/democraft", ""))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, body) = env.call(get("/api/catalog")).await;
    assert!(json::<Vec<artcraft_cloud_types::AppStatus>>(&body).is_empty());

    // Only the super admin manages apps.
    env.call(send(
        "POST",
        "/api/users",
        r#"{"username":"ada","password":"ada-password","role":"admin"}"#,
    ))
    .await;
    let ada = env.login("ada", "ada-password").await;
    let mut req = get("/api/admin/apps");
    req.headers_mut()
        .insert(header::COOKIE, ada.parse().unwrap());
    let (status, _, _) = env.call(req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn calendar_remote_credentials_are_sealed_and_not_returned() {
    let env = Env::boot().await;
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/users")
            .body(Body::from(
                r#"{"username":"ada","password":"ada-password","role":"user"}"#,
            ))
            .unwrap(),
    )
    .await;
    let ada = env.login("ada", "ada-password").await;
    let ada_id = env.state.db.user_by_username("ada").unwrap().unwrap().id;

    let put = |cookie: &str, account: &str, body: &str| {
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/api/calendar/remote/credentials/{account}"))
            .header(header::COOKIE, cookie)
            .body(Body::from(body.to_string()))
            .unwrap();
        req
    };

    let (status, _, _) = env
        .call(put(
            &ada,
            "acc_one",
            r#"{"username":"ada@cal.example","password":"caldav-secret-99"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The database holds only the sealed blob.
    let row = env
        .state
        .db
        .calendar_remote_credential(ada_id, "acc_one")
        .unwrap()
        .expect("stored");
    assert_eq!(row.username, "ada@cal.example");
    assert!(
        !row.secret.windows(16).any(|w| w == b"caldav-secret-99"),
        "password is sealed"
    );
    let opened = crate::vault::open(
        &env.state.secret,
        &crate::http::calendar::calendar_remote_context(ada_id, "acc_one"),
        &row.secret,
    )
    .unwrap();
    assert_eq!(opened, "caldav-secret-99");
    assert!(
        crate::vault::open(
            &env.state.secret,
            &crate::http::calendar::calendar_remote_context(ada_id, "acc_other"),
            &row.secret
        )
        .is_err(),
        "bound to the account"
    );
    for file in ["db.sqlite", "db.sqlite-wal"] {
        let bytes = std::fs::read(env._dir.path().join(file)).unwrap_or_default();
        assert!(
            !bytes.windows(16).any(|w| w == b"caldav-secret-99"),
            "plaintext must not appear in {file}"
        );
    }

    // Nothing is returned that would send the password back to the browser.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("GET")
                .uri("/api/calendar/remote/credentials/acc_one")
                .header(header::COOKIE, &ada)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(!String::from_utf8_lossy(&body).contains("caldav-secret-99"));

    let (status, _, _) = env.call(put(&ada, "_hidden", r#"{"password":"x"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = env
        .call(put(&ada, "acc_one", r#"{"username":"ada","password":""}"#))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A request without the app header is refused.
    let bare = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/calendar/remote/credentials/acc_one")
                .header(header::COOKIE, &ada)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"password":"nope"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bare.status(), StatusCode::FORBIDDEN);

    // Another person cannot read or overwrite it by id; their row is separate.
    env.call(
        Request::builder()
            .method("POST")
            .uri("/api/users")
            .body(Body::from(
                r#"{"username":"bob","password":"bob-password","role":"user"}"#,
            ))
            .unwrap(),
    )
    .await;
    let bob = env.login("bob", "bob-password").await;
    let bob_id = env.state.db.user_by_username("bob").unwrap().unwrap().id;
    assert!(env
        .state
        .db
        .calendar_remote_credential(bob_id, "acc_one")
        .unwrap()
        .is_none());
    let (status, _, _) = env
        .call(put(
            &bob,
            "acc_one",
            r#"{"username":"bob","password":"bobs-own"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let ada_pw = crate::vault::open(
        &env.state.secret,
        &crate::http::calendar::calendar_remote_context(ada_id, "acc_one"),
        &env.state
            .db
            .calendar_remote_credential(ada_id, "acc_one")
            .unwrap()
            .unwrap()
            .secret,
    )
    .unwrap();
    assert_eq!(ada_pw, "caldav-secret-99");

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("DELETE")
                .uri("/api/calendar/remote/credentials/acc_one")
                .header(header::COOKIE, &ada)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(env
        .state
        .db
        .calendar_remote_credential(ada_id, "acc_one")
        .unwrap()
        .is_none());
    assert!(
        env.state
            .db
            .calendar_remote_credential(bob_id, "acc_one")
            .unwrap()
            .is_some(),
        "bob's credential is still there"
    );
}

fn sidecraft_zip(id: &str, version: &str) -> Vec<u8> {
    use std::io::Write;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("index.html", options).unwrap();
    write!(
        zip,
        "<!doctype html><title>SideCraft {version}</title><script>parent.postMessage({{type:'{id}:ready'}},'*') // host=parent\nwindow.__probe=async()=>{{try{{const r=await fetch('/api/me',{{credentials:'include',headers:{{'x-requested-with':'artcraft'}}}});return {{status:r.status,body:await r.text()}};}}catch(e){{return {{error:String(e)}}}}}};</script>"
    )
    .unwrap();
    zip.finish().unwrap();
    out.into_inner()
}

fn multipart(meta: &serde_json::Value, zip: &[u8]) -> (String, Vec<u8>) {
    let bound = "testdroptestboundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{bound}\r\nContent-Disposition: form-data; name=\"meta\"\r\n\r\n{meta}\r\n",
            meta = meta
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{bound}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"app.zip\"\r\nContent-Type: application/zip\r\n\r\n").as_bytes());
    body.extend_from_slice(zip);
    body.extend_from_slice(format!("\r\n--{bound}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={bound}"), body)
}

fn host_req(
    method: &str,
    uri: &str,
    host: &str,
    body: Vec<u8>,
    content_type: Option<&str>,
    cookie: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    builder.body(Body::from(body)).unwrap()
}

/// A standalone app (bridge: false, not installed by default) is offered on the Apps page only,
/// installs on the admin's request although its archive has no bridge marker, and the admin view
/// and the catalog say it has no bridge, so the shell can label it.
#[tokio::test]
async fn a_standalone_app_is_offered_and_installed_only_when_the_admin_adds_it() {
    use crate::registry::{public_key, sign};
    use sha2::{Digest, Sha256};

    let engine = base64::engine::general_purpose::STANDARD;
    let registry_seed = engine.encode([7u8; 32]);
    let (base, files) = fake_registry::start().await;
    let registry_url = format!("{base}/apps.json");
    let env = Env::boot_with(|config| {
        config.registry = crate::registry::RegistryConfig {
            url: registry_url.clone(),
            keys: vec![public_key(&registry_seed).unwrap()],
            custom_keys: true,
        };
    })
    .await;
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // A web build without any bridge marker, unsigned (checksum from the registry only).
    let zip = {
        use std::io::Write;
        let mut out = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut out);
        zip.start_file("index.html", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(zip, "<!doctype html><title>DesignCraft 0.22.0</title>").unwrap();
        zip.finish().unwrap();
        out.into_inner()
    };
    let sha = hex::encode(Sha256::digest(&zip));
    let now = crate::registry::unix_now();
    let registry = serde_json::json!({"schema": 1, "serial": 5, "issued": now, "expires": now + 30 * 86400, "apps": [{
        "id": "designcraft", "title": "DesignCraft", "publisher": "Storytold", "owner": "storytold", "repo": "designcraft",
        "blurb": "Page layout and publishing", "extensions": [], "bridge": false, "default_install": false,
        "versions": [{"version": "0.22.0", "tag": "v0.22.0", "asset": "designcraft-web-0.22.0.zip",
            "url": format!("{base}/designcraft/0.22.0/designcraft-web-0.22.0.zip"), "sha256": sha, "signed": "none", "status": "ok"}],
    }]});
    let bytes = serde_json::to_vec_pretty(&registry).unwrap();
    {
        let mut files = files.lock().unwrap();
        files.insert("designcraft/0.22.0/designcraft-web-0.22.0.zip".into(), zip);
        files.insert(
            "apps.json.sig".into(),
            sign(&bytes, &registry_seed).unwrap().into_bytes(),
        );
        files.insert("apps.json".into(), bytes);
    }
    let admin = |body: &[u8]| -> artcraft_cloud_types::AdminApps { json(body) };

    let (status, _, _) = env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    assert_eq!(status, StatusCode::OK);
    crate::apps::sync_missing(
        &env.state.config.data_dir,
        &env.state.registry.current().unwrap(),
    )
    .await
    .unwrap();
    let (_, _, body) = env.call(get("/api/admin/apps")).await;
    let design = admin(&body)
        .apps
        .into_iter()
        .find(|a| a.id == "designcraft")
        .unwrap();
    assert_eq!(design.installed, None, "not installed by itself");
    assert!(!design.bridge, "the admin view says it has no host bridge");
    let (_, _, body) = env.call(get("/api/catalog")).await;
    assert!(
        json::<Vec<artcraft_cloud_types::AppStatus>>(&body).is_empty(),
        "offered on the Apps page, not in the launcher"
    );

    // The admin adds it: no bridge marker is needed for an app without the bridge.
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/admin/apps/designcraft/install",
            r#"{"version":"0.22.0"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let mut design = None;
    for _ in 0..200 {
        let (_, _, body) = env.call(get("/api/admin/apps")).await;
        let app = admin(&body)
            .apps
            .into_iter()
            .find(|a| a.id == "designcraft")
            .unwrap();
        if app.job.as_ref().is_none_or(|j| j.done) && app.installed.is_some() {
            design = Some(app);
            break;
        }
        if let Some(err) = app.job.as_ref().and_then(|j| j.error.clone()) {
            panic!("install failed: {err}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let design = design.expect("the install did not finish");
    assert_eq!(design.installed.as_deref(), Some("0.22.0"));
    assert!(!design.bridge);
    let (_, _, body) = env.call(get("/api/catalog")).await;
    let catalog: Vec<artcraft_cloud_types::AppStatus> = json(&body);
    let app = catalog.iter().find(|a| a.id == "designcraft").unwrap();
    assert!(app.installed && !app.bridge && app.extensions.is_empty());
    assert!(artcraft_cloud_types::runs_standalone(&app.id, app.bridge));
    let (status, _, body) = env.call(get("/apps/designcraft/")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("DesignCraft 0.22.0"));
}

#[tokio::test]
async fn sideloaded_apps_are_isolated_updated_blocked_and_audited() {
    use sha2::{Digest, Sha256};

    let (base, files) = fake_registry::start().await;
    let env = Env::boot().await;
    let zip = sidecraft_zip("sidecraft", "0.1.0");
    let sha1 = hex::encode(Sha256::digest(&zip));

    // Same-host sandbox is the default: no second origin is required.
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let me: artcraft_cloud_types::User = json(&body);
    assert!(me.apps_origin.is_none());

    // A sandboxed iframe sends Origin: null; the API must not honour the session cookie.
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/me")
                .header(header::ORIGIN, "null")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&body)
    );

    // Confirm is required.
    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","bridge":true,"extensions":["side"],"confirm":false});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );

    // Official file types need extra confirmation (and stay the default unless claimed).
    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","bridge":true,"extensions":["docx"],"confirm":true,"confirm_conflicts":false});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let err: artcraft_cloud_types::ErrorBody = json(&body);
    assert_eq!(err.code.as_deref(), Some("type_conflict"));
    assert!(err.conflicts.iter().any(|c| c.ext == "docx" && c.official));

    // A unique type installs.
    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","publisher":"Test","blurb":"A sideload","bridge":true,"extensions":["side"],"grants":["document"],"confirm":true});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    let app = view.apps.iter().find(|a| a.id == "sidecraft").unwrap();
    assert!(app.unverified);
    assert_eq!(app.installed.as_deref(), Some("0.1.0"));
    assert_eq!(app.sha256.as_deref(), Some(sha1.as_str()));
    assert!(view
        .audit
        .iter()
        .any(|e| e.action == "install" && e.app == "sidecraft"));

    // Catalog: unverified, isolated, default handler for .side, first-open warning pending.
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/apps")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let catalog: Vec<artcraft_cloud_types::AppStatus> = json(&body);
    let app = catalog.iter().find(|a| a.id == "sidecraft").unwrap();
    assert!(app.unverified && app.isolated && app.needs_ack && app.bridge);
    assert_eq!(app.isolation, "sandbox");
    assert!(app.defaults.iter().any(|e| e == "side"));
    assert!(app.extensions.iter().any(|e| e == "side"));

    // Ordinary user must ack once.
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/apps/sidecraft/ack")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, _, body) = env
        .call(
            Request::builder()
                .uri("/api/apps")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let catalog: Vec<artcraft_cloud_types::AppStatus> = json(&body);
    assert!(
        !catalog
            .iter()
            .find(|a| a.id == "sidecraft")
            .unwrap()
            .needs_ack
    );

    // Sideloaded apps are served on this host, sandboxed, with no mail/calendar hooks.
    let (status, headers, body) = env
        .call(
            Request::builder()
                .uri("/apps/sidecraft/index.html")
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("sandbox") && csp.contains("allow-scripts"),
        "{csp}"
    );
    assert!(!csp.contains("allow-same-origin"), "{csp}");
    assert!(csp.contains("frame-ancestors"), "{csp}");
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("SideCraft 0.1.0"));
    assert!(html.contains("__ARTCRAFT_PARENT__"), "{html}");
    assert!(!html.contains("mailcraftJmap") && !html.contains("calendarcraftHost"));

    // Capability token: scoped to one file the user already has.
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=hello.side")
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=other.side")
                .body(Body::from("other"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/apps/sidecraft/capability")
                .body(Body::from(r#"{"path":"hello.side"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let cap: serde_json::Value = json(&body);
    let token = cap["token"].as_str().expect("token").to_string();

    // Origin: null + cookie, no token: still forbidden on the opened file.
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=hello.side")
                .header(header::ORIGIN, "null")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Origin: null + token: can read and write only hello.side.
    let (status, headers, body) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=hello.side")
                .header(header::ORIGIN, "null")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, b"hello");
    let etag = headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .expect("etag")
        .to_string();
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=other.side")
                .header(header::ORIGIN, "null")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/files/content?path=hello.side")
                .header(header::ORIGIN, "null")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::IF_MATCH, etag)
                .body(Body::from("saved"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/me")
                .header(header::ORIGIN, "null")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A create-only token cannot read existing files.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/apps/sidecraft/capability")
                .body(Body::from(r#"{"create":true}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let create: serde_json::Value = json(&body);
    let create_token = create["token"].as_str().expect("token");
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/api/files/content?path=hello.side")
                .header(header::ORIGIN, "null")
                .header(header::AUTHORIZATION, format!("Bearer {create_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Connect a manifest source and install a newer zip from it.
    let zip2 = sidecraft_zip("sidecraft", "0.2.0");
    let sha2 = hex::encode(Sha256::digest(&zip2));
    {
        let mut files = files.lock().unwrap();
        files.insert("sidecraft-web-0.2.0.zip".into(), zip2);
        files.insert(
            "sidecraft.json".into(),
            serde_json::to_vec(&serde_json::json!({
                "id": "sidecraft",
                "versions": [{"version": "0.2.0", "url": format!("{base}/sidecraft-web-0.2.0.zip"), "sha256": sha2}]
            }))
            .unwrap(),
        );
    }
    let source = serde_json::json!({"kind":"manifest","url": format!("{base}/sidecraft.json")});
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/admin/apps/sidecraft/source")
                .body(Body::from(source.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/admin/apps/sidecraft/check")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    let app = view.apps.iter().find(|a| a.id == "sidecraft").unwrap();
    assert_eq!(app.update.as_deref(), Some("0.2.0"));
    let offered = app
        .versions
        .iter()
        .find(|v| v.version == "0.2.0")
        .expect("offered 0.2.0");
    assert_eq!(offered.signed, "source");

    let (status, _, _) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/admin/apps/sidecraft/install")
                .body(Body::from(r#"{"version":"0.2.0"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let mut installed = None;
    for _ in 0..200 {
        let (_, _, body) = env
            .call(
                Request::builder()
                    .uri("/api/admin/apps")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let view: artcraft_cloud_types::AdminApps = json(&body);
        let app = view
            .apps
            .iter()
            .find(|a| a.id == "sidecraft")
            .cloned()
            .unwrap();
        if app.job.as_ref().is_none_or(|j| j.done) {
            assert!(
                app.job.as_ref().and_then(|j| j.error.clone()).is_none(),
                "{:?}",
                app.job
            );
            installed = Some(app);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let app = installed.expect("source update finished");
    assert_eq!(app.installed.as_deref(), Some("0.2.0"));
    assert_eq!(app.sha256.as_deref(), Some(sha2.as_str()));

    // The official blocklist applies by checksum, even under this sideload id.
    let registry = env.state.registry.current().unwrap().registry.clone();
    let mut blocked = registry.clone();
    if let Some(first) = blocked.apps.first_mut() {
        if let Some(ver) = first.versions.first_mut() {
            ver.sha256 = sha2.clone();
            ver.status = artcraft_cloud_types::registry::VersionStatus::Blocked;
            ver.reason = Some("test block".into());
            ver.security = true;
        }
    }
    let done = crate::apps::enforce(
        &env.state.config.data_dir,
        &blocked,
        crate::apps::BlockAction::Security,
    );
    assert!(
        done.iter()
            .any(|line| line.contains("sidecraft") && line.contains("disabled")),
        "{done:?}"
    );
    let row = crate::manifest::read_manifest(&env.state.config.data_dir)
        .apps
        .get("sidecraft")
        .cloned()
        .unwrap();
    assert!(row.disabled.is_some(), "{row:?}");
    let (status, _, _) = env
        .call(
            Request::builder()
                .uri("/apps/sidecraft/index.html")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Enable is refused while the version is blocked? We disabled via enforce with a temporary registry
    // that is not the one in use, so enabling may succeed. Disable through the API and check the audit log.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/apps/sidecraft/settings")
                .body(Body::from(r#"{"disabled":true}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    assert!(view
        .audit
        .iter()
        .any(|e| e.action == "disable" && e.app == "sidecraft"));
    assert!(view
        .audit
        .iter()
        .any(|e| e.action == "update" && e.app == "sidecraft"));
    assert!(view
        .apps
        .iter()
        .find(|a| a.id == "sidecraft")
        .unwrap()
        .disabled
        .is_some());
}

#[tokio::test]
async fn an_optional_apps_host_still_hides_the_api() {
    let env = Env::boot_with(|c| {
        c.apps_url = Some("http://apps.localhost".into());
        c.public_url = Some("http://127.0.0.1".into());
    })
    .await;
    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let me: artcraft_cloud_types::User = json(&body);
    assert_eq!(me.apps_origin.as_deref(), Some("http://apps.localhost"));
    let (status, headers, _) = env
        .call(host_req(
            "GET",
            "/api/me",
            "apps.localhost",
            Vec::new(),
            None,
            Some(&env.cookie),
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "apps host must not serve the API"
    );
    assert!(headers.get(header::SET_COOKIE).is_none());
}

#[tokio::test]
async fn sideloaded_isolation_modes_are_chosen_and_enforced() {
    let env = Env::boot().await;
    let zip = sidecraft_zip("sidecraft", "0.1.0");

    // Regular needs an extra confirmation: the app can use the signed-in session.
    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","bridge":true,"extensions":["side"],"confirm":true,"isolation":"regular"});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body)
            .to_lowercase()
            .contains("session")
            || String::from_utf8_lossy(&body).contains("regular")
    );

    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","bridge":true,"extensions":["side"],"confirm":true,"isolation":"regular","confirm_regular":true});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    let app = view.apps.iter().find(|a| a.id == "sidecraft").unwrap();
    assert_eq!(app.isolation, "regular");
    assert!(view.audit.iter().any(|e| e.action == "install"
        && e.detail
            .as_deref()
            .is_some_and(|d| d.contains("isolation=regular"))));

    let (status, _, body) = env
        .call(
            Request::builder()
                .uri("/api/apps")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let catalog: Vec<artcraft_cloud_types::AppStatus> = json(&body);
    let app = catalog.iter().find(|a| a.id == "sidecraft").unwrap();
    assert!(app.unverified);
    assert!(!app.isolated);
    assert_eq!(app.isolation, "regular");

    let (status, headers, _) = env
        .call(
            Request::builder()
                .uri("/apps/sidecraft/index.html")
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(!csp.contains("sandbox"), "{csp}");

    // Domain is refused until ARTCRAFT_APPS_URL is set.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/apps/sidecraft/settings")
                .body(Body::from(r#"{"isolation":"domain"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );

    // Switching back to the default sandbox is recorded.
    let (status, _, body) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/apps/sidecraft/settings")
                .body(Body::from(r#"{"isolation":"sandbox"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    assert_eq!(
        view.apps
            .iter()
            .find(|a| a.id == "sidecraft")
            .unwrap()
            .isolation,
        "sandbox"
    );
    assert!(view
        .audit
        .iter()
        .any(|e| (e.action == "isolation" || e.action == "settings")
            && e.detail.as_deref() == Some("isolation=sandbox")));

    let (status, headers, _) = env
        .call(
            Request::builder()
                .uri("/apps/sidecraft/index.html")
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("sandbox") && csp.contains("allow-scripts"),
        "{csp}"
    );

    // With a second origin, domain mode redirects and the apps host keeps a real (unsandboxed) origin.
    let env = Env::boot_with(|c| {
        c.apps_url = Some("http://apps.localhost".into());
        c.public_url = Some("http://127.0.0.1".into());
    })
    .await;
    let zip = sidecraft_zip("sidecraft", "0.1.0");
    let meta = serde_json::json!({"id":"sidecraft","name":"SideCraft","version":"0.1.0","bridge":true,"extensions":["side"],"confirm":true,"isolation":"domain"});
    let (ct, body) = multipart(&meta, &zip);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: artcraft_cloud_types::AdminApps = json(&body);
    assert_eq!(
        view.apps
            .iter()
            .find(|a| a.id == "sidecraft")
            .unwrap()
            .isolation,
        "domain"
    );

    let (status, headers, _) = env
        .call(
            Request::builder()
                .uri("/apps/sidecraft/index.html")
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("http://apps.localhost/apps/sidecraft/index.html")
    );

    let (status, headers, _) = env
        .call(host_req(
            "GET",
            "/apps/sidecraft/index.html",
            "apps.localhost",
            Vec::new(),
            None,
            Some(&env.cookie),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(header::SET_COOKIE).is_none());
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        !csp.contains("sandbox"),
        "separate-domain apps need a real origin for storage: {csp}"
    );
    assert!(csp.contains("frame-ancestors"), "{csp}");
}

#[tokio::test]
async fn a_zip_that_escapes_its_directory_is_refused() {
    use std::io::Write;
    let env = Env::boot().await;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    zip.start_file("../evil.html", zip::write::SimpleFileOptions::default())
        .unwrap();
    write!(zip, "nope").unwrap();
    zip.finish().unwrap();
    let evil = out.into_inner();
    let meta = serde_json::json!({"id":"evilcraft","name":"Evil","version":"1.0.0","bridge":false,"confirm":true});
    let (ct, body) = multipart(&meta, &evil);
    let (status, _, body) = env
        .call(host_req(
            "POST",
            "/api/admin/apps/sideload",
            "127.0.0.1",
            body,
            Some(&ct),
            None,
        ))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body).contains("unsafe")
            || String::from_utf8_lossy(&body)
                .to_lowercase()
                .contains("zip")
    );
}

/// MailCraft installed as a stand-in page (its index only), so `/apps/mailcraft/` can be served.
fn fake_mailcraft(env: &Env) {
    let data = env._dir.path();
    let dir = crate::manifest::version_dir(data, "mailcraft", "0.15.0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<html><head><title>MailCraft</title></head><body>MailCraft app</body></html>",
    )
    .unwrap();
    let mut manifest = crate::manifest::read_manifest(data);
    manifest.apps.insert(
        "mailcraft".into(),
        crate::manifest::InstalledApp {
            version: "0.15.0".into(),
            previous: None,
            sha256: String::new(),
            signature: "ed25519".into(),
            installed_at: 0,
            disabled: None,
            auto_update: false,
            notice: None,
            sideload: None,
            size: 0,
        },
    );
    crate::manifest::write_manifest(data, &manifest).unwrap();
}

#[tokio::test]
async fn everyone_gets_a_mailbox_and_mailcraft_never_starts_on_its_sample() {
    let env = Env::boot().await;
    fake_mailcraft(&env);
    let (url, fake) = fake_stalwart::start().await;
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let as_user = |mut req: Request<Body>, cookie: &str| {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };
    let page = |body: &[u8]| String::from_utf8_lossy(body).to_string();

    // No mail server yet: MailCraft's page says so instead of opening the sample mailbox.
    let (status, _, body) = env.call(get("/apps/mailcraft/index.html")).await;
    assert_eq!(status, StatusCode::OK);
    let html = page(&body);
    assert!(
        html.contains("Mail is not connected yet")
            && html.contains("?sample")
            && !html.contains("MailCraft app"),
        "{html}"
    );
    // The sample is one click away, and only when asked for.
    let (_, _, body) = env.call(get("/apps/mailcraft/index.html?sample")).await;
    assert!(
        page(&body).contains("MailCraft app") && page(&body).contains("/api/mail/mailcraft.js")
    );
    // Signed out: no mailbox is made, and the page says to sign in.
    let (_, _, body) = env
        .call(as_user(get("/apps/mailcraft/"), "artcraft_session=none"))
        .await;
    assert!(page(&body).contains("Sign in first"));
    // A person made before mail was connected has no mailbox.
    let (status, _, body) = env
        .call(send(
            "POST",
            "/api/users",
            r#"{"username":"dan","password":"dan-password"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(!json::<artcraft_cloud_types::User>(&body).mailbox);

    // Connect the mail server (what mail-setup.sh does) with one domain.
    let config = format!(
        r#"{{"base_url":"{url}","auth":"basic","username":"{}","secret":"{}","create_api_key":true}}"#,
        fake_stalwart::ADMIN.0,
        fake_stalwart::ADMIN.1
    );
    let (status, _, _) = env.call(send("PUT", "/api/mail/config", &config)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/mail/domains",
            r#"{"name":"example.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // A new person without an email gets <username>@<the domain>, with their password.
    let (status, _, body) = env
        .call(send(
            "POST",
            "/api/users",
            r#"{"username":"cleo","password":"cleo-password"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let cleo: artcraft_cloud_types::User = json(&body);
    assert_eq!(
        (cleo.email.as_deref(), cleo.mailbox, cleo.mail_sync.as_str()),
        (Some("cleo@example.test"), true, "synced")
    );
    assert_eq!(
        fake.lock().unwrap().account("cleo").password,
        "cleo-password"
    );

    // The first admin (made at install, before mail): the first MailCraft open makes the mailbox
    // and MailCraft starts with it, the hook naming it.
    let (_, _, body) = env.call(get("/apps/mailcraft/index.html")).await;
    let html = page(&body);
    assert!(
        html.contains("MailCraft app") && html.contains("/api/mail/mailcraft.js"),
        "{html}"
    );
    let (_, _, body) = env.call(get("/api/mail/mailcraft.js")).await;
    let hook = page(&body);
    assert!(
        hook.contains("\"admin@example.test\"")
            && hook.contains("mailcraft.mailbox.v1")
            && hook.contains("removeItem"),
        "{hook}"
    );
    let (_, _, body) = env.call(get("/api/mail/me")).await;
    let me: artcraft_cloud_types::UserMail = json(&body);
    assert_eq!(
        (me.mailbox.as_deref(), me.password_sync.as_str()),
        (Some("admin@example.test"), "pending")
    );
    assert_eq!(
        fake.lock()
            .unwrap()
            .accounts
            .iter()
            .filter(|a| a.name == "admin")
            .count(),
        1,
        "made once"
    );
    // Its next sign-in gives it the artcraftCloud password, for other mail apps.
    env.login("admin", "admin-password-test").await;
    // Dan, made before mail, gets his at his next sign-in, with the password he typed.
    env.login("dan", "dan-password").await;
    for _ in 0..100 {
        let done = {
            let fake = fake.lock().unwrap();
            fake.accounts
                .iter()
                .any(|a| a.name == "dan" && a.password == "dan-password")
                && fake.account("admin").password == "admin-password-test"
        };
        if done {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(fake.lock().unwrap().account("dan").password, "dan-password");
    assert_eq!(
        fake.lock().unwrap().account("admin").password,
        "admin-password-test"
    );

    // Someone whose email is elsewhere keeps it; MailCraft's page says why there is no mailbox.
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/users",
            r#"{"username":"eve","password":"eve-password","email":"eve@elsewhere.org"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let eve = env.login("eve", "eve-password").await;
    let (_, _, body) = env
        .call(as_user(get("/apps/mailcraft/index.html"), &eve))
        .await;
    let html = page(&body);
    assert!(
        html.contains("eve@elsewhere.org")
            && html.contains("does not serve")
            && !html.contains("MailCraft app"),
        "{html}"
    );

    // A second domain: new people get no mailbox unless one is named (ARTCRAFT_MAIL_DOMAIN).
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/mail/domains",
            r#"{"name":"other.test"}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, _, body) = env
        .call(send(
            "POST",
            "/api/users",
            r#"{"username":"fay","password":"fay-password"}"#,
        ))
        .await;
    assert!(!json::<artcraft_cloud_types::User>(&body).mailbox);
}

#[tokio::test]
async fn automatic_mailboxes_can_be_turned_off() {
    let env = Env::boot_with(|c| c.mail_auto = false).await;
    let (url, _fake) = fake_stalwart::start().await;
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let config = format!(
        r#"{{"base_url":"{url}","auth":"basic","username":"{}","secret":"{}"}}"#,
        fake_stalwart::ADMIN.0,
        fake_stalwart::ADMIN.1
    );
    env.call(send("PUT", "/api/mail/config", &config)).await;
    env.call(send(
        "POST",
        "/api/mail/domains",
        r#"{"name":"example.test"}"#,
    ))
    .await;
    let (_, _, body) = env
        .call(send(
            "POST",
            "/api/users",
            r#"{"username":"gil","password":"gil-password"}"#,
        ))
        .await;
    assert!(!json::<artcraft_cloud_types::User>(&body).mailbox);
    fake_mailcraft(&env);
    let (_, _, body) = env
        .call(
            Request::builder()
                .uri("/apps/mailcraft/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(String::from_utf8_lossy(&body).contains("handed out by an administrator"));
}

#[tokio::test]
async fn updates_page_backs_up_updates_everything_and_rolls_back() {
    use crate::registry::{cloud_version, public_key, sign};
    use artcraft_cloud_types::{AdminUpdates, UpdateRecord};
    use sha2::{Digest, Sha256};

    let engine = base64::engine::general_purpose::STANDARD;
    let registry_seed = engine.encode([7u8; 32]);
    let app_seed = engine.encode([9u8; 32]);
    let (base, files) = fake_registry::start().await;
    let registry_url = format!("{base}/apps.json");
    let env = Env::boot_with(|config| {
        config.registry = crate::registry::RegistryConfig {
            url: registry_url.clone(),
            keys: vec![public_key(&registry_seed).unwrap()],
            custom_keys: true,
        };
    })
    .await;
    let data = env.state.config.data_dir.clone();
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let send = |method: &str, uri: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let mut versions = Vec::new();
    for version in ["1.0.0", "1.1.0"] {
        let zip = fake_registry::zip(version);
        let sha = hex::encode(Sha256::digest(&zip));
        let asset = format!("democraft-web-{version}.zip");
        let sums = format!("{sha}  {asset}\n");
        let mut files = files.lock().unwrap();
        files.insert(
            format!("democraft/{version}/SHA256SUMS.txt.sig"),
            sign(sums.as_bytes(), &app_seed).unwrap().into_bytes(),
        );
        files.insert(
            format!("democraft/{version}/SHA256SUMS.txt"),
            sums.into_bytes(),
        );
        files.insert(format!("democraft/{version}/{asset}"), zip);
        versions.push(serde_json::json!({"version": version, "tag": format!("v{version}"), "asset": asset, "url": format!("{base}/democraft/{version}/{asset}"), "sha256": sha, "signed": "ed25519", "status": "ok"}));
    }
    let new_digest = format!("sha256:{}", "b".repeat(64));
    let old_digest = format!("sha256:{}", "c".repeat(64));
    let publish = |serial: u64, recommended: &str| {
        let now = crate::registry::unix_now();
        let registry = serde_json::json!({"schema": 1, "serial": serial, "issued": now, "expires": now + 30 * 86400, "apps": [{
            "id": "democraft", "title": "DemoCraft", "publisher": "Test", "owner": "test", "repo": "democraft", "blurb": "A demo",
            "extensions": ["demo"], "bridge": true, "keys": {"ed25519": [public_key(&app_seed).unwrap()]}, "recommended": recommended, "versions": versions,
        }], "cloud": {"image": "ghcr.io/gheiler/artcraft-cloud", "versions": [
            {"version": cloud_version(), "digest": old_digest},
            {"version": "99.0.0", "digest": new_digest},
        ]}});
        let bytes = serde_json::to_vec_pretty(&registry).unwrap();
        let mut files = files.lock().unwrap();
        files.insert(
            "apps.json.sig".into(),
            sign(&bytes, &registry_seed).unwrap().into_bytes(),
        );
        files.insert("apps.json".into(), bytes);
    };
    let view = |body: &[u8]| -> AdminUpdates { json(body) };
    let wait = || async {
        for _ in 0..400 {
            let (_, _, body) = env.call(get("/api/admin/updates")).await;
            let v = view(&body);
            if v.job.as_ref().is_some_and(|j| j.done) {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the update did not finish");
    };

    // DemoCraft 1.0.0 installed; the registry then recommends 1.1.0 and artcraftCloud 99.0.0.
    publish(5, "1.0.0");
    env.call(send("POST", "/api/admin/apps/refresh", "")).await;
    assert_eq!(
        env.call(send("POST", "/api/admin/apps/democraft/install", "{}"))
            .await
            .0,
        StatusCode::ACCEPTED
    );
    for _ in 0..200 {
        if crate::read_manifest(&data)
            .apps
            .get("democraft")
            .is_some_and(|r| r.version == "1.0.0")
            && env.state.app_jobs.lock().unwrap().values().all(|j| j.done)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    publish(6, "1.1.0");
    let (status, _, body) = env.call(send("POST", "/api/admin/updates/check", "")).await;
    assert_eq!(status, StatusCode::OK);
    let v = view(&body);
    assert_eq!(
        (
            v.server.installed.as_str(),
            v.server.update.as_deref(),
            v.server.mode.as_str()
        ),
        (cloud_version(), Some("99.0.0"), "manual")
    );
    assert_eq!(
        v.server.reference.as_deref(),
        Some(format!("ghcr.io/gheiler/artcraft-cloud:99.0.0@{new_digest}").as_str())
    );
    let demo = v.apps.iter().find(|a| a.id == "democraft").unwrap();
    assert_eq!(
        (demo.installed.as_deref(), demo.update.as_deref()),
        (Some("1.0.0"), Some("1.1.0"))
    );

    // Super admin only, and only with the CSRF header.
    env.call(send(
        "POST",
        "/api/users",
        r#"{"username":"ada","password":"ada-password","role":"admin"}"#,
    ))
    .await;
    let ada = env.login("ada", "ada-password").await;
    for (method, uri) in [
        ("GET", "/api/admin/updates"),
        ("POST", "/api/admin/updates/apply"),
        ("POST", "/api/admin/updates/rollback"),
        ("POST", "/api/admin/updates/backup"),
    ] {
        let mut req = send(method, uri, "");
        req.headers_mut()
            .insert(header::COOKIE, ada.parse().unwrap());
        assert_eq!(
            env.call(req).await.0,
            StatusCode::FORBIDDEN,
            "{uri} is for the super admin"
        );
    }
    let mut forged = Request::builder()
        .method("POST")
        .uri("/api/admin/updates/apply")
        .header(header::COOKIE, env.cookie.as_str())
        .body(Body::empty())
        .unwrap();
    forged
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let response = env.app.clone().oneshot(forged).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "no X-Requested-With"
    );

    // Without the host helper (manual): Update backs up and updates the apps only.
    let (status, _, _) = env.call(send("POST", "/api/admin/updates/apply", "")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v = wait().await;
    let job = v.job.clone().unwrap();
    assert_eq!((job.phase.as_str(), job.error.as_deref()), ("done", None));
    assert_eq!(
        crate::read_manifest(&data).apps["democraft"].version,
        "1.1.0"
    );
    assert_eq!(v.backups.len(), 1);
    assert!(data
        .join("backups")
        .join(&v.backups[0].id)
        .join("db.sqlite")
        .is_file());
    let last: UpdateRecord = v.last.clone().unwrap();
    assert_eq!(
        (
            last.server_to.as_deref(),
            last.apps.len(),
            last.backup.as_deref()
        ),
        (None, 1, Some(v.backups[0].id.as_str()))
    );
    assert!(
        !data.join("updates/request.json").exists(),
        "manual servers get no host request"
    );
    // The backup is a real copy of the database.
    let copy = rusqlite::Connection::open(
        data.join("backups")
            .join(&v.backups[0].id)
            .join("db.sqlite"),
    )
    .unwrap();
    let users: i64 = copy
        .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(users, 2);

    // Roll back: the app goes back; the database is restored only together with the server.
    let (status, _, _) = env
        .call(send(
            "POST",
            "/api/admin/updates/rollback",
            r#"{"restore_data":true}"#,
        ))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, body) = env
        .call(send("POST", "/api/admin/updates/rollback", "{}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        crate::read_manifest(&data).apps["democraft"].version,
        "1.0.0"
    );
    assert!(view(&body).last.unwrap().rolled_back);
    assert_eq!(
        env.call(send("POST", "/api/admin/updates/rollback", "{}"))
            .await
            .0,
        StatusCode::CONFLICT,
        "nothing left to roll back"
    );

    // With the host helper (compose): the server part becomes a request for the host.
    std::fs::write(
        data.join("updates/updater.json"),
        r#"{"kind":"compose","version":1}"#,
    )
    .unwrap();
    let (status, _, _) = env.call(send("POST", "/api/admin/updates/apply", "")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v = wait().await;
    let job = v.job.clone().unwrap();
    assert_eq!((job.phase.as_str(), job.error.as_deref()), ("server", None));
    assert_eq!(
        (v.server.mode.as_str(), v.server.pending.as_deref()),
        ("compose", Some("99.0.0"))
    );
    assert_eq!(
        v.last.as_ref().unwrap().server_to.as_deref(),
        Some("99.0.0")
    );
    assert_eq!(v.backups.len(), 2);
    let request = std::fs::read(data.join("updates/request.json")).unwrap();
    let registry: artcraft_cloud_types::registry::Registry =
        serde_json::from_slice(&files.lock().unwrap()["apps.json"]).unwrap();
    let now = crate::registry::unix_now();
    let checked =
        crate::updates::check_request(&request, std::slice::from_ref(&registry), now).unwrap();
    assert_eq!(
        (checked.action.as_str(), checked.reference.as_str()),
        (
            "update",
            format!("ghcr.io/gheiler/artcraft-cloud:99.0.0@{new_digest}").as_str()
        )
    );
    assert_eq!(
        env.call(send("POST", "/api/admin/updates/apply", ""))
            .await
            .0,
        StatusCode::CONFLICT,
        "one request at a time"
    );
    // The rollback waits until the new server really runs.
    assert_eq!(
        env.call(send("POST", "/api/admin/updates/rollback", "{}"))
            .await
            .0,
        StatusCode::CONFLICT
    );

    // The host helper's check: another image, another digest, a blocked or unlisted version, or a
    // backup restore on an update are all refused.
    let edit = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value = serde_json::from_slice(&request).unwrap();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    };
    let refused = |bytes: Vec<u8>, reg: &artcraft_cloud_types::registry::Registry| {
        crate::updates::check_request(&bytes, std::slice::from_ref(reg), now).is_err()
    };
    assert!(refused(
        edit(&|v| v["reference"] =
            serde_json::json!(format!("docker.io/evil/artcraft-cloud:99.0.0@{new_digest}"))),
        &registry
    ));
    assert!(refused(
        edit(&|v| {
            v["digest"] = serde_json::json!(old_digest);
            v["reference"] = serde_json::json!(format!(
                "ghcr.io/gheiler/artcraft-cloud:99.0.0@{old_digest}"
            ))
        }),
        &registry
    ));
    assert!(refused(
        edit(&|v| {
            v["version"] = serde_json::json!("98.0.0");
            v["reference"] = serde_json::json!(format!(
                "ghcr.io/gheiler/artcraft-cloud:98.0.0@{new_digest}"
            ))
        }),
        &registry
    ));
    assert!(refused(
        edit(&|v| v["restore_backup"] = serde_json::json!("1700000000-abcdef")),
        &registry
    ));
    assert!(refused(
        edit(&|v| v["id"] = serde_json::json!("../../etc")),
        &registry
    ));
    let mut blocked = registry.clone();
    let cloud = blocked.cloud.as_mut().unwrap();
    cloud.versions[1].status = artcraft_cloud_types::registry::VersionStatus::Blocked;
    cloud.versions[1].reason = Some("broken".into());
    blocked.serial += 1;
    assert!(
        refused(request.clone(), &blocked),
        "blocked in the newest registry"
    );
    assert!(
        crate::updates::check_request(&request, &[blocked.clone(), registry.clone()], now).is_err(),
        "the newest registry decides"
    );
    let mut expired = registry.clone();
    expired.expires = 1;
    assert!(
        refused(request.clone(), &expired),
        "no update from an expired registry"
    );

    // Once the host reports on the request, it is no longer pending.
    std::fs::write(
        data.join("updates/status.json"),
        format!(
            r#"{{"id":"{}","state":"failed","version":"99.0.0","message":"x","at":1}}"#,
            checked.id
        ),
    )
    .unwrap();
    let (_, _, body) = env.call(get("/api/admin/updates")).await;
    let v = view(&body);
    assert_eq!(
        (
            v.server.pending.as_deref(),
            v.server.status.as_ref().map(|s| s.state.as_str())
        ),
        (None, Some("failed"))
    );
    // The host never switched, so a rollback puts back the apps only (and no database).
    assert_eq!(
        env.call(send(
            "POST",
            "/api/admin/updates/rollback",
            r#"{"restore_data":true}"#
        ))
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, _, _) = env
        .call(send("POST", "/api/admin/updates/rollback", "{}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let v = wait().await;
    assert!(v.last.as_ref().unwrap().rolled_back);
    assert_eq!(v.server.pending, None, "no new request for the host");
}

#[tokio::test]
async fn add_mail_from_the_mail_page_asks_the_host_and_keeps_the_choice_in_the_database() {
    use artcraft_cloud_types::MailSetupStatus;
    let env = Env::boot_with(|config| {
        config.public_url = Some("https://cloud.example.eu".into());
    })
    .await;
    let data = env.state.config.data_dir.clone();
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let post = |uri: &str| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .body(Body::from("{}"))
            .unwrap()
    };
    let as_user = |mut req: Request<Body>, cookie: &str| {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };
    let status = |body: &[u8]| -> MailSetupStatus { json(body) };

    // Only the super admin: an admin and a user are refused, and nothing is written.
    for (name, role) in [("boss", "admin"), ("jonas", "user")] {
        let (code, _, _) = env
            .call(
                Request::builder()
                    .method("POST")
                    .uri("/api/users")
                    .body(Body::from(format!(
                        r#"{{"username":"{name}","password":"{name}-password-1","role":"{role}"}}"#
                    )))
                    .unwrap(),
            )
            .await;
        assert_eq!(code, StatusCode::CREATED, "{name}");
        let cookie = env.login(name, &format!("{name}-password-1")).await;
        assert_eq!(
            env.call(as_user(get("/api/mail/setup"), &cookie)).await.0,
            StatusCode::FORBIDDEN,
            "{name} reads"
        );
        assert_eq!(
            env.call(as_user(post("/api/mail/setup"), &cookie)).await.0,
            StatusCode::FORBIDDEN,
            "{name} starts"
        );
    }
    assert!(!data.join("mail/request.json").exists());

    // A plain install has no host helper: the page shows the manual steps.
    let (code, _, body) = env.call(get("/api/mail/setup")).await;
    assert_eq!(code, StatusCode::OK);
    let s = status(&body);
    assert_eq!(
        (
            s.helper.as_str(),
            s.domain.as_str(),
            s.domain_ok,
            s.enabled,
            s.state.as_str()
        ),
        ("manual", "cloud.example.eu", true, false, "idle")
    );
    // The choice was seeded in the database and stays there.
    assert_eq!(
        env.state
            .db
            .server_setting(crate::mail_setup::ENABLED_KEY)
            .unwrap(),
        Some("0".into())
    );
    assert_eq!(
        env.call(post("/api/mail/setup")).await.0,
        StatusCode::CONFLICT,
        "no host helper"
    );

    // Set up with the recipe, but with host scripts from before the mail helper.
    std::fs::create_dir_all(data.join("updates")).unwrap();
    std::fs::write(
        data.join("updates/updater.json"),
        r#"{"kind":"compose","version":1}"#,
    )
    .unwrap();
    let (_, _, body) = env.call(get("/api/mail/setup")).await;
    assert_eq!(status(&body).helper, "outdated");
    assert_eq!(
        env.call(post("/api/mail/setup")).await.0,
        StatusCode::CONFLICT
    );

    // Once the host helper is announced, the button works.
    std::fs::create_dir_all(data.join("mail")).unwrap();
    std::fs::write(
        data.join("mail/helper.json"),
        r#"{"kind":"compose","mail":true}"#,
    )
    .unwrap();
    let (_, _, body) = env.call(get("/api/mail/setup")).await;
    assert_eq!(status(&body).helper, "host");
    let (code, _, body) = env.call(post("/api/mail/setup")).await;
    assert_eq!(
        code,
        StatusCode::ACCEPTED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let s = status(&body);
    assert!(s.enabled);
    assert_eq!(s.state, "queued");
    assert_eq!(
        env.state
            .db
            .server_setting(crate::mail_setup::ENABLED_KEY)
            .unwrap(),
        Some("1".into())
    );
    let req: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("mail/request.json")).unwrap()).unwrap();
    let id = req["id"].as_str().unwrap().to_string();
    assert_eq!(req["action"], "enable");
    assert_eq!(req["requested_by"], "admin");
    // A second press while it waits changes nothing.
    assert_eq!(
        env.call(post("/api/mail/setup")).await.0,
        StatusCode::CONFLICT
    );

    // The host picks it up and reports progress, then a failure.
    std::fs::rename(
        data.join("mail/request.json"),
        data.join("mail/request.processing.json"),
    )
    .unwrap();
    let now = crate::registry::unix_now();
    std::fs::write(
        data.join("mail/status.json"),
        format!(
            r#"{{"id":"{id}","state":"running","message":"Starting the mail server","at":{now}}}"#
        ),
    )
    .unwrap();
    let (_, _, body) = env.call(get("/api/mail/setup")).await;
    let s = status(&body);
    assert_eq!(
        (s.state.as_str(), s.message.as_str()),
        ("running", "Starting the mail server")
    );
    std::fs::write(
        data.join("mail/status.json"),
        format!(r#"{{"id":"{id}","state":"failed","message":"Could not start the mail server.","at":{now}}}"#),
    )
    .unwrap();
    std::fs::remove_file(data.join("mail/request.processing.json")).unwrap();
    let (_, _, body) = env.call(get("/api/mail/setup")).await;
    let s = status(&body);
    assert_eq!(
        (s.state.as_str(), s.message.as_str()),
        ("failed", "Could not start the mail server.")
    );

    // Try again writes a new request and clears the old status.
    let (code, _, body) = env.call(post("/api/mail/setup")).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(status(&body).state, "queued");
    assert!(!data.join("mail/status.json").exists());
    let req2: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("mail/request.json")).unwrap()).unwrap();
    assert_ne!(req2["id"].as_str().unwrap(), id);

    // Once a mail server is connected there is nothing to add.
    env.state
        .db
        .set_mail_config(&crate::db::MailConfigRow {
            base_url: "http://stalwart:8080".into(),
            auth: "bearer".into(),
            username: String::new(),
            secret: None,
            public_host: String::new(),
        })
        .unwrap();
    std::fs::remove_file(data.join("mail/request.json")).unwrap();
    assert_eq!(
        env.call(post("/api/mail/setup")).await.0,
        StatusCode::CONFLICT
    );
    let (_, _, body) = env.call(get("/api/mail/setup")).await;
    assert!(status(&body).connected);
}

#[tokio::test]
async fn add_mail_needs_an_own_domain_and_the_environment_seeds_the_choice() {
    use artcraft_cloud_types::MailSetupStatus;
    let env = Env::boot_with(|config| {
        config.public_url = Some("https://203-0-113-10.sslip.io".into());
        config.mail_enabled_env = true;
    })
    .await;
    let data = env.state.config.data_dir.clone();
    std::fs::create_dir_all(data.join("mail")).unwrap();
    std::fs::write(
        data.join("mail/helper.json"),
        r#"{"kind":"compose","mail":true}"#,
    )
    .unwrap();
    let (code, _, body) = env
        .call(
            Request::builder()
                .uri("/api/mail/setup")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(code, StatusCode::OK);
    let s: MailSetupStatus = json(&body);
    assert_eq!(
        (s.helper.as_str(), s.domain_ok, s.enabled),
        ("host", false, true)
    );
    let (code, _, body) = env
        .call(
            Request::builder()
                .method("POST")
                .uri("/api/mail/setup")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(String::from_utf8_lossy(&body).contains("own domain"));
    assert!(!data.join("mail/request.json").exists());
}

#[tokio::test]
async fn turn_off_mail_asks_the_host_and_disconnecting_stores_the_choice_off() {
    use artcraft_cloud_types::{MailSetupLog, MailSetupStatus};
    let env = Env::boot_with(|config| {
        config.public_url = Some("https://cloud.example.eu".into());
    })
    .await;
    let data = env.state.config.data_dir.clone();
    let req = |method: &str, uri: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from("{}"))
            .unwrap()
    };
    let as_user = |mut req: Request<Body>, cookie: &str| {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    };
    let status = |body: &[u8]| -> MailSetupStatus { json(body) };
    let stored = || {
        env.state
            .db
            .server_setting(crate::mail_setup::ENABLED_KEY)
            .unwrap()
    };
    let connect = || {
        env.state
            .db
            .set_mail_config(&crate::db::MailConfigRow {
                base_url: "http://stalwart:8080".into(),
                auth: "bearer".into(),
                username: String::new(),
                secret: None,
                public_host: String::new(),
            })
            .unwrap();
    };
    std::fs::create_dir_all(data.join("mail")).unwrap();
    std::fs::write(
        data.join("mail/helper.json"),
        r#"{"kind":"compose","mail":true}"#,
    )
    .unwrap();

    // Only the super admin may turn mail off or read the log.
    std::fs::write(data.join("mail/setup.log"), "== log\n").unwrap();
    for (name, role) in [("boss", "admin"), ("jonas", "user")] {
        env.call(
            Request::builder()
                .method("POST")
                .uri("/api/users")
                .body(Body::from(format!(
                    r#"{{"username":"{name}","password":"{name}-password-1","role":"{role}"}}"#
                )))
                .unwrap(),
        )
        .await;
        let cookie = env.login(name, &format!("{name}-password-1")).await;
        assert_eq!(
            env.call(as_user(req("DELETE", "/api/mail/setup"), &cookie))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{name} turns off"
        );
        assert_eq!(
            env.call(as_user(req("GET", "/api/mail/setup/log"), &cookie))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{name} reads the log"
        );
    }
    assert!(!data.join("mail/request.json").exists());
    let (code, _, body) = env.call(req("GET", "/api/mail/setup/log")).await;
    assert_eq!(code, StatusCode::OK);
    let log: MailSetupLog = json(&body);
    assert_eq!(log.log, "== log\n");

    // Mail connected on a recipe server: turning it off asks the host and keeps the connection
    // until the host has stopped the mail server.
    connect();
    env.state
        .db
        .set_server_setting(crate::mail_setup::ENABLED_KEY, "1")
        .unwrap();
    let (_, _, body) = env.call(req("GET", "/api/mail/setup")).await;
    let s = status(&body);
    assert!(s.connected && s.enabled && s.details);
    let (code, _, body) = env.call(req("DELETE", "/api/mail/setup")).await;
    assert_eq!(
        code,
        StatusCode::ACCEPTED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let s = status(&body);
    assert_eq!((s.state.as_str(), s.action.as_str()), ("queued", "disable"));
    assert!(s.connected, "the host disconnects it");
    // A new request clears the old log excerpt.
    assert!(!s.details && !data.join("mail/setup.log").exists());
    let request: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("mail/request.json")).unwrap()).unwrap();
    assert_eq!(request["action"], "disable");
    let id = request["id"].as_str().unwrap().to_string();
    // Nothing else starts meanwhile.
    assert_eq!(
        env.call(req("DELETE", "/api/mail/setup")).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        env.call(req("POST", "/api/mail/setup")).await.0,
        StatusCode::CONFLICT
    );

    // The host fails: the page shows the failure as a turn-off, with details.
    std::fs::rename(
        data.join("mail/request.json"),
        data.join("mail/request.processing.json"),
    )
    .unwrap();
    let now = crate::registry::unix_now();
    std::fs::write(
        data.join("mail/status.json"),
        format!(r#"{{"id":"{id}","state":"failed","message":"Could not stop the mail server. Try again.","action":"disable","at":{now}}}"#),
    )
    .unwrap();
    std::fs::remove_file(data.join("mail/request.processing.json")).unwrap();
    std::fs::write(data.join("mail/setup.log"), "docker: cannot stop\n").unwrap();
    let (_, _, body) = env.call(req("GET", "/api/mail/setup")).await;
    let s = status(&body);
    assert_eq!(
        (s.state.as_str(), s.action.as_str(), s.details),
        ("failed", "disable", true)
    );

    // Try again, and the host finishes: disconnected, choice off.
    assert_eq!(
        env.call(req("DELETE", "/api/mail/setup")).await.0,
        StatusCode::ACCEPTED
    );
    let request: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("mail/request.json")).unwrap()).unwrap();
    let id = request["id"].as_str().unwrap().to_string();
    std::fs::remove_file(data.join("mail/request.json")).unwrap();
    std::fs::write(
        data.join("mail/status.json"),
        format!(r#"{{"id":"{id}","state":"done","message":"Mail is turned off.","action":"disable","at":{now}}}"#),
    )
    .unwrap();
    // What `artcraft-cloud mail disconnect` does on the host's behalf.
    crate::mail_disconnect(&env.state).unwrap();
    let (_, _, body) = env.call(req("GET", "/api/mail/setup")).await;
    let s = status(&body);
    assert_eq!(
        (s.connected, s.enabled, s.state.as_str(), s.action.as_str()),
        (false, false, "done", "disable")
    );
    assert_eq!(stored(), Some("0".into()));

    // Turning it on again works.
    let (code, _, body) = env.call(req("POST", "/api/mail/setup")).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(status(&body).action, "enable");
    assert_eq!(stored(), Some("1".into()));
    std::fs::remove_file(data.join("mail/request.json")).unwrap();

    // Disconnect on the Mail page stores the choice off too, and connecting again stores on.
    connect();
    let (code, _, _) = env.call(req("DELETE", "/api/mail/config")).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(stored(), Some("0".into()));
    assert!(env.state.db.mail_config().unwrap().is_none());
    let (code, _, _) = env
        .call(
            Request::builder()
                .method("PUT")
                .uri("/api/mail/config")
                .body(Body::from(
                    r#"{"base_url":"http://stalwart:8080","auth":"bearer","secret":"k"}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(stored(), Some("1".into()));
}

#[tokio::test]
async fn turn_off_mail_without_a_host_helper_disconnects_here_and_the_log_is_capped() {
    use artcraft_cloud_types::MailSetupStatus;
    let env = Env::boot_with(|config| {
        config.public_url = Some("https://cloud.example.eu".into());
        config.mail_enabled_env = true;
    })
    .await;
    let data = env.state.config.data_dir.clone();
    env.state
        .db
        .set_mail_config(&crate::db::MailConfigRow {
            base_url: "http://stalwart:8080".into(),
            auth: "bearer".into(),
            username: String::new(),
            secret: None,
            public_host: String::new(),
        })
        .unwrap();
    let del = || {
        Request::builder()
            .method("DELETE")
            .uri("/api/mail/setup")
            .body(Body::from("{}"))
            .unwrap()
    };
    let (code, _, body) = env.call(del()).await;
    assert_eq!(code, StatusCode::OK);
    let s: MailSetupStatus = json(&body);
    assert_eq!(
        (s.helper.as_str(), s.connected, s.enabled),
        ("manual", false, false)
    );
    assert!(!data.join("mail/request.json").exists());
    // The environment still says ARTCRAFT_MAIL=1, but the stored choice stays off.
    let (_, _, body) = env
        .call(
            Request::builder()
                .uri("/api/mail/setup")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(!json::<MailSetupStatus>(&body).enabled);

    // A long log excerpt is cut to its last 64 KiB.
    std::fs::create_dir_all(data.join("mail")).unwrap();
    let mut long = "x".repeat(100 * 1024);
    long.push_str("\nlast line\n");
    std::fs::write(data.join("mail/setup.log"), &long).unwrap();
    let log = crate::mail_setup::log_details(&data);
    assert!(log.len() <= 64 * 1024 && log.ends_with("last line\n"));
}
