#!/usr/bin/env bash
# Called by scripts/ci-lint.sh: runs scripts/next-version.sh and scripts/release-decision.sh
# in throwaway git repositories, one case for each changelog and push they must handle.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
failures=0
expect() {
  if [[ "$2" == "$3" ]]; then
    printf 'ok   %s\n' "$1"
  else
    printf 'FAIL %s: expected %q, got %q\n' "$1" "$2" "$3" >&2
    failures=$((failures + 1))
  fi
}
set_version() { printf '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "%s"\n' "$2" > "$1/Cargo.toml"; }
set_protocol() {
  printf 'pub const VERSION: u32 = %s;\n' "$2" > "$1/crates/kumoba-protocol/src/lib.rs"
  [[ -z "${3:-}" ]] || seq -f 'pub const LINE_%g: u32 = 0;' "$3" >> "$1/crates/kumoba-protocol/src/lib.rs"
}
set_unreleased() {
  printf '# Changelog\n\n## [Unreleased]\n%b\n## [0.13.0] - 2026-12-01\n\n### Added\n\n- An older entry.\n\n[Unreleased]: https://github.com/Parassharmaa/kumoba/compare/v0.13.0...HEAD\n[0.13.0]: https://github.com/Parassharmaa/kumoba/compare/v0.12.0...v0.13.0\n' "$2" > "$1/CHANGELOG.md"
}
new_repo() {
  local dir=$work/$1
  rm -rf "$dir"
  mkdir -p "$dir/scripts" "$dir/crates/kumoba-protocol/src"
  git init -q -b main "$dir"
  cp "$root/scripts/version.sh" "$root/scripts/next-version.sh" "$root/scripts/release-decision.sh" "$dir/scripts/"
  set_version "$dir" "$2"
  set_protocol "$dir" 3
  set_unreleased "$dir" ''
  git -C "$dir" add -A
  git -C "$dir" commit -qm base
  git -C "$dir" tag -a "v$2" -m "v$2"
}
next_version() {
  local dir=$work/next out status=0
  new_repo next "${5:-0.13.0}"
  set_unreleased "$dir" "$3"
  [[ -z "${4:-}" ]] || set_protocol "$dir" "$4" "${6:-}"
  git -C "$dir" commit -qam change --allow-empty
  out=$(bash "$dir/scripts/next-version.sh" 2>/dev/null) || status=$?
  expect "next-version: $1" "$2" "$out exit $status"
}

next_version 'empty Unreleased' ' exit 3' ''
next_version 'blank lines only' ' exit 3' '\n\n\n'
next_version 'empty headings' ' exit 3' '\n### Added\n\n### Fixed\n'
next_version 'Fixed only' '0.13.1 exit 0' '\n### Fixed\n\n- A fix.\n'
next_version 'Fixed and Security' '0.13.1 exit 0' '\n### Fixed\n\n- A fix.\n\n### Security\n\n- A hardening.\n'
next_version 'Added' '0.14.0 exit 0' '\n### Added\n\n- A feature.\n'
next_version 'Changed after Fixed' '0.14.0 exit 0' '\n### Fixed\n\n- A fix.\n\n### Changed\n\n- A change.\n'
next_version 'Removed' '0.14.0 exit 0' '\n### Removed\n\n- A removal.\n'
next_version 'Deprecated' '0.14.0 exit 0' '\n### Deprecated\n\n- A deprecation.\n'
next_version 'upgrade notes before any heading' '0.14.0 exit 0' '\nUpgrade notes: rebuild images.\n\n### Fixed\n\n- A fix.\n'
next_version 'unknown heading' '0.14.0 exit 0' '\n### Performance\n\n- Faster.\n'
next_version 'empty Added heading with a fix' '0.13.1 exit 0' '\n### Added\n\n### Fixed\n\n- A fix.\n'
next_version 'new protocol version with a fix' '0.14.0 exit 0' '\n### Fixed\n\n- A fix.\n' 4
next_version 'new protocol version, empty Unreleased' ' exit 3' '' 4
next_version 'new protocol version in a large diff' '0.14.0 exit 0' '\n### Fixed\n\n- A fix.\n' 4 0.13.0 50000
next_version 'patch after 1.2.3' '1.2.4 exit 0' '\n### Fixed\n\n- A fix.\n' '' 1.2.3
next_version 'minor after 1.2.3' '1.3.0 exit 0' '\n### Added\n\n- A feature.\n' '' 1.2.3

new_repo main 0.13.0
main=$work/main
git -C "$main" commit -q --allow-empty -m 'unrelated change'
set_version "$main" 0.14.0
git -C "$main" commit -qam 'Release v0.14.0'
git -C "$main" commit -q --allow-empty -m 'merged during the release'
{ read -r tagged; read -r unrelated; read -r release; read -r later; } < <(git -C "$main" rev-list --reverse HEAD)
git clone -q --bare "$main" "$work/origin.git"
git -C "$work/origin.git" config uploadpack.allowAnySHA1InWant true
git clone -q --depth 1 "file://$work/origin.git" "$work/ci"
decision() {
  local out
  git -C "$work/ci" fetch -q --depth 1 origin "$3"
  git -C "$work/ci" checkout -q --detach "$3"
  out=$(cd "$work/ci" && GITHUB_EVENT_NAME=$4 GITHUB_REF_TYPE=$5 GITHUB_REF_NAME=$6 BEFORE=${7:-} bash scripts/release-decision.sh 2>/dev/null | tr '\n' ' ')
  expect "release-decision: $1" "$2" "$out"
}
decision 'manual run' 'release=false build=true tag= ' "$release" workflow_dispatch branch main
decision 'tag push' 'release=true build=true tag=v0.14.0 ' "$release" push tag v0.14.0
decision 'merge to main of a tagged version' 'release=false build=false tag= ' "$unrelated" push branch main "$tagged"
decision 'merge of the release pull request' 'release=true build=true tag=v0.14.0 ' "$release" push branch main "$unrelated"
decision 'merge during the release' 'release=false build=false tag= ' "$later" push branch main "$release"
decision 'push without a previous commit' 'release=false build=false tag= ' "$release" push branch main 0000000000000000000000000000000000000000
git -C "$work/origin.git" tag -a v0.14.0 -m v0.14.0 "$release"
decision 'main push next to a pushed tag' 'release=false build=false tag= ' "$release" push branch main "$unrelated"

(( failures == 0 )) || { echo "$failures release script cases failed" >&2; exit 1; }
