#!/usr/bin/env bash
# Called by scripts/release-pr.sh: prints the version of the next release, worked out from the
# last v* tag and the Unreleased section of CHANGELOG.md. An entry under any heading but
# Fixed and Security, text outside a heading, or a new guest protocol VERSION in
# crates/kumoba-protocol/src/lib.rs since the tag makes a minor bump; Fixed and Security
# entries alone make a patch bump. A major bump is always picked by hand. Prints nothing and
# exits 3 when Unreleased is empty, since there is nothing to release.
#   scripts/next-version.sh
set -euo pipefail
cd "$(dirname "$0")/.."
last=$(git describe --tags --abbrev=0 --match 'v*') || { echo 'no v* tag is reachable from HEAD; fetch the tags and full history first' >&2; exit 2; }
[[ "$last" =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || { echo "the last tag $last is not a plain vX.Y.Z version" >&2; exit 2; }
major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
bump=$(awk '
  /^## \[Unreleased\][[:space:]]*$/ { on = 1; next }
  !on { next }
  /^## / || /^\[.*\]: http/ { exit }
  /^### / { kind = $0 ~ /^### (Fixed|Security)[[:space:]]*$/ ? "patch" : "minor"; next }
  /[^[:space:]]/ { if (kind != "patch") level = "minor"; else if (level == "") level = "patch" }
  END { print level }
' CHANGELOG.md)
protocol=false
if git diff "$last" HEAD -- crates/kumoba-protocol/src/lib.rs | grep '^+pub const VERSION' >/dev/null; then protocol=true; fi
if [[ -z "$bump" ]]; then
  [[ "$protocol" == true ]] && echo "the guest protocol VERSION changed since $last, but Unreleased has no entry for it" >&2
  echo "nothing to release: the Unreleased section of CHANGELOG.md is empty" >&2
  exit 3
fi
[[ "$protocol" == true ]] && bump=minor
if [[ "$bump" == minor ]]; then
  echo "$major.$((minor + 1)).0"
else
  echo "$major.$minor.$((patch + 1))"
fi
