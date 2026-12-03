#!/usr/bin/env bash
# Called by Vercel as the ignoreCommand in site/vercel.json: exits 0 to skip a deploy when nothing
# the site reads changed since the branch's last deployed commit (or the previous commit on a
# branch's first deploy), and 1 to build. It builds whenever the diff cannot be computed, as when
# the shallow clone lacks the base commit.
set -uo pipefail
cd "$(git rev-parse --show-toplevel 2>/dev/null)" || exit 1
base=${VERCEL_GIT_PREVIOUS_SHA:-}
[[ -n "$base" ]] || base=$(git rev-parse --quiet --verify 'HEAD^') || exit 1
git cat-file -e "$base^{commit}" 2>/dev/null || exit 1
if git diff --quiet "$base" HEAD -- site docs scripts/install.sh scripts/build-site.sh scripts/check-site-links.mjs README.md CHANGELOG.md SECURITY.md CONTRIBUTING.md Cargo.toml; then
  echo "nothing the site reads changed since $base"
  exit 0
fi
exit 1
