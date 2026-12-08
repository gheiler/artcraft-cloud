//! Direct S3-compatible object storage client (SigV4 over HTTPS/HTTP).
//!
//! Used for storages configured in the admin UI without requiring FUSE, `rclone`, or SSH.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::stream::{self, StreamExt};
use hmac::{Hmac, Mac};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::error::Error;
use crate::paths::random_id;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// Files bigger than this are uploaded in parts (put_file_multipart), so a failed upload does not
// restart the whole file and providers keep their per-request limits.
const MULTIPART_THRESHOLD: u64 = 64 * 1024 * 1024;
// S3 wants at least 5 MiB per part (except the last) and allows at most 10,000 of them; 64 MiB
// keeps both the part count and the memory used per request low.
const MULTIPART_PART_SIZE: u64 = 64 * 1024 * 1024;
const MULTIPART_CONCURRENCY: usize = 4;

const AWS_URI: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

const AWS_PATH: &AsciiSet = &AWS_URI.remove(b'/');

#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub path_style: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
    pub modified: i64,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3ObjectMeta {
    pub size: u64,
    pub modified: i64,
    pub etag: String,
}

#[derive(Clone)]
pub struct S3Client {
    http: reqwest::Client,
    cfg: S3Config,
    scheme: String,
    host: String,
}

