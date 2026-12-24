#!/usr/bin/env bash
# Finishes Stalwart's first-run setup through its API and connects it to artcraftCloud, so
# mail works without opening Stalwart's admin UI. Called by install.sh; safe to run again.
#   1. Stalwart starts in bootstrap mode; STALWART_RECOVERY_ADMIN (from .env) signs in.
#   2. x:Bootstrap/set: host mail.<domain>, domain <domain>, DKIM keys. Stalwart answers with
#      its permanent administrator, saved to /root/artcraft-mail-admin.txt (0600).
#   3. Restart Stalwart and rename its administrator from admin@<domain> to
#      mailadmin@<domain>: admin@<domain> is the mailbox artcraftCloud's own admin gets.
#   4. `artcraft-cloud mail connect` uses that login once to create an API key; artcraftCloud
#      stores only the key (encrypted) and gives every person a mailbox <name>@<domain>.
#   5. Remove STALWART_RECOVERY_ADMIN (a full-access login while set) and restart Stalwart.
set -euo pipefail
root=${ARTCRAFT_ROOT:-/opt/artcraft}
admin_file=${ARTCRAFT_MAIL_SECRET_FILE:-/root/artcraft-mail-admin.txt}
api=${ARTCRAFT_STALWART_API:-http://127.0.0.1:8081}
tries=${ARTCRAFT_WAIT_TRIES:-60}
pause=${ARTCRAFT_WAIT_SECONDS:-5}
cd "$root"
set -a
# shellcheck source=/dev/null
. ./.env
set +a
compose=(docker compose --profile mail)
domain=${ARTCRAFT_DOMAIN:-}
host="mail.$domain"

setenv() { # setenv KEY VALUE: rewrite one line of .env
  local tmp; tmp=$(mktemp); grep -v "^$1=" .env > "$tmp" || true
  printf '%s=%s\n' "$1" "$2" >> "$tmp"; cat "$tmp" > .env; rm -f "$tmp"
}
# perms CREDENTIAL: Stalwart's permission list for a login, one per line (empty if refused).
perms() {
  curl -fsS -m 10 -u "$1" "$api/api/account" 2> /dev/null \
    | python3 -c 'import json,sys; print("\n".join(json.load(sys.stdin).get("permissions", [])))' 2> /dev/null || true
}
wait_up() { # until Stalwart answers HTTP at all
  for _ in $(seq 1 "$tries"); do
    case $(curl -s -o /dev/null -m 10 -w '%{http_code}' "$api/api/account" || true) in
      200 | 401 | 403) return 0 ;;
    esac
    sleep "$pause"
  done
  return 1
}
wait_for() { # wait_for CREDENTIAL PERMISSION
  for _ in $(seq 1 "$tries"); do
    if grep -qx "$2" <<< "$(perms "$1")"; then return 0; fi
    sleep "$pause"
  done
  return 1
}
# rename_admin: Stalwart's administrator admin@<domain> becomes mailadmin@<domain> (the file
# is updated), so artcraftCloud's admin can have the mailbox admin@<domain>. Idempotent.
rename_admin() {
  local user password new
  user=$(sed -n 's/^user: //p' "$admin_file" 2> /dev/null || true)
  password=$(sed -n 's/^password: //p' "$admin_file" 2> /dev/null || true)
  [ "${user%%@*}" = admin ] && [ -n "$password" ] || return 0
  new="mailadmin@${user#*@}"
  if STALWART_PW="$password" python3 - "$api" "$user" "$new" << 'PY'
import base64, json, os, sys, urllib.request
api, user, new = sys.argv[1:4]
auth = base64.b64encode(("%s:%s" % (user, os.environ["STALWART_PW"])).encode()).decode()
def call(calls):
    body = json.dumps({"using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"], "methodCalls": calls}).encode()
    req = urllib.request.Request(api + "/jmap/", body, {"Content-Type": "application/json", "Authorization": "Basic " + auth})
    return json.load(urllib.request.urlopen(req, timeout=30))["methodResponses"]
