#!/usr/bin/env bash
# Called by scripts/prepare-linux-host.sh on a Linux host and by scripts/build-linux-release.sh
# inside the release build container: builds the patched libkrun, fetches libkrunfw and writes
# .local/linux-host.env pointing at both. Needs Rust 1.99.0 and the tools
# scripts/build-libkrun-closefix.sh lists.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
[[ "$host_os" == linux ]] || { echo 'Linux only' >&2; exit 2; }
bash scripts/build-libkrun-closefix.sh patched
case "$image_arch" in
  x86_64) fw_asset=libkrunfw-x86_64.tgz; fw_digest=25a5554137dcc11dd71246627264f67539154ee783aa8450acfa79139e802e64; fw_dir=x86_64-linux-gnu ;;
  arm64) fw_asset=libkrunfw-aarch64.tgz; fw_digest=c031d9b582b766b921701e2427c0feb318e63c38207796ef196b613f311de98e; fw_dir=aarch64-linux-gnu ;;
esac
fw_version=5.6.4
fw_archive=".local/downloads/libkrunfw-$fw_version-${fw_asset#libkrunfw-}"
mkdir -p .local/downloads .local/libkrunfw
[[ -f "$fw_archive" ]] || curl --fail --location --retry 2 "https://github.com/containers/libkrunfw/releases/download/v$fw_version/$fw_asset" -o "$fw_archive"
printf '%s  %s\n' "$fw_digest" "$fw_archive" | verify_sha256
tar -xzf "$fw_archive" -C .local/libkrunfw
printf 'export KUMOBAD_LIBKRUN=%s\nexport KUMOBAD_LIBKRUNFW=%s\n' \
  "$PWD/.local/libkrun-closefix/patched/libkrun.so.1" \
  "$PWD/.local/libkrunfw/lib/$fw_dir/libkrunfw.so.5" > .local/linux-host.env
