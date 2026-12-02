#!/usr/bin/env bash
# Called by .github/workflows/release.yml on each release runner (Linux x86_64, Linux arm64,
# macOS arm64): builds the binaries for this host and packs them with scripts/package.sh. On
# Linux it builds against glibc 2.28 with scripts/build-linux-release.sh, fails when
# scripts/check-glibc.sh finds a binary in the tarball that needs a newer glibc, and leaves
# the static live view engine beside the tarball for use outside kumoba.
#   scripts/release-assets.sh <version> [output-dir]
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
version=${1:?usage: release-assets.sh <version> [output-dir]}
output_dir=${2:-.local/dist}
if [[ "$host_os" == linux ]]; then
  command -v zstd >/dev/null || { sudo apt-get update -qq && sudo apt-get install -y -qq --no-install-recommends zstd >/dev/null; }
  bash scripts/build-linux-release.sh
  source .local/linux-host.env
else
  command -v zstd >/dev/null || brew install zstd
  bash scripts/build.sh
fi
bundle=$(bash scripts/package.sh "$version" "$output_dir" | tail -1)
if [[ "$host_os" == linux ]]; then
  bash scripts/check-glibc.sh "$bundle"
  install -m 0755 .local/bin/kumoba-view "$output_dir/kumoba-view-linux-$image_arch"
fi