pub fn clean_endpoint(raw: &str) -> Result<String, Error> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Error::Invalid("S3 endpoint is required".into()));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme)
        .map_err(|_| Error::Invalid("S3 endpoint must be a valid URL or host name".into()))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(Error::Invalid(
            "S3 endpoint must use https:// or http://".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::Invalid(
            "S3 endpoint must not contain credentials".into(),
        ));
    }
    if !matches!(parsed.path(), "" | "/") || parsed.query().is_some() || parsed.fragment().is_some()
    {
        return Err(Error::Invalid(
            "S3 endpoint must be a host name without a path".into(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(Error::Invalid("S3 endpoint is missing a host".into()));
    }
    Ok(with_scheme)
}

pub fn valid_bucket(raw: &str) -> Result<String, Error> {
    let b = raw.trim();
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !(3..=63).contains(&b.len())
        || !b.chars().all(|c| ok(c) || c == '.' || c == '-')
        || !b.chars().next().is_some_and(ok)
        || !b.chars().last().is_some_and(ok)
    {
        return Err(Error::Invalid(
            "Bucket name must be 3–63 lowercase letters, digits, dots or dashes".into(),
        ));
    }
    Ok(b.to_string())
}

pub fn clean_prefix(raw: &str) -> Result<String, Error> {
    let p = raw.trim().trim_matches('/');
    if p.is_empty() {
        return Ok(String::new());
    }
    if p.contains("..") || p.chars().any(|c| c.is_control()) {
        return Err(Error::Invalid(
            "S3 prefix contains invalid characters".into(),
        ));
    }
    Ok(format!("{p}/"))
}

impl S3Client {
    pub fn new(http: reqwest::Client, cfg: S3Config) -> Result<Self, Error> {
        let endpoint = clean_endpoint(&cfg.endpoint)?;
        let bucket = valid_bucket(&cfg.bucket)?;
        let prefix = clean_prefix(&cfg.prefix)?;
        if cfg.access_key_id.trim().is_empty() || cfg.secret_access_key.trim().is_empty() {
            return Err(Error::Invalid(
                "S3 access key and secret key are required".into(),
            ));
        }
        let parsed =
            url::Url::parse(&endpoint).map_err(|_| Error::Invalid("bad S3 endpoint".into()))?;
        let scheme = parsed.scheme().to_string();
        let host = match parsed.port() {
            Some(port) => format!("{}:{port}", parsed.host_str().unwrap_or_default()),
            None => parsed.host_str().unwrap_or_default().to_string(),
        };
        Ok(Self {
            http,
            cfg: S3Config {
                endpoint,
                region: cfg.region.trim().to_string(),
                bucket,
                prefix,
                access_key_id: cfg.access_key_id.trim().to_string(),
                secret_access_key: cfg.secret_access_key.trim().to_string(),
                path_style: cfg.path_style,
            },
            scheme,
            host,
        })
    }

    pub fn prefix(&self) -> &str {
        &self.cfg.prefix
    }

    pub fn label(&self) -> String {
        let ep = self
            .cfg
            .endpoint
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        if self.cfg.prefix.is_empty() {
            format!("{ep}/{}", self.cfg.bucket)
        } else {
            format!(
                "{ep}/{}/{}",
                self.cfg.bucket,
                self.cfg.prefix.trim_end_matches('/')
            )
        }
    }

    fn signing_region(&self) -> &str {
        if self.cfg.region.is_empty() {
            "us-east-1"
        } else {
            &self.cfg.region
        }
    }

    fn target(&self, key: &str, query: &[(&str, &str)]) -> (String, String, String, String) {
        let clean_key = key.trim_start_matches('/');
        let encoded_key = utf8_percent_encode(clean_key, AWS_PATH).to_string();
        let (host_header, canonical_uri) = if self.cfg.path_style {
            let uri = if clean_key.is_empty() {
                format!("/{}", self.cfg.bucket)
            } else {
                format!("/{}/{}", self.cfg.bucket, encoded_key)
            };
            (self.host.clone(), uri)
        } else {
            let uri = if clean_key.is_empty() {
                "/".to_string()
            } else {
                format!("/{encoded_key}")
            };
            (format!("{}.{}", self.cfg.bucket, self.host), uri)
        };
        let mut pairs: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| {
                (
                    utf8_percent_encode(k, AWS_URI).to_string(),
                    utf8_percent_encode(v, AWS_URI).to_string(),
                )
            })
            .collect();
        pairs.sort();
        let canonical_query = pairs
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let full_url = if canonical_query.is_empty() {
            format!("{}://{host_header}{canonical_uri}", self.scheme)
        } else {
            format!(
                "{}://{host_header}{canonical_uri}?{canonical_query}",
                self.scheme
            )
        };
        (full_url, host_header, canonical_uri, canonical_query)
    }

    #[allow(clippy::too_many_arguments)]
    fn signed_headers(
        &self,
        method: &Method,
        host_header: &str,
        canonical_uri: &str,
        canonical_query: &str,
        payload_hash: &str,
        extra: &[(&str, &str)],
        now: u64,
    ) -> Result<HeaderMap, Error> {
        let (date_stamp, amz_date) = format_amz_date(now);
        let mut headers_to_sign: Vec<(String, String)> = vec![
            ("host".into(), host_header.to_string()),
            ("x-amz-content-sha256".into(), payload_hash.to_string()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        for (k, v) in extra {
            headers_to_sign.push((k.to_ascii_lowercase(), v.trim().to_string()));
        }
        headers_to_sign.sort_by(|a, b| a.0.cmp(&b.0));

        let canonical_headers = headers_to_sign
            .iter()
            .map(|(k, v)| format!("{k}:{v}\n"))
            .collect::<String>();
        let signed_names = headers_to_sign
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(";");

        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.as_str(),
            canonical_uri,
            canonical_query,
            canonical_headers,
            signed_names,
            payload_hash
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let region = self.signing_region();
        let scope = format!("{date_stamp}/{region}/s3/aws4_request");
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{req_hash}");

        let k_date = hmac_sha256(
            format!("AWS4{}", self.cfg.secret_access_key).as_bytes(),
            date_stamp.as_bytes(),
        )?;
        let k_region = hmac_sha256(&k_date, region.as_bytes())?;
        let k_service = hmac_sha256(&k_region, b"s3")?;
        let k_signing = hmac_sha256(&k_service, b"aws4_request")?;
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes())?);

        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_names}, Signature={signature}",
            self.cfg.access_key_id
        );

        let mut map = HeaderMap::new();
        map.insert(
            "x-amz-date",
            HeaderValue::from_str(&amz_date).map_err(|_| Error::Invalid("bad header".into()))?,
        );
        map.insert(
            "x-amz-content-sha256",
            HeaderValue::from_str(payload_hash).map_err(|_| Error::Invalid("bad header".into()))?,
        );
        map.insert(
            reqwest::header::AUTHORIZATION,
            HeaderValue::from_str(&auth).map_err(|_| Error::Invalid("bad auth header".into()))?,
        );
        for (k, v) in extra {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| Error::Invalid("bad header".into()))?;
            let val =
                HeaderValue::from_str(v).map_err(|_| Error::Invalid("bad header value".into()))?;
            map.insert(name, val);
        }
        Ok(map)
    }

    async fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        extra: &[(&str, &str)],
        payload_hash: &str,
        body: reqwest::Body,
    ) -> Result<reqwest::Response, Error> {
        let (url, host_header, canonical_uri, canonical_query) = self.target(key, query);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let headers = self.signed_headers(
            &method,
            &host_header,
            &canonical_uri,
            &canonical_query,
            payload_hash,
            extra,
            now,
        )?;
        self.http
            .request(method, url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|err| Error::Invalid(format!("S3 request failed: {err}")))
    }

    pub async fn test_connection(&self) -> Result<(), Error> {
        let _ = self
            .list_objects_page(&self.cfg.prefix, Some("/"), None, Some(1))
            .await?;
        let probe = format!("{}.artcraft-storage-test-{}", self.cfg.prefix, random_id());
        self.put_bytes(&probe, b"ok").await?;
        self.delete_object(&probe).await?;
        Ok(())
    }

    async fn list_objects_page(
        &self,
        prefix: &str,
        delimiter: Option<&str>,
        continuation: Option<&str>,
        max_keys: Option<u32>,
    ) -> Result<ListPage, Error> {
        let mut query: Vec<(&str, String)> = vec![("list-type", "2".into())];
        if !prefix.is_empty() {
            query.push(("prefix", prefix.to_string()));
        }
        if let Some(d) = delimiter {
            query.push(("delimiter", d.to_string()));
        }
        if let Some(tok) = continuation {
            query.push(("continuation-token", tok.to_string()));
        }
        if let Some(max) = max_keys {
            query.push(("max-keys", max.to_string()));
        }
        let refs: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let resp = self
            .send(
                Method::GET,
                "",
                &refs,
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|err| Error::Invalid(format!("S3 reply failed: {err}")))?;
        if !status.is_success() {
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(parse_list_v2(&text))
    }

    /// Returns `(folder_names, objects_directly_in_prefix)`.
    pub async fn list_dir(&self, prefix: &str) -> Result<(Vec<String>, Vec<S3Object>), Error> {
        let mut folders = Vec::new();
        let mut files = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .list_objects_page(prefix, Some("/"), token.as_deref(), None)
                .await?;
            for p in page.common_prefixes {
                if let Some(stripped) = p.strip_prefix(prefix) {
                    let name = stripped.trim_end_matches('/');
                    if !name.is_empty() {
                        folders.push(name.to_string());
                    }
                }
            }
            for obj in page.contents {
                if obj.key == prefix {
                    continue;
                }
                files.push(obj);
            }
            if !page.is_truncated || page.next_token.is_none() {
                break;
            }
            token = page.next_token;
        }
        Ok((folders, files))
    }

    pub async fn list_all(&self, prefix: &str) -> Result<Vec<S3Object>, Error> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .list_objects_page(prefix, None, token.as_deref(), None)
                .await?;
            all.extend(page.contents);
            if !page.is_truncated || page.next_token.is_none() {
                break;
            }
            token = page.next_token;
        }
        Ok(all)
    }

    pub async fn head(&self, key: &str) -> Result<Option<S3ObjectMeta>, Error> {
        let resp = self
            .send(
                Method::HEAD,
                key,
                &[],
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(Error::Invalid(format!(
                "S3 HEAD failed with HTTP {}",
                status.as_u16()
            )));
        }
        let size = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let modified = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| httpdate::parse_http_date(s).ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_matches('"')
            .to_string();
        Ok(Some(S3ObjectMeta {
            size,
            modified,
            etag,
        }))
    }

    pub async fn get_response(&self, key: &str) -> Result<reqwest::Response, Error> {
        let resp = self
            .send(
                Method::GET,
                key,
                &[],
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(Error::NotFound);
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(resp)
    }

    pub async fn download_to_file(&self, key: &str, dest: &Path) -> Result<(), Error> {
        let mut resp = self.get_response(key).await?;
        let mut file = tokio::fs::File::create(dest).await?;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| Error::Invalid(format!("S3 read failed: {err}")))?
        {
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(())
    }

    pub async fn put_bytes(&self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        let hash = hex::encode(Sha256::digest(bytes));
        let len = bytes.len().to_string();
        let resp = self
            .send(
                Method::PUT,
                key,
                &[],
                &[("content-length", &len)],
                &hash,
                reqwest::Body::from(bytes.to_vec()),
            )
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(())
    }

    pub async fn put_file(&self, key: &str, path: &Path) -> Result<(), Error> {
        let total = tokio::fs::metadata(path).await?.len();
        if total > MULTIPART_THRESHOLD {
            return self.put_file_multipart(key, path, total).await;
        }
        let path_owned = path.to_path_buf();
        let (hash, len) = tokio::task::spawn_blocking(move || sha256_file(&path_owned))
            .await
            .map_err(|_| Error::Locked)??;
        let len_str = len.to_string();
        let file = tokio::fs::File::open(path).await?;
        let stream = ReaderStream::new(file);
        let resp = self
            .send(
                Method::PUT,
                key,
                &[],
                &[("content-length", &len_str)],
                &hash,
                reqwest::Body::wrap_stream(stream),
            )
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(())
    }

    // Multipart upload of one local file (put_file calls this above MULTIPART_THRESHOLD): create an
    // upload, put every part (up to MULTIPART_CONCURRENCY at a time, 3 tries each), then complete.
    // Any failure aborts the upload, so no half-uploaded parts are left on the bucket.
    async fn put_file_multipart(
        &self,
        key: &str,
        path: &Path,
        total_len: u64,
    ) -> Result<(), Error> {
        let upload_id = self.create_multipart_upload(key).await?;
        let n_parts = total_len.div_ceil(MULTIPART_PART_SIZE) as usize;
        let uploaded: Vec<(usize, Result<String, Error>)> = stream::iter(0..n_parts)
            .map(|i| {
                let client = self.clone();
                let key = key.to_string();
                let path = path.to_path_buf();
                let upload_id = upload_id.clone();
                async move {
                    (
                        i,
                        client
                            .upload_part(&key, path, &upload_id, (i + 1) as u32, total_len)
                            .await,
                    )
                }
            })
            .buffer_unordered(MULTIPART_CONCURRENCY)
            .collect()
            .await;
        let mut parts: Vec<(usize, String)> = Vec::with_capacity(n_parts);
        for (i, res) in uploaded {
            match res {
                Ok(etag) => parts.push((i, etag)),
                Err(err) => {
                    let _ = self.abort_multipart_upload(key, &upload_id).await;
                    return Err(err);
                }
            }
        }
        parts.sort_by_key(|(i, _)| *i);
        let etags: Vec<String> = parts.into_iter().map(|(_, etag)| etag).collect();
        self.complete_multipart_upload(key, &upload_id, &etags)
            .await
    }

    async fn create_multipart_upload(&self, key: &str) -> Result<String, Error> {
        let resp = self
            .send(
                Method::POST,
                key,
                &[("uploads", "")],
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(s3_error(status.as_u16(), &text));
        }
        extract_tag(&text, "UploadId")
            .ok_or_else(|| Error::Invalid("S3 did not return an upload id".into()))
    }

    // One part: the sha256 of its range is signed (the bytes never leave the file twice), then the
    // range is streamed straight from the file. A failed part is retried twice before giving up.
    async fn upload_part(
        &self,
        key: &str,
        path: std::path::PathBuf,
        upload_id: &str,
        part_number: u32,
        total_len: u64,
    ) -> Result<String, Error> {
        let offset = (u64::from(part_number) - 1) * MULTIPART_PART_SIZE;
        let len = std::cmp::min(MULTIPART_PART_SIZE, total_len - offset);
        let hash_path = path.clone();
        let hash = tokio::task::spawn_blocking(move || sha256_range(&hash_path, offset, len))
            .await
            .map_err(|_| Error::Locked)??;
        let len_str = len.to_string();
        let num_str = part_number.to_string();
        for attempt in 1..=3u32 {
            let mut file = tokio::fs::File::open(&path).await?;
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            let stream = ReaderStream::new(file.take(len));
            let resp = self
                .send(
                    Method::PUT,
                    key,
                    &[("partNumber", &num_str), ("uploadId", upload_id)],
                    &[("content-length", &len_str)],
                    &hash,
                    reqwest::Body::wrap_stream(stream),
                )
                .await;
            match resp {
                Ok(resp) if resp.status().is_success() => {
                    let etag = resp
                        .headers()
                        .get("etag")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .trim_matches('"')
                        .to_string();
                    if etag.is_empty() {
                        return Err(Error::Invalid(format!(
                            "S3 did not return an ETag for part {part_number}"
                        )));
                    }
                    return Ok(etag);
                }
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    if attempt == 3 {
                        return Err(s3_error(status.as_u16(), &text));
                    }
                }
                Err(err) => {
                    if attempt == 3 {
                        return Err(err);
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt))).await;
        }
        unreachable!("the loop above returns on every attempt")
    }

    async fn complete_multipart_upload(
        &self,
        key: &str,
        upload_id: &str,
        etags: &[String],
    ) -> Result<(), Error> {
        let mut body = String::from("<CompleteMultipartUpload>");
        for (i, etag) in etags.iter().enumerate() {
            body.push_str("<Part><PartNumber>");
            body.push_str(&(i + 1).to_string());
            body.push_str("</PartNumber><ETag>\"");
            body.push_str(etag);
            body.push_str("\"</ETag></Part>");
        }
        body.push_str("</CompleteMultipartUpload>");
        let hash = hex::encode(Sha256::digest(body.as_bytes()));
        let resp = self
            .send(
                Method::POST,
                key,
                &[("uploadId", upload_id)],
                &[],
                &hash,
                reqwest::Body::from(body),
            )
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        // Some providers answer 200 with an error document in the body.
        if !status.is_success() || text.contains("<Error>") {
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(())
    }

    async fn abort_multipart_upload(&self, key: &str, upload_id: &str) -> Result<(), Error> {
        let resp = self
            .send(
                Method::DELETE,
                key,
                &[("uploadId", upload_id)],
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(s3_error(status.as_u16(), &text))
    }

    pub async fn copy_object(&self, src_key: &str, dst_key: &str) -> Result<(), Error> {
        let clean_src = src_key.trim_start_matches('/');
        let copy_source = format!(
            "/{}/{}",
            self.cfg.bucket,
            utf8_percent_encode(clean_src, AWS_PATH)
        );
        let resp = self
            .send(
                Method::PUT,
                dst_key,
                &[],
                &[("x-amz-copy-source", &copy_source)],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(Error::NotFound);
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(s3_error(status.as_u16(), &text));
        }
        Ok(())
    }

    pub async fn delete_object(&self, key: &str) -> Result<(), Error> {
        let resp = self
            .send(
                Method::DELETE,
                key,
                &[],
                &[],
                EMPTY_SHA256,
                reqwest::Body::from(bytes::Bytes::new()),
            )
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND || status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(s3_error(status.as_u16(), &text))
    }

    pub async fn delete_prefix(&self, prefix: &str) -> Result<(), Error> {
        let objects = self.list_all(prefix).await?;
        let mut tasks = stream::iter(
            objects
                .into_iter()
                .map(|obj| async move { self.delete_object(&obj.key).await }),
        )
        .buffer_unordered(8);
        while let Some(res) = tasks.next().await {
            res?;
        }
        Ok(())
    }
}

fn sha256_file(path: &Path) -> Result<(String, u64), Error> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok((hex::encode(hasher.finalize()), len))
}

