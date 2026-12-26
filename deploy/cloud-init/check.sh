#!/usr/bin/env bash
# Checks deploy/cloud-init/artcraft-cloud.yaml without a VPS: the YAML parses, the embedded files
# parse, install.sh and mail-setup.sh pass shellcheck (when installed), a dry run with stubbed
# docker, ufw, systemctl, ip and curl writes the expected .env and Caddyfile, with and without a
# domain, and mail-setup.sh sets up and connects a fake Stalwart.
# Usage: deploy/cloud-init/check.sh   (needs python3 with PyYAML)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

python3 - "$here/artcraft-cloud.yaml" "$work" <<'PY'
import os, sys, yaml
src, out = sys.argv[1], sys.argv[2]
with open(src) as f:
    first = f.readline()
    assert first.strip() == "#cloud-config", "first line must be #cloud-config"
    doc = yaml.safe_load(first + f.read())
files = {w["path"]: w["content"] for w in doc["write_files"]}
for need in ("/opt/artcraft/.env", "/opt/artcraft/compose.yaml", "/opt/artcraft/install.sh", "/opt/artcraft/update.sh", "/etc/systemd/system/artcraft-update.path", "/etc/systemd/system/artcraft-update.service", "/opt/artcraft/mail-enable.sh", "/etc/systemd/system/artcraft-mail.path", "/etc/systemd/system/artcraft-mail.service"):
    assert need in files, f"missing {need}"
compose = yaml.safe_load(files["/opt/artcraft/compose.yaml"])
assert {"artcraft-cloud", "caddy", "stalwart"} <= set(compose["services"]), "compose services"
assert compose["services"]["stalwart"]["profiles"] == ["mail"]
assert doc["runcmd"] == [["bash", "/opt/artcraft/install.sh"]]
# Buckets live in the app (Storages page): no rclone service, no mount, no keys anywhere.
assert "storage" not in compose["services"], "no storage container expected"
server = compose["services"]["artcraft-cloud"]
assert "cap_add" not in server and server["cap_drop"] == ["ALL"], server
for body in files.values():
    assert "ARTCRAFT_S3" not in body and "rclone" not in body, "leftover S3-mount bits"
os.makedirs(os.path.join(out, "root"))
# The image carries the recipe's host files, which update.sh copies onto the host after an
# update; they must be exactly the recipe's.
host = os.path.join(os.path.dirname(src), "host")
listed = {}
for line in open(os.path.join(os.path.dirname(src), "host-files.sha256")):
    if line.strip():
        mode, path = line.split()
        listed[path] = mode
expected = {w["path"]: str(w.get("permissions", "0644")).strip('"') for w in doc["write_files"] if not w["path"].endswith("/.env")}
assert listed == expected, f"host-files.sha256 differs from the recipe: {listed} vs {expected}"
for path in expected:
    name = os.path.basename(path)
    with open(os.path.join(host, name)) as f:
        assert f.read() == files[path], f"host/{name} differs from the recipe"
assert "PathExists=/opt/artcraft/data/mail/request.json" in files["/etc/systemd/system/artcraft-mail.path"]
assert "ExecStart=/usr/bin/env bash /opt/artcraft/mail-enable.sh" in files["/etc/systemd/system/artcraft-mail.service"]
assert "docker.sock" not in files["/opt/artcraft/compose.yaml"], "the app never gets the Docker socket"
for path, body in files.items():
    with open(os.path.join(out, "root", os.path.basename(path)), "w") as f:
        f.write(body)
PY

# One release everywhere: the recipe, Helm and the Kubernetes manifest pull the image of the
# workspace version (docs/releasing.md), so a deploy gets the server code its recipe was made for.
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/../../Cargo.toml" | head -1)
for f in "$here/artcraft-cloud.yaml" "$here/../kubernetes/artcraft-cloud.yaml"; do
  if grep -o 'ghcr.io/gheiler/artcraft-cloud:[^}" ]*' "$f" | grep -vqx "ghcr.io/gheiler/artcraft-cloud:$version"; then
    echo "$f pulls another image than ghcr.io/gheiler/artcraft-cloud:$version"; exit 1
  fi
