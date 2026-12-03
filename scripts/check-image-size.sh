#!/usr/bin/env bash
# Called by scripts/ci-image.sh and scripts/release-images.sh on Linux. Prints the default image's
# allocated and zstd -12 compressed size and fails when either passes its limit, so the image
# cannot grow unnoticed. Pass the .zst the release already made to skip compressing again.
#   scripts/check-image-size.sh <image.raw> [image.raw.zst]
set -euo pipefail
raw=${1:?usage: check-image-size.sh <image.raw> [image.raw.zst]}
zst=${2:-}
max_allocated_mib=2048
max_compressed_mib=540
allocated=$(( $(stat -c '%b * %B' "$raw") ))
if [[ -n "$zst" ]]; then compressed=$(stat -c %s "$zst")
else compressed=$(zstd -T0 -12 -q -c "$raw" | wc -c)
fi
allocated_mib=$(( allocated >> 20 ))
compressed_mib=$(( compressed >> 20 ))
printf 'image %s: %s MiB allocated (limit %s), %s MiB compressed (limit %s)\n' \
  "$(basename "$raw")" "$allocated_mib" "$max_allocated_mib" "$compressed_mib" "$max_compressed_mib"
(( allocated_mib <= max_allocated_mib )) || { echo "the image grew past $max_allocated_mib MiB allocated" >&2; exit 1; }
(( compressed_mib <= max_compressed_mib )) || { echo "the image grew past $max_compressed_mib MiB compressed" >&2; exit 1; }
