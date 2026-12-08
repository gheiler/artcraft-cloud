use std::path::Path;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};

use crate::davlock::{self, DavLock, DavLocks, LockError};
use crate::db::Account;
use crate::error::{ApiError, Error};
use crate::password::verify_password;
use crate::paths::{quote_etag, random_id, sha256_hex, RelPath};
use crate::state::AppState;
use crate::static_files::content_type;
use artcraft_cloud_types::FileEntry;

const PATH_ESCAPE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'?')
    .add(b'<')
    .add(b'>');
const ALLOW: &str =
    "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK";

pub async fn dav(State(state): State<AppState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    // Clients often probe with an unauthenticated OPTIONS; answer so they see we speak WebDAV.
    if parts.method == Method::OPTIONS {
        return options();
    }
    let user = match basic_user(&state, &parts.headers) {
        Ok(user) => user,
        Err(response) => return *response,
    };
    if let Err(err) = state.store.ensure_home(user.id) {
        return ApiError::from(err).into_response();
    }
    let rel = match dav_rel(parts.uri.path()) {
        Ok(rel) => rel,
        Err(err) => return ApiError::from(err).into_response(),
    };
    let method = parts.method.clone();
    let result = if method.as_str() == "PROPFIND" {
        propfind(&state, user.id, &rel, &parts.headers)
    } else if method.as_str() == "PROPPATCH" {
        proppatch(&rel)
    } else if method == Method::GET || method == Method::HEAD {
        get_file(&state, user.id, &rel, method == Method::HEAD).await
    } else if method == Method::PUT {
        if let Err(response) = require_write(&state.dav_locks, user.id, &rel, &parts.headers) {
            return response;
        }
        put_file(&state, user.id, &rel, &parts.headers, body).await
    } else if method == Method::DELETE {
        if let Err(response) = require_write(&state.dav_locks, user.id, &rel, &parts.headers) {
            return response;
        }
        delete_path(&state, user.id, &rel)
    } else if method.as_str() == "MKCOL" {
        if let Err(response) = require_write(&state.dav_locks, user.id, &rel, &parts.headers) {
            return response;
        }
        mkcol(&state, user.id, &rel)
    } else if method.as_str() == "MOVE" || method.as_str() == "COPY" {
        transfer(
            &state,
            user.id,
            &rel,
            &parts.headers,
            method.as_str() == "COPY",
        )
    } else if method.as_str() == "LOCK" {
        lock_path(&state, user.id, &rel, &parts.headers, body).await
    } else if method.as_str() == "UNLOCK" {
        unlock_path(&state, user.id, &parts.headers)
    } else {
        Err(Error::Invalid("method not allowed".into()))
    };
    match result {
        Ok(response) => with_dav_headers(response),
        Err(Error::NotFound) if method.as_str() == "MKCOL" => StatusCode::CONFLICT.into_response(),
        Err(Error::Exists) if method.as_str() == "MKCOL" => method_not_allowed(),
        Err(err) => ApiError::from(err).into_response(),
    }
}

fn basic_user(state: &AppState, headers: &HeaderMap) -> Result<Account, Box<Response>> {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return Err(unauthorized());
    };
    let Some(encoded) = value.strip_prefix("Basic ") else {
        return Err(unauthorized());
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return Err(unauthorized());
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(unauthorized());
    };
    let Some((username, password)) = text.split_once(':') else {
        return Err(unauthorized());
    };
    let username = username.trim().to_lowercase();
    if password.len() > 1024 {
        return Err(unauthorized());
    }
    let cache_key = sha256_hex(format!("{username}\0{password}").as_bytes());
    if let Some(id) = state.basic_cache.get(&cache_key) {
        if let Ok(Some(account)) = state.db.user_by_id(id) {
            if !account.disabled {
                return Ok(account);
            }
        }
    }
    // Failed sign-ins only: a live client (Finder, rclone, cadaver) sends many requests
    // a minute, and a cached success must not count against the limit.
    if !state.throttle.allow(&format!("dav:{username}"), 20, 600) {
        return Err(Box::new(StatusCode::TOO_MANY_REQUESTS.into_response()));
    }
    let stored = state.db.user_by_username(&username).ok().flatten();
    let hash = stored
        .as_ref()
        .map(|a| a.password_hash.as_str())
        .unwrap_or(state.dummy_hash.as_str());
    let matches_account = verify_password(password, hash);
    let Some(account) = stored else {
        return Err(unauthorized());
    };
    if account.disabled {
        return Err(unauthorized());
    }
    if matches_account {
        state.basic_cache.insert(cache_key, account.id, 60);
        return Ok(account);
    }
    // App passwords: hashed at rest, shown only when created. They keep working after the
    // account password changes.
    let tokens = state
        .db
        .list_webdav_passwords(account.id)
        .unwrap_or_default();
    if let Some(row) = tokens
        .into_iter()
        .find(|row| verify_password(password, &row.password_hash))
    {
        let _ = state.db.touch_webdav_password(row.id);
        state.basic_cache.insert(cache_key, account.id, 60);
        return Ok(account);
    }
    Err(unauthorized())
}

