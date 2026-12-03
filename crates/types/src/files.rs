//! Bulk file actions and archive downloads: what the shell and the server say to each other when
//! several files are changed at once.

use serde::{Deserialize, Serialize};

/// `POST /api/files/bulk`: one action on several paths of My files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BulkRequest {
    /// `trash`, `move`, `star` or `unstar`.
    pub op: String,
    pub paths: Vec<String>,
    /// The folder to move into (`move` only; `""` is the top).
    #[serde(default)]
    pub to_dir: Option<String>,
}

/// What a bulk action did: it goes on after a failure, so the rest still happens.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BulkResult {
    pub done: usize,
    #[serde(default)]
    pub failed: Vec<BulkFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BulkFailure {
    pub path: String,
    pub error: String,
}

/// `GET /api/files/zip?info=1`: how big an archive would be, before downloading it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZipInfo {
    pub files: u64,
    pub folders: u64,
    /// Bytes before zipping.
    pub bytes: u64,
    /// The name the download will have.
    pub name: String,
}
