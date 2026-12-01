# libkrun 1.19.8 Unix-vsock close fix

Local patch for how libkrun closes a guest connection to a host Unix socket. The library ABI stays at 1 and firmware is libkrunfw 5.6.4. No system library is replaced. This is not an upstream release or a published fork.

## Provenance

- Upstream: [libkrun/libkrun, v1.19.8](https://github.com/libkrun/libkrun/tree/v1.19.8).
- Commit: `c4d283c233bc0ae1993c289ec2a1b4da2242f1f8`.
- Archive URL: `https://api.github.com/repos/libkrun/libkrun/tarball/v1.19.8`.
- Archive SHA-256: `680176bbdf7c091527be0d28b15690b85de6890a5197bf67b22df8843a77584f`.
- Cargo.lock SHA-256: `2981e08fc59570cdea83f27e43b6799c56d8fbd27614f61e842334ce84b31a88`.
- Upstream licensing: [Apache 2.0](LICENSE.upstream). The patches retain upstream context and add the close regression tests and fix described here.
- Patch checksums: [SHA256SUMS](SHA256SUMS).

`0001-close-regressions.patch` adds tests only. `0002-drain-before-reset.patch` changes the Unix proxy receive loop. Both apply to the pinned archive in order.

## What upstream fixed and what remains

Up to 1.19.6, a host Unix socket peer that wrote final bytes and closed before epoll was polled produced `IN | HANG_UP` together, and libkrun handled the hang-up first: it sent a reset and dropped the queued bytes. kumoba patched that. libkrun 1.19.7 fixed it upstream ("virtio/vsock: drain buffered Unix stream data before closing"): a connected proxy now treats a hang-up as readable, only `recv` establishes EOF, a closed proxy is reclaimed after its reset, and a credit update no longer reopens a proxy that is not waiting for credit. Those parts of the old patch are dropped.

Upstream still needs guest credit before it looks for EOF: with no credit, `recv_to_pkt` returns `WaitForCredit` before calling `recv`, so a peer that has closed with nothing left to send keeps the connection open until the guest grants credit. The remaining patch peeks one byte before taking an RX descriptor. EOF or a terminal error closes the connection and sends the reset at once, whatever the credit; queued data still waits for descriptors and credit, and nothing is consumed or reset while the guest has posted no RX descriptors.

Six regression cases cover combined readable/hang-up delivery, zero credit, no RX descriptors, empty EOF at zero credit, partial delivery followed by forwarded credit, and data then reset after a write-half close. Traced against stock 1.19.8, four pass and two fail: empty EOF at zero credit, and the final reset of the partial-delivery case, which ends waiting for credit instead. With the fix, all six pass.

## Build and reproduce

Run inside the prepared Linux host, from the Kumoba root. Prerequisites are Rust/rustup 1.99.0, GCC, static glibc development files, curl, tar, patch, util-linux `flock`, coreutils and binutils. On the Fedora test host, missing build tools were installed with `dnf install glibc-static patch`. The runtime firmware binary remains unchanged.

```sh
# Expected nonzero test exit: 2 failed, 4 passed. A compiler/setup failure is not the expected result.
bash scripts/build-libkrun-closefix.sh stock

# Apply the same regression tests plus the fix; test and build locally.
bash scripts/build-libkrun-closefix.sh patched
```

The [builder](../../scripts/build-libkrun-closefix.sh) checks archive and patch hashes, extracts fresh sources, uses the upstream lockfile, serializes builds, and isolates stock/patched target directories under `.local/libkrun-closefix`. Sources and binaries remain ignored. It records the compiler, source, lockfile, patch and binary hashes in `patched/build-manifest.txt`. These are pinned build inputs and a reproducible procedure, not a promise of identical binaries across toolchains or source paths.

The local build enables default `init-blob` plus `blk`, the features needed for Kumoba's block-disk/vsock workloads. It does not enable optional GPU, sound, input or guest NIC devices. It is not a full-feature replacement for the distribution package.

## Use the trusted override

```sh
bash scripts/prepare-linux-host.sh
source .local/linux-host.env
bash scripts/test-vm.sh
```

`scripts/prepare-linux-host.sh` builds the patched library, downloads libkrunfw and writes `KUMOBAD_LIBKRUN` and `KUMOBAD_LIBKRUNFW` to `.local/linux-host.env`. Keep these paths in trusted host configuration. `RuntimeConfig::for_host` and the test scripts honor them. No default SDK selection or global installation was changed.
