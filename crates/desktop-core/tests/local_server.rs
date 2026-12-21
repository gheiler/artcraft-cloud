//! The local server mode (#26): start on a free port, answer health checks and sign-in, stop
//! cleanly, start again on the same data.

mod common;

use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_server_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("server");
    let srv = new_server(&data).await;
    let url = srv.server.url();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(
        srv.server.addr().ip().is_loopback(),
        "local only unless the network is allowed"
    );
    assert!(srv.server.lan_url().is_none());
    let http = reqwest::Client::new();
    for path in ["healthz", "readyz"] {
        let r = http.get(format!("{url}{path}")).send().await.unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
    }
    let login = http
        .post(format!("{url}api/session"))
        .header("X-Requested-With", "artcraft")
        .json(&serde_json::json!({"username": "admin", "password": srv.admin_password}))
        .send()
        .await
        .unwrap();
    assert!(
        login.status().is_success(),
        "the admin can sign in: {}",
        login.status()
    );
    let bad = http
        .post(format!("{url}api/session"))
        .header("X-Requested-With", "artcraft")
        .json(&serde_json::json!({"username": "admin", "password": "not-the-password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);
    assert!(
        data.join("db.sqlite").exists(),
        "{:?}",
        std::fs::read_dir(&data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>()
    );

    let port = srv.server.port();
    srv.server.stop().await.expect("clean stop");
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens after Stop"
    );

    // Same data again: the admin from the first start is still there, the new password is ignored.
    let again = start_server(&data, "another-password-1234").await;
    let login = http
        .post(format!("{}api/session", again.url()))
        .header("X-Requested-With", "artcraft")
        .json(&serde_json::json!({"username": "admin", "password": srv.admin_password}))
        .send()
        .await
        .unwrap();
    assert!(login.status().is_success());
    again.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_taken_port_falls_back_to_a_free_one() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let tmp = tempfile::tempdir().unwrap();
    let server = artcraft_cloud_desktop_core::local::LocalServer::start(
        artcraft_cloud_desktop_core::local::LocalServerOptions {
            data_dir: tmp.path().join("server"),
            port,
            allow_lan: false,
            shell_dir: tmp.path().join("shell"),
            admin_user: "admin".into(),
            admin_password: artcraft_cloud_desktop_core::local::generate_admin_password(),
            public_url: None,
            mail_url: None,
            skip_app_sync: true,
        },
    )
    .await
    .unwrap();
    assert_ne!(server.port(), port);
    server.stop().await.unwrap();
}
