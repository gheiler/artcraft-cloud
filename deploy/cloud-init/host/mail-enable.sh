#!/usr/bin/env bash
# Sets up mail that the super admin asked for with "Add mail" on the Mail page;
# artcraft-mail.path starts it when data/mail/request.json appears. It does what setting
# ARTCRAFT_MAIL=1 in .env and running install.sh did: opens the mail ports (25, 465, 993), starts
# the Stalwart container and runs mail-setup.sh, which sets Stalwart up for the domain, connects it
# to artcraftCloud and removes the one-time setup login. Progress and errors go to
# data/mail/status.json, which the Mail page shows. Safe to run again: every step is idempotent.
set -euo pipefail
# The overrides exist for deploy/cloud-init/check.sh, which runs this script with stubs.
root=${ARTCRAFT_ROOT:-/opt/artcraft}
mail="$root/data/mail"
cd "$root"
exec 8> "$root/.mail-enable.lock"
flock -n 8 || exit 0
[ -f "$mail/request.json" ] || exit 0
exec >> "${ARTCRAFT_MAIL_LOG:-/var/log/artcraft-mail.log}" 2>&1
echo "== artcraftCloud mail setup $(date -Is)"
# One attempt per request; pressing Add mail again (or Try again) writes a new one.
mv -f "$mail/request.json" "$mail/request.processing.json"

id=$(python3 -c 'import json, sys; print(str(json.load(open(sys.argv[1])).get("id", ""))[:40])' \
  "$mail/request.processing.json" 2> /dev/null | tr -cd '0-9a-f-' || true)
report() { # report STATE MESSAGE: mail/status.json, which the Mail page shows
  python3 - "$mail/status.json" "$id" "$1" "$2" <<'PY'
import json, os, sys, time
path, id_, state, message = sys.argv[1:5]
with open(path + ".tmp", "w") as f:
    json.dump({"id": id_, "state": state, "message": message, "at": int(time.time())}, f)
os.replace(path + ".tmp", path)
PY
  chown 10001 "$mail/status.json" 2> /dev/null || true
  echo "$1: $2"
}
finished=0
trap 'if [ "$finished" = 0 ]; then report failed "The mail setup stopped unexpectedly. Try again; details: /var/log/artcraft-mail.log"; fi; rm -f "$mail/request.processing.json"' EXIT

setenv() { # setenv KEY VALUE: rewrite one line of .env
  local tmp; tmp=$(mktemp); grep -v "^$1=" .env > "$tmp" || true
  printf '%s=%s\n' "$1" "$2" >> "$tmp"; cat "$tmp" > .env; rm -f "$tmp"
}
fail() {
  report failed "$1"
  finished=1
  exit 1
}

set -a
# shellcheck source=/dev/null
. ./.env
set +a
domain=${ARTCRAFT_DOMAIN:-}
case "$domain" in
  "" | *.sslip.io)
    fail "Mail needs your own domain (ARTCRAFT_DOMAIN); nothing was changed." ;;
esac

report running "Turning mail on"
if grep -q '^ARTCRAFT_MAIL=' .env; then
  setenv ARTCRAFT_MAIL 1
else
  printf 'ARTCRAFT_MAIL=1\n' >> .env
fi

report running "Opening the mail ports (25, 465, 993)"
if command -v ufw > /dev/null; then
  ufw allow 25/tcp > /dev/null || true
  ufw allow 465/tcp > /dev/null || true
  ufw allow 993/tcp > /dev/null || true
fi

compose=(docker compose --profile mail)
# Mail: a one-time credential lets mail-setup.sh finish Stalwart's first-run setup and connect it
# to artcraftCloud; mail-setup.sh removes it again when that is done.
if [ ! -e "$root/.mail-ready" ] && [ -z "${STALWART_RECOVERY_ADMIN:-}" ]; then
  setenv STALWART_RECOVERY_ADMIN "admin:$(openssl rand -base64 36 | tr -dc 'A-Za-z0-9' | head -c 32)"
fi

report running "Starting the mail server"
if ! "${compose[@]}" pull stalwart || ! "${compose[@]}" up -d stalwart; then
  fail "Could not start the mail server. Try again; details: /var/log/artcraft-mail.log"
fi

report running "Setting up the mail server for $domain and connecting it"
if ! bash "$root/mail-setup.sh"; then
  fail "The mail server could not be set up or connected. Try again; details: /var/log/artcraft-mail.log"
fi
if ! "${compose[@]}" exec -T artcraft-cloud artcraft-cloud mail test > /dev/null 2>&1; then
  fail "The mail server was set up, but artcraftCloud is not connected to it. Try again; details: /var/log/artcraft-mail.log"
fi
report "done" "Mail is set up. Publish the DNS records below at your DNS provider."
finished=1