// Hash of one range of a local file (one part of a multipart upload).
fn sha256_range(path: &Path, offset: u64, len: u64) -> Result<String, Error> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut hasher = Sha256::new();
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = std::cmp::min(buf.len() as u64, remaining) as usize;
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(hex::encode(hasher.finalize()))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid("HMAC key error".into()))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn s3_error(status: u16, body: &str) -> Error {
    let code = extract_tag(body, "Code");
    let message = extract_tag(body, "Message");
    match (code, message) {
        (Some(c), Some(m)) => Error::Invalid(format!("S3 error ({c}): {m}")),
        (Some(c), None) => Error::Invalid(format!("S3 error ({c}, HTTP {status})")),
        _ => Error::Invalid(format!("S3 returned HTTP {status}")),
    }
}

#[derive(Debug, Default)]
struct ListPage {
    common_prefixes: Vec<String>,
    contents: Vec<S3Object>,
    is_truncated: bool,
    next_token: Option<String>,
}

fn parse_list_v2(xml: &str) -> ListPage {
    let mut page = ListPage {
        is_truncated: extract_tag(xml, "IsTruncated").as_deref() == Some("true"),
        next_token: extract_tag(xml, "NextContinuationToken"),
        ..Default::default()
    };
    for block in iter_blocks(xml, "CommonPrefixes") {
        if let Some(p) = extract_tag(block, "Prefix") {
            page.common_prefixes.push(p);
        }
    }
    for block in iter_blocks(xml, "Contents") {
        let Some(key) = extract_tag(block, "Key") else {
            continue;
        };
        let size = extract_tag(block, "Size")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let modified = extract_tag(block, "LastModified")
            .and_then(|s| parse_iso8601_utc(&s))
            .unwrap_or(0);
        let etag = extract_tag(block, "ETag")
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        page.contents.push(S3Object {
            key,
            size,
            modified,
            etag,
        });
    }
    page
}