fn unauthorized() -> Box<Response> {
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"artcraftCloud\""),
    );
    add_dav_headers(response.headers_mut());
    Box::new(response)
}

fn options() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    add_dav_headers(response.headers_mut());
    response
}

fn method_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    add_dav_headers(response.headers_mut());
    response
}

fn with_dav_headers(mut response: Response) -> Response {
    add_dav_headers(response.headers_mut());
    response
}

fn add_dav_headers(headers: &mut HeaderMap) {
    headers.insert("DAV", HeaderValue::from_static("1,2"));
    headers.insert("MS-Author-Via", HeaderValue::from_static("DAV"));
    headers.insert(header::ALLOW, HeaderValue::from_static(ALLOW));
}

fn dav_rel(path: &str) -> Result<RelPath, Error> {
    let decoded = percent_decode_str(path).decode_utf8_lossy();
    // strip_prefix, not trim_start_matches: "/dav/dav-notes.txt" must keep its own "dav".
    let rest = decoded
        .strip_prefix("/dav")
        .unwrap_or(&decoded)
        .trim_start_matches('/');
    RelPath::parse(rest)
}

fn propfind(
    state: &AppState,
    owner: i64,
    rel: &RelPath,
    headers: &HeaderMap,
) -> Result<Response, Error> {
    let depth = match headers
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("infinity")
    {
        "0" => 0,
        "1" => 1,
        _ => 8,
    };
    let mut items = Vec::new();
    collect(state, owner, rel, depth, &mut items)?;
    let mut xml = String::from(r#"<?xml version="1.0" encoding="utf-8"?>"#);
    xml.push_str(r#"<d:multistatus xmlns:d="DAV:">"#);
    for (href, entry) in items {
        xml.push_str("<d:response><d:href>");
        xml.push_str(&xml_escape(&href));
        xml.push_str("</d:href><d:propstat><d:prop>");
        let name = if entry.name.is_empty() {
            "/"
        } else {
            &entry.name
        };
        xml.push_str("<d:displayname>");
        xml.push_str(&xml_escape(name));
        xml.push_str("</d:displayname>");
        if !entry.is_dir {
            xml.push_str(&format!(
                "<d:getcontentlength>{}</d:getcontentlength>",
                entry.size
            ));
            xml.push_str("<d:getcontenttype>");
            xml.push_str(&xml_escape(content_type(Path::new(&entry.name))));
            xml.push_str("</d:getcontenttype>");
        }
        if !entry.etag.is_empty() {
            xml.push_str(&format!(
                "<d:getetag>{}</d:getetag>",
                xml_escape(&quote_etag(&entry.etag))
            ));
        }
        xml.push_str("<d:resourcetype>");
        if entry.is_dir {
            xml.push_str("<d:collection/>");
        }
        xml.push_str("</d:resourcetype>");
        let modified = httpdate::fmt_http_date(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(entry.modified.max(0) as u64),
        );
        xml.push_str(&format!(
            "<d:getlastmodified>{}</d:getlastmodified>",
            xml_escape(&modified)
        ));
        let created = chrono_like(entry.modified.max(0) as u64);
        xml.push_str(&format!(
            "<d:creationdate>{}</d:creationdate>",
            xml_escape(&created)
        ));
        xml.push_str(concat!(
            "<d:supportedlock><d:lockentry><d:lockscope><d:exclusive/></d:lockscope>",
            "<d:locktype><d:write/></d:locktype></d:lockentry>",
            "<d:lockentry><d:lockscope><d:shared/></d:lockscope>",
            "<d:locktype><d:write/></d:locktype></d:lockentry></d:supportedlock>",
        ));
        let child_rel = RelPath::parse(&entry.path).unwrap_or_else(|_| rel.clone());
        xml.push_str(&lockdiscovery_xml(
            &state.dav_locks.discovery(owner, &child_rel),
        ));
        xml.push_str("</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>");
    }
    xml.push_str("</d:multistatus>");
    xml_response(StatusCode::MULTI_STATUS, xml)
}

fn collect(
    state: &AppState,
    owner: i64,
    rel: &RelPath,
    depth: u32,
    out: &mut Vec<(String, FileEntry)>,
) -> Result<(), Error> {
    if out.len() > 10_000 {
        return Err(Error::TooLarge);
    }
    let storage = state.store.local_storage();
    let entry = state.store.stat(owner, &storage, rel)?;
    out.push((href(rel, entry.is_dir), entry.clone()));
    if depth > 0 && entry.is_dir {
        for child in state.store.list(owner, &storage, rel)? {
            let child_rel = RelPath::parse(&child.path)?;
            if depth == 1 {
                out.push((href(&child_rel, child.is_dir), child));
            } else {
                collect(state, owner, &child_rel, depth - 1, out)?;
            }
        }
    }
    Ok(())
}

fn href(rel: &RelPath, is_dir: bool) -> String {
    let mut out = String::from("/dav/");
    if !rel.is_root() {
        for (index, part) in rel.as_str().split('/').enumerate() {
            if index > 0 {
                out.push('/');
            }
            out.push_str(&utf8_percent_encode(part, PATH_ESCAPE).to_string());
        }
    }
    if is_dir && !out.ends_with('/') {
        out.push('/');
    }
    out
}

async fn get_file(
    state: &AppState,
    owner: i64,
    rel: &RelPath,
    head: bool,
) -> Result<Response, Error> {
    let storage = state.store.local_storage();
    let entry = state.store.stat(owner, &storage, rel)?;
    if entry.is_dir {
        return Ok(method_not_allowed());
    }
    let (path, entry) = state.store.open_path(owner, &storage, rel)?;
    let mut response = if head {
        Response::new(Body::empty())
    } else {
        let file = tokio::fs::File::open(&path).await?;
        Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(Path::new(&entry.name))),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&entry.size.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    if let Ok(etag) = HeaderValue::from_str(&quote_etag(&entry.etag)) {
        headers.insert(header::ETAG, etag);
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    Ok(response)
}

async fn put_file(
    state: &AppState,
    owner: i64,
    rel: &RelPath,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, Error> {
    let tmp = state.store.tmp_root.join(format!("dav-{}", random_id()));
    if let Err(err) = write_body(&tmp, body, state.config.max_upload_bytes).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err);
    }
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // WebDAV PUT overwrites unless If-Match says otherwise. `*` matches any current etag.
    let guard = if_match.or_else(|| Some("*".to_string()));
    let storage = state.store.local_storage();
    let existed = state.store.stat(owner, &storage, rel).is_ok();
    let store = state.store.clone();
    let rel = rel.clone();
    let tmp_for_task = tmp.clone();
    let entry = match tokio::task::spawn_blocking(move || {
        store.write_file(owner, &storage, &rel, &tmp_for_task, guard.as_deref())
    })
    .await
    {
        Ok(result) => result,
        Err(_) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(Error::Invalid("worker failed".into()));
        }
    };
    let _ = tokio::fs::remove_file(&tmp).await;
    let entry = entry?;
    let status = if existed {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    let mut response = status.into_response();
    if let Ok(etag) = HeaderValue::from_str(&quote_etag(&entry.etag)) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    Ok(response)
}

pub(crate) async fn write_body(path: &Path, body: Body, max: u64) -> Result<(), Error> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut stream = body.into_data_stream();
    let mut total = 0u64;
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            if err.to_string().to_lowercase().contains("length") {
                Error::TooLarge
            } else {
                Error::Invalid(err.to_string())
            }
        })?;
        total = total.saturating_add(chunk.len() as u64);
        if total > max {
            return Err(Error::TooLarge);
        }
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
    }
    file.sync_all().await?;
    Ok(())
}

