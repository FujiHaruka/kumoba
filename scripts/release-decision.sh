#!/usr/bin/env bash
# Called by .github/workflows/release.yml first: prints release=, build= and tag= lines for
# $GITHUB_OUTPUT. A pushed v* tag releases. A push to main releases v<version> when it
# changed the workspace version and that tag does not exist yet, which is the merge of the
# release pull request; other pushes to main build nothing. Checking for the tag alone is
# not enough: the version stays untagged until the release finishes, so every merge in
# that hour would start another release from another commit. A manual run builds and
# smoke tests without publishing.
#   GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=branch BEFORE=<sha> scripts/release-decision.sh
set -euo pipefail
cd "$(dirname "$0")/.."
decide() { printf 'release=%s\nbuild=%s\ntag=%s\n' "$1" "$1" "${2:-}"; }
case "${GITHUB_EVENT_NAME:?}/${GITHUB_REF_TYPE:?}" in
  workflow_dispatch/*)
    echo 'manual run: build and smoke test, publish nothing' >&2
    printf 'release=false\nbuild=true\ntag=\n'
    ;;
  push/tag)
    decide true "${GITHUB_REF_NAME:?}"
    ;;
  push/branch)
    version=$(bash scripts/version.sh)
    lookup=0
    git ls-remote --exit-code --tags origin "refs/tags/v$version" >/dev/null || lookup=$?
    if (( lookup == 0 )); then
      echo "v$version is already tagged: nothing to release" >&2
      decide false
      exit 0
    fi
    (( lookup == 2 )) || { echo "could not look up the tag v$version" >&2; exit "$lookup"; }
    before=${BEFORE:-}
    if [[ -z "$before" || "$before" =~ ^0+$ ]]; then
      echo 'no previous commit to compare with: nothing to release' >&2
      decide false
      exit 0
    fi
    git cat-file -e "$before^{commit}" 2>/dev/null || git fetch --quiet --depth=1 origin "$before"
    previous=$(bash scripts/version.sh "$before")
    if [[ "$previous" == "$version" ]]; then
      echo "::warning::v$version is not tagged, but this push did not change the version: a release of it is running or failed; see docs/releasing.md" >&2
      decide false
      exit 0
    fi
    echo "this push changed the version from $previous to $version: releasing v$version" >&2
    decide true "v$version"
    ;;
  *)
    echo "unexpected event $GITHUB_EVENT_NAME/$GITHUB_REF_TYPE" >&2
    exit 2
    ;;
esac
