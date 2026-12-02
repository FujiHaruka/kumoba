#!/usr/bin/env bash
# Called by .github/workflows/release.yml with an OIDC token from npm trusted publishing:
# publishes the package that the check job packed, after checking its name and version,
# with --ignore-scripts and no npm ci, so no package script or dependency runs while the
# token can publish. npm signs the provenance over the tarball. Skips a version npm already
# has, so a rerun after a failure later in the workflow is safe.
#   scripts/publish-npm.sh <tarball>      e.g. scripts/publish-npm.sh dist/npm/kumoba-0.2.0.tgz
set -euo pipefail
cd "$(dirname "$0")/.."
tarball=${1:?usage: publish-npm.sh <tarball>}
version=$(bash scripts/version.sh)
[[ "$(basename "$tarball")" == "kumoba-$version.tgz" ]] || { echo "expected kumoba-$version.tgz, got $tarball" >&2; exit 1; }
read -r name packed < <(tar -xzOf "$tarball" package/package.json | jq -r '"\(.name) \(.version)"')
[[ "$name" == kumoba && "$packed" == "$version" ]] || { echo "the tarball holds $name@$packed, not kumoba@$version" >&2; exit 1; }
if npm view "kumoba@$version" version >/dev/null 2>&1; then
  printf 'skip kumoba@%s: already on npm\n' "$version"
  exit 0
fi
[[ "$tarball" == /* || "$tarball" == ./* ]] || tarball=./$tarball
npm publish "$tarball" --ignore-scripts --provenance
