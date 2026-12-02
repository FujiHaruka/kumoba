#!/usr/bin/env bash
# Called by scripts/release-pr.sh before it pushes a release commit built in a job without a
# token: the commit must have the base commit as its only parent, the title
# "Release vX.Y.Z", and edit only the files scripts/prepare-release.sh may change, as regular
# files. Cargo.toml, crates/kumobad/Cargo.toml, sdk/typescript/package.json and CHANGELOG.md
# must be exactly what scripts/release-edits.sh makes of the base's files; Cargo.lock may
# change only the versions of the workspace crates, and package-lock.json only its own
# version. The live view client (codec.ts, view.js) is not checked here, as that needs a
# build: the check job of .github/workflows/release.yml, which every publish job needs,
# rebuilds it from the released commit (scripts/ci-lint.sh) and fails when it differs. Uses
# git, perl and jq only, never cargo or npm.
#   scripts/check-release-commit.sh <base> <commit> <version>
set -euo pipefail
cd "$(dirname "$0")/.."
base=$(git rev-parse --verify "${1:?usage: check-release-commit.sh <base> <commit> <version>}^{commit}")
commit=$(git rev-parse --verify "${2:?usage: check-release-commit.sh <base> <commit> <version>}^{commit}")
version=${3:?usage: check-release-commit.sh <base> <commit> <version>}
fail() { echo "the release commit $commit $1" >&2; exit 1; }
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "names $version, not an X.Y.Z version"
[[ "$(git rev-list --parents -n 1 "$commit")" == "$commit $base" ]] || fail "must have exactly one parent, $base"
[[ "$(git log -1 --format=%s "$commit")" == "Release v$version" ]] || fail "is not titled \"Release v$version\""

allowed=$(bash scripts/prepare-release.sh --files)
while IFS=$'\t' read -r meta path; do
  read -r old new _ _ status <<< "$meta"
  [[ "$old $new $status" == ":100644 100644 M" ]] || fail "changes $path ($status, mode ${old#:} to $new): only edits of regular files are allowed"
  grep -qxF -- "$path" <<< "$allowed" || fail "changes $path, which a release does not"
done < <(git diff --raw --no-renames --no-abbrev "$base" "$commit")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/crates/kumobad" "$work/sdk/typescript"
edited=(Cargo.toml crates/kumobad/Cargo.toml sdk/typescript/package.json CHANGELOG.md)
for file in "${edited[@]}"; do git show "$base:$file" > "$work/$file"; done
previous=$(git describe --tags --abbrev=0 --match 'v*' "$base")
date=$(git show "$commit:CHANGELOG.md" | V=$version perl -ne 'print $1 if /^## \[\Q$ENV{V}\E\] - (\d{4}-\d{2}-\d{2})$/')
[[ -n "$date" ]] || fail "has no \"## [$version] - YYYY-MM-DD\" section in CHANGELOG.md"
bash scripts/release-edits.sh "$version" "$previous" "$date" "$work"
for file in "${edited[@]}"; do
  git show "$commit:$file" | cmp -s - "$work/$file" || fail "changes $file beyond the release edits"
done

lock_shape() { perl -0ne 'for (split /\n(?=\[\[package\]\]\n)/) { s/^version = "[^"]+"$/version = "WORKSPACE"/m unless /^source = /m; print "$_\n" }'; }
workspace_versions() { perl -0ne 'for (split /\n(?=\[\[package\]\]\n)/) { print "$1\n" if /^\[\[package\]\]\n/ && !/^source = /m && /^version = "([^"]+)"$/m }' | sort -u; }
cmp -s <(git show "$base:Cargo.lock" | lock_shape) <(git show "$commit:Cargo.lock" | lock_shape) || fail "changes Cargo.lock beyond the workspace versions"
[[ "$(git show "$commit:Cargo.lock" | workspace_versions)" == "$version" ]] || fail "does not set the workspace crates to $version in Cargo.lock"

npm_lock=sdk/typescript/package-lock.json
npm_shape() { jq -S 'del(.version, .packages[""].version)'; }
cmp -s <(git show "$base:$npm_lock" | npm_shape) <(git show "$commit:$npm_lock" | npm_shape) || fail "changes package-lock.json beyond its version"
[[ "$(git show "$commit:$npm_lock" | jq -r '.version, .packages[""].version' | sort -u)" == "$version" ]] || fail "does not set version $version in package-lock.json"
