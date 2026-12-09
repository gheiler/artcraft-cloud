#!/bin/sh
# Bump the release version everywhere it appears (docs/releasing.md, step 1):
#
#   scripts/bump-version.sh 0.4.0
#
# It edits Cargo.toml (and Cargo.lock via cargo update), the image tag in the cloud-init recipe
# (two places), the update-test fixtures in deploy/cloud-init/check.sh, version / appVersion in
# deploy/helm/artcraft-cloud/Chart.yaml, and re-renders deploy/kubernetes/artcraft-cloud.yaml
# (needs helm). Then it verifies what deploy/cloud-init/check.sh (CI) checks. Listing the release
# in the signed registry (step 4 of docs/releasing.md) stays manual:
#   artcraft-cloud registry add-cloud-version <version> --recommend
set -eu
cd "$(dirname "$0")/.."

[ $# -eq 1 ] || { echo "usage: $0 <version>   (e.g. $0 0.4.0)" >&2; exit 2; }
new=$1
printf '%s' "$new" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || { echo "not a plain x.y.z version: $new" >&2; exit 2; }

old=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
[ -n "$old" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
[ "$new" != "$old" ] || { echo "Cargo.toml is already at $old" >&2; exit 2; }

command -v helm > /dev/null || { echo "helm is needed to re-render deploy/kubernetes/artcraft-cloud.yaml" >&2; exit 1; }
command -v cargo > /dev/null || { echo "cargo is needed to update Cargo.lock" >&2; exit 1; }

# sub FILE OLD NEW: replace OLD with NEW where OLD ends a version token (not followed by another
# digit or dot, so 0.3.1 never matches inside 0.3.11). One version per line everywhere.
sub() {
  tmp="$1.tmp$$"
  awk -v old="$2" -v new="$3" '{
    line = ""; rest = $0
    while ((i = index(rest, old)) > 0) {
      after = substr(rest, i + length(old), 1)
      if (after == "" || after !~ /[0-9.]/) {
        line = line substr(rest, 1, i - 1) new
      } else {
        line = line substr(rest, 1, i + length(old) - 1)
      }
      rest = substr(rest, i + length(old))
    }
    print line rest
  }' "$1" > "$tmp"
  mv "$tmp" "$1"
}

sub Cargo.toml "version = \"$old\"" "version = \"$new\""
sub deploy/cloud-init/artcraft-cloud.yaml "artcraft-cloud:$old" "artcraft-cloud:$new"
sub deploy/cloud-init/check.sh "artcraft-cloud:$old@sha256" "artcraft-cloud:$new@sha256"
sub deploy/cloud-init/check.sh "version=$old" "version=$new"
sub deploy/helm/artcraft-cloud/Chart.yaml "version: $old" "version: $new"
sub deploy/helm/artcraft-cloud/Chart.yaml "appVersion: \"$old\"" "appVersion: \"$new\""

cargo update -w --quiet

sh scripts/render-manifest.sh

# The checks deploy/cloud-init/check.sh runs on the bumped files.
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
[ "$version" = "$new" ] || { echo "Cargo.toml does not say $new" >&2; exit 1; }
for f in deploy/cloud-init/artcraft-cloud.yaml deploy/kubernetes/artcraft-cloud.yaml; do
  if grep -o 'ghcr.io/gheiler/artcraft-cloud:[^}" ]*' "$f" | grep -vqx "ghcr.io/gheiler/artcraft-cloud:$new"; then
    echo "$f pulls another image than ghcr.io/gheiler/artcraft-cloud:$new" >&2; exit 1
  fi
done
grep -qx "appVersion: \"$new\"" deploy/helm/artcraft-cloud/Chart.yaml || { echo "Chart appVersion is not $new" >&2; exit 1; }
if grep -rn -- "$old" Cargo.toml deploy/cloud-init/artcraft-cloud.yaml deploy/kubernetes/artcraft-cloud.yaml \
    deploy/helm/artcraft-cloud/Chart.yaml; then
  echo "the old version $old is still there (see matches above)" >&2; exit 1
fi

echo "bumped $old -> $new"
echo "left to do by hand: artcraft-cloud registry add-cloud-version $new --recommend (docs/releasing.md, step 4)"