done
grep -qx "appVersion: \"$version\"" "$here/../helm/artcraft-cloud/Chart.yaml" || { echo "Chart appVersion is not $version"; exit 1; }
if command -v shellcheck > /dev/null; then
  shellcheck -s bash "$work/root/install.sh" "$work/root/mail-setup.sh" "$work/root/mail-enable.sh" "$work/root/update.sh"
else
  echo "shellcheck not installed, skipped"
fi

mkdir -p "$work/bin"
for cmd in docker ufw systemctl chown flock; do
  printf '#!/bin/sh\necho "%s $*" >> "%s/calls"\n' "$cmd" "$work" > "$work/bin/$cmd"
done
printf '#!/bin/sh\necho "1.1.1.1 via 203.0.113.1 dev eth0 src 203.0.113.10 uid 0"\n' > "$work/bin/ip"
printf '#!/bin/sh\nexit 0\n' > "$work/bin/curl"
chmod +x "$work/bin/"*

run() {
  cp "$work/root/.env.orig" "$work/root/.env"
  : > "$work/calls"
  env PATH="$work/bin:$PATH" ARTCRAFT_ROOT="$work/root" ARTCRAFT_LOG="$work/log" \
    ARTCRAFT_SECRET_FILE="$work/secret" ARTCRAFT_WAIT_SECONDS=0 bash "$work/root/install.sh" > /dev/null
}
cp "$work/root/.env" "$work/root/.env.orig"

# 1. No domain: sslip.io name from the route's source address, generated password, no mail.
run
grep -qx 'ARTCRAFT_DOMAIN=203-0-113-10.sslip.io' "$work/root/.env"
grep -Eq '^ARTCRAFT_ADMIN_PASSWORD=[A-Za-z0-9]{24}$' "$work/root/.env"
grep -q '^203-0-113-10.sslip.io {' "$work/root/Caddyfile"
if grep -q 'email' "$work/root/Caddyfile"; then echo 'unexpected email'; exit 1; fi
grep -q 'password: ' "$work/secret"
grep -q '^docker compose up -d' "$work/calls"
if grep -q 'ufw allow 25' "$work/calls"; then echo 'unexpected mail port'; exit 1; fi
# The Updates page's host helper is installed and announced to the server.
grep -q '^systemctl enable --now artcraft-update.path' "$work/calls"
grep -q '"kind":"compose"' "$work/root/data/updates/updater.json"
grep -q '^systemctl enable --now artcraft-mail.path' "$work/calls"
grep -q '"mail":true' "$work/root/data/mail/helper.json"

# 2. Domain, ACME mail, fixed password and mail on.
sed -i.bak -e 's/^ARTCRAFT_DOMAIN=.*/ARTCRAFT_DOMAIN=cloud.example.eu/' \
  -e 's/^ARTCRAFT_ACME_EMAIL=.*/ARTCRAFT_ACME_EMAIL=me@example.eu/' \
  -e 's/^ARTCRAFT_ADMIN_PASSWORD=.*/ARTCRAFT_ADMIN_PASSWORD=Secret123/' \
  -e 's/^ARTCRAFT_MAIL=.*/ARTCRAFT_MAIL=1/' "$work/root/.env.orig"
run
grep -qx 'ARTCRAFT_DOMAIN=cloud.example.eu' "$work/root/.env"
grep -qx 'ARTCRAFT_ADMIN_PASSWORD=Secret123' "$work/root/.env"
grep -q 'email me@example.eu' "$work/root/Caddyfile"
grep -q '^cloud.example.eu {' "$work/root/Caddyfile"
grep -q '^docker compose --profile mail up -d' "$work/calls"
grep -q 'ufw allow 25/tcp' "$work/calls"
# mail-setup.sh ran; the stubbed `mail test` succeeds, so it only retires the setup login.
grep -q 'compose --profile mail exec -T artcraft-cloud artcraft-cloud mail test' "$work/calls"
grep -qx 'STALWART_RECOVERY_ADMIN=' "$work/root/.env"
[ -e "$work/root/.mail-ready" ]
# With .mail-ready, a re-run does not touch mail again.
: > "$work/calls"
env PATH="$work/bin:$PATH" ARTCRAFT_ROOT="$work/root" ARTCRAFT_LOG="$work/log" \
  ARTCRAFT_SECRET_FILE="$work/secret" ARTCRAFT_WAIT_SECONDS=0 bash "$work/root/install.sh" > /dev/null
