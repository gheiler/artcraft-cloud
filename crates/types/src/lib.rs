//! Types shared by the server and the wasm shell. The catalog of Crafting Apps is no longer built
//! in: it is the signed app registry (`registry` module, `registry/apps.json`).

use serde::{Deserialize, Serialize};

pub mod files;
pub mod prefs;
pub mod registry;

/// Contract version of `craft-web-host`. Unknown versions are treated as this one.
pub const HOST_CONTRACT_VERSION: &str = "1";

/// Default isolation for a sideloaded app: same-host sandboxed iframe (opaque origin).
pub const ISOLATION_SANDBOX: &str = "sandbox";
/// Same origin as the shell: full browser storage; the app can use the signed-in session.
pub const ISOLATION_REGULAR: &str = "regular";
/// Served from `ARTCRAFT_APPS_URL`: a real origin with storage, and no session access.
pub const ISOLATION_DOMAIN: &str = "domain";

/// Map a user-facing or stored isolation value to the canonical name.
pub fn normalize_isolation_name(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "sandbox" | "sandboxed" | "iframe" => Some(ISOLATION_SANDBOX),
        "regular" | "same-origin" | "same" => Some(ISOLATION_REGULAR),
        "domain" | "separate" | "apps" | "separate-domain" => Some(ISOLATION_DOMAIN),
        _ => None,
    }
}

/// Sandboxed iframe or separate domain: not the shell's origin.
pub fn isolation_is_isolated(mode: &str) -> bool {
    matches!(
        normalize_isolation_name(mode),
        Some(ISOLATION_SANDBOX | ISOLATION_DOMAIN)
    )
}

/// A Crafting App as the shell keeps it: built from `/api/catalog` (the registry's apps that are
/// installed and enabled), with strings that live as long as the page.
#[derive(Debug, Clone, Copy)]
pub struct CraftApp {
    pub id: &'static str,
    pub title: &'static str,
    pub blurb: &'static str,
    pub extensions: &'static [&'static str],
    /// Suffixes this app is the default handler for (a subset of `extensions`).
    pub defaults: &'static [&'static str],
    /// The app reads `?author=` for comments and tracked changes.
    pub author_query: bool,
    /// The app understands `?chrome=nofiletab` (ignored by the others).
    pub chrome_query: bool,
    /// The web build speaks the `craft-web-host` contract (opens and saves drive files). MailCraft
    /// does not: it is launched on its own and reaches mail over JMAP.
    pub bridge: bool,
    /// Not on the signed app registry (a sideloaded zip or source).
    pub unverified: bool,
    /// Served from the apps origin, not the shell's origin.
    pub isolated: bool,
    /// `sandbox`, `regular` or `domain` for a sideload; empty for official apps.
    pub isolation: &'static str,
}

/// An app that runs on its own: its web build has no host bridge and it is not the mail client.
/// It opens from its card, and files are opened and saved inside the app, with the browser's own
/// dialogs and downloads, never from or to the artcraftCloud drive. MailCraft has no host bridge
/// because it is a mail client, not a file app, so it is not one.
pub fn runs_standalone(id: &str, bridge: bool) -> bool {
    !bridge && id != "mailcraft"
}

impl CraftApp {
    /// See [`runs_standalone`].
    pub fn standalone(&self) -> bool {
        runs_standalone(self.id, self.bridge)
    }

    /// Strings leaked to live as long as the page (the shell builds the catalog a few times per
    /// visit; a few kilobytes each).
    pub fn leak(app: &AppStatus) -> CraftApp {
        let leak = |s: &str| -> &'static str { Box::leak(s.to_string().into_boxed_str()) };
        let extensions: Vec<&'static str> = app.extensions.iter().map(|e| leak(e)).collect();
        let defaults: Vec<&'static str> = app.defaults.iter().map(|e| leak(e)).collect();
        CraftApp {
            id: leak(&app.id),
            title: leak(&app.title),
            blurb: leak(&app.blurb),
            extensions: Box::leak(extensions.into_boxed_slice()),
            defaults: Box::leak(defaults.into_boxed_slice()),
            author_query: app.author_query,
            chrome_query: app.chrome_query,
            bridge: app.bridge,
            unverified: app.unverified,
            isolated: app.isolated,
            isolation: leak(&app.isolation),
        }
    }
}

