# Releasing

A deploy gets one release everywhere: the cloud-init recipe (`deploy/cloud-init/artcraft-cloud.yaml`),
the Helm chart and the Kubernetes manifest all pull `ghcr.io/gheiler/artcraft-cloud:<version>`, the
workspace version in `Cargo.toml`. `deploy/cloud-init/check.sh` (CI) fails when they differ. So a
server set up from a recipe runs the server code that recipe was written for: a recipe that expects
automatic mailboxes never meets an image without them.

Images: CI pushes `:latest` and `:main` on every push to `main`, `:pr-N` for pull requests (built, not
pushed) and `:<version>` (e.g. `:0.2.0`) for a tag `v<version>`.

## Steps

1. In a PR: bump `version` in `Cargo.toml` (then `cargo check` to update `Cargo.lock`), the image
   tag in the recipe (two places), and `version` / `appVersion` in
   `deploy/helm/artcraft-cloud/Chart.yaml`; then `sh scripts/render-manifest.sh` (needs helm) for
   `deploy/kubernetes/artcraft-cloud.yaml`. `deploy/cloud-init/check.sh` tells you
   what you missed.
2. Merge it, then tag the merge commit and push the tag:
   `git tag v0.2.0 <merge commit> && git push origin v0.2.0`.
3. Wait for CI on the tag: the `docker image` job publishes `ghcr.io/gheiler/artcraft-cloud:0.2.0`.
   Until then the recipe on `main` names an image that does not exist yet, so do 2 and 3 right
   after merging.
4. artcraftcloud.com: set `scripts/cloud-init.ref` in artcraft-cloud-web to `v0.2.0`, run
   `scripts/sync-cloud-init.sh`, and deploy the site. The wizard then hands out exactly the tagged
   recipe.

Existing servers keep the image their `.env` names (`ARTCRAFT_IMAGE`). To update one: set
`ARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:<version>` in `/opt/artcraft/.env` and run
`bash /opt/artcraft/install.sh`.
