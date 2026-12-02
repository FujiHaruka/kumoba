#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
[[ "$host_os" == linux ]] || { echo 'Linux only' >&2; exit 2; }
sudo apt-get update -qq
sudo apt-get install -y -qq --no-install-recommends e2fsprogs patch curl build-essential zstd >/dev/null
rustup toolchain install 1.99.0 --profile minimal >/dev/null
bash scripts/prepare-libkrun.sh
