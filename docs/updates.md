# Updates

The super admin (the first admin, see People) has an **Updates** page (`/admin/updates`). It shows
the artcraftCloud version that runs and the newest one, the installed and newest version of every
app, and one button that updates everything:

1. **Backup.** The database is copied with `VACUUM INTO` to `data/backups/<id>/db.sqlite`, next to
   the apps manifest and a `meta.json`. The newest 5 backups are kept (folders are `0700`). Stored
   files are not copied: updates never change them. *Back up now* takes one by hand.
2. **Apps.** Every app with a newer registry release is updated one after the other, the same way
   as on the Apps page (signature and checksum from the signed registry). Each app keeps its
   previous version for rollback.
3. **artcraftCloud itself**, when the signed registry lists a newer server release (below) and the
   server was set up with the cloud-init recipe. Otherwise the page shows the commands to run.

*Roll back* undoes the last update: apps go back to the versions they had before. When that update
switched artcraftCloud, it also goes back to the previous image, and, if you tick it, the
database goes back to the backup taken before the update (changes since then are lost; the
database it replaces is kept in `data/backups/replaced-<time>`).

The page checks the registry when it opens (*Check now* fetches it again), polls while an update
runs and reloads itself once the new server answers. Each run is listed in the audit log, and the
newest 20 in `data/updates/history.json`.

## Security

- Super admin only; every change needs the CSRF header like the rest of the admin API
  (`GET/POST /api/admin/updates`, `/check`, `/backup`, `/apply`, `/rollback`).
- Apps: only releases in the signed registry, checked as for any app install.
- artcraftCloud: the registry has a `cloud` section (see [registry.md](registry.md#artcraftcloud-releases))
  that names each release of **`ghcr.io/gheiler/artcraft-cloud` only**, by its **sha256 digest**,
  with a status. The server never pulls images. It writes a request to `data/updates/request.json`
  (an id, the action, the version and the image reference `ghcr.io/gheiler/artcraft-cloud:<version>@sha256:…`).
- The host does not trust that request, since it comes from inside the container. `update.sh`
  runs the image that is running now (read-only, no capabilities) as
  `artcraft-cloud updates check-request`. That verifies the registry with the **built-in keys
  only** (the one embedded in the binary, the cached one and a fresh one from GitHub; the newest
  serial wins), and accepts the request only when its reference is exactly the official image
  with the digest that registry lists, the status is not blocked, and for an update the registry
  has not expired. Then it pulls by digest, so the tag cannot be swapped.
- A rollback may only go back to the version that ran before, and only if the registry has not
  blocked it since. Restoring a backup is only possible together with a server rollback, and the
  backup id is checked (`[0-9a-f-]`) before it reaches a path.
- If the new server does not pass its health check within about three minutes, `update.sh` puts
  back the previous image (and database) and the page says so.

## Compose (the cloud-init recipe)

The recipe installs `/opt/artcraft/update.sh` and two systemd units: `artcraft-update.path` watches
for `data/updates/request.json` and starts `artcraft-update.service`, which runs the script. It sets
`ARTCRAFT_IMAGE` in `/opt/artcraft/.env` to the new reference and runs `docker compose up -d
artcraft-cloud`. `install.sh` writes `data/updates/updater.json` (`{"kind":"compose"}`); that file
tells the server that the host can update it. Log: `/var/log/artcraft-update.log`; status:
`data/updates/status.json`. `deploy/cloud-init/check.sh` runs `update.sh` with stubs (update, a
refused request, a failed start that reverts, a rollback with database restore).

From 0.4.1 the image also carries the recipe's host files (scripts, `compose.yaml` and the systemd
units, in `/usr/share/artcraft/host`). After a successful server update, or after a failed one was
reverted, `update.sh` copies newer ones from that image onto the host, runs `systemctl
daemon-reload` and enables new units such as `artcraft-mail.path` (the Mail page's **Add mail**,
[mail.md](mail.md#adding-mail-later-from-the-mail-page)). They come from the official image only,
never from the data folder. An `update.sh` installed before 0.4.1 does not do this, so the update
that brings 0.4.1 does not refresh the host files yet; the next server update does.

### Servers set up before 0.3.0

They have no `update.sh` yet, so their Updates page updates the apps and shows the commands for the
server. To switch one to the new recipe once (as root):

```sh
curl -fsSL https://raw.githubusercontent.com/gheiler/artcraft-cloud/v0.3.0/deploy/cloud-init/artcraft-cloud.yaml -o /root/artcraft-recipe.yaml
python3 - /root/artcraft-recipe.yaml <<'PY'
import os, sys, yaml   # every file of the recipe except .env, which keeps your settings
for f in yaml.safe_load(open(sys.argv[1]))["write_files"]:
    if f["path"].endswith("/.env"):
        continue
    with open(f["path"], "w") as out:
        out.write(f["content"])
    os.chmod(f["path"], int(f.get("permissions", "0644"), 8))
PY
sed -i 's#^ARTCRAFT_IMAGE=.*#ARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.3.0#' /opt/artcraft/.env
bash /opt/artcraft/install.sh
```

## Kubernetes / Helm

The chart sets `ARTCRAFT_DEPLOY=kubernetes`. The page then updates the apps (they live on the data
volume) and shows, for the server, `helm upgrade … --set image.tag=<version>` and the equivalent
`kubectl set image … @sha256:…`. Take a backup first (*Back up now*). An in-cluster updater (a Job
with a narrowly scoped ServiceAccount) is a possible follow-up.

## Other installs

Without `updater.json` and `ARTCRAFT_DEPLOY`, the server reports `manual`: apps are updated, and the
page shows the `ARTCRAFT_IMAGE=…` line and `docker compose up -d artcraft-cloud`.

## Publishing a server release

After the Release workflow has published `v<version>` ([releasing.md](releasing.md)), add it to
the registry in a pull request:

```sh
artcraft-cloud registry add-cloud-version <version> --recommend   # looks up the digest on ghcr
```

Until a release is listed there, the page shows *Not listed yet* and offers no server update.

## Auto-update (apps)

Each installed app has an **Auto-update** checkbox on this page (off until you turn it on). When it
is on, the server installs the version the signed registry recommends (or, for a sideload, a newer
version from its connected source):

- when the server starts
- every 6 hours after that
- when you press **Check now** (Apps or Updates)

There is no cron job or systemd timer on the host for this: it is a loop inside the
artcraftCloud process. A server that used to postpone the first check until it had been up for
6 hours would never auto-update if it restarted more often than that; from 0.3.0 it also runs at
start.

artcraftCloud **itself** (the server image) is not updated automatically. Press **Update everything**
on a server set up with the cloud-init recipe (or run the commands the page shows, for Helm or a
hand-made install). The host's `update.sh` only runs when that button writes a request file.

Existing servers: after this release, turn Auto-update on for the apps you want, or use Update
everything. No extra install step is needed for app auto-update. Server updates still need the
0.3.0 recipe (`update.sh` and the systemd path unit), as described above.

