# Releasing

kumoba ships as four crates on crates.io (`kumoba-protocol`, `kumoba-guest`, `kumoba`, `kumobad`), one npm package (`kumoba`) and a GitHub release with host tarballs. They share one version and go out together from one tag.

## Versioning

- One version for everything. The SDK version tells you which `kumobad` it was tested against, and the `kumobad` version tells you which guest agent its images need.
- Pre-1.0: a minor bump (`0.2.0`) may break the HTTP API, the SDK or the host-guest protocol; a patch bump never does.
- Bumping `VERSION` in `crates/kumoba-protocol/src/lib.rs` is always a minor bump, and the changelog entry says that images must be rebuilt. The worker refuses a guest with another protocol version, so a stale image fails loudly rather than subtly.
- Every pull request that changes behaviour adds a line under `## [Unreleased]` in `CHANGELOG.md`. The release notes are generated from that section, so write for users, not for the diff.

## Cutting a release

On a clean `main` checkout that CI has passed. CI can't boot macOS guests, so when a change touches macOS sandboxes, first run `scripts/macos-smoke.sh` on an Apple silicon Mac with `kumobad` running and the `macos` image built. When it touches the live view, also open `kumoba desktop <id> --open` on a macOS sandbox and check the picture, typing, a click and the scroll wheel; CI covers the Linux live view only:

```sh
scripts/release.sh 0.2.0
git show --stat HEAD
git push origin main v0.2.0
```

`release.sh` writes the version into `Cargo.toml`, `Cargo.lock`, `package.json` and `package-lock.json`, turns the Unreleased section into `## [0.2.0] - <date>` with compare links, runs `scripts/release-check.sh`, commits `Release v0.2.0` and tags `v0.2.0`. It pushes nothing.

Pushing the tag runs `.github/workflows/release.yml`:

1. **check**: `scripts/ci-release.sh` confirms the tag, manifests and changelog agree, runs the Rust lints and unit tests, `cargo publish --workspace --dry-run` and the SDK typecheck, build, tests and `npm pack --dry-run`.
2. **assets**: builds `kumoba-<version>-linux-x86_64.tar.zst`, `-linux-arm64.tar.zst` and `-macos-arm64.tar.zst` with `scripts/release-assets.sh`. Linux tarballs carry the patched libkrun and libkrunfw; the macOS tarball expects Homebrew's. The Linux binaries and libkrun are built in the AlmaLinux 8 container of `images/linux-build` (`scripts/build-linux-release.sh`), so they need glibc 2.28, and `scripts/check-glibc.sh` fails the job when a binary in the tarball needs a newer one. It counts every glibc version a binary requires, also the ones the linker marked weak, since whether a linker marks one weak varies. The job then runs `kumobad --version` and `kumoba --version` in that container and fails when `ldd` finds a library missing. The `release-build` job in `ci.yml` does the same for x86_64 on every pull request.
3. **images**: `scripts/release-images.sh` builds the `test` and `default` guest images on Linux x86_64 and arm64 as `kumoba-image-<name>-<version>-<arch>.raw.zst`. macOS uses the arm64 images.
4. **smoke**: `scripts/release-smoke.sh` installs the x86_64 tarball and both images with `scripts/install.sh`, starts `kumobad` with an empty environment and boots each image through the SDK with no options. Nothing is published unless this passes.
5. **publish-crates**: `scripts/publish-crates.sh` publishes the crates in dependency order with a short-lived token from crates.io trusted publishing.
6. **publish-npm**: `scripts/publish-npm.sh` publishes `kumoba` to npm through trusted publishing, which also attaches a provenance attestation.
7. **release**: `scripts/publish-release.sh` creates the GitHub release with the changelog section, an install section, the generated contributor notes, the tarballs, the images and `SHA256SUMS`. `scripts/install.sh` downloads from the latest release, so users get it from this moment.

Every publish step skips a version the registry already has, so rerunning a failed workflow is safe. Running the workflow by hand from the Actions tab does steps 1 to 4 only, which is the way to test the pipeline, including the installer, without a tag.

## When something goes wrong

- A release that must not be used: `cargo yank --version X.Y.Z <crate>` for each crate and `npm deprecate kumoba@X.Y.Z "<reason>"`, then ship a fixed patch release. Nothing is ever unpublished or re-tagged.
- A broken tarball with good packages: fix the script, rerun the workflow. `publish-release.sh` replaces assets on an existing release.
- A tag on the wrong commit that has not been pushed: `git tag -d vX.Y.Z` and `git reset --hard HEAD~1`, then start again.

## Pinned tools

Actions, npm and the image base are pinned, so a new upstream release does not change what a tag builds or publishes. Every action in `.github/workflows/` is pinned to a full commit SHA with its version in a trailing comment (the `cargo-deny` version comes with the `taiki-e/install-action` commit), the image Dockerfiles pin `debian:trixie-slim` and the release build container `almalinux:8.10` by digest, and `publish-npm` installs npm 11.21.3, a version that supports trusted publishing and runs on Node 22. Dependabot (`.github/dependabot.yml`) opens weekly pull requests for new action commits, image digests, crates and SDK dependencies. It does not see the npm version in the `run:` step, the actionlint version in `scripts/install-actionlint.sh` or the Verus release and toolchain in `scripts/install-verus.sh`; bump those by hand. Dependabot keeps `almalinux` on version 8, since a newer one would raise the glibc the Linux release needs, and skips `vstd`, which must move together with the Verus release, so bump it in `Cargo.toml` in the same change. Pin any new action or base image the same way.

## Registry setup

Done for kumoba 0.1.0: the four crates and the npm package trust `release.yml` in this repository through OIDC, so releases publish without stored tokens, npm attaches provenance, and nothing needs a manual publish. Repository rulesets stop `v*` tags from being moved or deleted and stop force pushes to or deletion of `main`.

A new crate or npm package added to the release needs the same setup once: publish its first version by hand from the tagged commit, then add the trusted publisher (crates.io: the crate's Settings, Trusted Publishing, GitHub, owner `Parassharmaa`, repository `kumoba`, workflow `release.yml`; npm: `npm trust github <package> --file release.yml --repo Parassharmaa/kumoba --allow-publish`). npm drops a trusted publisher that has not published within two days of being added, so add it right before a release.
