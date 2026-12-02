#!/usr/bin/env bash
# Called by scripts/release.sh and scripts/release-pr.sh: sets the shared version in the Cargo
# workspace and the npm package, rebuilds the browser client (its decoder changes with the
# version), turns the Unreleased changelog section into the release section with compare
# links, runs scripts/release-check.sh and stages the changed files. It commits nothing.
# --files lists the files it may change.
#   scripts/prepare-release.sh <version>      e.g. scripts/prepare-release.sh 0.2.0
#   scripts/prepare-release.sh --files
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
files=(Cargo.toml Cargo.lock crates/kumobad/Cargo.toml CHANGELOG.md sdk/typescript/package.json sdk/typescript/package-lock.json sdk/typescript/src/view/codec.ts crates/kumoba-view/viewer/view.js)
if [[ "${1:-}" == --files ]]; then printf '%s\n' "${files[@]}"; exit 0; fi
version=${1:?usage: prepare-release.sh <version>}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "not a semver version: $version" >&2; exit 2; }
git tag -l "v$version" | grep -q . && { echo "tag v$version already exists" >&2; exit 2; }
grep -q '^## \[Unreleased\]$' CHANGELOG.md || { echo 'CHANGELOG.md needs an Unreleased section' >&2; exit 2; }
previous=$(git describe --tags --abbrev=0 --match 'v*') || { echo 'no v* tag is reachable from HEAD; fetch the tags and full history first' >&2; exit 2; }
today=$(date -u +%Y-%m-%d)

perl -0pi -e "s/^(\[workspace\.package\]\n(?:.*\n)*?)version = \"[^\"]+\"/\$1version = \"$version\"/m" Cargo.toml
perl -pi -e "s/^(kumoba-protocol = \{ version = )\"[^\"]+\"/\$1\"$version\"/" Cargo.toml
perl -pi -e "s/^(kumoba = \{ version = )\"[^\"]+\"/\$1\"$version\"/" crates/kumobad/Cargo.toml
# --offline needs the registry index in the local cache, which a fresh CI runner does not have.
cargo update --workspace --offline --quiet 2>/dev/null || cargo update --workspace --quiet
registry_packages() { perl -0ne 'while (/^\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"\nsource = /mg) { print "$1 $2\n" }'; }
if ! diff <(git show HEAD:Cargo.lock | registry_packages) <(registry_packages < Cargo.lock) >&2; then
  echo 'cargo update changed dependencies in Cargo.lock; only the workspace crates may change' >&2
  exit 1
fi
(cd sdk/typescript && npm version "$version" --no-git-tag-version --allow-same-version >/dev/null)
bash scripts/build-view.sh >/dev/null

perl -pi -e "s/^## \[Unreleased\]\$/## [Unreleased]\n\n## [$version] - $today/" CHANGELOG.md
perl -pi -e "s{^\[Unreleased\]: .*\$}{[Unreleased]: https://github.com/Parassharmaa/kumoba/compare/v$version...HEAD\n[$version]: https://github.com/Parassharmaa/kumoba/compare/$previous...v$version}" CHANGELOG.md

bash scripts/release-check.sh "v$version"
bash scripts/release-notes.sh "$version" >/dev/null
git add "${files[@]}"
