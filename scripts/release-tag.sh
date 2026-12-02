#!/usr/bin/env bash
# Called by .github/workflows/release.yml once the packages are published: creates and pushes
# the annotated tag for the released commit when the run started from the merge of the
# release pull request, or confirms that an existing tag names that commit.
#   scripts/release-tag.sh <tag> [commit]      the commit defaults to $GITHUB_SHA, else HEAD
set -euo pipefail
cd "$(dirname "$0")/.."
tag=${1:?usage: release-tag.sh <tag> [commit]}
commit=$(git rev-parse --verify "${2:-${GITHUB_SHA:-HEAD}}^{commit}")
tagged=$(git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}" | awk '{ sha = $1 } END { print sha }')
if [[ -n "$tagged" ]]; then
  [[ "$tagged" == "$commit" ]] || { echo "$tag already names $tagged, not $commit" >&2; exit 1; }
  printf '%s already names %s\n' "$tag" "$commit"
  exit 0
fi
git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
  tag -a "$tag" -m "kumoba $tag" "$commit"
git push --quiet origin "refs/tags/$tag"
printf 'tagged %s at %s\n' "$tag" "$commit"
