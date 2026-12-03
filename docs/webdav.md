# Connect to your computer (WebDAV)

artcraftCloud serves each person's files at `/dav/` with HTTP Basic authentication. The shell has a **Connect to your computer** page (`/connect`) with the exact address, the username, app passwords, and copy-paste steps for macOS, Windows, Linux, iPhone and iPad, and Android, plus a two-way sync snippet for rclone.

Open it from My files, from the computer icon next to Sign out, or from Settings.

## Address

```
https://<your host>/dav/
```

Finder and many Linux file managers also accept:

```
davs://<your host>/dav/
```

The username is the artcraftCloud username (not the email address). A trailing slash on the collection is fine; both `/dav` and `/dav/` work.

## App passwords

On the Connect page, create an **app password**, copy it (it is shown only once), and use it in Finder or the sync app. The secret is stored as argon2id, like the sign-in password, and keeps working if that password changes. Revoke it if a computer is lost. You can keep up to 10. The sign-in password still works for WebDAV, but an app password is the better choice so a desktop client never holds the account password.

## macOS Finder

1. Go ▸ Connect to Server (Command-K).
2. Paste `davs://<host>/dav/` (or the `https://` form if the dialog asks for it).
3. Sign in with the username and an app password. You can save it in the keychain.
4. The folder appears under Locations in the sidebar.

Finder talks WebDAV class 2 (LOCK/UNLOCK). artcraftCloud supports exclusive and shared write locks so Finder can save.

## Windows File Explorer

1. This PC ▸ Map network drive, and paste the `https://<host>/dav/` address.
2. Tick “Connect using different credentials”, then sign in with the username and an app password.
3. The **WebClient** service must be running (`services.msc` ▸ WebClient). Windows only sends Basic authentication over **HTTPS**.

Mapping often fails even when the server is fine. [RaiDrive](https://www.raidrive.com), [Cyberduck](https://cyberduck.io) or rclone are more reliable than File Explorer.

## Linux

- **GNOME Files:** Other Locations ▸ Connect to Server, then `davs://<host>/dav/`.
- **KDE Dolphin:** paste the same address in the address bar.
- **davfs2:**

```sh
sudo mkdir -p /mnt/artcraft
# /etc/davfs2/secrets (mode 600):
# https://<host>/dav/ <username> <app-password>
sudo mount -t davfs https://<host>/dav/ /mnt/artcraft
```

## iPhone and iPad

In the Files app, open the ⋯ menu, then **Connect to Server** (on some versions this is under Browse). Paste `https://<host>/dav/` and sign in. The server appears under Shared. Other apps (Documents by Readdle, for example) use the same address.

## Android

The system Files app has no WebDAV client. Use FolderSync, Solid Explorer, WebDAV Provider, or rclone in Termux, with the same address, username and app password.

## Two-way sync

A mounted folder is live, but it is not a backup, and some apps dislike working on a network drive. For a real two-way copy on the computer, use [rclone bisync](https://rclone.org/bisync/), or a sync client such as Cyberduck, Mountain Duck or WinSCP.

The Connect page fills this in with your address and username:

```sh
rclone config create artcraft webdav url https://<host>/dav/ vendor nextcloud user <username> pass '<app-password>'

mkdir -p ~/ArtcraftCloud
# First time:
rclone bisync ~/ArtcraftCloud artcraft: --resync
# Every later sync:
rclone bisync ~/ArtcraftCloud artcraft:
```

`vendor nextcloud` is only there so rclone treats modification times as supported, which bisync needs; the server is not Nextcloud. On rclone 1.66 or newer you can add `--create-empty-src-dirs --compare size,modtime --resilient`. If both sides change the same file, rclone keeps both and names one with a conflict suffix. A scheduled task or `cron` job can run the second command.

## Server notes

- **TLS:** put the site behind HTTPS (the VPS recipe does this with Caddy). Windows File Explorer will not send a password over plain HTTP.
- **Methods:** `OPTIONS`, `GET`, `HEAD`, `PUT`, `DELETE`, `MKCOL`, `COPY`, `MOVE`, `PROPFIND`, `PROPPATCH`, `LOCK`, `UNLOCK`. Unauthenticated `OPTIONS` is allowed so clients can discover the server. `DAV` is advertised as `1,2`.
- **PUT** overwrites unless the client sends `If-Match`. A missing `Content-Length` on GET or PROPFIND is a common Finder failure; both set it.
- **Locks** live in memory in the artcraftCloud process and expire (default 10 minutes, cap 1 hour). They are not shared across several processes.
- **Limits:** the same upload limit as the drive (`ARTCRAFT_MAX_UPLOAD_MB`, 512 MB in the image by default). Failed WebDAV sign-ins are rate limited per username (20 per 10 minutes); a successful connection is not.
- Mail and calendar on Stalwart use a different path (`/caldav/`, IMAP). They are not this drive.