if grep -q 'mail test' "$work/calls"; then echo 'mail setup ran twice'; exit 1; fi
rm "$work/root/.mail-ready"
# Without it, a one-time Stalwart setup login is generated first.
cp "$work/root/.env.orig" "$work/root/.env"
printf '#!/bin/sh\nexit 1\n' > "$work/root/mail-setup.sh.stub"
cp "$work/root/mail-setup.sh" "$work/root/mail-setup.sh.real"
cp "$work/root/mail-setup.sh.stub" "$work/root/mail-setup.sh"
env PATH="$work/bin:$PATH" ARTCRAFT_ROOT="$work/root" ARTCRAFT_LOG="$work/log" \
  ARTCRAFT_SECRET_FILE="$work/secret" ARTCRAFT_WAIT_SECONDS=0 bash "$work/root/install.sh" > /dev/null
grep -Eq '^STALWART_RECOVERY_ADMIN=admin:[A-Za-z0-9]{32}$' "$work/root/.env"
grep -q 'Mail is not connected yet' "$work/log"
cp "$work/root/mail-setup.sh.real" "$work/root/mail-setup.sh"

# 3. mail-setup.sh against a fake Stalwart: bootstrap, restart, connect, retire the setup login.
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
python3 - "$port" "$work" <<'PY' &
import base64, json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
port, work = int(sys.argv[1]), sys.argv[2]
state = {"setup": None, "admin": "admin"}
def login(h):
    raw = h.headers.get("Authorization", "")
    return base64.b64decode(raw[6:]).decode() if raw.startswith("Basic ") else ""
def normal():  # the docker stub touches this file on "restart stalwart"
    return state["setup"] is not None and os.path.exists(os.path.join(work, "restarted"))
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data))); self.end_headers(); self.wfile.write(data)
    def do_GET(self):
        who = login(self)
        if not normal() and who == "admin:" + "R" * 32:
            return self.reply(200, {"permissions": ["sysBootstrapGet", "sysBootstrapUpdate"]})
        if normal() and who in ("admin@cloud.example.eu:Gen3rated", "mailadmin@cloud.example.eu:Gen3rated"):
            return self.reply(200, {"permissions": ["sysDomainGet", "sysAccountCreate"]})
        self.reply(401, {})
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        call = body["methodCalls"][0]
        if normal() and login(self) == "admin@cloud.example.eu:Gen3rated" and call[0] == "x:Account/query":
            return self.reply(200, {"methodResponses": [["x:Account/query", {"ids": ["b", "c"]}, "q"],
                ["x:Account/get", {"list": [{"id": "c", "name": "someone"}, {"id": "b", "name": state["admin"]}]}, "g"]]})
        if normal() and login(self) == "admin@cloud.example.eu:Gen3rated" and call[0] == "x:Account/set":
            assert call[1] == {"update": {"b": {"name": "mailadmin"}}}, call
            state["admin"] = "mailadmin"
            open(os.path.join(work, "renamed"), "w").close()
            return self.reply(200, {"methodResponses": [["x:Account/set", {"updated": {"b": None}}, "s"]]})
        if normal() or login(self) != "admin:" + "R" * 32 or call[0] != "x:Bootstrap/set":
            return self.reply(401, {})
        state["setup"] = call[1]["update"]["singleton"]
        with open(os.path.join(work, "bootstrap.json"), "w") as f:
            json.dump(state["setup"], f)
        self.reply(200, {"methodResponses": [["x:Bootstrap/set", {"updated": {"singleton": {"username": "admin@cloud.example.eu", "secret": "Gen3rated"}}}, "b"]]})
HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
fake=$!
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin3"
cat > "$work/bin3/docker" <<SH
#!/bin/sh
echo "docker \$*" >> "$work/calls"
case "\$*" in
  *"mail test"*) exit 1 ;;
  *"mail connect"*) cat > "$work/stdin"; exit 0 ;;
  *"restart stalwart"*) touch "$work/restarted" ;;