/// The app that opens `name` by its extension, from `apps`. An app listed in `defaults` for that
/// suffix is preferred (the default handler).
pub fn app_for_name_in<'a>(apps: &'a [CraftApp], name: &str) -> Option<&'a CraftApp> {
    let ext = extension_of(name)?.to_ascii_lowercase();
    if let Some(app) = apps
        .iter()
        .find(|app| app.defaults.iter().any(|candidate| *candidate == ext))
    {
        return Some(app);
    }
    apps.iter()
        .find(|app| app.extensions.iter().any(|candidate| *candidate == ext))
}

pub fn extension_of(name: &str) -> Option<&str> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, ext) = base.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext)
}

/// `Report.docx` + 1 → `Report (copy).docx`. Further copies are numbered.
pub fn conflict_copy_name(name: &str, n: u32) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, ext) = match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (base, None),
    };
    let label = if n <= 1 {
        "copy".to_string()
    } else {
        format!("copy {n}")
    };
    match ext {
        Some(ext) => format!("{stem} ({label}).{ext}"),
        None => format!("{stem} ({label})"),
    }
}

/// The revision prefix of an etag minted as `{rev}-{random hex}`.
pub fn rev_from_etag(etag: &str) -> i64 {
    etag.trim()
        .trim_matches('"')
        .split('-')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub disabled: bool,
    /// The main admin: the only account that can promote or demote admins.
    #[serde(default)]
    pub super_admin: bool,
    /// The user's email address (admins see it in People; everyone sees their own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// A mailbox on the configured mail server is linked to this user.
    #[serde(default)]
    pub mailbox: bool,
    /// Whether the mailbox's password is the user's artcraftCloud password: `synced`,
    /// `pending` (set at their next sign-in or password change) or `failed`. Empty without a mailbox.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mail_sync: String,
    /// The mailbox is suspended on the mail server (the person is disabled): no sign-in from any
    /// mail app, no sending; mail still arrives.
    #[serde(default)]
    pub mail_suspended: bool,
    /// Why the last suspend or restore did not reach the mail server (it is retried).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_access_error: Option<String>,
    /// Origin isolated apps are served from (`ARTCRAFT_APPS_URL`), when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps_origin: Option<String>,
    /// The storage id used for this person's default "My files" drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_storage_id: Option<i64>,
    /// Storages this person is permitted to access (admins see all in People).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub storage_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordChange {
    pub current: String,
    pub next: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminPasswordReset {
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub role: Option<String>,
    pub display_name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// Create the mailbox on the mail server when the address's domain is served there.
    #[serde(default)]
    pub create_mailbox: bool,
    /// Optional explicit storage permissions; empty grants the default storage.
    #[serde(default)]
    pub storage_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub home_storage_id: Option<i64>,
}

/// `GET /api/mail/config` (super admin): the mail server connection, without its secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailConfig {
    /// Stalwart's base URL, e.g. `http://stalwart:8080`. Empty: not configured.
    pub base_url: String,
    /// `basic` (admin account name and password) or `bearer` (API key).
    pub auth: String,
    /// Admin account name for `basic`.
    #[serde(default)]
    pub username: String,
    /// Whether a password or API key is stored (it is never sent back).
    #[serde(default)]
    pub has_secret: bool,
    /// A base URL from the environment (`ARTCRAFT_MAIL_URL`) to offer when none is set.
    #[serde(default)]
    pub suggested_url: String,
    /// The mail host name people put in other mail apps (IMAP/SMTP); empty: the domain's MX.
    #[serde(default)]
    pub public_host: String,
}

