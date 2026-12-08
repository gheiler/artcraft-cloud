//! `artcraft-cloud updates …`: what the host helper of the cloud-init recipe (`update.sh`) runs,
//! from the image that is running now, before it replaces the server.

use std::path::Path;

use artcraft_cloud_server::registry::{
    self, unix_now, BUILTIN_KEYS, DEFAULT_URL, EMBEDDED_JSON, EMBEDDED_SIG, USER_AGENT,
};
use artcraft_cloud_server::updates;
use artcraft_cloud_types::registry::Registry;

fn builtin_keys() -> Vec<String> {
    BUILTIN_KEYS.iter().map(|k| k.to_string()).collect()
}

async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|err| err.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("{url}: {err}"))?;
    if !response.status().is_success() {
        return Err(format!("{url}: {}", response.status()));
    }
    Ok(response
        .bytes()
        .await
        .map_err(|err| err.to_string())?
        .to_vec())
}

/// `updates check-request FILE`: exit 0 and print `KEY=value` lines (id, action, version,
/// reference, restore_backup) only when the request names the official image by a digest that the
/// newest validly signed registry (built-in keys only) allows. Registries considered: the one built
/// into this binary, the server's cached copy (`--registry-dir`) and, unless `--offline`, the one
/// on GitHub. Anything the server wrote is checked, never trusted.
pub async fn check_request(
    file: &Path,
    registry_dir: Option<&Path>,
    offline: bool,
) -> Result<(), String> {
    let bytes = std::fs::read(file).map_err(|err| format!("{}: {err}", file.display()))?;
    let keys = builtin_keys();
    let mut found: Vec<Registry> = Vec::new();
    let mut note = |what: &str, result: Result<Registry, String>| match result {
        Ok(reg) => found.push(reg),
        Err(err) => eprintln!("{what}: not used ({err})"),
    };
    note(
        "built-in registry",
        registry::verify(EMBEDDED_JSON, EMBEDDED_SIG, &keys),
    );
    if let Some(dir) = registry_dir {
        let json = std::fs::read(dir.join("apps.json")).map_err(|e| e.to_string());
        let sig = std::fs::read_to_string(dir.join("apps.json.sig")).map_err(|e| e.to_string());
        note(
            "cached registry",
            json.and_then(|j| sig.and_then(|s| registry::verify(&j, &s, &keys))),
        );
    }
    if !offline {
        let json = fetch(DEFAULT_URL).await;
        let sig = fetch(&format!("{DEFAULT_URL}.sig"))
            .await
            .and_then(|s| String::from_utf8(s).map_err(|e| e.to_string()));
        note(
            "registry on GitHub",
            json.and_then(|j| sig.and_then(|s| registry::verify(&j, &s, &keys))),
        );
    }
    let req = updates::check_request(&bytes, &found, unix_now())?;
    println!("id={}", req.id);
    println!("action={}", req.action);
    println!("version={}", req.version);
    println!("reference={}", req.reference);
    println!("restore_backup={}", req.restore_backup.unwrap_or_default());
    Ok(())
}