esac
exit 0
SH
chmod +x "$work/bin3/docker"
grep -v '^STALWART_RECOVERY_ADMIN=' "$work/root/.env" > "$work/env3"
printf 'STALWART_RECOVERY_ADMIN=admin:%s\n' "$(printf 'R%.0s' $(seq 32))" >> "$work/env3"
cp "$work/env3" "$work/root/.env"
: > "$work/calls"
env PATH="$work/bin3:$PATH" ARTCRAFT_ROOT="$work/root" ARTCRAFT_MAIL_SECRET_FILE="$work/mail-admin" \
  ARTCRAFT_STALWART_API="http://127.0.0.1:$port" ARTCRAFT_WAIT_SECONDS=0.2 ARTCRAFT_WAIT_TRIES=50 \
  bash "$work/root/mail-setup.sh" > "$work/mail-log"
python3 - "$work/bootstrap.json" <<'PY'
import json, sys
b = json.load(open(sys.argv[1]))
assert b["defaultHostname"] == "mail.cloud.example.eu" and b["defaultDomain"] == "cloud.example.eu", b
assert b["generateDkimKeys"] is True and "dataStore" not in b, b
PY
# Stalwart's administrator was renamed so artcraftCloud's admin can have admin@<domain>.
[ -e "$work/renamed" ]
grep -qx 'user: mailadmin@cloud.example.eu' "$work/mail-admin"
[ "$(stat -c %a "$work/mail-admin" 2> /dev/null || stat -f %Lp "$work/mail-admin")" = 600 ]
grep -qx 'Gen3rated' "$work/stdin"
grep -q 'mail connect --url http://stalwart:8080 --admin mailadmin@cloud.example.eu --public-host mail.cloud.example.eu' "$work/calls"
grep -q 'compose --profile mail up -d stalwart' "$work/calls"
grep -qx 'STALWART_RECOVERY_ADMIN=' "$work/root/.env"
[ -e "$work/root/.mail-ready" ]
if grep -q 'Gen3rated' "$work/mail-log"; then echo 'secret in the log'; exit 1; fi

# 4. update.sh: the running image checks the request, then the new one is pulled by digest and
# started; a refused request changes nothing; a server that does not come up is put back.
ref="ghcr.io/gheiler/artcraft-cloud:0.3.1@sha256:$(printf 'a%.0s' $(seq 64))"
u="$work/u"
mkdir -p "$u/bin" "$u/root/data/updates" "$u/root/data/backups/1700000000-abcdef" "$u/root/data/registry"
cp "$work/root/update.sh" "$u/root/update.sh"
cat > "$u/bin/docker" <<SH
#!/bin/sh
echo "docker \$*" >> "$u/calls"
case "\$*" in
  *"updates check-request"*)
    [ -e "$u/refuse" ] && { echo "error: not in the signed registry" >&2; exit 1; }
    cat "$u/checked"; exit 0 ;;
  *healthcheck*) [ -e "$u/unhealthy" ] && exit 1; exit 0 ;;
