#!/usr/bin/env bash
# Carries out what the super admin asked for on the Mail page: "Add mail" (action "enable") or
# "Turn off mail" (action "disable"). artcraft-mail.path starts it when data/mail/request.json
# appears.
#
# enable does what setting ARTCRAFT_MAIL=1 in .env and running install.sh did: opens the mail
# ports (25, 465, 993), starts the Stalwart container and runs mail-setup.sh, which sets Stalwart
# up for the domain, connects it to artcraftCloud and removes the one-time setup login.
#
# disable sets ARTCRAFT_MAIL=0 in .env, disconnects artcraftCloud from the mail server and stores
# the choice "off" in the database (`artcraft-cloud mail disconnect`), stops and removes the
# Stalwart container (its volumes with the mailboxes stay) and closes the mail ports in ufw.
# "Add mail" turns it on again later, with the kept mailboxes.
#
# Progress and errors go to data/mail/status.json, which the Mail page shows. When a run fails,
# the end of this log (secrets removed) is copied to data/mail/setup.log, which the Mail page
# shows under "View details". Safe to run again: every step is idempotent.
set -euo pipefail
# The overrides exist for deploy/cloud-init/check.sh, which runs this script with stubs.
root=${ARTCRAFT_ROOT:-/opt/artcraft}
mail="$root/data/mail"
log=${ARTCRAFT_MAIL_LOG:-/var/log/artcraft-mail.log}
cd "$root"
exec 8> "$root/.mail-enable.lock"
flock -n 8 || exit 0
[ -f "$mail/request.json" ] || exit 0
exec >> "$log" 2>&1
echo "== artcraftCloud mail request $(date -Is)"
# One attempt per request; pressing Add mail or Try again writes a new one.
mv -f "$mail/request.json" "$mail/request.processing.json"

field() { # field NAME: a short string from the request
  python3 -c 'import json, sys; print(str(json.load(open(sys.argv[1])).get(sys.argv[2], ""))[:40])' \
    "$mail/request.processing.json" "$1" 2> /dev/null | tr -cd '0-9a-zA-Z-' || true
}
id=$(field id)
action=$(field action)
[ "$action" = disable ] || action=enable

# save_log: the last 64 KiB of this log, without secrets, for the Mail page's "View details".
save_log() {
  python3 - "$log" "$mail/setup.log" "$root/.env" <<'PY' || true
import os, re, sys
log, out, env = sys.argv[1:4]
try:
    with open(log, "rb") as f:
        f.seek(0, 2)
        size = f.tell()
        f.seek(max(0, size - 64 * 1024))
        text = f.read().decode("utf-8", "replace")
except OSError:
    text = ""
if size > 64 * 1024:
    text = "[... earlier lines left out ...]\n" + text.split("\n", 1)[-1]
# Values of secret settings in .env (passwords, one-time setup login) never reach the page.
secrets = []
try:
    for line in open(env):
        key, _, value = line.strip().partition("=")
        if re.search(r"PASSWORD|SECRET|TOKEN|KEY|ADMIN", key):
            value = value.strip().strip('"').strip("'")
            secrets += [value, value.partition(":")[2]]
except OSError:
    pass
for s in sorted({s for s in secrets if len(s) >= 6}, key=len, reverse=True):
    text = text.replace(s, "[removed]")
text = re.sub(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}", lambda m: m.group(1) + " [removed]", text)
text = re.sub(r"(?i)\b(password|passwd|secret|token|api[_-]?key|authorization)(\s*[:=]\s*|\"\s*:\s*\")(\S+)",
              lambda m: m.group(1) + m.group(2) + "[removed]", text)
with open(out + ".tmp", "w") as f:
    f.write(text)
os.replace(out + ".tmp", out)
PY
  chown 10001 "$mail/setup.log" 2> /dev/null || true
}

report() { # report STATE MESSAGE: mail/status.json, which the Mail page shows
  if [ "$1" = failed ]; then save_log; fi
  python3 - "$mail/status.json" "$id" "$1" "$2" "$action" <<'PY'
import json, os, sys, time
path, id_, state, message, action = sys.argv[1:6]
with open(path + ".tmp", "w") as f:
    json.dump({"id": id_, "state": state, "message": message, "action": action, "at": int(time.time())}, f)
os.replace(path + ".tmp", path)
PY
  chown 10001 "$mail/status.json" 2> /dev/null || true
  echo "$1: $2"
}
finished=0
trap 'if [ "$finished" = 0 ]; then if [ "$action" = disable ]; then report failed "Turning mail off stopped unexpectedly. Try again."; else report failed "The mail setup stopped unexpectedly. Try again."; fi; fi; rm -f "$mail/request.processing.json"' EXIT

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
compose=(docker compose --profile mail)
rm -f "$mail/setup.log"

if [ "$action" = disable ]; then
  report running "Turning mail off"
  if grep -q '^ARTCRAFT_MAIL=' .env; then
    setenv ARTCRAFT_MAIL 0
  else
    printf 'ARTCRAFT_MAIL=0\n' >> .env
  fi

  report running "Disconnecting mail from artcraftCloud"
  if ! "${compose[@]}" exec -T artcraft-cloud artcraft-cloud mail disconnect; then
    fail "Could not disconnect mail from artcraftCloud. Try again."
  fi

  report running "Stopping the mail server"
  # Stops and removes the container only; the volumes stalwart-data and stalwart-config stay.
  if ! "${compose[@]}" rm -sf stalwart; then
    fail "Could not stop the mail server. Try again."
  fi

  if command -v ufw > /dev/null; then
    report running "Closing the mail ports (25, 465, 993)"
    ufw delete allow 25/tcp > /dev/null 2>&1 || true
    ufw delete allow 465/tcp > /dev/null 2>&1 || true
    ufw delete allow 993/tcp > /dev/null 2>&1 || true
  fi
  report "done" "Mail is turned off. The mailboxes stay on this server; Add mail turns it on again."
  finished=1
  exit 0
fi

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

# Mail: a one-time credential lets mail-setup.sh finish Stalwart's first-run setup and connect it
# to artcraftCloud; mail-setup.sh removes it again when that is done.
if [ ! -e "$root/.mail-ready" ] && [ -z "${STALWART_RECOVERY_ADMIN:-}" ]; then
  setenv STALWART_RECOVERY_ADMIN "admin:$(openssl rand -base64 36 | tr -dc 'A-Za-z0-9' | head -c 32)"
fi

report running "Starting the mail server"
if ! "${compose[@]}" pull stalwart || ! "${compose[@]}" up -d stalwart; then
  fail "Could not start the mail server. Try again."
fi

report running "Setting up the mail server for $domain and connecting it"
if ! bash "$root/mail-setup.sh"; then
  fail "The mail server could not be set up or connected. Try again."
fi
if ! "${compose[@]}" exec -T artcraft-cloud artcraft-cloud mail test > /dev/null 2>&1; then
  fail "The mail server was set up, but artcraftCloud is not connected to it. Try again."
fi
report "done" "Mail is set up. Publish the DNS records below at your DNS provider."
finished=1
