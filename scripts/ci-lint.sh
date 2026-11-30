#!/usr/bin/env bash
# Called by .github/workflows/ci.yml and scripts/ci-release.sh, and by hand before a pull
# request: formatting, that the committed browser client matches scripts/build-view.sh,
# clippy with warnings denied (host crates and the musl guest), rustdoc, the cargo-deny
# supply-chain checks, that test-only crates stay out of shipped ones and that the qcow2
# library the layer tests use is the one libkrun links, shellcheck, actionlint, the SDK's Biome checks and a build of the docs
# site, which fails on dead links, and the default image's desktop helper tests.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
cargo fmt --all --check
bash scripts/build-view.sh
git diff --exit-code -- sdk/typescript/src/view/codec.ts crates/kumoba-view/viewer/view.js || { echo 'run scripts/build-view.sh and commit its output' >&2; exit 1; }
cargo clippy --workspace --all-targets --locked -- -D warnings
if [[ "$host_os" == linux ]]; then
  rustup target add "$guest_target" >/dev/null
  RUSTFLAGS='-C linker=rust-lld' cargo clippy -p kumoba-guest --target "$guest_target" --all-targets --locked -- -D warnings
fi
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked
cargo deny --log-level error check
[[ -z "$(cargo tree --locked --workspace --target all -e normal,build -i bincode 2>/dev/null)" ]] || { echo 'bincode reaches a shipped crate, but deny.toml ignores RUSTSEC-2025-0141 only because tests alone use it' >&2; exit 1; }
imago=$(awk '/^name = "imago"$/ { getline; gsub(/"/, "", $3); print $3 }' Cargo.lock)
[[ "$imago" == "$(<patches/libkrun-1.19.6/imago-version)" ]] || { echo "the imago dev-dependency ($imago) must match the imago libkrun links (patches/libkrun-1.19.6/imago-version)" >&2; exit 1; }
shellcheck -x -S warning scripts/*.sh
python3 -I images/default/kumoba-desktop-test.py
actionlint
cd sdk/typescript
npm ci --no-fund --no-audit
npm run lint
npm run typecheck
cd ../..
bash scripts/build-site.sh