esac
exit 0
SH
printf '#!/bin/sh\nexit 0\n' > "$u/bin/chown"
printf '#!/bin/sh\nexit 0\n' > "$u/bin/flock"
chmod +x "$u/bin/"*
update() { # update [restore_backup]: one request, one run of update.sh
  printf 'ARTCRAFT_DOMAIN=cloud.example.eu\nARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.3.0\n' > "$u/root/.env"
  printf '{"id":"1700000001-abcdef","action":"x"}' > "$u/root/data/updates/request.json"
  printf 'id=1700000001-abcdef\naction=%s\nversion=0.3.1\nreference=%s\nrestore_backup=%s\n' \
    "$([ -n "${1:-}" ] && echo rollback || echo update)" "$ref" "${1:-}" > "$u/checked"
  : > "$u/calls"
  env PATH="$u/bin:$PATH" ARTCRAFT_ROOT="$u/root" ARTCRAFT_UPDATE_LOG="$u/log" ARTCRAFT_WAIT_SECONDS=0 \
    ARTCRAFT_WAIT_TRIES=2 bash "$u/root/update.sh" || true
}
state() { python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); print(s["state"], s["id"])' "$u/root/data/updates/status.json"; }
update
[ "$(state)" = "done 1700000001-abcdef" ]
grep -qx "ARTCRAFT_IMAGE=$ref" "$u/root/.env"
grep -q "^docker run --rm --read-only .* ghcr.io/gheiler/artcraft-cloud:0.3.0 updates check-request" "$u/calls"
grep -qx "docker pull $ref" "$u/calls"
grep -qx 'docker compose up -d artcraft-cloud' "$u/calls"
[ ! -e "$u/root/data/updates/request.json" ] && [ ! -e "$u/root/data/updates/request.processing.json" ]
touch "$u/refuse"; update; rm "$u/refuse"
[ "$(state)" = "failed 1700000001-abcdef" ]
grep -qx 'ARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.3.0' "$u/root/.env"
if grep -q 'docker pull' "$u/calls"; then echo 'pulled a refused image'; exit 1; fi
touch "$u/unhealthy"; update; rm "$u/unhealthy"
[ "$(state)" = "reverted 1700000001-abcdef" ]
grep -qx 'ARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.3.0' "$u/root/.env"
# A rollback with the database from a backup: the database in use is kept aside first.
echo now > "$u/root/data/db.sqlite"; echo before > "$u/root/data/backups/1700000000-abcdef/db.sqlite"
update 1700000000-abcdef
[ "$(state)" = "done 1700000001-abcdef" ]
grep -qx before "$u/root/data/db.sqlite"
grep -qx now "$u/root/data/backups"/replaced-*/db.sqlite
grep -qx 'docker compose stop artcraft-cloud' "$u/calls"
# Nothing to do without a request.
: > "$u/calls"
env PATH="$u/bin:$PATH" ARTCRAFT_ROOT="$u/root" ARTCRAFT_UPDATE_LOG="$u/log" bash "$u/root/update.sh"
[ ! -s "$u/calls" ]
# 5. Storage: buckets are added in the app (Storages), never in .env. An extra files folder on
#    the host passes through to the container untouched.
sed -i.bak 's|^ARTCRAFT_STORAGE_DIR=.*|ARTCRAFT_STORAGE_DIR=/srv/bigdisk|' "$work/root/.env.orig"
run
grep -qx 'ARTCRAFT_STORAGE_DIR=/srv/bigdisk' "$work/root/.env"
# compose.yaml passes the value through to the container; Docker Compose resolves it from .env.
grep -qF 'ARTCRAFT_STORAGE_DIR: ${ARTCRAFT_STORAGE_DIR:-}' "$work/root/compose.yaml"
rm -f "$work/root/.env.orig.bak"

# 6. mail-enable.sh: the Mail page's "Add mail" turns mail on, opens the ports, starts Stalwart and
#    runs mail-setup.sh; failures are reported to the Mail page, and a retry works.
m="$work/m"
mkdir -p "$m/bin" "$m/root/data/mail" "$m/root/data/updates" "$m/systemd"
for f in mail-enable.sh mail-setup.sh update.sh compose.yaml; do cp "$work/root/$f" "$m/root/$f"; done
cat > "$m/bin/docker" <<SH
#!/bin/sh
echo "docker \$*" >> "$m/calls"
case "\$*" in
  *"mail test"*) [ -e "$m/connected" ] ;;
  *"up -d stalwart"*) [ -e "$m/nostart" ] && exit 1; touch "$m/connected"; exit 0 ;;
  *"rm -sf stalwart"*) [ -e "$m/nostop" ] && { echo "cannot stop" >&2; exit 1; }; rm -f "$m/connected"; exit 0 ;;
  *"mail disconnect"*) exit 0 ;;
  "create "*) echo cid123; exit 0 ;;
  "cp "*)
    case "\$2" in
      *host-files.sha256) tar -cf - -C "$here" host-files.sha256 2>/dev/null || tar -cf - -C "$here" ./host-files.sha256 ;;
      *host/.) tar -cf - -C "$here/host" . | tar -xf - -C "\${3:-/nonexistent}" ;;
    esac
    exit 0 ;;
  *"updates check-request"*) printf 'id=1700000002-abcdef\naction=update\nversion=0.4.1\nreference=%s\nrestore_backup=\n' "$ref" ;;
  *) exit 0 ;;
