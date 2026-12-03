#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
verus_bin=$(bash scripts/install-verus.sh | tail -n 1)
PATH="$verus_bin:$PATH" cargo verus focus -p kumoba -p kumoba-view-codec -p kumobad --locked
