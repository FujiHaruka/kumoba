#!/usr/bin/env bash
# Called by .github/workflows/release.yml first: prints release=, build= and tag= lines for
# $GITHUB_OUTPUT. A pushed v* tag releases. A push to main releases v<version> only when it
# is the merge of the release pull request: the push changed the workspace version and only
# files scripts/prepare-release.sh changes, that tag does not exist yet, and $GITHUB_SHA
# belongs to a merged pull request that github-actions opened from release/next in this
# repository, whose head commit was built on $BEFORE, the main it merged into. GitHub links
# a merge to its pull request a little after the push, so the lookup is retried with waits of
# $RELEASE_LOOKUP_DELAYS seconds (default 5 10 15 30) before it searches the closed release
# pull requests by merge commit. Other pushes to main build nothing. Checking for the
# tag alone is not enough: the version stays untagged until the release finishes, so every
# merge in that hour would start another release from another commit. A manual run builds
# and smoke tests without publishing.
#   GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=branch GITHUB_SHA=<sha> BEFORE=<sha> \
#     GITHUB_REPOSITORY=<owner/repo> GH_TOKEN=<token> scripts/release-decision.sh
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
    [[ -n "$version" ]] || { echo 'Cargo.toml has no workspace version' >&2; exit 2; }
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
    [[ -n "$previous" ]] || { echo "Cargo.toml at $before has no workspace version" >&2; exit 2; }
    if [[ "$previous" == "$version" ]]; then
      echo "::warning::v$version is not tagged, but this push did not change the version: a release of it is running or failed; see docs/releasing.md" >&2
      decide false
      exit 0
    fi
    extra=$(comm -23 <(git diff --no-renames --name-only "$before" "${GITHUB_SHA:?}" | sort) <(bash scripts/prepare-release.sh --files | sort))
    if [[ -n "$extra" ]]; then
      echo "::warning::this push changed the version from $previous to $version and also $(tr '\n' ' ' <<< "$extra")which a release does not change: nothing to release; see docs/releasing.md" >&2
      decide false
      exit 0
    fi
    release_pr='[.[] | select(.merged_at != null and .base.ref == "main" and .head.ref == "release/next" and .head.repo.full_name == .base.repo.full_name and .user.login == "github-actions[bot]")][0] | select(. != null) | "\(.number) \(.head.sha)"'
    merged=''
    for delay in 0 ${RELEASE_LOOKUP_DELAYS-5 10 15 30}; do
      sleep "$delay"
      merged=$(gh api "repos/${GITHUB_REPOSITORY:?}/commits/$GITHUB_SHA/pulls" --jq "$release_pr" || true)
      [[ -z "$merged" ]] || break
    done
    if [[ -z "$merged" ]]; then
      merged=$(gh api "repos/$GITHUB_REPOSITORY/pulls?state=closed&base=main&head=${GITHUB_REPOSITORY%%/*}:release/next&per_page=100" \
        --jq "[.[] | select(.merge_commit_sha == \"$GITHUB_SHA\")] | $release_pr")
    fi
    if [[ -z "$merged" ]]; then
      echo "::warning::this push changed the version from $previous to $version, but it is not the merge of the release pull request: nothing to release; see docs/releasing.md" >&2
      decide false
      exit 0
    fi
    read -r number head <<< "$merged"
    built_on=$(gh api "repos/$GITHUB_REPOSITORY/commits/$head" --jq '.parents[0].sha')
    if [[ "$built_on" != "$before" ]]; then
      echo "::warning::release pull request #$number was built on $built_on, not on $before, the main it merged into: nothing to release; see docs/releasing.md" >&2
      decide false
      exit 0
    fi
    echo "release pull request #$number changed the version from $previous to $version: releasing v$version" >&2
    decide true "v$version"
    ;;
  *)
    echo "unexpected event $GITHUB_EVENT_NAME/$GITHUB_REF_TYPE" >&2
    exit 2
    ;;
esac
