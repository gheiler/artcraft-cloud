//! Shared by the integration tests: a real artcraftCloud server in this process.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use artcraft_cloud_desktop_core::dav::DavClient;
use artcraft_cloud_desktop_core::local::{
    generate_admin_password, LocalServer, LocalServerOptions,
};

pub struct TestServer {
    pub server: LocalServer,
    pub data: PathBuf,
    pub admin_password: String,
}

pub async fn start_server(data: &Path, admin_password: &str) -> LocalServer {
    LocalServer::start(LocalServerOptions {
        data_dir: data.to_path_buf(),
        port: 0,
        allow_lan: false,
        shell_dir: data.join("no-shell"),
        admin_user: "admin".into(),
        admin_password: admin_password.into(),
        public_url: None,
        mail_url: None,
        skip_app_sync: true,
    })
    .await
    .expect("server starts")
}

pub async fn new_server(data: &Path) -> TestServer {
    let admin_password = generate_admin_password();
    let server = start_server(data, &admin_password).await;
    TestServer {
        server,
        data: data.to_path_buf(),
        admin_password,
    }
}

/// Sign in as the admin with the password and create a WebDAV app password, like the Connect page.
pub async fn create_app_password(base: &str, password: &str) -> String {
    let http = reqwest::Client::new();
    let login = http
        .post(format!("{base}api/session"))
        .header("X-Requested-With", "artcraft")
        .json(&serde_json::json!({"username": "admin", "password": password}))
        .send()
        .await
        .unwrap();
    assert!(login.status().is_success(), "login: {}", login.status());
    let cookies: Vec<String> = login
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").to_string())
        .collect();
    let created = http
        .post(format!("{base}api/webdav/passwords"))
        .header("X-Requested-With", "artcraft")
        .header(reqwest::header::COOKIE, cookies.join("; "))
        .json(&serde_json::json!({"name": "Desktop test"}))
        .send()
        .await
        .unwrap();
    assert!(
        created.status().is_success(),
        "app password: {}",
        created.status()
    );
    let created: artcraft_cloud_types::WebDavPassword = created.json().await.unwrap();
    created.password.expect("shown once")
}

/// "Another device": writes straight to the server.
pub struct Remote(pub DavClient);

impl Remote {
    pub async fn put(&self, path: &str, contents: &str) {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), contents).unwrap();
        if let Some((parent, _)) = path.rsplit_once('/') {
            self.0.mkcol_all(parent).await.unwrap();
        }
        self.0.upload(path, tmp.path(), None).await.unwrap();
    }

    pub async fn get(&self, path: &str) -> Option<String> {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        match self.0.download(path, tmp.path()).await {
            Ok(_) => Some(std::fs::read_to_string(tmp.path()).unwrap()),
            Err(artcraft_cloud_desktop_core::dav::DavError::NotFound) => None,
            Err(e) => panic!("get {path}: {e}"),
        }
    }

    pub async fn exists(&self, path: &str) -> bool {
        self.0.stat(path).await.is_ok()
    }

    pub async fn files(&self, path: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .0
            .list_tree(path)
            .await
            .unwrap()
            .into_iter()
            .map(|e| {
                if e.is_dir {
                    format!("{}/", e.path)
                } else {
                    e.path
                }
            })
            .collect();
        v.sort();
        v
    }
}

pub fn write(root: &Path, rel: &str, contents: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

pub fn read(root: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(root.join(rel)).ok()
}

/// Every file and folder under `root`, folders with a trailing slash.
pub fn tree(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        for item in std::fs::read_dir(dir).unwrap().flatten() {
            let name = item.file_name().into_string().unwrap();
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if item.path().is_dir() {
                out.push(format!("{child}/"));
                walk(&item.path(), &child, out);
            } else {
                out.push(child);
            }
        }
    }
    let mut out = Vec::new();
    if root.exists() {
        walk(root, "", &mut out);
    }
    out.sort();
    out
}

/// Files in the server's trash folder (anything moved there by a WebDAV DELETE).
pub fn trash_count(data: &Path) -> usize {
    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|items| {
                items
                    .flatten()
                    .map(|i| {
                        if i.path().is_dir() {
                            1 + count(&i.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
            .unwrap_or(0)
    }
    count(&data.join("trash"))
}