/// `GET /api/mail/setup` and `POST /api/mail/setup`: adding mail later from the Mail page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailSetupStatus {
    /// The mail choice stored in the database (seeded from `ARTCRAFT_MAIL=1` or a connection).
    #[serde(default)]
    pub enabled: bool,
    /// A mail server is connected.
    #[serde(default)]
    pub connected: bool,
    /// `host` when the host helper can set mail up, `outdated` on a recipe server whose host
    /// scripts predate it, `kubernetes` or `manual`.
    #[serde(default)]
    pub helper: String,
    /// The domain of `ARTCRAFT_PUBLIC_URL`.
    #[serde(default)]
    pub domain: String,
    /// Whether that is an own domain, which mail needs.
    #[serde(default)]
    pub domain_ok: bool,
    /// `idle`, `queued`, `running`, `done` or `failed`.
    #[serde(default)]
    pub state: String,
    /// The host helper's last message (progress or the error).
    #[serde(default)]
    pub message: String,
    /// What the last request asked for: `enable` or `disable`.
    #[serde(default)]
    pub action: String,
    /// The host helper saved a log excerpt for the last failure ("View details").
    #[serde(default)]
    pub details: bool,
}

/// `GET /api/mail/setup/log`: the log excerpt of the last failed mail setup or turn-off.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailSetupLog {
    #[serde(default)]
    pub log: String,
}

/// `PUT /api/mail/config`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MailConfigUpdate {
    pub base_url: String,
    pub auth: String,
    #[serde(default)]
    pub username: String,
    /// New password or API key; `None` or empty keeps the stored one.
    #[serde(default)]
    pub secret: Option<String>,
    /// With `basic`: use the admin login once to create an API key for artcraftCloud, and store
    /// only the key.
    #[serde(default)]
    pub create_api_key: bool,
    #[serde(default)]
    pub public_host: String,
}

/// `POST /api/mail/test`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailTest {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub edition: String,
    /// The credential may list domains and create accounts.
    #[serde(default)]
    pub can_manage: bool,
}

/// A DNS record a mail domain needs, from the server's zone file.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DnsRecord {
    pub name: String,
    /// `MX`, `TXT`, `CNAME`, `SRV`…
    pub kind: String,
    pub value: String,
    /// `MX`, `SPF`, `DKIM`, `DMARC` or empty for the others.
    #[serde(default)]
    pub purpose: String,
}

/// `GET /api/mail/domains`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailDomain {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub records: Vec<DnsRecord>,
}

/// `POST /api/mail/domains`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewMailDomain {
    pub name: String,
}

/// `PUT /api/users/{id}/email`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetUserEmail {
    /// `None` or empty clears it (only while no mailbox is linked).
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub create_mailbox: bool,
}

/// `DELETE /api/users/{id}/mailbox`: unlink, or delete the mailbox on the server too.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoveMailbox {
    #[serde(default)]
    pub delete: bool,
    /// The mailbox address typed again, required to delete.
    #[serde(default)]
    pub confirm: String,
}

/// `GET /api/users/{id}/mail` and `GET /api/mail/me`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserMail {
    #[serde(default)]
    pub email: Option<String>,
    /// The linked mailbox address.
    #[serde(default)]
    pub mailbox: Option<String>,
    /// A mail server is configured.
    #[serde(default)]
    pub configured: bool,
    /// The email's domain is one the mail server serves.
    #[serde(default)]
    pub domain_served: bool,
    /// `synced`, `pending` or `failed` (see [`User::mail_sync`]); empty without a mailbox.
    #[serde(default)]
    pub password_sync: String,
    /// Why the last update of the mailbox password failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
    /// How to set up another mail app (only in `GET /api/mail/me`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<MailClient>,
}

/// IMAP/SMTP settings for other mail apps. The password is the artcraftCloud password.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailClient {
    /// Empty when the server cannot tell (no MX, no public host set).
    pub host: String,
    pub username: String,
    /// IMAP over TLS.
    pub imap_port: u16,
    /// SMTP submission over TLS.
    pub smtp_port: u16,
    /// SMTP submission with STARTTLS.
    pub smtp_starttls_port: u16,
}

