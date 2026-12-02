#!/usr/bin/env bash
# Prints the shared version from the Cargo workspace, or from Cargo.toml at a commit. Used by
# the release workflows and scripts.
#   scripts/version.sh [commit]
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -n "${1:-}" ]]; then git show "$1:Cargo.toml"; else cat Cargo.toml; fi |
  perl -0ne 'print $1 if /^\[workspace\.package\]\n(?:.*\n)*?version = "([^"]+)"/m'
