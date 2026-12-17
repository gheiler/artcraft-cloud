//! A small WebDAV client for artcraftCloud's `/dav/` (HTTP Basic with an app password).
//!
//! Paths are relative to the `/dav/` root, use `/` between names and have no leading or
//! trailing slash (`""` is the root, `Photos/2026/a.jpg` a file).

use std::path::Path;
use std::time::Duration;

use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use reqwest::{Method, StatusCode};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

/// Characters escaped in one path segment.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

#[derive(Debug, thiserror::Error)]
pub enum DavError {
    /// The server could not be reached (no network, server stopped, DNS, timeout).
    #[error("offline: {0}")]
    Offline(String),
    #[error("the username or app password was not accepted")]
    Unauthorized,
    #[error("not found")]
    NotFound,
    /// `If-Match` did not match: the file changed on the server since it was last synced.
    #[error("changed on the server")]
    PreconditionFailed,
    /// The parent folder does not exist (PUT, MKCOL).
    #[error("parent folder missing")]
    Conflict,
    #[error("server answered {0}: {1}")]
    Status(u16, String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("unreadable WebDAV answer: {0}")]
    Parse(String),
}

impl DavError {
    pub fn is_offline(&self) -> bool {
        matches!(self, DavError::Offline(_))
    }
}

impl From<reqwest::Error> for DavError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_connect() || err.is_timeout() || err.is_request() || err.is_body() {
            DavError::Offline(short_error(&err))
        } else {
            DavError::Status(0, short_error(&err))
        }
    }
}

fn short_error(err: &dyn std::error::Error) -> String {
    // reqwest puts the URL first and the reason in the sources; keep the deepest reason.
    let mut msg = err.to_string();
    let mut source = err.source();
    while let Some(s) = source {
        msg = s.to_string();
        source = s.source();
    }
    msg
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: String,
    pub is_dir: bool,
    /// As the server sends it, quotes included; empty for folders without one.
    pub etag: String,
    pub size: u64,
    /// Unix seconds.
    pub modified: Option<i64>,
}

#[derive(Clone)]
pub struct DavClient {
    http: reqwest::Client,
    base: Url,
    user: String,
    password: String,
}