/// A WebDAV app password (`GET /api/webdav/passwords`). The secret itself is only set on create.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebDavPassword {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    /// Plaintext, only in the response to `POST /api/webdav/passwords`. Shown once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// `POST /api/webdav/passwords`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebDavPasswordCreate {
    #[serde(default)]
    pub name: String,
}

/// `POST /api/me/password`, `POST /api/users/{id}/password`, `POST /api/users/{id}/disable` and
/// `/enable`: what happened to the mailbox.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordChanged {
    /// `none` (no mailbox), `synced` or `failed`.
    pub mail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Where files are kept (the legacy rclone mount; the readiness check reports on it).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageInfo {
    /// `local` (the server's disk) or `s3` (a bucket mounted with rclone).
    pub kind: String,
    /// Where the bucket is (`endpoint / bucket`), never a key.
    #[serde(default)]
    pub label: Option<String>,
    /// False when files cannot go where they should, for example the bucket is no longer mounted.
    pub ok: bool,
    #[serde(default)]
    pub problem: Option<String>,
    /// The mount's file system type, for example `fuse.rclone`.
    #[serde(default)]
    pub fs_type: Option<String>,
    /// Free room on the disk. Empty for a bucket, which has no limit the server could trust.
    #[serde(default)]
    pub free_bytes: Option<u64>,
}

/// A configured storage backend visible to a permitted signed-in user (`GET /api/storages`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageSummary {
    pub id: i64,
    pub name: String,
    /// `local` or `s3`.
    pub kind: String,
    /// User-friendly location (e.g. `Server disk` or `fsn1.your-objectstorage.com/my-bucket`), never keys.
    pub label: String,
    pub is_home: bool,
    #[serde(default)]
    pub available: Option<u64>,
    #[serde(default)]
    pub problem: Option<String>,
}

/// Full storage configuration for admins (`GET /api/admin/storages`), never exposing secrets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminStorage {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub has_keys: bool,
    pub is_default: bool,
    pub enabled: bool,
    pub builtin: bool,
    pub ok: bool,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default)]
    pub free_bytes: Option<u64>,
    #[serde(default)]
    pub user_ids: Vec<i64>,
}

/// `POST /api/admin/storages`, `PUT /api/admin/storages/{id}`, and `POST /api/admin/storages/test`.
/// Every field defaults: the test endpoint takes `{}` (or just the keys) to check what is saved;
/// the save endpoints still ask for a name themselves.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveStorageRequest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub secret_access_key: String,
    #[serde(default = "default_true")]
    pub path_style: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub user_ids: Vec<i64>,
    #[serde(default)]
    pub grant_all: bool,
}

fn default_true() -> bool {
    true
}

/// `POST /api/admin/storages/{id}/test` and `POST /api/admin/storages/test`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageTestResponse {
    pub ok: bool,
    pub message: String,
}

