#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
version=0.2026.11.29.f823b28
toolchain=1.100.0
case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) platform=arm64-macos; sha256=ba1f2414ad310b244e5ce69d92346cce69f63d03a3ebb74e452f5e064335e45d ;;
  Darwin/x86_64) platform=x86-macos; sha256=41e7fc6f9b479404c2b62eaaa3ba3ea818e0b5aa7841afb51cafc5419f2d989c ;;
  Linux/aarch64) platform=arm64-linux; sha256=04d4734090552428266cf1b15435f0b604603c4b9ec02dbb1dd1120e62bc3e09 ;;
  Linux/x86_64) platform=x86-linux; sha256=1cb9ec46bb68674a46697f1abb50b2471eda7bd91604cc5fca616821678acb16 ;;
  *) echo "Verus has no release for $(uname -s)/$(uname -m)" >&2; exit 2 ;;
esac
directory=".local/verus/$version"
if [[ ! -x "$directory/verus-$platform/cargo-verus" ]]; then
  archive=".local/downloads/verus-$version-$platform.zip"
  mkdir -p .local/downloads
  curl -fsSL -o "$archive.part" "https://github.com/verus-lang/verus/releases/download/release/$version/verus-$version-$platform.zip"
  if command -v sha256sum >/dev/null; then
    echo "$sha256  $archive.part" | sha256sum -c -
  else
    echo "$sha256  $archive.part" | shasum -a 256 -c -
  fi
  mv "$archive.part" "$archive"
  rm -rf "$directory" "$directory.part"
  mkdir -p "$directory.part"
  unzip -q "$archive" -d "$directory.part"
  mv "$directory.part" "$directory"
fi
if [[ "$(rustup toolchain list)" != *"$toolchain-"* ]]; then
  rustup toolchain install "$toolchain" --profile minimal >/dev/null
fi
echo "$PWD/$directory/verus-$platform"
