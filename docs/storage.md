# Files in an S3-compatible bucket

By default artcraftCloud keeps everyone's files as plain folders on the server's disk. You can
instead keep them in an **S3-compatible bucket** (Hetzner Object Storage, Backblaze B2, Wasabi,
MinIO, Amazon S3, or anything that speaks the S3 API). It is optional, off by default, and changes
nothing for people: sharing, trash, WebDAV, zip downloads and the apps work as before.

artcraftCloud talks to the bucket itself, over HTTPS with signed requests (SigV4). No FUSE, no
rclone container, no mount: the bucket is just another storage the app knows, which also means
buckets are added and changed live, from the app, after the server is running.

```
 artcraftCloud ── SigV4 over HTTPS ──▶ your bucket
 (keys sealed in the database)
```

- The **keys are sealed** in the database with the server's `secret.key` (the same mechanism as the
  mail connection) and are never sent to the browser, never logged, and never put in `.env` or a
  Compose file.
- Each person's files live under their own prefix in the bucket (`<prefix><user id>/…`), the trash
  under `<prefix>.artcraft-trash/…`. Folders are zero-byte `name/` markers, so the bucket stays a
  plain, portable copy of the files: you can browse it in the provider's console or move it with
  any S3 tool.
- The database (`db.sqlite`), `secret.key` and the installed apps stay on the server's disk
  (the `data` volume). **Back them up as before**; the bucket alone does not contain accounts,
  shares or settings.

## Set up

You need a bucket, and an access key that can list, read, write and delete in it. A bucket of its
own is best; to share one, set a **prefix** and the files stay inside that folder.

Sign in as an admin, open **Storages** in the admin menu, and press **Add a storage**. Fill in
endpoint, bucket, optional region and prefix, and the two keys, then press **Test connection** —
it does one read and one write against the bucket and reports wrong values before anything is
saved. On save, the storage is live at once and you choose who may use it (everyone, or picked
people in People).

Every new person starts in the storage marked **New people start here** (the server's disk until
you change it). People see which storage they are working in next to the file list, and can switch
between the ones they are allowed to use.

### Providers

| Provider | Endpoint | Notes |
|---|---|---|
| Hetzner Object Storage | `fsn1.your-objectstorage.com` (or `nbg1`, `hel1`) | Region = the location code. Create the bucket and an S3 key in the console. |
| Backblaze B2 | `s3.<region>.backblazeb2.com` | Use an application key limited to the bucket. Region as in the endpoint (`us-west-004`). |
| Wasabi | `s3.<region>.wasabisys.com` | Wasabi bills a 90-day minimum for every object, including ones you delete or overwrite; the trash and rename-by-copy count. |
| MinIO / Ceph / others | your URL, `http://host:9000` if it has no TLS | Keep plain `http://` to a network you trust: the keys are signed, not sent, but the files are not encrypted. |
| Amazon S3 | `s3.<region>.amazonaws.com` | Leave path-style addressing off; buckets are addressed as subdomains. |

## What you see

**Storages** (admin) lists every storage with where it is (`host/bucket/prefix`, never a key), who
may use it, whether it is enabled, and its **Test connection** button. From there you edit, rename,
disable, or remove a storage — removing one removes its files and its trash rows for good, and
people who used it fall back to the server's disk. People (non-admin) only see the storages they
are allowed to use, as a picker in Drive.

The server's disk is always there, as a storage of its own: it can be renamed, disabled and
granted per person like any other, but not removed, because the database and apps live beside it.

## Coming from the rclone mount (recipe versions before 0.4)

Older recipes mounted the bucket with an rclone container and artcraftCloud saw it as a folder.
Those keep working after an upgrade — the app still sees the mounted folder as its storage, and you
can leave it as it is. If you want to move to a managed storage:

1. Add the same bucket in **Storages** (with a prefix if the mount used one) and give it to
   everyone.
2. Copy the files over with any S3 tool, keeping the layout (`files/<user id>/…` →
   `<prefix><user id>/…`), for example:

   ```sh
   docker run --rm -v artcraft-data:/data:ro -e RCLONE_CONFIG_S3_TYPE=s3 \
     -e RCLONE_CONFIG_S3_ENDPOINT=https://… -e RCLONE_CONFIG_S3_ACCESS_KEY_ID … \
     -e RCLONE_CONFIG_S3_SECRET_ACCESS_KEY … \
     rclone/rclone:1.76.0 copy /data/files s3:my-bucket --s3-no-check-bucket -P
   ```

3. Switch the default storage and each person's home storage in **Storages** and **People**, and
   retire the rclone container from your compose file when everyone is moved.

## Limits and things to know

- **Renaming or moving a folder costs one server-side copy and delete per object.** A folder with a
  few hundred files takes about a second; a folder with hundreds of thousands takes minutes, during
  which it shows partly in both places. Renaming a file is a single copy.
- **Latency.** Listing a folder is one request; there is no cache between the app and the bucket,
  so a cold read downloads the file over your link. Expect the provider's first-byte time
  (often 50–300 ms) on every request.
- **Free space** is not shown for a bucket, and the server cannot enforce quotas on it; use the
  provider's.
- **Object-store behaviour.** Folders are zero-byte `name/` markers. Two uploads of the same file
  name at once, or a rename onto an existing name, end with whichever finished last. Provider-side
  versioning or object lock makes deletes and overwrites keep (and bill) old versions.
- **Backups.** The bucket is the files, not the accounts. Back up the `data` volume (database and
  `secret.key`) as before; for the files use the provider's replication or `rclone sync` to a
  second bucket.
- **Large files** upload in parts (S3 multipart) from a scratch folder on the server's disk; the
  server needs room there for the parts of one upload at a time.
