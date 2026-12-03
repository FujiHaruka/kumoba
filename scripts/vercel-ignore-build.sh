#!/usr/bin/env bash
# Called by Vercel as the ignoreCommand in site/vercel.json: exits 0 to skip a deploy and 1 to
# build. It skips only when the range from the branch's last deployed commit to HEAD is real and
# touches nothing the site reads. Anything else builds: a redeploy (the previous commit is HEAD),
# a first deploy (no previous commit), a base the shallow clone lacks, or a failed diff, because a
# skipped deploy cannot tell whether the project settings changed since.
set -uo pipefail
cd "$(git rev-parse --show-toplevel 2>/dev/null)" || exit 1
base=${VERCEL_GIT_PREVIOUS_SHA:-}
head=$(git rev-parse --quiet --verify 'HEAD^{commit}') || exit 1
[[ -n "$base" ]] || exit 1
base=$(git rev-parse --quiet --verify "$base^{commit}" 2>/dev/null) || exit 1
[[ "$base" != "$head" ]] || exit 1
git diff --quiet "$base" "$head" -- site docs scripts/install.sh scripts/build-site.sh scripts/check-site-links.mjs scripts/vercel-ignore-build.sh README.md CHANGELOG.md SECURITY.md CONTRIBUTING.md Cargo.toml
status=$?
if [[ $status -eq 0 ]]; then
  echo "nothing the site reads changed in $base..$head"
  exit 0
fi
exit 1
