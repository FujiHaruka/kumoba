#!/usr/bin/env bash
# Called by scripts/release-assets.sh on the Linux release runners: runs scripts/prepare-libkrun.sh
# and scripts/build.sh in the AlmaLinux 8 container of images/linux-build, so the patched
# libkrun, kumobad, the kumoba CLI and kumoba-worker link against glibc 2.28 and run on any
# Linux with glibc 2.28 or later, not only on one as new as the runner's. The container uses the
# host's Rust toolchain and cargo cache, runs as the calling user, and builds into
# target/glibc-2.28 so a host build in target/ is never packaged.
#   scripts/build-linux-release.sh
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
[[ "$host_os" == linux ]] || { echo 'Linux only' >&2; exit 2; }
rustup toolchain install 1.99.0 --profile minimal >/dev/null
rustup target add --toolchain 1.99.0 "$guest_target" >/dev/null
docker build -q -t kumoba-image:linux-build images/linux-build >/dev/null
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
docker run --rm --user "$(id -u):$(id -g)" \
  -e HOME="$HOME" -e CARGO_HOME="$cargo_home" -e RUSTUP_HOME="$rustup_home" \
  -e CARGO_TARGET_DIR="$PWD/target/glibc-2.28" \
  -v "$cargo_home:$cargo_home" -v "$rustup_home:$rustup_home" -v "$PWD:$PWD" -w "$PWD" \
  kumoba-image:linux-build bash -c 'bash scripts/prepare-libkrun.sh && bash scripts/build.sh'
