#!/usr/bin/env bash
# Run by hand on a clean main checkout to cut a release without the release pull request:
# scripts/prepare-release.sh writes the version and the changelog section, then this commits
# and tags. Pushing the tag starts .github/workflows/release.yml.
#   scripts/release.sh <version>      e.g. scripts/release.sh 0.1.0
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?usage: release.sh <version>}
[[ -z "$(git status --porcelain)" ]] || { echo 'working tree must be clean' >&2; exit 2; }
[[ "$(git branch --show-current)" == main ]] || { echo 'release from main' >&2; exit 2; }
bash scripts/prepare-release.sh "$version"
git commit --quiet -m "Release v$version"
git tag -a "v$version" -m "kumoba v$version"
printf 'Tagged v%s. Publish with:\n  git push origin main v%s\n' "$version" "$version"