fn delete_path(state: &AppState, owner: i64, rel: &RelPath) -> Result<Response, Error> {
    state
        .store
        .trash(owner, &state.store.local_storage(), rel)?;
    state.dav_locks.drop_path_and_children(owner, rel);
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn mkcol(state: &AppState, owner: i64, rel: &RelPath) -> Result<Response, Error> {
    state
        .store
        .mkdir(owner, &state.store.local_storage(), rel)?;
    Ok(StatusCode::CREATED.into_response())
}

fn transfer(
    state: &AppState,
    owner: i64,
    from: &RelPath,
    headers: &HeaderMap,
    copy: bool,
) -> Result<Response, Error> {
    if let Err(response) = require_write(&state.dav_locks, owner, from, headers) {
        return Ok(response);
    }
    let dest_header = headers
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| Error::Invalid("missing Destination".into()))?;
    let path = if let Ok(url) = url::Url::parse(dest_header) {
        url.path().to_string()
    } else if dest_header.starts_with('/') {
        dest_header.to_string()
    } else {
        return Err(Error::Invalid("bad Destination".into()));
    };
    let dest = dav_rel(&path)?;
    if dest.as_str() == from.as_str() {
        return Err(Error::Forbidden("forbidden".into()));
    }
    if let Err(response) = require_write(&state.dav_locks, owner, &dest, headers) {
        return Ok(response);
    }
    let overwrite = headers
        .get("overwrite")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("T");
    let storage = state.store.local_storage();
    if overwrite.eq_ignore_ascii_case("F") && state.store.stat(owner, &storage, &dest).is_ok() {
        return Err(Error::Conflict {
            etag: String::new(),
        });
    }
    if state.store.stat(owner, &storage, &dest).is_ok() {
        state.store.trash(owner, &storage, &dest)?;
    }
    let name = dest.name().ok_or(Error::BadPath)?.to_string();
    let parent = dest.parent();
    if copy {
        state
            .store
            .copy(owner, &storage, from, &parent, Some(&name))?;
    } else {
        state
            .store
            .move_into(owner, &storage, from, &parent, Some(&name))?;
        state.dav_locks.drop_path_and_children(owner, from);
    }
    Ok(StatusCode::CREATED.into_response())
}

