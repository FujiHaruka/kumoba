#!/usr/bin/env bash
# Called by .github/workflows/ci.yml on every pull request: builds and checks the Linux x86_64
# release tarball exactly as the release does, so a change that raises the glibc it needs,
# such as a new base image digest or crate, fails before release day.
set -euo pipefail
cd "$(dirname "$0")/.."
bash scripts/release-assets.sh "$(bash scripts/version.sh)" .local/ci-dist
