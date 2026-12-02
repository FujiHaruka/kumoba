#!/usr/bin/env bash
# Called by scripts/release-assets.sh on the Linux release runners, and by hand on any Linux
# tarball or directory: fails when a binary in it needs a glibc newer than the oldest one
# kumoba supports. It reads each ELF file's version references, which the dynamic loader
# checks at start. A reference the linker marked weak (flag 0x2) only names symbols that are
# all weak, such as pidfd_spawnp that Rust's std looks for and does without on an older
# glibc, so the loader starts the binary without that version; those are listed, not counted.
#   scripts/check-glibc.sh <tarball-or-directory>...      KUMOBA_MAX_GLIBC=2.28 by default
set -euo pipefail
max=${KUMOBA_MAX_GLIBC:-2.28}
(( $# )) || { echo 'usage: check-glibc.sh <tarball-or-directory>...' >&2; exit 2; }
objdump=$(command -v objdump || command -v llvm-objdump) || { echo 'Missing prerequisite: objdump' >&2; exit 2; }
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
newer() { [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" == "$1" ]]; }
highest() { sort -V | tail -1; }
failed=0
checked=0
for input in "$@"; do
  root=$input
  if [[ -f "$input" ]]; then
    root=$(mktemp -d "$scratch/tar.XXXXXX")
    zstd -dc "$input" | tar -xf - -C "$root"
  fi
  [[ -d "$root" ]] || { echo "not a tarball or directory: $input" >&2; exit 2; }
  while IFS= read -r -d '' file; do
    [[ "$(head -c 4 "$file" | od -An -c | tr -d ' ')" == '177ELF' ]] || continue
    checked=$((checked + 1))
    name="$input:${file#"$root"/}"
    references=$("$objdump" -p "$file" | awk '
      /^Version References:/ { inside = 1; next }
      inside && /^[^ ]/ { inside = 0 }
      inside && $4 ~ /^GLIBC_/ { sub(/^GLIBC_/, "", $4); print (substr($2, length($2)) ~ /[2367abefABEF]/ ? "weak" : "strong"), $4 }
    ')
    strong=$(awk '$1 == "strong" && $2 ~ /^[0-9.]+$/ { print $2 }' <<<"$references" | highest)
    weak=$(awk '$1 == "weak" && $2 ~ /^[0-9.]+$/ { print $2 }' <<<"$references" | highest)
    unknown=$(awk '$1 == "strong" && $2 !~ /^[0-9.]+$/ { print "GLIBC_" $2 }' <<<"$references" | sort -u | paste -sd ' ' -)
    weak_note=${weak:+, weak up to $weak}
    if [[ -n "$unknown" ]]; then
      printf 'FAIL %s: needs %s, which glibc %s may not have\n' "$name" "$unknown" "$max"
      failed=1
    elif [[ -z "$strong" ]]; then
      printf 'ok   %s: no glibc version needed%s\n' "$name" "$weak_note"
    elif newer "$strong" "$max"; then
      symbols=$("$objdump" -T "$file" | awk -v want="GLIBC_$strong" 'NF > 2 { version = $(NF - 1); gsub(/[()]/, "", version); if (version == want) print $NF }' | sort -u | head -8 | paste -sd ' ' -)
      printf 'FAIL %s: needs GLIBC_%s, above %s (%s)%s\n' "$name" "$strong" "$max" "$symbols" "$weak_note"
      failed=1
    else
      printf 'ok   %s: needs GLIBC_%s%s\n' "$name" "$strong" "$weak_note"
    fi
  done < <(find "$root" -type f -print0 | sort -z)
done
(( checked )) || { echo 'no ELF files found' >&2; exit 2; }
exit "$failed"
