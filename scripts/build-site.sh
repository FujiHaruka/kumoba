#!/usr/bin/env bash
# Called by vercel.json (the kumoba.dev build), .github/workflows/pages.yml and scripts/ci-lint.sh,
# and by hand: builds the VitePress site from docs/ (which pulls sections of README.md,
# CHANGELOG.md, SECURITY.md and CONTRIBUTING.md in, and copies scripts/install.sh to /install.sh)
# into docs/.vitepress/dist. Fails on dead links and when the inline scripts no longer match the
# Content-Security-Policy in vercel.json. Vercel clones only the last 10 commits, which would date
# most pages to the oldest of them, so a shallow clone is deepened first; pages show no date when
# the history cannot be fetched.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(git rev-parse --is-shallow-repository 2>/dev/null)" == true ]]; then
  git fetch --quiet --unshallow || echo 'build-site.sh: cannot fetch the full git history, so pages show no last-updated date' >&2
fi
(cd docs && npm ci --no-fund --no-audit && npm run build)
node scripts/check-site-csp.mjs docs/.vitepress/dist vercel.json