/// `PUT /api/users/{id}/storages`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetUserStorages {
    pub storage_ids: Vec<i64>,
    #[serde(default)]
    pub home_storage_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub etag: String,
    pub modified: i64,
    /// Monotonic revision from which `etag` is minted (`{rev}-…`).
    #[serde(default)]
    pub rev: i64,
    #[serde(default)]
    pub storage_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
    /// Paths of the entries the person starred (My files only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub starred: Vec<String>,
    #[serde(default)]
    pub storage_id: i64,
    #[serde(default)]
    pub storage_name: String,
    #[serde(default)]
    pub storage_kind: String,
    #[serde(default)]
    pub storage_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteResult {
    pub path: String,
    pub etag: String,
    pub size: u64,
    pub is_dir: bool,
    /// Monotonic revision from which `etag` is minted (`{rev}-…`).
    #[serde(default)]
    pub rev: i64,
    #[serde(default)]
    pub storage_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathBody {
    pub path: String,
    #[serde(default)]
    pub storage_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameBody {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub storage_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferBody {
    pub from: String,
    pub to_dir: String,
    pub name: Option<String>,
    #[serde(default)]
    pub storage_id: Option<i64>,
    #[serde(default)]
    pub to_storage_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrashEntry {
    pub id: String,
    pub name: String,
    pub original_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub deleted_at: i64,
    /// When the cleanup job removes it for good (seconds); 0 when the trash is never emptied by itself.
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub storage_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateShareRequest {
    pub path: String,
    /// Username of another account. Empty when `public` is set.
    pub grantee: Option<String>,
    /// `view` or `edit`.
    pub permission: String,
    pub public: bool,
    pub password: Option<String>,
    /// Unix seconds. `None` means the link does not expire.
    pub expires_at: Option<i64>,
    /// Name of a group to share with (instead of `grantee`).
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub storage_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Share {
    pub id: i64,
    pub path: String,
    pub owner: String,
    pub grantee: Option<String>,
    pub permission: String,
    pub public: bool,
    pub token: Option<String>,
    pub has_password: bool,
    pub expires_at: Option<i64>,
    pub is_dir: bool,
    /// Set when the share is with a group rather than one person.
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub storage_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockRequest {
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicShareView {
    pub token: String,
    pub permission: String,
    pub needs_password: bool,
    pub expired: bool,
    pub is_dir: bool,
    pub name: String,
    pub listing: Option<DirListing>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppStatus {
    pub id: String,
    pub title: String,
    pub blurb: String,
    pub extensions: Vec<String>,
    pub installed: bool,
    pub version: Option<String>,
    pub previous: Option<String>,
    pub signature: Option<String>,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub bridge: bool,
    #[serde(default)]
    pub author_query: bool,
    #[serde(default)]
    pub chrome_query: bool,
    /// This build is not on the signed app registry.
    #[serde(default)]
    pub unverified: bool,
    /// Served from the apps origin (no session cookie), or in a sandboxed iframe.
    #[serde(default)]
    pub isolated: bool,
    /// `sandbox`, `regular` or `domain` for a sideload; empty for official apps.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isolation: String,
    /// Suffixes this app is the default handler for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<String>,
    /// Capability grants (`document`, `drive`, `mail`, `calendar`, `clipboard`, `fullscreen`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// The person has not yet accepted the first-open warning for this unverified app.
    #[serde(default)]
    pub needs_ack: bool,
}

/// `GET /api/admin/apps` (super admin): the registry, every app in it and what is installed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminApps {
    pub registry: RegistryStatus,
    /// The running artcraftCloud version, which versions are checked against.
    pub cloud_version: String,
    pub apps: Vec<AdminApp>,
    /// Installed versions the registry blocks, and what was done about them.
    pub alerts: Vec<AppAlert>,
    /// Recent install, update, disable and remove actions (newest first, one page).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audit: Vec<AuditEvent>,
    /// There are older audit events than this page (`?audit_before=` the oldest id here).
    #[serde(default)]
    pub audit_older: bool,
    /// There are newer audit events than this page (`?audit_after=` the newest id here).
    #[serde(default)]
    pub audit_newer: bool,
    /// Origin isolated apps are served from, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps_origin: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryStatus {
    /// Where the registry is fetched from.
    pub url: String,
    /// What is in use: `network` (fetched this run), `cache` (fetched before), `embedded` (the copy
    /// built into this artcraftCloud) or `none`.
    pub source: String,
    pub serial: u64,
    pub issued: i64,
    pub expires: i64,
    pub expired: bool,
    /// The registry in use carries a valid signature (always true when one is in use).
    pub signature_ok: bool,
    /// A self-hosted registry with its own keys (`ARTCRAFT_REGISTRY_KEYS`).
    pub custom_keys: bool,
    pub last_fetch: Option<i64>,
    pub last_attempt: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminApp {
    pub id: String,
    pub title: String,
    pub publisher: String,
    pub blurb: String,
    /// The web build speaks the host bridge (opens and saves drive files). Apps without it run on
    /// their own: MailCraft as the mail client, the others as standalone file apps.
    #[serde(default)]
    pub bridge: bool,
    pub repo_url: String,
    pub in_registry: bool,
    pub installed: Option<String>,
    pub previous: Option<String>,
    /// The previous version is still on disk and allowed: Roll back is offered.
    pub can_roll_back: bool,
    /// `verified` (the app's own release signature), `registry` (checksum from the registry),
    /// `local` (installed by hand) or what an older artcraftCloud wrote.
    pub signature: Option<String>,
    /// The installed version: `ok`, `blocked`, `incompatible`, `unlisted`; `absent` when not installed.
    pub state: String,
    pub reason: Option<String>,
    /// Why the app is disabled (hidden and not served), when it is.
    pub disabled: Option<String>,
    pub auto_update: bool,
    /// Something done automatically that the admin should know about.
    pub notice: Option<String>,
    pub recommended: Option<String>,
    pub latest: Option<String>,
    /// The version Update installs, when it is newer than the installed one.
    pub update: Option<String>,
    pub versions: Vec<AdminVersion>,
    pub job: Option<AppJob>,
    /// Not on the signed registry (a zip or a connected source).
    #[serde(default)]
    pub unverified: bool,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<AppSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The official registry now lists this sideloaded id; offer to switch.
    #[serde(default)]
    pub official_available: bool,
    /// This sideload is allowed to be the default handler even when it collides with an official app.
    #[serde(default)]
    pub claim_defaults: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<String>,
    /// `sandbox`, `regular` or `domain`. Empty for official apps.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isolation: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminVersion {
    pub version: String,
    /// `ok`, `blocked` or `incompatible`.
    pub status: String,
    pub reason: Option<String>,
    pub installable: bool,
    pub recommended: bool,
    /// `ed25519`, `openpgp` or `none`.
    pub signed: String,
}

/// An install, update or rollback running (or just finished) on the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppJob {
    pub action: String,
    pub version: Option<String>,
    /// `downloading`, `verifying`, `installing`, `done` or `failed`.
    pub phase: String,
    pub percent: Option<u8>,
    pub error: Option<String>,
    pub done: bool,
    pub started: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppAlert {
    pub app: String,
    pub title: String,
    pub version: String,
    pub reason: String,
    pub security: bool,
    /// `rolled_back` (to `to`), `disabled`, or none (a warning only).
    pub action: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

/// `POST /api/admin/apps/{id}/install`: add or update; no version means the recommended one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppInstallRequest {
    #[serde(default)]
    pub version: Option<String>,
}

/// `PUT /api/admin/apps/{id}/settings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppSettingsRequest {
    #[serde(default)]
    pub auto_update: Option<bool>,
    /// `true` disables the app (hidden, not served); `false` enables it again.
    #[serde(default)]
    pub disabled: Option<bool>,
    /// File types the sideloaded app should open (lower-case suffixes without a dot).
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    #[serde(default)]
    pub grants: Option<Vec<String>>,
    /// Make this app the default handler for its types even if an official app already claims them.
    #[serde(default)]
    pub claim_defaults: Option<bool>,
    /// The admin confirmed a file-type conflict (or overwriting an official app).
    #[serde(default)]
    pub confirm_conflicts: Option<bool>,
    /// Isolation mode for a sideload: `sandbox`, `regular` or `domain`.
    #[serde(default)]
    pub isolation: Option<String>,
    /// Extra confirmation required to choose or switch to `regular` isolation.
    #[serde(default)]
    pub confirm_regular: Option<bool>,
}

/// A source the server can poll for new versions of a sideloaded app.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSource {
    /// `github` or `manifest`.
    pub kind: String,
    /// GitHub `owner/repo` or the https manifest URL.
    pub url: String,
}

/// One row of the app-management audit log.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEvent {
    pub id: i64,
    pub at: i64,
    pub actor: String,
    /// `install`, `update`, `rollback`, `disable`, `enable`, `remove`, `settings` or `source`.
    pub action: String,
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Metadata for a Danger-zone zip or source install (the zip is a separate part).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SideloadRequest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub blurb: String,
    #[serde(default)]
    pub bridge: bool,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub grants: Vec<String>,
    /// The admin confirmed the unverified-app warning.
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub confirm_conflicts: bool,
    #[serde(default)]
    pub claim_defaults: bool,
    #[serde(default)]
    pub source: Option<AppSource>,
    /// Isolation mode: `sandbox` (default), `regular` or `domain`.
    #[serde(default)]
    pub isolation: String,
    /// Extra confirmation required when `isolation` is `regular`.
    #[serde(default)]
    pub confirm_regular: bool,
}

/// A file type another app already opens.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TypeConflict {
    pub ext: String,
    pub app: String,
    pub title: String,
    pub official: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<TypeConflict>,
}

/// `GET /api/admin/updates`: the Updates page (super admin).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminUpdates {
    pub server: ServerUpdate,
    pub apps: Vec<AppUpdate>,
    pub registry: RegistryStatus,
    /// The update or rollback running now (until the server restarts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<UpdateJob>,
    /// The last update; Roll back undoes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<UpdateRecord>,
    /// Database snapshots, newest first.
    #[serde(default)]
    pub backups: Vec<BackupInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerUpdate {
    /// The running artcraftCloud.
    pub installed: String,
    /// The newest release the signed registry allows.
    pub latest: Option<String>,
    /// `latest` when it is newer than `installed`.
    pub update: Option<String>,
    /// The image Update pulls, `ghcr.io/gheiler/artcraft-cloud:<version>@sha256:…`.
    pub reference: Option<String>,
    /// How the server is replaced: `compose` (the host helper of the cloud-init recipe does it),
    /// `kubernetes` (Helm chart or manifest) or `manual`; for the last two the page shows the command.
    pub mode: String,
    /// An update or rollback handed to the host helper and not finished yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// What the host helper last reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HostStatus>,
}

/// `updates/status.json`, written by the host helper.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostStatus {
    pub id: String,
    /// `running`, `done`, `failed` or `reverted` (the new version did not come up; the old one runs).
    pub state: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppUpdate {
    pub id: String,
    pub title: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    /// The version Update installs, when it is newer.
    pub update: Option<String>,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default)]
    pub can_roll_back: bool,
    #[serde(default)]
    pub in_registry: bool,
    #[serde(default)]
    pub unverified: bool,
    /// The app has a connected source (a sideload), so Versions and auto-update apply.
    #[serde(default)]
    pub has_source: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<AdminVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<AppJob>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateJob {
    /// `update` or `rollback`.
    pub action: String,
    /// `backup`, `apps`, `server` (handed to the host; it restarts the server), `done` or `failed`.
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub done: bool,
    pub started: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateRecord {
    pub id: String,
    pub at: i64,
    pub by: String,
    /// The backup taken first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    pub server_from: String,
    /// Set when the server was updated too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_to: Option<String>,
    #[serde(default)]
    pub apps: Vec<AppChange>,
    #[serde(default)]
    pub rolled_back: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppChange {
    pub id: String,
    pub title: String,
    pub from: Option<String>,
    pub to: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupInfo {
    pub id: String,
    pub at: i64,
    /// The artcraftCloud version that wrote it.
    pub version: String,
    pub bytes: u64,
}

/// `POST /api/admin/updates/rollback`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRollbackRequest {
    /// Also put back the database from the backup taken before the update (needs the server to be
    /// rolled back too; changes made since are lost).
    #[serde(default)]
    pub restore_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthBody {
    pub status: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetRoleRequest {
    /// `admin` or `user`.
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// Usernames of the members.
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateGroupRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupMemberRequest {
    pub username: String,
}

/// Who a file can be shared with: every other enabled account, and every group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Directory {
    pub users: Vec<DirectoryUser>,
    pub groups: Vec<DirectoryGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectoryUser {
    pub username: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectoryGroup {
    pub name: String,
    pub members: usize,
}

/// What `GET /api/files/kind` found out about a file from its content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct FileKind {
    /// App id that should open it, when the content says so (for example a LightCraft library backup zip).
    pub app: Option<String>,
    /// Short label of what the file is, for example `LightCraft library backup`.
    pub label: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> registry::Registry {
        serde_json::from_str(include_str!("../../../registry/apps.json"))
            .expect("registry/apps.json parses")
    }

    #[test]
    fn the_registry_snapshot_is_valid_and_extensions_belong_to_one_app() {
        let reg = snapshot();
        reg.validate().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for app in &reg.apps {
            // An app opens documents exactly when it speaks the host bridge (MailCraft opens none).
            assert_eq!(app.extensions.is_empty(), !app.bridge, "{}", app.id);
            for ext in &app.extensions {
                assert!(seen.insert(ext.clone()), "{ext} is claimed twice");
                assert_eq!(ext, &ext.to_ascii_lowercase());
            }
            assert!(
                app.target("0.1.0").is_some(),
                "{} has an installable version",
                app.id
            );
        }
    }

    #[test]
    fn standalone_apps_are_offered_but_not_installed_by_default() {
        let reg = snapshot();
        for id in [
            "designcraft",
            "effectcraft",
            "soundcraft",
            "texturecraft",
            "materialcraft",
            "craft-anything",
            "chromaforge",
        ] {
            let app = reg
                .app(id)
                .unwrap_or_else(|| panic!("{id} is in the registry"));
            assert!(!app.bridge, "{id} has no host bridge");
            assert!(
                !app.default_install,
                "{id} is installed only when an admin adds it"
            );
            assert!(app.extensions.is_empty(), "{id} opens no drive files");
            assert!(runs_standalone(&app.id, app.bridge), "{id} is standalone");
            assert!(
                app.versions.iter().all(|v| v.signed != "none"),
                "{id} releases are signed by their publisher"
            );
        }
        // MailCraft has no host bridge either, but it is the mail client, not a standalone file app.
        let mail = reg.app("mailcraft").unwrap();
        assert!(!mail.bridge && !runs_standalone(&mail.id, mail.bridge));
        assert!(!runs_standalone("wordcraft", true));
        // Every default app speaks the host bridge or is the mail client.
        for app in reg.apps.iter().filter(|a| a.default_install) {
            assert!(!runs_standalone(&app.id, app.bridge), "{}", app.id);
        }
    }

    #[test]
    fn names_pick_the_app() {
        let apps: Vec<CraftApp> = snapshot()
            .apps
            .iter()
            .map(|a| {
                CraftApp::leak(&AppStatus {
                    id: a.id.clone(),
                    title: a.title.clone(),
                    blurb: a.blurb.clone(),
                    extensions: a.extensions.clone(),
                    defaults: a.extensions.clone(),
                    author_query: a.author_query,
                    chrome_query: a.chrome_query,
                    bridge: a.bridge,
                    ..AppStatus::default()
                })
            })
            .collect();
        let app_for_name = |name: &str| app_for_name_in(&apps, name).map(|a| a.id);
        assert_eq!(app_for_name("Notes.DOCX"), Some("wordcraft"));
        assert_eq!(app_for_name("sheet.xlsx"), Some("gridcraft"));
        assert_eq!(app_for_name("deck.deckcraft"), Some("deckcraft"));
        assert_eq!(app_for_name("a.pdf"), Some("pdfcraft"));
        assert_eq!(app_for_name("plan.dxf"), Some("cadcraft"));
        assert_eq!(app_for_name("ui.figcraft"), Some("figcraft"));
        assert_eq!(app_for_name("photo.JPEG"), Some("lightcraft"));
        assert_eq!(app_for_name("cut.fcproj"), Some("filmcraft"));
        assert_eq!(app_for_name("Holidays.ICS"), Some("calendarcraft"));
        assert!(app_for_name("archive.zip").is_none());
        assert!(app_for_name(".docx").is_none());
    }

    #[test]
    fn conflict_names_keep_the_extension() {
        assert_eq!(conflict_copy_name("Report.docx", 1), "Report (copy).docx");
        assert_eq!(
            conflict_copy_name("dir/Report.docx", 2),
            "Report (copy 2).docx"
        );
        assert_eq!(conflict_copy_name("README", 1), "README (copy)");
    }
}