fn proppatch(rel: &RelPath) -> Result<Response, Error> {
    // Dead properties are not stored. Clients (Windows, Office) still expect a 207, not 403.
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>{}</d:href><d:propstat><d:prop/><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
        xml_escape(&href(rel, false))
    );
    xml_response(StatusCode::MULTI_STATUS, xml)
}

async fn lock_path(
    state: &AppState,
    owner: i64,
    rel: &RelPath,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, Error> {
    let timeout = davlock::parse_timeout(headers.get("timeout").and_then(|v| v.to_str().ok()));
    let tokens = request_tokens(headers);
    let bytes = body_bytes(body).await?;
    let xml = String::from_utf8_lossy(&bytes);
    let refresh = xml.trim().is_empty();
    let lock = if refresh {
        let token = tokens
            .first()
            .ok_or_else(|| Error::Invalid("missing lock token".into()))?;
        match state.dav_locks.refresh(owner, token, timeout) {
            Ok(lock) => lock,
            Err(LockError::NotFound) => return Ok(StatusCode::PRECONDITION_FAILED.into_response()),
            Err(LockError::Conflict) => return Ok(StatusCode::FORBIDDEN.into_response()),
            Err(LockError::Busy) => return Err(Error::Locked),
        }
    } else {
        let exclusive = !xml.to_ascii_lowercase().contains("<shared");
        let depth_infinity = headers
            .get("depth")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|d| d.eq_ignore_ascii_case("infinity"));
        let owner_xml = extract_owner(&xml).unwrap_or_default();
        match state
            .dav_locks
            .lock(owner, rel, exclusive, depth_infinity, owner_xml, timeout)
        {
            Ok(lock) => lock,
            Err(LockError::Conflict) => return Ok(StatusCode::LOCKED.into_response()),
            Err(LockError::Busy) => return Err(Error::Locked),
            Err(LockError::NotFound) => return Ok(StatusCode::PRECONDITION_FAILED.into_response()),
        }
    };
    lock_response(&lock, rel)
}

