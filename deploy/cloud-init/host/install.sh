#!/usr/bin/env bash
# Idempotent: safe to run again after editing /opt/artcraft/.env.
set -euo pipefail
# The overrides exist for deploy/cloud-init/check.sh, which runs this script with stubs.
root=${ARTCRAFT_ROOT:-/opt/artcraft}
secret_file=${ARTCRAFT_SECRET_FILE:-/root/artcraft-admin-password.txt}
cd "$root"
exec > >(tee -a "${ARTCRAFT_LOG:-/var/log/artcraft-install.log}") 2>&1
echo "== artcraftCloud install $(date -Is)"

setenv() { # setenv KEY VALUE: rewrite one line of .env
  local tmp; tmp=$(mktemp); grep -v "^$1=" .env > "$tmp" || true
  printf '%s=%s\n' "$1" "$2" >> "$tmp"; cat "$tmp" > .env; rm -f "$tmp"
}
set -a
# shellcheck source=/dev/null
. ./.env
set +a

if [ -z "${ARTCRAFT_DOMAIN:-}" ]; then
  # The address the default route leaves from. On hosts that put the server behind NAT,
  # set ARTCRAFT_DOMAIN instead.
  ip=$(ip -4 route get 1.1.1.1 | awk '{for (i = 1; i < NF; i++) if ($i == "src") print $(i + 1)}')
  ARTCRAFT_DOMAIN="${ip//./-}.sslip.io"
  setenv ARTCRAFT_DOMAIN "$ARTCRAFT_DOMAIN"
  echo "No domain set, using $ARTCRAFT_DOMAIN"
fi

if [ -z "${ARTCRAFT_ADMIN_PASSWORD:-}" ]; then
  ARTCRAFT_ADMIN_PASSWORD=$(openssl rand -base64 24 | tr -dc 'A-Za-z0-9' | head -c 24)
  setenv ARTCRAFT_ADMIN_PASSWORD "$ARTCRAFT_ADMIN_PASSWORD"
fi
umask 077
printf 'https://%s\nuser: admin\npassword: %s\n' "$ARTCRAFT_DOMAIN" "$ARTCRAFT_ADMIN_PASSWORD" \
  > "$secret_file"

# Reload what was just written.
set -a
# shellcheck source=/dev/null
. ./.env
set +a

if ! command -v docker > /dev/null || ! docker compose version > /dev/null 2>&1; then
  curl -fsSL https://get.docker.com | sh
fi
systemctl enable --now docker

mkdir -p "$root/data/updates"
# The Updates page hands server updates to update.sh (artcraft-update.path watches for them).
printf '{"kind":"compose","version":1}\n' > "$root/data/updates/updater.json"
mkdir -p "$root/data/mail"
# The Mail page's "Add mail" hands the setup to mail-enable.sh (artcraft-mail.path watches).
printf '{"kind":"compose","mail":true}\n' > "$root/data/mail/helper.json"
# The image runs as an unprivileged user; let it own its data folder.
chown -R 10001 "$root/data"
systemctl daemon-reload
systemctl enable --now artcraft-update.path
systemctl enable --now artcraft-mail.path

# Caddy gets the certificate for the domain on its own.
{
  if [ -n "${ARTCRAFT_ACME_EMAIL:-}" ]; then printf '{\n  email %s\n}\n' "$ARTCRAFT_ACME_EMAIL"; fi
  printf '%s {\n  encode zstd gzip\n  reverse_proxy artcraft-cloud:8080\n}\n' "$ARTCRAFT_DOMAIN"
} > Caddyfile
chmod 644 Caddyfile

ufw allow 22/tcp
ufw allow 80/tcp
ufw allow 443
compose=(docker compose)
if [ "${ARTCRAFT_MAIL:-0}" = "1" ]; then
  ufw allow 25/tcp; ufw allow 465/tcp; ufw allow 993/tcp
  compose+=(--profile mail)
fi
ufw --force enable

# Mail: a one-time credential lets mail-setup.sh finish Stalwart's first-run setup and
# connect it to artcraftCloud; it is removed again when that is done.
mail_setup=0
if [ "${ARTCRAFT_MAIL:-0}" = "1" ] && [ ! -e "$root/.mail-ready" ]; then
  mail_setup=1
  if [ -z "${STALWART_RECOVERY_ADMIN:-}" ]; then
    STALWART_RECOVERY_ADMIN="admin:$(openssl rand -base64 36 | tr -dc 'A-Za-z0-9' | head -c 32)"
    setenv STALWART_RECOVERY_ADMIN "$STALWART_RECOVERY_ADMIN"
  fi
fi

"${compose[@]}" pull
"${compose[@]}" up -d --remove-orphans

if [ "$mail_setup" = "1" ]; then
  bash "$root/mail-setup.sh" || echo "Mail is not connected yet; run bash $root/mail-setup.sh again, or connect it in artcraftCloud under Mail."
fi

echo "Waiting for https://$ARTCRAFT_DOMAIN/healthz ..."
for _ in $(seq 1 "${ARTCRAFT_WAIT_TRIES:-60}"); do
  if curl -fsS -o /dev/null "https://$ARTCRAFT_DOMAIN/healthz"; then
    echo "artcraftCloud is up: https://$ARTCRAFT_DOMAIN (login in $secret_file)"
    exit 0
  fi
  sleep "${ARTCRAFT_WAIT_SECONDS:-10}"
done
echo "Started, but https://$ARTCRAFT_DOMAIN/healthz is not answering yet."
echo "Check DNS for $ARTCRAFT_DOMAIN and: docker compose -f $root/compose.yaml logs"
