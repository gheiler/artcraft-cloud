# Releasing

A deploy gets one release everywhere: the cloud-init recipe (`deploy/cloud-init/artcraft-cloud.yaml`),
the Helm chart and the Kubernetes manifest all pull `ghcr.io/gheiler/artcraft-cloud:<version>`, the
workspace version in `Cargo.toml`. `deploy/cloud-init/check.sh` (CI) fails when they differ. So a
server set up from a recipe runs the server code that recipe was written for: a recipe that expects
automatic mailboxes never meets an image without them.

Images: CI pushes `:latest` and `:main` on every push to `main`, `:pr-N` for pull requests (built, not
pushed) and `:<version>` (e.g. `:0.2.0`) for a tag `v<version>`. The Release workflow publishes
`:<version>` on its own: after green CI on main it tags the merge commit `v<version>` — only when
that tag does not exist yet — builds the image and opens the GitHub release. A merge that does not
bump the version releases nothing.

## Steps

1. In a PR: `sh scripts/bump-version.sh <version>` (e.g. `0.3.2`). It does all of step 1 for you:
   `version` in `Cargo.toml` (and `Cargo.lock`), the image tag in the recipe (two places), the
   update-test fixtures in `deploy/cloud-init/check.sh`, `version` / `appVersion` in
   `deploy/helm/artcraft-cloud/Chart.yaml`, and `sh scripts/render-manifest.sh` for
   `deploy/kubernetes/artcraft-cloud.yaml` (needs helm and cargo). It then verifies what
   `deploy/cloud-init/check.sh` (CI) checks.
2. Merge it. When CI is green, the Release workflow tags the merge commit and publishes the image
   in the same run — no manual tag, and no window where the recipe on `main` names an image that
   does not exist yet.
3. artcraftcloud.com: its CD's `recipe-ref` job opens a pull request pointing
   `scripts/cloud-init.ref` at the new tag once the image is on ghcr. Merge that PR and the
   wizard hands out exactly that recipe.
4. In a PR, list the release in the signed registry so the Updates page offers it to running servers:
   `artcraft-cloud registry add-cloud-version <version> --recommend` ([updates.md](updates.md)).

Existing servers keep the image their `.env` names (`ARTCRAFT_IMAGE`). The super admin updates one
from the Updates page, which backs up the database first ([updates.md](updates.md)). By hand: set
`ARTCRAFT_IMAGE=ghcr.io/gheiler/artcraft-cloud:<version>` in `/opt/artcraft/.env` and run
`bash /opt/artcraft/install.sh`.
