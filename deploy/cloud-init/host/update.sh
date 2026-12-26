#!/usr/bin/env bash
# Carries out an update or rollback of artcraftCloud that the super admin started on the Updates
# page; artcraft-update.path starts it when data/updates/request.json appears. Nothing in the
# request is trusted: the image running now checks it first (`artcraft-cloud updates
# check-request`: only ghcr.io/gheiler/artcraft-cloud, by a digest the signed app registry allows
# for that version). Only then is that image pulled by digest and started. When the new server
# does not answer its health check, the previous image (and database) is put back.
set -euo pipefail
# The overrides exist for deploy/cloud-init/check.sh, which runs this script with stubs.
root=${ARTCRAFT_ROOT:-/opt/artcraft}
updates="$root/data/updates"
cd "$root"
exec 9> "$root/.update.lock"
flock -n 9 || exit 0
[ -f "$updates/request.json" ] || exit 0
exec >> "${ARTCRAFT_UPDATE_LOG:-/var/log/artcraft-update.log}" 2>&1
echo "== artcraftCloud update $(date -Is)"
# One attempt per request; the next press of Update writes a new one.
mv -f "$updates/request.json" "$updates/request.processing.json"
trap 'rm -f "$updates/request.processing.json"' EXIT
# Host files of this recipe, refreshed from the new image after an update, so a server set up with
# an older recipe gets newer host scripts and units (such as the Mail page's "Add mail")
# through an ordinary update. The files come from the official image only, never from the
# data folder the container can write. A failure here never fails the update itself.
refresh_host_files() { # refresh_host_files IMAGE
  local image=$1 cid stage f target mode changed=0 listing
  [ -n "$image" ] || return 0
  cid=$(docker create "$image" 2> /dev/null) || return 0
  listing=$(docker cp "$cid:/usr/share/artcraft/host-files.sha256" - 2> /dev/null | tar -xO 2> /dev/null || true)
  stage=$(mktemp -d)
  if [ -n "$listing" ] && docker cp "$cid:/usr/share/artcraft/host/." "$stage" > /dev/null 2>&1; then
    while read -r mode target; do
      f=${target##*/}
      case "$f" in "" | .env | *[!A-Za-z0-9._-]*) continue ;; esac
      [ -f "$stage/$f" ] || continue
      case "$target" in
        /opt/artcraft/* | /etc/systemd/system/artcraft-*.path | /etc/systemd/system/artcraft-*.service) ;;
        *) continue ;;
      esac
      if [ "${target#/etc/}" != "$target" ]; then
        target="${ARTCRAFT_SYSTEMD_DIR:-/etc/systemd/system}/$f"
      else
        target="$root/$f"
      fi
      if ! cmp -s "$stage/$f" "$target"; then
        if cp "$stage/$f" "$target.new" && chmod "$mode" "$target.new" && mv -f "$target.new" "$target"; then
          changed=1
          echo "host file updated: $target"
        fi
      fi
    done <<< "$listing"
    if [ -f "$stage/artcraft-mail.path" ]; then
      mkdir -p "$root/data/mail"
      if [ ! -f "$root/data/mail/helper.json" ]; then
        printf '{"kind":"compose","mail":true}\n' > "$root/data/mail/helper.json"
        chown 10001 "$root/data/mail" "$root/data/mail/helper.json" 2> /dev/null || true
        changed=1
      fi
    fi
    if [ "$changed" = 1 ]; then
      systemctl daemon-reload || true
      [ -f "$stage/artcraft-mail.path" ] && { systemctl enable --now artcraft-mail.path || true; }
    fi
  fi
  docker rm "$cid" > /dev/null 2>&1 || true
  rm -rf "$stage"
  return 0
}

setenv() { # setenv KEY VALUE: rewrite one line of .env
  local tmp; tmp=$(mktemp); grep -v "^$1=" .env > "$tmp" || true
  printf '%s=%s\n' "$1" "$2" >> "$tmp"; cat "$tmp" > .env; rm -f "$tmp"
}
id=$(python3 -c 'import json, sys; print(str(json.load(open(sys.argv[1])).get("id", ""))[:40])' \
  "$updates/request.processing.json" 2> /dev/null | tr -cd '0-9a-f-' || true)
version=""
report() { # report STATE MESSAGE: updates/status.json, which the Updates page shows
  python3 - "$updates/status.json" "$id" "$1" "$version" "$2" <<'PY'
import json, os, sys, time
path, id_, state, version, message = sys.argv[1:6]
with open(path + ".tmp", "w") as f:
    json.dump({"id": id_, "state": state, "version": version, "message": message, "at": int(time.time())}, f)
os.replace(path + ".tmp", path)
PY
  chown 10001 "$updates/status.json" 2> /dev/null || true
  echo "$1: $2"
}

set -a
# shellcheck source=/dev/null
. ./.env
set +a
current=${ARTCRAFT_IMAGE:?ARTCRAFT_IMAGE is not set in .env}
if ! checked=$(docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  -v "$updates/request.processing.json:/check/request.json:ro" \
  -v "$root/data/registry:/check/registry:ro" \
  "$current" updates check-request /check/request.json --registry-dir /check/registry); then
  report failed "The running artcraftCloud refused the request (see /var/log/artcraft-update.log); nothing was changed."
  exit 1
fi
field() { printf '%s\n' "$checked" | sed -n "s/^$1=//p" | head -1; }
action=$(field action)
version=$(field version)
reference=$(field reference)
backup=$(field restore_backup)
# The shapes the check guarantees, checked once more before they reach docker and the shell.
if ! [[ "$reference" =~ ^ghcr\.io/gheiler/artcraft-cloud:[0-9A-Za-z.+-]+@sha256:[0-9a-f]{64}$ ]] \
  || ! [[ "$action" =~ ^(update|rollback)$ ]] || ! [[ -z "$backup" || "$backup" =~ ^[0-9a-f][0-9a-f-]{0,39}$ ]]; then
  report failed "Unexpected request; nothing was changed."
  exit 1
fi

report running "Downloading artcraftCloud $version"
if ! docker pull "$reference"; then
  report failed "Could not download $reference; nothing was changed."
  exit 1
fi

kept=""
if [ -n "$backup" ]; then
  if [ ! -f "$root/data/backups/$backup/db.sqlite" ]; then
    report failed "Backup $backup is gone; nothing was changed."
    exit 1
  fi
  report running "Restoring the database from backup $backup"
  docker compose stop artcraft-cloud
  kept="$root/data/backups/replaced-$(date +%s)"
  mkdir -p "$kept"
  cp -a "$root/data/db.sqlite" "$kept/" 2> /dev/null || true
  cp -a "$root/data/db.sqlite-wal" "$kept/" 2> /dev/null || true
  rm -f "$root/data/db.sqlite-wal" "$root/data/db.sqlite-shm"
  cp "$root/data/backups/$backup/db.sqlite" "$root/data/db.sqlite"
  chown -R 10001 "$root/data/db.sqlite" "$kept"
fi

report running "Starting artcraftCloud $version"
setenv ARTCRAFT_IMAGE "$reference"
docker compose up -d artcraft-cloud
for _ in $(seq 1 "${ARTCRAFT_WAIT_TRIES:-45}"); do
  sleep "${ARTCRAFT_WAIT_SECONDS:-4}"
  if docker exec artcraft-cloud artcraft-cloud healthcheck > /dev/null 2>&1; then
    refresh_host_files "$reference" || true
    report "done" "artcraftCloud $version is running ($action)."
    exit 0
  fi
done

# The new server did not come up: put back what ran before.
setenv ARTCRAFT_IMAGE "$current"
if [ -n "$kept" ]; then
  docker compose stop artcraft-cloud
  rm -f "$root/data/db.sqlite-wal" "$root/data/db.sqlite-shm"
  cp -a "$kept/db.sqlite" "$root/data/db.sqlite"
  if [ -f "$kept/db.sqlite-wal" ]; then cp -a "$kept/db.sqlite-wal" "$root/data/"; fi
fi
docker compose up -d artcraft-cloud
refresh_host_files "$current" || true
report reverted "artcraftCloud $version did not start, so the previous version runs again. Details: /var/log/artcraft-update.log"
exit 1
