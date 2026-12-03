---
title: Getting started
---

> [!WARNING]
> **Alpha.** The API, CLI, SDK and image format may change between 0.x releases. Pin a version (`KUMOBA_VERSION=@version@`) for anything you depend on.

This page installs kumoba, runs code in a fresh VM, keeps a sandbox to work in, and opens its desktop in your browser.

## Before you begin

kumoba needs hardware virtualization: an Apple silicon Mac, or Linux with KVM.

| Host | You need |
| --- | --- |
| macOS 14 or later, Apple silicon | Homebrew |
| Linux, x86_64 or arm64, glibc 2.28 or later (RHEL 8, Ubuntu 20.04 and newer) | Write access to `/dev/kvm`, and `zstd` |
| Either | About 5 GB of free disk for the `default` image |

1. On macOS, install libkrun:

   ```sh
   brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd
   ```

2. On Linux, install `zstd`, add your user to the `kvm` group, and log out and in again:

   ```sh
   sudo apt install -y zstd
   sudo usermod -aG kvm "$USER"
   ```

   On a cloud VM, pick an instance type with nested virtualization or a bare-metal one.

If the machine your code runs on has neither, run kumobad on one that does and [reach it over TLS](/guide/remote-daemon).

## Install and run

<!--@include: ../../../README.md#getting-started-->

## What success looks like

- `kumoba --version` prints `kumoba @version@`.
- `kumobad` prints one JSON line per event to the terminal. The line with `"event":"ready"` means it serves requests.
- `kumoba run` prints the platform of the sandbox's own Linux kernel, also on a Mac, such as `Linux-6.12.109-aarch64-with-glibc2.41`. The kernel version depends on your libkrunfw.
- `kumoba create -q` prints the new sandbox's id, which the commands after it use.
- `kumoba desktop --open` opens a page in your browser with the sandbox's xfce desktop, which you can use with the keyboard and mouse.

## Use it from code

<!--@include: ../../../README.md#sdk-->

## If something goes wrong

| What you see | What to do |
| --- | --- |
| The installer says libkrun is missing (macOS) | Install it with Homebrew, as in [Before you begin](#before-you-begin), and run the installer again. See [Troubleshooting](/troubleshooting#the-installer-says-libkrun-is-missing-macos). |
| `/dev/kvm` is not writable (Linux) | Add your user to the `kvm` group and log in again. See [Troubleshooting](/troubleshooting#devkvm-is-not-writable-linux). |
| `kumoba: Cannot reach kumobad` | kumobad isn't running. Start it with `kumobad` in another terminal. See [Troubleshooting](/troubleshooting#kumoba-cannot-reach-kumobad). |

[Troubleshooting](/troubleshooting) covers more errors.

## Next steps

- [How kumoba works](/architecture), in brief
- [Run code once](/guide/run-code) or [work in a sandbox](/guide/sandboxes)
- [Open the desktop live view](/guide/desktop)
- [Control network access](/guide/network) and [use a secret token](/guide/secrets)
- [Install options](/install) and the [FAQ](/faq)