found = call([["x:Account/query", {}, "q"], ["x:Account/get", {"#ids": {"resultOf": "q", "name": "x:Account/query", "path": "/ids"}, "properties": ["name"]}, "g"]])
ids = [a["id"] for a in found[1][1].get("list", []) if a.get("name") == user.split("@")[0]]
if ids:
    done = call([["x:Account/set", {"update": {ids[0]: {"name": new.split("@")[0]}}}, "s"]])[0][1]
    if ids[0] not in (done.get("updated") or {}):
        sys.exit("Stalwart did not rename its administrator: %s" % json.dumps(done)[:300])
PY
  then
    sed -i.bak "s/^user: .*/user: $new/" "$admin_file" && rm -f "$admin_file.bak"
    echo "Stalwart's administrator is now $new (admin@${user#*@} is for artcraftCloud's admin)."
  else
    echo "Could not rename Stalwart's administrator; artcraftCloud's admin gets no mailbox until it is."
  fi
}
done_() {
  setenv STALWART_RECOVERY_ADMIN ""
  "${compose[@]}" up -d stalwart > /dev/null
  touch "$root/.mail-ready"
}

case "$domain" in
  "" | *.sslip.io)
    echo "Mail needs your own domain (ARTCRAFT_DOMAIN); skipped."
    exit 0 ;;
esac

if "${compose[@]}" exec -T artcraft-cloud artcraft-cloud mail test > /dev/null 2>&1; then
  echo "Mail is already connected."
  rename_admin
  done_
  exit 0
fi

if ! wait_up; then
  echo "Stalwart does not answer on $api; see: docker compose logs stalwart"
  exit 1
fi
recovery=${STALWART_RECOVERY_ADMIN:-}
if [ -n "$recovery" ] && grep -qx sysBootstrapUpdate <<< "$(perms "$recovery")"; then
  echo "Setting up Stalwart for $domain (mail host $host) ..."
  # ARTCRAFT_STALWART_DATA only for check.sh; the container's default is its data volume.
  body=$(python3 -c '
import json, sys
setup = {"defaultHostname": sys.argv[1], "defaultDomain": sys.argv[2], "requestTlsCertificate": False,
         "generateDkimKeys": True, "tracer": {"@type": "Stdout"}}
if sys.argv[3]:
    setup["dataStore"] = {"@type": "RocksDb", "path": sys.argv[3]}
print(json.dumps({"using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                  "methodCalls": [["x:Bootstrap/set", {"update": {"singleton": setup}}, "b"]]}))
' "$host" "$domain" "${ARTCRAFT_STALWART_DATA:-}")
  if ! login=$(curl -fsS -m 30 -u "$recovery" -H 'Content-Type: application/json' -d "$body" "$api/jmap/" \
    | python3 -c '
import json, sys
res = json.load(sys.stdin)["methodResponses"][0][1]
done = (res.get("updated") or {}).get("singleton") or {}
if not done.get("username") or not done.get("secret"):
    sys.exit("Stalwart did not accept the setup: %s" % json.dumps(res.get("notUpdated") or res)[:300])
print("Stalwart administrator (only for Stalwart itself; artcraftCloud already uses an API key)")
print("user: " + done["username"])
print("password: " + done["secret"])
'); then
    exit 1
  fi
  (umask 077 && printf '%s\n' "$login" > "$admin_file")
  "${compose[@]}" restart stalwart > /dev/null
fi

if [ ! -s "$admin_file" ]; then
  echo "Stalwart was set up before, and $admin_file is missing; connect it in artcraftCloud under Mail."
  exit 1
fi
user=$(sed -n 's/^user: //p' "$admin_file")
password=$(sed -n 's/^password: //p' "$admin_file")
if ! wait_for "$user:$password" sysDomainGet; then
  echo "Stalwart does not accept its administrator yet; see: docker compose logs stalwart"
  exit 1
fi
rename_admin
user=$(sed -n 's/^user: //p' "$admin_file")
if ! wait_for "$user:$password" sysDomainGet; then
  echo "Stalwart does not accept its renamed administrator yet; see: docker compose logs stalwart"
  exit 1
fi
printf '%s\n' "$password" | "${compose[@]}" exec -T artcraft-cloud \
  artcraft-cloud mail connect --url http://stalwart:8080 --admin "$user" --public-host "$host"
done_
echo "Mail is connected: everyone gets a mailbox <name>@$domain (artcraftCloud › Mail and People)."