fn unlock_path(state: &AppState, owner: i64, headers: &HeaderMap) -> Result<Response, Error> {
    let tokens = request_tokens(headers);
    let Some(token) = tokens.first() else {
        return Err(Error::Invalid("missing Lock-Token".into()));
    };
    match state.dav_locks.unlock(owner, token) {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(LockError::NotFound) => Ok(StatusCode::CONFLICT.into_response()),
        Err(LockError::Conflict) => Ok(StatusCode::FORBIDDEN.into_response()),
        Err(LockError::Busy) => Err(Error::Locked),
    }
}

#[allow(clippy::result_large_err)]
fn require_write(
    locks: &DavLocks,
    owner: i64,
    rel: &RelPath,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if locks.write_allowed(owner, rel, &request_tokens(headers)) {
        Ok(())
    } else {
        let mut response = StatusCode::LOCKED.into_response();
        add_dav_headers(response.headers_mut());
        Err(response)
    }
}

fn request_tokens(headers: &HeaderMap) -> Vec<String> {
    let mut values = Vec::new();
    if let Some(v) = headers.get("lock-token").and_then(|v| v.to_str().ok()) {
        values.push(v);
    }
    if let Some(v) = headers.get("if").and_then(|v| v.to_str().ok()) {
        values.push(v);
    }
    davlock::tokens_from_headers(values)
}

fn lock_response(lock: &DavLock, rel: &RelPath) -> Result<Response, Error> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><d:prop xmlns:d="DAV:">{}</d:prop>"#,
        lockdiscovery_xml(std::slice::from_ref(lock))
    );
    let mut response = xml_response(StatusCode::OK, xml)?;
    let token = format!("<{}>", lock.token);
    if let Ok(value) = HeaderValue::from_str(&token) {
        response.headers_mut().insert("Lock-Token", value);
    }
    let _ = rel;
    Ok(response)
}

fn lockdiscovery_xml(locks: &[DavLock]) -> String {
    let mut xml = String::from("<d:lockdiscovery>");
    for lock in locks {
        let scope = if lock.exclusive {
            "<d:exclusive/>"
        } else {
            "<d:shared/>"
        };
        let depth = if lock.depth_infinity { "infinity" } else { "0" };
        xml.push_str("<d:activelock><d:locktype><d:write/></d:locktype><d:lockscope>");
        xml.push_str(scope);
        xml.push_str("</d:lockscope><d:depth>");
        xml.push_str(depth);
        xml.push_str("</d:depth>");
        if !lock.owner_xml.is_empty() {
            xml.push_str("<d:owner>");
            xml.push_str(&lock.owner_xml);
            xml.push_str("</d:owner>");
        }
        xml.push_str(&format!(
            "<d:timeout>Second-{}</d:timeout>",
            lock.timeout_secs
        ));
        xml.push_str("<d:locktoken><d:href>");
        xml.push_str(&xml_escape(&lock.token));
        xml.push_str("</d:href></d:locktoken></d:activelock>");
    }
    xml.push_str("</d:lockdiscovery>");
    xml
}

fn extract_owner(xml: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let start = lower.find("<d:owner>").or_else(|| lower.find("<owner>"))?;
    let rest = &xml[start..];
    let close_at = rest
        .to_ascii_lowercase()
        .find("</d:owner>")
        .or_else(|| rest.to_ascii_lowercase().find("</owner>"))?;
    let inner = rest[..close_at].split_once('>')?.1;
    Some(inner.trim().to_string())
}

fn chrono_like(secs: u64) -> String {
    // PROPFIND creationdate is ISO-8601 (RFC 3339); last-modified stays HTTP-date.
    iso8601_utc(secs)
}

fn iso8601_utc(secs: u64) -> String {
    let zdays = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(zdays as i64);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Howard Hinnant's civil-from-days, Unix epoch 1970-01-01 = day 0.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

async fn body_bytes(body: Body) -> Result<Vec<u8>, Error> {
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| Error::Invalid(err.to_string()))?;
        if out.len().saturating_add(chunk.len()) > 64 * 1024 {
            return Err(Error::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn xml_response(status: StatusCode, xml: String) -> Result<Response, Error> {
    let len = xml.len();
    let mut response = Response::new(Body::from(xml));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    Ok(response)
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
