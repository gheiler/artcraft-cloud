# artcraftCloud Desktop

One app for macOS, Windows and Linux that does two independent things. You pick one or both on the
first start and can change it later (About tab):

- **Connect to a server** ([#27](https://github.com/gheiler/artcraft-cloud/issues/27)): keep folders
  on this computer in two-way sync with any artcraftCloud (a VPS, a NAS, or the server below), over
  WebDAV with an app password.
- **Run on this computer** ([#26](https://github.com/gheiler/artcraft-cloud/issues/26)): the
  artcraftCloud server itself, inside the app, at `http://127.0.0.1:8080`. No VPS, no Docker.

Docker, Compose, Helm and the cloud-init recipe stay the way to run artcraftCloud on servers and NAS
boxes; the desktop app does not replace them.

![First start](screenshots/desktop-welcome.png)

## Install

Download the file for your system from the [releases](https://github.com/gheiler/artcraft-cloud/releases)
(`artcraft-cloud-desktop-<version>-macos-arm64.zip`, `-windows-x86_64.zip`, `-linux-x86_64.tar.gz`).
Every pull request also builds them (Actions › Desktop › Artifacts).

- **macOS**: unzip and move *artcraftCloud.app* to Applications. The app is not signed or notarized
  yet, so the first time right-click it › *Open* › *Open* (or `xattr -dr com.apple.quarantine
  /Applications/artcraftCloud.app`).
- **Windows**: unzip anywhere and run `artcraft-cloud-desktop.exe`. SmartScreen asks once because
  the program is not signed yet (*More info* › *Run anyway*).
- **Linux**: unpack and run `./artcraft-cloud-desktop`. It needs GTK 3 and, for the tray icon,
  libayatana-appindicator (`sudo apt install libgtk-3-0 libayatana-appindicator3-1 libxdo3`). GNOME
  shows tray icons only with the *AppIndicator* extension. `artcraft-cloud-desktop.desktop` in the
  archive adds it to the app menu.

The app lives in the tray (menu bar on macOS). Closing the window keeps it running; **Quit** in the
tray menu stops syncing and the server cleanly.

## Sync

![Sync settings](screenshots/desktop-sync.png)

1. On the server, open **Connect to your computer** (`/connect`) and make an **app password**.
2. In the app's **Sync** tab enter the server's address (`https://cloud.example.com`; `/dav/` is
   added for you), your username and the app password, and press **Check and load folders**.
3. Choose a local folder (`~/artcraftCloud` is suggested) and either **Everything** or **Only these
   folders** (each chosen server folder gets a folder of the same name inside the local one).
4. **Save and start syncing**.

The tray icon shows the state (green: up to date, blue: syncing, amber: paused or offline, red: an
error) and its menu has **Sync now**, **Pause/Resume sync**, **Open synced folder** and **Open
artcraftCloud in the browser**.

### How it works

Each pass compares three views of every path: the local folder now, the server now (a WebDAV
`PROPFIND`), and both as they were after the last successful sync, kept in a small SQLite file
(`sync-state.sqlite` in the app's data folder). The server side changed when its **ETag** changed; a
local file changed when its size or modification time changed **and** its content hash differs (so
re-saving the same bytes or touching a file uploads nothing).

| on this computer | on the server | result |
|---|---|---|
| changed | unchanged | uploaded, with `If-Match` so a server edit made meanwhile is caught |
| unchanged | changed | downloaded to a hidden `.~acsync-….part` file, then renamed into place |
| deleted | unchanged | deleted on the server, which puts it in the **trash** (30 days) |
| unchanged | deleted | deleted here (the server's trash still has it) |
| changed | changed | **both kept**: yours becomes `name (conflict 2026-12-17 143005).ext`, next to the server's version, on both sides |
| deleted | changed | the server's version comes back (an edit beats a delete) |
| changed | deleted | yours is uploaded again (an edit beats a delete) |

- A pass starts right after you save something in the folder (file watcher, after a second of
  quiet), every 30 seconds for changes on the server (configurable), and on **Sync now**.
- **Offline**: a pass that cannot reach the server stops and leaves everything as it was. Work done
  offline is simply "different from the last sync", so nothing has to be queued and nothing is lost:
  the next pass after reconnecting uploads, downloads and makes conflict copies as above.
- Whole folders deleted on one side are deleted on the other in one step (one item in the trash).
  A folder deleted on the server while you added files to it here is recreated with only your new
  files.
- If the local folder disappears (an unplugged drive, a moved folder) or a chosen server folder is
  deleted, sync stops with a message instead of deleting the other side.
- Not synced: `.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, Office lock files (`~$*`),
  symbolic links, and names that are not valid UTF-8. A file on one side with a folder of the same
  name on the other is reported and skipped.
- Renaming a file is a delete plus an upload (the old name goes to the server's trash).
- The app password is stored in the **system keychain** (macOS Keychain, Windows Credential Manager,
  Secret Service on Linux). Without one (a headless Linux box) it goes to `secrets.json` next to the
  settings, readable only by you, and the Sync tab says so. It is never in `settings.json`.

## Run on this computer

![Local server](screenshots/desktop-server.png)

Press **Start** (or let it start with the app). The server is the same code as the Docker image,
running inside the app, so everything works as on a VPS: files, sharing, apps, WebDAV.

- **Address**: `http://127.0.0.1:8080`, or the next free port if 8080 is taken. **Open in browser**
  opens it.
- **First sign-in**: user `admin` with a password the app makes on the first start, shown (hidden
  until **Show**) and copyable in the tab, and kept in the keychain. Change it on the web afterwards.
- **Data** (database, apps, files) is in the app's data folder (`server/`), or a folder you choose.
  The default ArtCraft apps are downloaded and signature-checked on the first start, as on a server.
- **Stopping** (Stop, Quit, or shutting down) finishes requests in flight and closes the database.
  Nothing of the server runs while it is stopped or when the mode is off.
- **Start at login**: *Open artcraftCloud Desktop when I sign in* starts the app hidden in the tray
  (LaunchAgent on macOS, the Run key on Windows, `~/.config/autostart` on Linux).
- **Mail is off** by default (home connections can rarely send mail). A Stalwart server can still
  be connected under Settings › Mail on the web; *Mail server* pre-fills its address.
- **S3 bucket**: optional, like on a VPS: sign in, open **Storages** in the admin menu and add the
  bucket ([storage.md](storage.md)). **Open Storages** goes there.
- **Use it for sync**: *Use the server running on this computer* in the Sync tab fills in its address.

### Other devices

- **Home network**: tick *Allow phones and computers on my home network*; the server then listens on
  all interfaces and the tab shows its address (`http://192.168.1.20:8080`). Plain http: only do
  this on a network you trust.
- **From anywhere**, without opening ports: run a tunnel in front of it and put its https address in
  *Public address* (then restart the server, so cookies become secure and links use it):
  - Tailscale, your own devices only: `tailscale serve --bg 8080`
  - Tailscale Funnel, a public link: `tailscale funnel --bg 8080`
  - Cloudflare quick tunnel: `cloudflared tunnel --url http://127.0.0.1:8080`

  The tab shows these with the real port and whether `tailscale` / `cloudflared` are installed.
  The server is only reachable while this computer is awake and the app runs.

## Where things are

| | macOS | Windows | Linux |
|---|---|---|---|
| settings | `~/Library/Application Support/dev.artcraft.artcraftCloud/settings.json` | `%APPDATA%\artcraft\artcraftCloud\config\settings.json` | `~/.config/artcraftcloud/settings.json` |
| sync state, server data | `~/Library/Application Support/dev.artcraft.artcraftCloud/` | `%LOCALAPPDATA%\artcraft\artcraftCloud\data\` | `~/.local/share/artcraftcloud/` |

`ARTCRAFT_DESKTOP_HOME=/some/folder` keeps everything in one folder instead (portable use, tests).
`ARTCRAFT_LOG=debug` shows more in the terminal.

## Architecture

```
artcraft-cloud-desktop (crates/desktop)      window (egui/eframe), tray (tray-icon), keychain (keyring),
        │                                     start at login (auto-launch), folder picker (rfd)
        ▼
artcraft-cloud-desktop-core (crates/desktop-core)   no GUI dependencies, tested on every OS in CI
   ├─ sync/    engine (one pass), runner (watcher + timer + commands), state (SQLite)
   ├─ dav.rs   WebDAV client: PROPFIND, GET, PUT with If-Match, DELETE, MKCOL
   ├─ local.rs the server in-process: Config::from_vars + bootstrap + serve_until
   └─ settings.rs, secrets.rs
        │
        ▼
artcraft-cloud-server (crates/server)        unchanged except two additions: Config::from_vars
                                             (settings without environment variables) and serve_until
                                             (a stop signal other than Ctrl-C/SIGTERM)
```

Both desktop crates are workspace members but not default members: `cargo build` at the root, the
Docker image (`cargo build -p artcraft-cloud`) and the Helm chart never build them or their GUI
dependencies. The main CI job tests `desktop-core` with the rest of the workspace; the **Desktop**
workflow (`.github/workflows/desktop.yml`) checks, tests and packages both crates on Linux, macOS and
Windows, and attaches the packages to each new GitHub release.

## Build from source

```sh
# Linux only: GTK, appindicator, xdo and D-Bus headers
sudo apt install pkg-config libgtk-3-dev libayatana-appindicator3-dev libxdo-dev libdbus-1-dev
(cd crates/shell && trunk build --release)       # the web UI the local server serves
cargo run -p artcraft-cloud-desktop
cargo test -p artcraft-cloud-desktop-core        # sync engine and local server, against a real server
```

A development build finds the web UI in `crates/shell/dist`; a package carries it as `shell/` next
to the program (`Contents/Resources/shell` in the macOS app). `ARTCRAFT_SHELL_DIR` overrides both.

## Not done yet

- Signed and notarized macOS app, signed Windows installer (MSI) and Linux AppImage/deb.
- A download button in the deploy wizard (artcraft-cloud-web).
- An outgoing SMTP relay setting for the local server (the server has no relay option yet).
- Faster folder renames (detected as a rename instead of delete + upload), large-file resume, and
  per-file progress in the tray.
