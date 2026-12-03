# Files in an S3-compatible bucket

By default artcraftCloud keeps everyone's files as plain folders on the server's disk. You can
instead keep them in an **S3-compatible bucket** (Hetzner Object Storage, Backblaze B2, Wasabi,
MinIO, Amazon S3, or anything that speaks the S3 API). It is optional, off by default, and changes
nothing for people: sharing, trash, WebDAV, zip downloads and the apps work as before.

How it fits together:

```
 artcraftCloud ── reads and writes a folder ──▶ /mnt/storage ◀── rclone mount ──▶ your bucket
 (no keys)                                       (FUSE)          (holds the keys)
```

- A small **rclone** container mounts the bucket as a folder. It is the only part that holds the
  access keys. artcraftCloud sees an ordinary directory, and its permissions are unchanged: nobody
  but the server talks to the bucket, and each person's folder is a key prefix
  (`files/<user id>/…`) that only the server can reach.
- `files/`, `trash/` and `tmp/` all live in the bucket, so a move to the trash or a restore is a
  rename inside one file system, exactly as on disk.
- The database (`db.sqlite`), `secret.key` and the installed apps stay on the server's disk
  (the `data` volume). They are small and need a real file system. **Back them up as before**; the
  bucket alone does not contain accounts, shares or settings.
- The server refuses to start (and `/readyz` answers 503) while `ARTCRAFT_STORAGE=s3` and nothing
  from the bucket is mounted on the storage folder. Files can therefore never end up on the host's
  disk by accident because the mount was down.

## Why rclone mount

I compared three ways to turn a bucket into a folder, on a box with a local MinIO, with a 100 MB
file, a 500-file folder and the whole test list below:

| | rclone `mount` with the VFS cache | JuiceFS | s3fs / mount-s3 / geesefs |
|---|---|---|---|
| Objects in the bucket | **your files under their own names** (`files/1/docs/a.txt`) | opaque chunks (`chunks/0/0/100_0_8`); names only in a metadata database | your files, by name |
| Extra service to run and back up | none | a metadata database (SQLite, Redis, …) that **is** your file tree | none |
| Folder rename | server-side copy + delete of every object below it (35 ms for 3 files, 0.5 s for 500, local MinIO) | O(1), 2 ms | copy + delete, or not supported |
| Files written then renamed (uploads go through `tmp/`) | one upload, under the final key | one upload | depends; several lack rename or append |
| Memory | ~80–120 MB for rclone with the settings below | ~80 MB + ~135 MB | small to medium |
| Lose the host, keep the bucket | everything is still there, readable by any S3 tool | **nothing is readable** without the metadata database | everything is there |

rclone wins on what matters for a file server people own: the bucket stays a plain, portable copy of
the files (you can browse it in the provider's console, move it with `rclone copy`, or point a
second tool at it), there is no extra database to lose, and with `--vfs-cache-mode full` it gives
the server a real POSIX file system (rename, partial writes, `fsync`, seek for zip streaming).
JuiceFS has the better rename, but renaming a big folder is rare here, and its price is that the
bucket is unreadable without its database. Mounts that skip a write cache (plain s3fs, mount-s3)
cannot reopen a file for writing, which the upload path and WebDAV need.

rclone is pinned (`docker.io/rclone/rclone:1.76.0`) in the recipe, compose file and chart.

## Set up

You need a bucket, and an access key that can list, read, write and delete in it. A bucket of its
own is best; to share one, set a **prefix** and the files stay inside that folder.

### On a server with the cloud-init recipe

Add to `/opt/artcraft/.env` (the recipe leaves the lines empty; they are in the file already when
you set the options in the deploy wizard on artcraftcloud.com):

```
ARTCRAFT_STORAGE=s3
ARTCRAFT_S3_ENDPOINT=fsn1.your-objectstorage.com     # https:// is added; use http://host:port for a local MinIO
ARTCRAFT_S3_REGION=fsn1                               # optional for some providers
ARTCRAFT_S3_BUCKET=my-artcraft-files
ARTCRAFT_S3_PREFIX=                                   # optional folder inside the bucket
ARTCRAFT_S3_ACCESS_KEY_ID=…
ARTCRAFT_S3_SECRET_ACCESS_KEY=…
ARTCRAFT_S3_CACHE_SIZE=5G                             # see "Cache" below
```

