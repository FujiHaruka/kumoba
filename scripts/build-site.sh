#!/usr/bin/env bash
# Called by Vercel (buildCommand in site/vercel.json), .github/workflows/pages.yml and
# scripts/ci-lint.sh, and by hand: builds the kumoba.dev site in site/ (Next.js and Fumadocs; the
# pages include parts of README.md, CHANGELOG.md, SECURITY.md, CONTRIBUTING.md and
# docs/releasing.md, and /install.sh serves scripts/install.sh) and fails on dead links. Vercel
# installs the packages itself, so the install runs only elsewhere. Page dates come from git, and
# Vercel clones only the last 10 commits, so a shallow clone is deepened first; pages show no date
# when the history cannot be fetched.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(git rev-parse --is-shallow-repository 2>/dev/null)" == true ]]; then
  git fetch --quiet --unshallow || echo 'build-site.sh: cannot fetch the full git history, so pages show no last-updated date' >&2
fi
cd site
[[ -n "${VERCEL:-}" ]] || npm ci --no-fund --no-audit
NEXT_TELEMETRY_DISABLED=1 npm run build
node ../scripts/check-site-links.mjs .next/server/app public