impl std::fmt::Debug for DavClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DavClient")
            .field("base", &self.base.as_str())
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// `cloud.example.com`, `https://cloud.example.com/`, `https://cloud.example.com/dav` and
/// `davs://cloud.example.com/dav/` all become `https://cloud.example.com/dav/`. A server under a
/// path (`https://example.com/cloud`) keeps it. Plain `http://` stays (a local server).
pub fn dav_base_url(input: &str) -> Result<Url, String> {
    let mut text = input.trim().to_string();
    if text.is_empty() {
        return Err("enter the server's address".into());
    }
    if let Some(rest) = text.strip_prefix("davs://") {
        text = format!("https://{rest}");
    } else if let Some(rest) = text.strip_prefix("dav://") {
        text = format!("http://{rest}");
    } else if !text.contains("://") {
        let local = text.starts_with("localhost") || text.starts_with("127.");
        text = format!("{}://{text}", if local { "http" } else { "https" });
    }
    let mut url = Url::parse(&text).map_err(|e| format!("not a web address: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("the address must start with https:// (or http:// on your own network)".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("the address has no host".into());
    }
    url.set_query(None);
    url.set_fragment(None);
    let mut path = url.path().trim_end_matches('/').to_string();
    if !path.ends_with("/dav") {
        path.push_str("/dav");
    }
    path.push('/');
    url.set_path(&path);
    Ok(url)
}

/// The web UI's address for a `/dav/` base (`https://cloud.example.com/`).
pub fn web_url(base: &Url) -> String {
    let mut url = base.clone();
    let path = url
        .path()
        .trim_end_matches('/')
        .trim_end_matches("/dav")
        .to_string();
    url.set_path(&format!("{path}/"));
    url.to_string()
}

pub fn join(parent: &str, name: &str) -> String {
    match (parent.is_empty(), name.is_empty()) {
        (true, _) => name.to_string(),
        (_, true) => parent.to_string(),
        _ => format!("{parent}/{name}"),
    }
}

pub fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

impl DavClient {
    pub fn new(server: &str, user: &str, password: &str) -> Result<Self, String> {
        let base = dav_base_url(server)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .user_agent(concat!("artcraftCloud-Desktop/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            base,
            user: user.trim().to_string(),
            password: password.to_string(),
        })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    pub fn url_for(&self, path: &str, dir: bool) -> Url {
        let mut encoded: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
            .collect();
        if dir && !encoded.is_empty() {
            encoded.push(String::new());
        }
        let mut url = self.base.clone();
        url.set_path(&format!("{}{}", self.base.path(), encoded.join("/")));
        url
    }

    fn request(&self, method: Method, path: &str, dir: bool) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.url_for(path, dir))
            .basic_auth(&self.user, Some(&self.password))
    }

    fn check(status: StatusCode, body: &str) -> Result<(), DavError> {
        match status.as_u16() {
            200..=299 => Ok(()),
            401 | 403 => Err(DavError::Unauthorized),
            404 => Err(DavError::NotFound),
            409 => Err(DavError::Conflict),
            412 => Err(DavError::PreconditionFailed),
            502..=504 => Err(DavError::Offline(format!("server answered {status}"))),
            code => Err(DavError::Status(
                code,
                body.chars().take(200).collect::<String>(),
            )),
        }
    }

    /// Sign-in check: the root answers PROPFIND with these credentials.
    pub async fn probe(&self) -> Result<(), DavError> {
        self.stat("").await.map(|_| ())
    }

    pub async fn stat(&self, path: &str) -> Result<RemoteEntry, DavError> {
        let entries = self.propfind(path, "0").await?;
        entries
            .into_iter()
            .find(|e| e.path == path)
            .ok_or_else(|| DavError::Parse("no entry for the requested path".into()))
    }

    /// The folder's direct children (not the folder itself).
    pub async fn list(&self, path: &str) -> Result<Vec<RemoteEntry>, DavError> {
        Ok(self
            .propfind(path, "1")
            .await?
            .into_iter()
            .filter(|e| e.path != path)
            .collect())
    }

    /// Everything below `path`, folders before their contents.
    pub async fn list_tree(&self, path: &str) -> Result<Vec<RemoteEntry>, DavError> {
        let mut out = Vec::new();
        let mut queue = std::collections::VecDeque::from([path.to_string()]);
        while let Some(dir) = queue.pop_front() {
            for entry in self.list(&dir).await? {
                if entry.is_dir {
                    queue.push_back(entry.path.clone());
                }
                out.push(entry);
            }
        }
        Ok(out)
    }

    async fn propfind(&self, path: &str, depth: &str) -> Result<Vec<RemoteEntry>, DavError> {
        let body = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getetag/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;
        let resp = self
            .request(Method::from_bytes(b"PROPFIND").expect("method"), path, true)
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        Self::check(status, &text)?;
        parse_multistatus(&text, self.base.path())
    }

    /// Download into `dest` (created or truncated); returns the sha256 of what was written.
    pub async fn download(&self, path: &str, dest: &Path) -> Result<String, DavError> {
        let mut resp = self.request(Method::GET, path, false).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            Self::check(status, &text)?;
            return Err(DavError::Status(status.as_u16(), text));
        }
        let mut file = tokio::fs::File::create(dest).await?;
        let mut hash = Sha256::new();
        while let Some(chunk) = resp.chunk().await? {
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        Ok(hex::encode(hash.finalize()))
    }

    /// Upload `src`. `if_match`: only replace the server's file while it still has this etag.
    /// Returns the new etag when the server sends one.
    pub async fn upload(
        &self,
        path: &str,
        src: &Path,
        if_match: Option<&str>,
    ) -> Result<Option<String>, DavError> {
        let file = tokio::fs::File::open(src).await?;
        let len = file.metadata().await?.len();
        let mut req = self
            .request(Method::PUT, path, false)
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(reqwest::Body::from(file));
        if let Some(etag) = if_match.filter(|e| !e.is_empty()) {
            req = req.header(reqwest::header::IF_MATCH, etag);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = resp.text().await.unwrap_or_default();
        Self::check(status, &text)?;
        Ok(etag)
    }

    /// Delete a file or a folder with everything in it. artcraftCloud moves it to the trash.
    /// Already gone counts as done.
    pub async fn delete(&self, path: &str, dir: bool) -> Result<(), DavError> {
        let resp = self.request(Method::DELETE, path, dir).send().await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match Self::check(status, &text) {
            Err(DavError::NotFound) => Ok(()),
            other => other,
        }
    }

    /// Create a folder; an existing folder counts as done.
    pub async fn mkcol(&self, path: &str) -> Result<(), DavError> {
        let resp = self
            .request(Method::from_bytes(b"MKCOL").expect("method"), path, true)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::METHOD_NOT_ALLOWED {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Self::check(status, &text)
    }

    /// Create a folder and every missing folder above it.
    pub async fn mkcol_all(&self, path: &str) -> Result<(), DavError> {
        let mut current = String::new();
        for part in path.split('/').filter(|s| !s.is_empty()) {
            current = join(&current, part);
            self.mkcol(&current).await?;
        }
        Ok(())
    }
}

/// Parse a 207 Multi-Status answer into entries, with hrefs made relative to `base_path`
/// (the `/dav/` root's URL path). Element names match without their namespace prefix.
pub fn parse_multistatus(xml: &str, base_path: &str) -> Result<Vec<RemoteEntry>, DavError> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut href = String::new();
    let mut etag = String::new();
    let mut size = 0u64;
    let mut modified = None;
    let mut is_dir = false;
    let mut ok = true;
    let mut status_ok_seen = false;
    let base = base_path.trim_end_matches('/');
    loop {
        let event = reader
            .read_event()
            .map_err(|e| DavError::Parse(e.to_string()))?;
        match event {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if name == "response" {
                    href.clear();
                    etag.clear();
                    size = 0;
                    modified = None;
                    is_dir = false;
                    ok = true;
                    status_ok_seen = false;
                }
                if name == "collection" {
                    is_dir = true;
                }
                stack.push(name);
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if name == "collection" {
                    is_dir = true;
                }
            }
            Event::Text(t) => {
                let text = t
                    .unescape()
                    .map_err(|e| DavError::Parse(e.to_string()))?
                    .trim()
                    .to_string();
                match stack.last().map(String::as_str) {
                    Some("href") => href.push_str(&text),
                    Some("getetag") => etag.push_str(&text),
                    Some("getcontentlength") => size = text.parse().unwrap_or(0),
                    Some("getlastmodified") => {
                        modified = httpdate::parse_http_date(&text).ok().map(|t| {
                            t.duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs() as i64)
                                .unwrap_or(0)
                        })
                    }
                    Some("status") => {
                        // A propstat whose status is not 2xx carries properties the server lacks.
                        let good = text
                            .split_whitespace()
                            .nth(1)
                            .is_some_and(|c| c.starts_with('2'));
                        if good {
                            status_ok_seen = true;
                        } else if stack.iter().rev().nth(1).map(String::as_str) == Some("response")
                        {
                            ok = false;
                        }
                    }
                    _ => {}
                }
            }
            Event::End(_) => {
                if let Some(name) = stack.pop() {
                    if name == "response" && ok {
                        let _ = status_ok_seen;
                        let raw = href_path(&href);
                        let decoded = percent_decode_str(&raw).decode_utf8_lossy().to_string();
                        let rel = decoded
                            .strip_prefix(base)
                            .unwrap_or(&decoded)
                            .trim_matches('/')
                            .to_string();
                        out.push(RemoteEntry {
                            path: rel,
                            is_dir,
                            etag: etag.clone(),
                            size: if is_dir { 0 } else { size },
                            modified,
                        });
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// The path of an href that may be absolute (`https://host/dav/a`) or a path (`/dav/a`).
fn href_path(href: &str) -> String {
    if href.contains("://") {
        Url::parse(href)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| href.to_string())
    } else {
        href.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls() {
        for input in [
            "cloud.example.com",
            "https://cloud.example.com",
            "https://cloud.example.com/",
            "https://cloud.example.com/dav",
            "https://cloud.example.com/dav/",
            "davs://cloud.example.com/dav/",
            " https://cloud.example.com/?x=1 ",
        ] {
            assert_eq!(
                dav_base_url(input).unwrap().as_str(),
                "https://cloud.example.com/dav/",
                "{input}"
            );
        }
        assert_eq!(
            dav_base_url("localhost:8080").unwrap().as_str(),
            "http://localhost:8080/dav/"
        );
        assert_eq!(
            dav_base_url("https://example.com/cloud").unwrap().as_str(),
            "https://example.com/cloud/dav/"
        );
        assert!(dav_base_url("").is_err());
        assert!(dav_base_url("ftp://x").is_err());
        let base = dav_base_url("https://example.com/cloud").unwrap();
        assert_eq!(web_url(&base), "https://example.com/cloud/");
    }

    #[test]
    fn urls_escape_each_segment() {
        let c = DavClient::new("http://127.0.0.1:1", "a", "b").unwrap();
        assert_eq!(
            c.url_for("My Files/a#b?.txt", false).as_str(),
            "http://127.0.0.1:1/dav/My%20Files/a%23b%3F.txt"
        );
        assert_eq!(c.url_for("", true).as_str(), "http://127.0.0.1:1/dav/");
        assert_eq!(c.url_for("x", true).as_str(), "http://127.0.0.1:1/dav/x/");
        assert!(!format!("{c:?}").contains("password"));
    }

    #[test]
    fn parses_multistatus() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
 <d:response><d:href>/dav/Photos/</d:href><d:propstat><d:prop>
   <d:resourcetype><d:collection/></d:resourcetype><d:getetag>"d1"</d:getetag>
   <d:getlastmodified>Thu, 17 Dec 2026 04:00:00 GMT</d:getlastmodified>
 </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <D:response xmlns:D="DAV:"><D:href>https://h/dav/Photos/caf%C3%A9%20%26%20bar.jpg</D:href><D:propstat><D:prop>
   <D:resourcetype/><D:getetag>"e&amp;2"</D:getetag><D:getcontentlength>42</D:getcontentlength>
 </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>
</d:multistatus>"#;
        let entries = parse_multistatus(xml, "/dav/").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "Photos");
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].modified, Some(1_797_480_000));
        assert_eq!(entries[1].path, "Photos/café & bar.jpg");
        assert!(!entries[1].is_dir);
        assert_eq!(entries[1].etag, "\"e&2\"");
        assert_eq!(entries[1].size, 42);
    }

    #[test]
    fn path_helpers() {
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("a", "b"), "a/b");
        assert_eq!(parent_of("a/b/c"), "a/b");
        assert_eq!(parent_of("a"), "");
    }
}
