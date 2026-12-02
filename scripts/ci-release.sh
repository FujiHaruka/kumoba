#!/usr/bin/env bash
# Called by .github/workflows/release.yml before anything is published: the version in the
# tag must match the manifests and the changelog, and both registries must accept a dry run.
# Packs the npm package into dist/npm, which publish-npm publishes without running any of
# its scripts or dependencies.
#   scripts/ci-release.sh [tag]      no tag on a manual dry run
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
tag=${1:-}
version=$(bash scripts/version.sh)
if [[ -n "$tag" ]]; then
  bash scripts/release-check.sh "$tag"
  bash scripts/release-notes.sh "$version" > /dev/null
fi
bash scripts/ci-lint.sh
cargo test --workspace --lib --bins --locked
cargo publish --workspace --dry-run --locked
cd sdk/typescript
npm run build
npm test
rm -rf ../../dist/npm
mkdir -p ../../dist/npm
npm pack --pack-destination ../../dist/npm
