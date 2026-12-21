//! artcraftCloud running inside the desktop app (#26): same server as the Docker image, started
//! from a button, on `127.0.0.1` unless you allow the local network.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use artcraft_cloud_server::{bootstrap, serve_until, Config};

#[derive(Debug, Clone)]
pub struct LocalServerOptions {
    pub data_dir: PathBuf,
    /// Preferred port; a free one is used when it is taken. 0 for any free port.
    pub port: u16,
    /// Listen on all interfaces (phones and other computers at home) instead of this computer only.
    pub allow_lan: bool,
    /// The web UI's files (`crates/shell/dist` in a build, `shell/` next to the app in a package).
    pub shell_dir: PathBuf,
    pub admin_user: String,
    /// Used to create the admin account on the first start only.
    pub admin_password: String,
    /// The address used from outside (Tailscale, Cloudflare Tunnel), if any.
    pub public_url: Option<String>,
    /// A mail server to suggest in Settings › Mail; mail stays off without one.
    pub mail_url: Option<String>,
    /// Do not install the default ArtCraft apps (tests, offline).
    pub skip_app_sync: bool,
}

pub struct LocalServer {
    addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    data_dir: PathBuf,
}

impl std::fmt::Debug for LocalServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl LocalServer {
    /// Bind, open (or create) the data folder and serve. Returns once requests are answered.
    pub async fn start(opts: LocalServerOptions) -> Result<Self, String> {
        std::fs::create_dir_all(&opts.data_dir)
            .map_err(|e| format!("cannot create {}: {e}", opts.data_dir.display()))?;
        let ip = if opts.allow_lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let listener = match tokio::net::TcpListener::bind(SocketAddr::new(ip, opts.port)).await {
            Ok(l) => l,
            Err(err) if opts.port != 0 => {
                tracing::info!(port = opts.port, error = %err, "port taken, using a free one");
                tokio::net::TcpListener::bind(SocketAddr::new(ip, 0))
                    .await
                    .map_err(|e| format!("cannot listen: {e}"))?
            }
            Err(err) => return Err(format!("cannot listen: {err}")),
        };
        let addr = listener.local_addr().map_err(|e| e.to_string())?;

        let mut vars: HashMap<&str, String> = HashMap::new();
        vars.insert("ARTCRAFT_DATA", opts.data_dir.display().to_string());
        vars.insert("ARTCRAFT_LISTEN", addr.to_string());
        vars.insert("ARTCRAFT_SHELL_DIR", opts.shell_dir.display().to_string());
        vars.insert("ARTCRAFT_ADMIN_USER", opts.admin_user.clone());
        vars.insert("ARTCRAFT_ADMIN_PASSWORD", opts.admin_password.clone());
        // Plain http on this computer or the home network; https comes from a tunnel in front.
        let secure = opts
            .public_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://"));
        vars.insert(
            "ARTCRAFT_COOKIE_SECURE",
            if secure { "1" } else { "0" }.into(),
        );
        // No mail server at home by default: do not try to make mailboxes.
        vars.insert(
            "ARTCRAFT_MAIL_AUTO",
            if opts.mail_url.is_some() { "1" } else { "0" }.into(),
        );
        if let Some(url) = &opts.public_url {
            vars.insert("ARTCRAFT_PUBLIC_URL", url.clone());
        }
        if let Some(url) = &opts.mail_url {
            vars.insert("ARTCRAFT_MAIL_URL", url.clone());
        }
        if opts.skip_app_sync {
            vars.insert("ARTCRAFT_SKIP_APP_SYNC", "1".into());
        }
        let config = Config::from_vars(|key| vars.get(key).cloned()).map_err(|e| e.to_string())?;
        let boot = tokio::task::spawn_blocking(move || bootstrap(&config))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("cannot open the server's data: {e}"))?;

        let (shutdown, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_until(boot.state, listener, async move {
            let _ = rx.await;
        }));
        let server = Self {
            addr,
            shutdown: Some(shutdown),
            task: Some(task),
            data_dir: opts.data_dir,
        };
        server.wait_ready(Duration::from_secs(20)).await?;
        Ok(server)
    }

    async fn wait_ready(&self, limit: Duration) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + limit;
        let url = format!("{}readyz", self.url());
        let http = reqwest::Client::new();
        loop {
            if let Ok(r) = http.get(&url).send().await {
                if r.status().is_success() {
                    return Ok(());
                }
            }
            if tokio::time::Instant::now() > deadline {
                return Err("the server did not become ready".into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The address on this computer, `http://127.0.0.1:8080/`.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.addr.port())
    }

    /// The address for other devices on the home network, when that is allowed.
    pub fn lan_url(&self) -> Option<String> {
        if !self.addr.ip().is_unspecified() {
            return None;
        }
        lan_ip().map(|ip| format!("http://{ip}:{}/", self.addr.port()))
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// Whether the server task is still running.
    pub fn is_running(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Stop accepting, finish requests in flight (up to 10 s), close the database.
    pub async fn stop(mut self) -> Result<(), String> {
        self.shutdown_inner().await
    }

    async fn shutdown_inner(&mut self) -> Result<(), String> {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let Some(mut task) = self.task.take() else {
            return Ok(());
        };
        match tokio::time::timeout(Duration::from_secs(10), &mut task).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(e.to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => {
                task.abort();
                Err("requests were still running after 10 s; stopped anyway".into())
            }
        }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// This computer's address on the home network (no packet is sent).
pub fn lan_ip() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// A new admin password that passes the server's password rules.
pub fn generate_admin_password() -> String {
    use rand::Rng;
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    loop {
        let raw: String = (0..20)
            .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
            .collect();
        // Groups of five are easier to read out and type: abcde-fghij-…
        let password = raw
            .as_bytes()
            .chunks(5)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("-");
        if artcraft_cloud_server::check_password_policy(&password).is_ok() {
            return password;
        }
    }
}

/// Tunnel tools found on this computer, for the "Reach it from anywhere" guidance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TunnelTools {
    pub tailscale: Option<PathBuf>,
    pub cloudflared: Option<PathBuf>,
}

pub fn find_tunnel_tools() -> TunnelTools {
    TunnelTools {
        tailscale: find_program(&[
            "tailscale",
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ]),
        cloudflared: find_program(&["cloudflared"]),
    }
}

fn find_program(names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let candidate = PathBuf::from(name);
        if candidate.is_absolute() {
            if candidate.is_file() {
                return Some(candidate);
            }
            continue;
        }
        let path = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path) {
            for ext in ["", ".exe"] {
                let full = dir.join(format!("{name}{ext}"));
                if full.is_file() {
                    return Some(full);
                }
            }
        }
    }
    None
}

/// The commands that put the local server on a tunnel, for the guidance panel.
pub fn tunnel_commands(port: u16) -> Vec<(&'static str, String)> {
    vec![
        (
            "Tailscale (your devices only)",
            format!("tailscale serve --bg {port}"),
        ),
        (
            "Tailscale Funnel (public link)",
            format!("tailscale funnel --bg {port}"),
        ),
        (
            "Cloudflare quick tunnel",
            format!("cloudflared tunnel --url http://127.0.0.1:{port}"),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_passwords_pass_the_policy() {
        for _ in 0..20 {
            let p = generate_admin_password();
            assert!(
                artcraft_cloud_server::check_password_policy(&p).is_ok(),
                "{p}"
            );
            assert_eq!(p.len(), 23);
        }
    }

    #[test]
    fn tunnel_commands_use_the_port() {
        assert!(tunnel_commands(8123)
            .iter()
            .all(|(_, c)| c.contains("8123")));
    }
}
