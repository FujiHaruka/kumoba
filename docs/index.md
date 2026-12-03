---
layout: home
title: kumoba
titleTemplate: Fast sandboxes for AI agents
description: Fast sandboxes for AI agents. Each sandbox is a real VM that boots in under a second, on your laptop, your servers or your cloud.

home:
  badge: alpha
  title: Fast sandboxes for AI agents
  tagline: Real VMs that boot in under a second. Run them on your laptop, your servers or your cloud.
  actions:
    - text: Get started
      link: /getting-started
      brand: true
    - text: CLI reference
      link: /cli
    - text: GitHub
      link: https://github.com/Parassharmaa/kumoba
  terminal: A terminal that installs kumoba, starts the daemon, runs code in a sandbox and opens its desktop
  featuresTitle: Why kumoba
  features:
    - title: Fast
      details: Create, boot, run and delete in about half a second.
    - title: Real VMs
      details: Each sandbox has its own kernel, not a shared one.
    - title: Built for agents
      details: A CLI and SDKs where every command has a JSON Schema.
    - title: Safe by default
      details: Egress allowlists, hidden secrets, a log of every connection.
    - title: Live desktop
      details: Watch and drive a sandbox's desktop from your browser in kumoba's own viewer, on Linux and macOS sandboxes.
    - title: Runs anywhere
      details: Your laptop, your servers, your cloud. Apache-2.0.
  codeTitle: Use it from code
  quickstartTitle: Quick start
---

<HomePage>
<template #code-text>

Install the SDK with `npm install kumoba`. `new Kumoba()` finds the daemon by itself, and `run` returns the guest's exit code, stdout and stderr.

Read the [TypeScript SDK](/typescript), [Rust](/rust) or [HTTP API](/http-api) reference.

</template>
<template #code>

<<< @/snippets/sdk.ts

</template>
<template #quickstart>

<<< @/snippets/quickstart.sh

On macOS install libkrun first: `brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd`. The [getting started guide](/getting-started) walks through the rest.

| | |
| --- | --- |
| Install | [`install.sh`](https://github.com/Parassharmaa/kumoba/blob/main/scripts/install.sh) · [Releases](https://github.com/Parassharmaa/kumoba/releases) |
| TypeScript | [`npm install kumoba`](https://www.npmjs.com/package/kumoba) |
| Rust | [`cargo install kumobad`](https://crates.io/crates/kumobad) · [`cargo add kumoba`](https://crates.io/crates/kumoba) · [docs.rs](https://docs.rs/kumoba) |
| Project | [GitHub](https://github.com/Parassharmaa/kumoba) · [Changelog](/changelog) · [Security](/security) |

</template>
</HomePage>
