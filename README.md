<div align="center">

# kumoba

**Fast sandboxes for AI agents.**

Each sandbox is a real VM that boots in under a second, on your laptop, your servers or your cloud.

[Documentation](https://kumoba.dev) · [日本語](https://kumoba.dev/ja) · [Quick start](#quick-start) · [Changelog](CHANGELOG.md)

[![Release](https://img.shields.io/github/v/release/Parassharmaa/kumoba?sort=semver)](https://github.com/Parassharmaa/kumoba/releases/latest)
[![CI](https://github.com/Parassharmaa/kumoba/actions/workflows/ci.yml/badge.svg)](https://github.com/Parassharmaa/kumoba/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/kumoba?label=npm)](https://www.npmjs.com/package/kumoba)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

<img src="https://raw.githubusercontent.com/Parassharmaa/kumoba/main/docs/assets/demo.gif" alt="A terminal runs Python in a fresh kumoba VM, creates and starts a sandbox, runs commands in it, then opens its desktop in the browser, where a terminal is typed into through the live view" width="820">

</div>

## Why kumoba

- **Real VMs that start fast.** Each sandbox is a hardware-isolated VM with its own kernel, not a shared one. A sandbox boots and runs its first command in about half a second on an Apple silicon Mac.
- **Runs where you are.** One daemon on your laptop, your servers or your cloud. No account and no hosted service.
- **Safe by default.** Egress allowlists, secrets that never enter the VM, and a log of every connection.
- **Live desktop.** Watch and drive a sandbox's desktop from your browser, with kumoba's own viewer.
- **Linux and macOS.** On an Apple silicon Mac, a sandbox can run macOS too, with the same CLI, SDK and network rules.
- **Built for agents.** Every CLI command has a JSON Schema and returns the guest's exit code. When one fails, it prints the next command to run.

## Quick start

You need an Apple silicon Mac with macOS 14 or later, or a Linux machine (x86_64 or arm64) with `/dev/kvm`. On macOS, install libkrun first:

```sh
brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd
```

On Linux, install `zstd`. See [all requirements](https://kumoba.dev/getting-started#before-you-begin).

<!-- #region getting-started -->

**1. Install** the `kumobad` daemon, the `kumoba` CLI and the `default` image (Debian with Python, Node, Chromium and a desktop) into `~/.kumoba`:

```sh
curl -fsSL https://kumoba.dev/install.sh | bash
export PATH="$HOME/.kumoba/bin:$PATH"     # add this to your shell profile
```

**2. Start the daemon.** It needs no configuration. Leave it running:

```sh
kumobad
```

**3. Run code in a VM.** In another terminal:

```sh
kumoba run -- python3 -c 'import platform; print(platform.platform())'
```

`kumoba run` boots a fresh sandbox, runs the command, prints its output and deletes the sandbox. To keep a sandbox and work in it:

```sh
id=$(kumoba create --image default -q)
kumoba start "$id" -q
kumoba exec "$id" -- pip install requests
kumoba shell "$id"                           # a terminal inside the sandbox; exit to leave
kumoba desktop "$id" --user kumoba --open    # the desktop, live in your browser
kumoba delete "$id"
```

Run `kumoba` to list every command, and `kumoba <command> --help` for its options.

<!-- #endregion getting-started -->

## Use it from code

<!-- #region sdk -->

```sh
npm install kumoba
```

```ts
import { Kumoba } from "kumoba";

const kumoba = new Kumoba();

const once = await kumoba.run("python3 --version");     // fresh VM, deleted afterwards
console.log(once.stdout);

const sandbox = await kumoba.create({ user: "kumoba" });
await sandbox.files.write("/workspace/a.txt", "hello");
console.log((await sandbox.run("cat /workspace/a.txt")).stdout);
await sandbox.delete();
```

`new Kumoba()` finds the daemon by itself. There is also a [Rust library](https://kumoba.dev/rust) and an [HTTP API](https://kumoba.dev/http-api).

<!-- #endregion sdk -->

## What you can build

- **Coding agents** that install packages and run code they wrote, with network access limited to the hosts you allow and API keys the code never sees. See [network access](https://kumoba.dev/guide/network) and [secrets](https://kumoba.dev/guide/secrets).
- **Computer-use agents** that see and drive a full desktop with Chromium: screenshots, clicks, typing and an accessibility tree from the SDK, and a [live view](https://kumoba.dev/guide/desktop) for the people watching.
- **Code interpreters** that give every snippet a fresh VM with [`run`](https://kumoba.dev/guide/run-code), or keep one sandbox per session with its files.
- **CI and eval runs** that need a clean machine per job, on one host or a [fleet of hosts](https://kumoba.dev/guide/fleet).
- **macOS builds and tests** with Apple's compilers, in a [macOS sandbox](https://kumoba.dev/guide/macos) on an Apple silicon Mac.

## How it compares

| | kumoba | Containers (Docker) | Hosted sandboxes (such as E2B) |
| --- | --- | --- | --- |
| Isolation | A VM with its own kernel | Containers share one kernel | Varies by provider; E2B uses Firecracker VMs |
| Where it runs | Your laptop, your servers or your cloud | Anywhere Docker runs | The provider's cloud; E2B can also be self-hosted on a Linux host with KVM or in your own cloud |
| Needs an account | No | No | Yes, for the hosted service |
| Live desktop in the browser | Built in, for Linux and macOS | Not built in | Some offer one, such as E2B Desktop |
| macOS sandboxes | Yes, on Apple silicon | No | Not on E2B |
| Open source | Apache-2.0 | Docker Engine (Moby) is Apache-2.0 | Varies; E2B is Apache-2.0 |

## Learn more

| | |
| --- | --- |
| Start here | [Getting started](https://kumoba.dev/getting-started) · [How it works](https://kumoba.dev/architecture) · [FAQ](https://kumoba.dev/faq) · [Install options](https://kumoba.dev/install) |
| Guides | [Run code once](https://kumoba.dev/guide/run-code) · [Work in a sandbox](https://kumoba.dev/guide/sandboxes) · [Live desktop](https://kumoba.dev/guide/desktop) · [macOS sandboxes](https://kumoba.dev/guide/macos) · [Network access](https://kumoba.dev/guide/network) · [Secrets](https://kumoba.dev/guide/secrets) |
| Reference | [CLI](https://kumoba.dev/cli) · [TypeScript SDK](https://kumoba.dev/typescript) · [Rust](https://kumoba.dev/rust) · [HTTP API](https://kumoba.dev/http-api) · [Configuration](https://kumoba.dev/configuration) |
| Operate | [Run as a service](https://kumoba.dev/service) · [Another machine](https://kumoba.dev/guide/remote-daemon) · [Security](https://kumoba.dev/security) · [Troubleshooting](https://kumoba.dev/troubleshooting) |

## Status

kumoba is **alpha**. Every release is installed and tested on real VMs, but the API, CLI and image format may change between 0.x releases. Pin a version with `KUMOBA_VERSION` for anything you depend on.

## Contributing

Bug reports, ideas and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers building from source, the tests and writing docs. Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## License

Apache-2.0. libkrun is Apache-2.0; libkrunfw ships a GPL-2.0 Linux kernel. See [NOTICE](NOTICE).

---

If kumoba is useful to you, a star helps others find it.