fn iter_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            break;
        };
        out.push(&after_open[..end]);
        rest = &after_open[end + close.len()..];
    }
    out
}

fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml_unescape(&xml[start..start + end]))
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let ent = &after[..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(c) = ch {
                out.push(c);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Formats Unix seconds as `(YYYYMMDD, YYYYMMDDTHHMMSSZ)`.
fn format_amz_date(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    let stamp = format!("{year:04}{month:02}{day:02}");
    let iso = format!("{stamp}T{hour:02}{min:02}{sec:02}Z");
    (stamp, iso)
}

/// Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn parse_iso8601_utc(s: &str) -> Option<i64> {
    // e.g. "2026-12-07T17:26:31.000Z" or "2026-12-07T17:26:31Z"
    let s = s.trim();
    if s.len() < 20 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let hh: i64 = s[11..13].parse().ok()?;
    let mm: i64 = s[14..16].parse().ok()?;
    let ss: i64 = s[17..19].parse().ok()?;
    let days = days_from_civil(y, m, d);
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_endpoints_buckets_and_prefixes() {
        assert_eq!(
            clean_endpoint("fsn1.your-objectstorage.com/").unwrap(),
            "https://fsn1.your-objectstorage.com"
        );
        assert_eq!(
            clean_endpoint("http://127.0.0.1:9000").unwrap(),
            "http://127.0.0.1:9000"
        );
        assert!(clean_endpoint("https://user:pass@s3.example.com").is_err());
        assert!(clean_endpoint("https://s3.example.com/path").is_err());
        assert_eq!(valid_bucket("my-bucket.1").unwrap(), "my-bucket.1");
        assert!(valid_bucket("My_Bucket").is_err());
        assert_eq!(clean_prefix("/team/files/").unwrap(), "team/files/");
        assert_eq!(clean_prefix(" ").unwrap(), "");
    }

    #[test]
    fn dates_and_xml_parse_cleanly() {
        assert_eq!(
            format_amz_date(0),
            ("19700101".into(), "19700101T000000Z".into())
        );
        let ts = parse_iso8601_utc("2026-12-07T17:26:31.000Z").unwrap();
        assert_eq!(
            format_amz_date(ts as u64),
            ("20261207".into(), "20261207T172631Z".into())
        );

        let xml = r#"
        <ListBucketResult>
          <IsTruncated>true</IsTruncated>
          <NextContinuationToken>tok+1</NextContinuationToken>
          <Contents>
            <Key>files/1/a &amp; b.txt</Key>
            <LastModified>2026-12-07T17:26:31.000Z</LastModified>
            <ETag>&quot;abc123&quot;</ETag>
            <Size>42</Size>
          </Contents>
          <CommonPrefixes>
            <Prefix>files/1/Photos/</Prefix>
          </CommonPrefixes>
        </ListBucketResult>"#;
        let page = parse_list_v2(xml);
        assert!(page.is_truncated);
        assert_eq!(page.next_token.as_deref(), Some("tok+1"));
        assert_eq!(page.common_prefixes, vec!["files/1/Photos/"]);
        assert_eq!(page.contents.len(), 1);
        assert_eq!(page.contents[0].key, "files/1/a & b.txt");
        assert_eq!(page.contents[0].size, 42);
        assert_eq!(page.contents[0].etag, "abc123");
    }

    #[test]
    fn sigv4_produces_canonical_authorization() {
        let client = S3Client::new(
            reqwest::Client::new(),
            S3Config {
                endpoint: "https://s3.eu-central-1.amazonaws.com".into(),
                region: "eu-central-1".into(),
                bucket: "my-bucket".into(),
                prefix: "".into(),
                access_key_id: "AKIAEXAMPLE".into(),
                secret_access_key: "secret-key".into(),
                path_style: true,
            },
        )
        .unwrap();
        let (url, host, uri, query) =
            client.target("files/1/hello world.txt", &[("list-type", "2")]);
        assert_eq!(
            url,
            "https://s3.eu-central-1.amazonaws.com/my-bucket/files/1/hello%20world.txt?list-type=2"
        );
        let headers = client
            .signed_headers(
                &Method::GET,
                &host,
                &uri,
                &query,
                EMPTY_SHA256,
                &[],
                1_796_664_391,
            )
            .unwrap();
        let auth = headers
            .get(reqwest::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20261207/eu-central-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="));
    }
}