esac
SH
for c in ufw systemctl chown; do printf '#!/bin/sh\necho "%s $*" >> "%s/calls"\n' "$c" "$m" > "$m/bin/$c"; done
chmod +x "$m/bin/"*
printf 'ARTCRAFT_DOMAIN=cloud.example.eu\nARTCRAFT_MAIL=0\nARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.4.0\n' > "$m/root/.env"
mstate() { python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); print(s["state"], s["id"])' "$m/root/data/mail/status.json"; }
enable_mail() {
  printf '{"id":"1700000003-abcdef","action":"enable","requested_by":"admin"}' > "$m/root/data/mail/request.json"
  : > "$m/calls"
  env PATH="$m/bin:$PATH" ARTCRAFT_ROOT="$m/root" ARTCRAFT_MAIL_LOG="$m/log" ARTCRAFT_MAIL_SECRET_FILE="$m/mail-admin" \
    ARTCRAFT_WAIT_SECONDS=0 ARTCRAFT_WAIT_TRIES=2 bash "$m/root/mail-enable.sh" > /dev/null 2>&1 || true
}
# Starting Stalwart fails: reported, ARTCRAFT_MAIL already on, nothing left behind.
touch "$m/nostart"
enable_mail
[ "$(mstate)" = "failed 1700000003-abcdef" ]
grep -qx 'ARTCRAFT_MAIL=1' "$m/root/.env"
[ ! -e "$m/root/data/mail/request.json" ] && [ ! -e "$m/root/data/mail/request.processing.json" ]
# Try again: succeeds and connects.
rm "$m/nostart"; rm -f "$m/connected"
enable_mail
[ "$(mstate)" = "done 1700000003-abcdef" ]
grep -q '^ufw allow 25/tcp' "$m/calls" && grep -q '^ufw allow 465/tcp' "$m/calls" && grep -q '^ufw allow 993/tcp' "$m/calls"
grep -q 'docker compose --profile mail up -d stalwart' "$m/calls"
grep -Eq '^STALWART_RECOVERY_ADMIN=admin:[A-Za-z0-9]{32}$' "$m/root/.env" || grep -qx 'STALWART_RECOVERY_ADMIN=' "$m/root/.env"
[ ! -e "$m/root/data/mail/request.processing.json" ]
# Again when mail is already connected: still done (idempotent).
touch "$m/root/.mail-ready"
enable_mail
[ "$(mstate)" = "done 1700000003-abcdef" ]
# Without an own domain nothing is changed.
sed -i.bak 's/^ARTCRAFT_DOMAIN=.*/ARTCRAFT_DOMAIN=203-0-113-10.sslip.io/; s/^ARTCRAFT_MAIL=.*/ARTCRAFT_MAIL=0/' "$m/root/.env"
enable_mail
[ "$(mstate)" = "failed 1700000003-abcdef" ]
grep -qx 'ARTCRAFT_MAIL=0' "$m/root/.env"
if grep -q 'up -d stalwart' "$m/calls"; then echo 'started mail without a domain'; exit 1; fi
# Nothing to do without a request.
: > "$m/calls"
env PATH="$m/bin:$PATH" ARTCRAFT_ROOT="$m/root" ARTCRAFT_MAIL_LOG="$m/log" bash "$m/root/mail-enable.sh"
[ ! -s "$m/calls" ]