then `bash /opt/artcraft/install.sh`. The script checks the values, then tries the bucket (list,
write and delete one small marker) before it starts anything and stops with a clear message if
that fails. `.env` is `0600`, root only; the keys are never written to the install log, shown by
the script, or given to the artcraftCloud container (only to the storage container).

If you paste the recipe into a host's "user data" box (or the artcraftcloud.com wizard does it for
you), the keys are part of that user data, and hosts keep user data: in the project, on the server
in `/var/lib/cloud` (root only) and, on many, at a metadata address the server can read. So make an
access key **limited to this one bucket**, and rotate it if the recipe ever leaves your hands. To keep
the keys out of the user data altogether, leave the two key lines empty in the recipe: the first start then stops
with a message asking for them; add them to `/opt/artcraft/.env` over SSH and run
`bash /opt/artcraft/install.sh` again.

### With Docker Compose

Put the same variables in `.env` (`chmod 600 .env`) and run:

```sh
docker compose -f compose.yaml -f compose.s3.yaml up -d
```

[`compose.s3.yaml`](../compose.s3.yaml) adds the storage container and points artcraftCloud at it.
Linux only: the host needs FUSE (`/dev/fuse`) and shared mount propagation (the default with
systemd; the recipe's `install.sh` also runs `mount --make-rshared /` if it is not). **Docker
Desktop on a Mac or Windows cannot share a FUSE mount between containers**; use a Linux server.

### With Helm

```sh
helm install office ./deploy/helm/artcraft-cloud \
  --set storage.s3.enabled=true \
  --set storage.s3.endpoint=https://s3.example.com \
  --set storage.s3.bucket=my-bucket \
  --set storage.s3.existingSecret=artcraft-s3     # a Secret with access-key-id and secret-access-key
```

`storage.s3.accessKeyId` and `secretAccessKey` also work and go into a Secret the chart makes, but
they then sit in your Helm values and release history; the existing Secret is the better way.
The chart adds an rclone sidecar to the pod. **The sidecar must be privileged** (FUSE and mount
propagation), so the namespace has to allow it (not the "restricted" Pod Security level). The chart
renders and lints in CI, but I have **not run this on a live cluster yet**; try it on a test
namespace first. With `enabled: false` (the default) the rendered manifest is unchanged.

### Providers

| Provider | Endpoint | Notes |
|---|---|---|
| Hetzner Object Storage | `fsn1.your-objectstorage.com` (or `nbg1`, `hel1`) | Region = the location code. Create the bucket and an S3 key in the console. |
| Backblaze B2 | `s3.<region>.backblazeb2.com` | Use an application key limited to the bucket. Region as in the endpoint (`us-west-004`). |
| Wasabi | `s3.<region>.wasabisys.com` | Wasabi bills a 90-day minimum for every object, including ones you delete or overwrite; the trash and rename-by-copy count. |
| MinIO / Ceph / others | your URL, `http://host:9000` if it has no TLS | Keep plain `http://` to a network you trust: the keys are signed, not sent, but the files are not encrypted. |
| Amazon S3 | `s3.<region>.amazonaws.com`, `ARTCRAFT_S3_PROVIDER=AWS` | The recipe picks `AWS` for `*.amazonaws.com` by itself. |

Key values may contain letters, digits and `+ / = _ . @ -` only; the recipe rejects anything else
instead of putting it in a config file.

## What you see

**People** (admin) has a read-only **Storage** card: "Files are kept on this server's disk. 119 GB
free." or "Files are kept in an S3 bucket (host/bucket/prefix), mounted with rclone." with a
warning if the server cannot see the mount. It never shows the keys, and for a bucket it shows **no
free space**, because a bucket has none (`df` on an rclone mount reports a made-up 1 PB). The same
information is at `GET /api/admin/storage` (admins only).

## Moving existing files into the bucket

Stop the server, copy the two folders with their layout, then switch the variables on:

```sh
docker compose stop artcraft-cloud
docker run --rm -v artcraft-data:/data:ro -e RCLONE_CONFIG_S3_TYPE=s3 \
  -e RCLONE_CONFIG_S3_PROVIDER=Other -e RCLONE_CONFIG_S3_ENDPOINT=https://… \
  -e RCLONE_CONFIG_S3_ACCESS_KEY_ID … -e RCLONE_CONFIG_S3_SECRET_ACCESS_KEY … \
  rclone/rclone:1.76.0 copy /data/files s3:my-bucket/files --s3-no-check-bucket -P
# the same for /data/trash → s3:my-bucket/trash
```

(Add `PREFIX/` to the destination if you use a prefix.) Compare with `rclone check`, enable S3
storage as above, and keep the old volume until you are sure. Going the other way is the same copy
in reverse.

## Limits and things to know

- **Renaming or moving a folder costs one server-side copy and delete per object.** A folder with a
  few hundred files takes about a second; a folder with hundreds of thousands takes minutes, during
  which it shows partly in both places. Renaming a file is a single copy. Large uploads are not
  affected: they are written once, under their final name.
- **Latency.** Listing a folder is one request per folder (cached for 5 minutes by rclone; changes
  made through artcraftCloud show at once, changes made in the bucket by other tools after up to 5
  minutes). The first read of a file that is not in the cache downloads it first. In the local test a
  100 MB file took 0.3–0.4 s; over the internet expect your link's speed plus the provider's
  first-byte time (often 50–300 ms per request).
- **Writes are acknowledged before they reach the bucket.** A file is written to the local cache,
  then uploaded about 5 seconds later. A stop or restart waits (up to 110 seconds) for pending
  uploads; a 150 MB file written just before a stop was complete in the bucket afterwards. After a
  crash or power loss, uploads that were pending are finished from the cache on the next start,
  **so do not delete the cache volume** (`artcraft-storage-cache`) as a way of cleaning up.
- **Cache.** `ARTCRAFT_S3_CACHE_SIZE` (default 5G) is the most the cache keeps on this host's disk
  for downloaded and not-yet-uploaded files; rclone also keeps 1 GB free. Files being written
  or waiting for upload are never evicted, so the disk needs room for your largest upload and the
  uploads still queued (a 150 MB file, or several GB over a slow link).
- **Memory.** rclone used 80–120 MB during the tests and is limited to 256 MB (compose).
- **Crashes.** `kill -9` of rclone left a dead mount; the container restarted by itself within
  about a second, detached the dead mount and mounted again, and the server was ready right away
  without a restart. While the mount is down the server answers 503 on `/readyz` and file requests
  fail with an error; it does not write to the host disk.
- **Free space** is not shown for a bucket, and the server cannot enforce quotas on it; use the
  provider's.
- **Object-store behaviour.** Folders are zero-byte `name/` markers. Two uploads of the same file name
  at once, or a rename onto an existing name, end with whichever finished last. Provider-side
  versioning or object lock makes deletes and overwrites keep (and bill) old versions.
- **Backups.** The bucket is the files, not the accounts. Back up the `data` volume (database and
  `secret.key`) as before; for the files use the provider's replication or `rclone sync` to a second
  bucket.
- **Docker Desktop** (Mac, Windows) is not supported for this; the Helm sidecar is privileged and
  untested on a live cluster; with no TLS on the endpoint the files travel unencrypted.

## How it was tested

Against a local MinIO with the real compose pieces (rclone container + the server image): upload
(`PUT`, multipart, 100 MB), download, folder rename with 100 MB inside, empty folders, delete to
trash, restore and purge, WebDAV (`MKCOL`, `PUT`, `PROPFIND`, `MOVE` of a file and a folder,
`DELETE`), a zip of everything with a 100 MB member, a stop 6 s after a 150 MB write, the bucket
mount missing (503, nothing written to disk) and coming back, `kill -9` of rclone, a cold read with
an empty cache. `deploy/cloud-init/check.sh` also covers the recipe's S3 handling and that the
copies of `deploy/storage/storage-mount.sh` (in the recipe and the chart) have not drifted from
the original.
