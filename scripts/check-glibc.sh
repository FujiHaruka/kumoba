#!/usr/bin/env bash
# Called by scripts/release-assets.sh on the Linux release runners, and by hand on any Linux
# tarball or directory: fails when a binary in it needs a glibc newer than the oldest one
# kumoba supports. It reads each ELF file's version references, which the dynamic loader
# checks at start. References the linker marked weak count too: whether a linker marks one
# weak varies (0.13.0 had pidfd_spawnp weak on x86_64 but not on arm64), so a weak one is no
# promise the binary starts without that version. A file that names libc.so.6 but yields no
# GLIBC_ reference fails, so output this script cannot parse never passes.
#   scripts/check-glibc.sh <tarball-or-directory>...      KUMOBA_MAX_GLIBC=2.28 by default
set -euo pipefail
max=${KUMOBA_MAX_GLIBC:-2.28}
(( $# )) || { echo 'usage: check-glibc.sh <tarball-or-directory>...' >&2; exit 2; }
objdump=$(command -v objdump || command -v llvm-objdump) || { echo 'Missing prerequisite: objdump' >&2; exit 2; }
export LC_ALL=C
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
newer() { [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" == "$1" ]]; }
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
    headers=$("$objdump" -p "$file") || { printf 'FAIL %s: objdump could not read it\n' "$name"; failed=1; continue; }
    references=$(awk '
      /^Version References:/ { inside = 1; next }
      inside && /^[^ ]/ { inside = 0 }
      inside && $4 ~ /^GLIBC_/ { sub(/^GLIBC_/, "", $4); print (substr($2, length($2)) ~ /[2367abefABEF]/ ? "weak" : "strong"), $4 }
    ' <<<"$headers")
    if [[ -z "$references" ]]; then
      if grep -qa 'libc\.so\.6' "$file"; then
        printf 'FAIL %s: names libc.so.6 but no GLIBC_ version reference was read from objdump\n' "$name"
        failed=1
      else
        printf 'ok   %s: no glibc version needed\n' "$name"
      fi
      continue
    fi
    unknown=$(awk '$2 !~ /^[0-9.]+$/ { print "GLIBC_" $2 }' <<<"$references" | sort -u | paste -sd ' ' -)
    highest=$(awk '$2 ~ /^[0-9.]+$/ { print $2 }' <<<"$references" | sort -V | tail -1)
    kind=$(awk -v v="$highest" '$2 == v { print $1 }' <<<"$references" | sort -u | paste -sd '/' -)
    if [[ -n "$unknown" ]]; then
      printf 'FAIL %s: needs %s, which glibc %s may not have\n' "$name" "$unknown" "$max"
      failed=1
    elif newer "$highest" "$max"; then
      symbols=$("$objdump" -T "$file" | awk -v want="GLIBC_$highest" 'NF > 2 { version = $(NF - 1); gsub(/[()]/, "", version); if (version == want) print $NF }' | sort -u | head -8 | paste -sd ' ' -)
      printf 'FAIL %s: needs GLIBC_%s (%s), above %s (%s)\n' "$name" "$highest" "$kind" "$max" "$symbols"
      failed=1
    else
      printf 'ok   %s: needs GLIBC_%s\n' "$name" "$highest"
    fi
  done < <(find "$root" -type f -print0 | sort -z)
done
(( checked )) || { echo 'no ELF files found' >&2; exit 2; }
exit "$failed"