# 6b. Turning mail off: action "disable" sets ARTCRAFT_MAIL=0, disconnects artcraftCloud, stops and
#     removes the Stalwart container (volumes kept) and closes the mail ports; mail can be added
#     again afterwards. A failure saves the end of the log, without secrets, for "View details".
sed -i.bak 's/^ARTCRAFT_DOMAIN=.*/ARTCRAFT_DOMAIN=cloud.example.eu/; s/^ARTCRAFT_MAIL=.*/ARTCRAFT_MAIL=1/' "$m/root/.env"
printf 'ARTCRAFT_ADMIN_PASSWORD=Sup3rSecretPw\n' >> "$m/root/.env"
disable_mail() {
  printf '{"id":"%s","action":"disable","requested_by":"admin"}' "${1:-1700000004-abcdef}" > "$m/root/data/mail/request.json"
  : > "$m/calls"
  env PATH="$m/bin:$PATH" ARTCRAFT_ROOT="$m/root" ARTCRAFT_MAIL_LOG="$m/log" \
    bash "$m/root/mail-enable.sh" > /dev/null 2>&1 || true
}
# Stopping the mail server fails: reported as a turn-off, with the log excerpt and no secrets.
touch "$m/nostop"
echo 'password: Sup3rSecretPw' >> "$m/log"
echo 'Authorization: Bearer abcdefghijklmnop' >> "$m/log"
disable_mail
[ "$(mstate)" = "failed 1700000004-abcdef" ]
python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); assert s["action"] == "disable", s' "$m/root/data/mail/status.json"
if grep -q 'details: /var/log' "$m/root/data/mail/status.json"; then echo 'log path shown to the user'; exit 1; fi
[ -s "$m/root/data/mail/setup.log" ]
grep -q 'artcraftCloud mail request' "$m/root/data/mail/setup.log"
if grep -q 'Sup3rSecretPw' "$m/root/data/mail/setup.log"; then echo 'secret in the log excerpt'; exit 1; fi
if grep -q 'abcdefghijklmnop' "$m/root/data/mail/setup.log"; then echo 'token in the log excerpt'; exit 1; fi
grep -q 'mail disconnect' "$m/calls"
[ ! -e "$m/root/data/mail/request.processing.json" ]
# Try again: succeeds.
rm "$m/nostop"
disable_mail 1700000005-abcdef
[ "$(mstate)" = "done 1700000005-abcdef" ]
grep -qx 'ARTCRAFT_MAIL=0' "$m/root/.env"
grep -q 'compose --profile mail exec -T artcraft-cloud artcraft-cloud mail disconnect' "$m/calls"
grep -q 'compose --profile mail rm -sf stalwart' "$m/calls"
if grep -q 'rm .* -v\|down -v\|--volumes' "$m/calls"; then echo 'mail volumes removed'; exit 1; fi
grep -q '^ufw delete allow 25/tcp' "$m/calls" && grep -q '^ufw delete allow 465/tcp' "$m/calls" && grep -q '^ufw delete allow 993/tcp' "$m/calls"
[ ! -e "$m/root/data/mail/setup.log" ]
# Again when mail is already off: still done (idempotent).
disable_mail 1700000006-abcdef
[ "$(mstate)" = "done 1700000006-abcdef" ]
# Add mail again after turning it off.
rm -f "$m/connected"
enable_mail
[ "$(mstate)" = "done 1700000003-abcdef" ]
grep -qx 'ARTCRAFT_MAIL=1' "$m/root/.env"
grep -q 'docker compose --profile mail up -d stalwart' "$m/calls"
python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); assert s.get("action") == "enable", s' "$m/root/data/mail/status.json"
# An enable failure also saves the log excerpt, and names no log path.
touch "$m/nostart"
enable_mail
[ "$(mstate)" = "failed 1700000003-abcdef" ]
[ -s "$m/root/data/mail/setup.log" ]
if grep -q 'details: /var/log' "$m/root/data/mail/status.json"; then echo 'log path shown to the user'; exit 1; fi
rm "$m/nostart"

# 7. After an update, update.sh refreshes the recipe's host files from the new image, so a server
#    set up with an older recipe gets mail-enable.sh and the artcraft-mail units.
cp "$work/root/mail-enable.sh" "$m/keep"
rm -f "$m/root/mail-enable.sh" "$m/root/data/mail/helper.json"
printf '#!/old/update.sh\n' > "$m/root/update.sh"
printf 'ARTCRAFT_DOMAIN=cloud.example.eu\nARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:0.4.0\n' > "$m/root/.env"
printf '{"id":"1700000002-abcdef","action":"update"}' > "$m/root/data/updates/request.json"
: > "$m/calls"
env PATH="$m/bin:$PATH" ARTCRAFT_ROOT="$m/root" ARTCRAFT_UPDATE_LOG="$m/log" ARTCRAFT_SYSTEMD_DIR="$m/systemd" \
  ARTCRAFT_WAIT_SECONDS=0 ARTCRAFT_WAIT_TRIES=2 bash "$work/root/update.sh" || true
python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); assert s["state"] == "done", s' "$m/root/data/updates/status.json"
cmp "$m/root/mail-enable.sh" "$m/keep"
cmp "$m/root/update.sh" "$work/root/update.sh"
cmp "$m/systemd/artcraft-mail.path" "$here/host/artcraft-mail.path"
cmp "$m/systemd/artcraft-mail.service" "$here/host/artcraft-mail.service"
grep -q '"mail":true' "$m/root/data/mail/helper.json"
grep -q '^systemctl enable --now artcraft-mail.path' "$m/calls"
grep -q "^docker create $ref" "$m/calls"
[ ! -e "$m/root/.env.new" ]

echo "cloud-init recipe OK"
