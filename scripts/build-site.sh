#!/usr/bin/env bash
# Called by vercel.json (the kumoba.dev build), .github/workflows/pages.yml and scripts/ci-lint.sh,
# and by hand: builds the VitePress site from docs/ (which pulls sections of README.md,
# CHANGELOG.md, SECURITY.md and CONTRIBUTING.md in, and copies scripts/install.sh to /install.sh)
# into docs/.vitepress/dist. Fails on dead links and when the inline scripts no longer match the
# Content-Security-Policy in vercel.json.
set -euo pipefail
cd "$(dirname "$0")/.."
(cd docs && npm ci --no-fund --no-audit && npm run build)
node scripts/check-site-csp.mjs docs/.vitepress/dist vercel.json
