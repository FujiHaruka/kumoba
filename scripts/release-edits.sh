#!/usr/bin/env bash
# Called by scripts/prepare-release.sh to write a release, and by
# scripts/check-release-commit.sh to redo it on the files of the commit it was built on:
# sets the version in Cargo.toml, crates/kumobad/Cargo.toml and sdk/typescript/package.json,
# and turns the Unreleased changelog section into the release section with compare links.
# Text edits only, so the check can run it without building anything.
#   scripts/release-edits.sh <version> <previous-tag> <date> [dir]      dir defaults to the repo
set -euo pipefail
export V=${1:?usage: release-edits.sh <version> <previous-tag> <date> [dir]} P=${2:?usage: release-edits.sh <version> <previous-tag> <date> [dir]} D=${3:?usage: release-edits.sh <version> <previous-tag> <date> [dir]}
cd "${4:-$(dirname "$0")/..}"
perl -0pi -e 's/^(\[workspace\.package\]\n(?:.*\n)*?)version = "[^"]+"/$1version = "$ENV{V}"/m' Cargo.toml
perl -pi -e 's/^(kumoba-protocol = \{ version = )"[^"]+"/$1"$ENV{V}"/' Cargo.toml
perl -pi -e 's/^(kumoba = \{ version = )"[^"]+"/$1"$ENV{V}"/' crates/kumobad/Cargo.toml
perl -0pi -e 's/^(\{\n(?:  .*\n)*?  "version": )"[^"]+"/$1"$ENV{V}"/m' sdk/typescript/package.json
perl -pi -e 's/^## \[Unreleased\]$/## [Unreleased]\n\n## [$ENV{V}] - $ENV{D}/' CHANGELOG.md
perl -pi -e 's{^\[Unreleased\]: .*$}{[Unreleased]: https://github.com/Parassharmaa/kumoba/compare/v$ENV{V}...HEAD\n[$ENV{V}]: https://github.com/Parassharmaa/kumoba/compare/$ENV{P}...v$ENV{V}}' CHANGELOG.md
