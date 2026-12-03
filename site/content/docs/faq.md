---
title: FAQ
---

## What is kumoba?

A sandbox runtime for AI agents and the code they run. Each sandbox is a VM with its own kernel. You start the `kumobad` daemon on a machine with hardware virtualization and drive sandboxes from the `kumoba` CLI, the [TypeScript SDK](/typescript), the [Rust library](/rust) or the [HTTP API](/http-api).

## How is it different from a container?

A container shares one kernel with every other container on the machine, so a kernel bug or a misconfiguration can expose the host. A kumoba sandbox is a hardware-isolated VM with its own kernel, and its only channels to the host are the guest agent and the network proxy. See the [security model](/security).

A kumoba sandbox also brings what an agent needs: a network policy per sandbox, secrets the guest never sees, a log of every connection, and a desktop you can watch and drive from a browser.

## How is it different from Firecracker?

Firecracker is a virtual machine monitor for Linux with KVM: it boots VMs, and images, network rules and a way to run code in them are up to you. kumoba builds on libkrun, which runs on Linux with KVM and on macOS with Hypervisor.framework, so the same sandboxes run on an Apple silicon Mac and on a Linux server. Around the VM, kumoba adds the daemon, its API and CLI, images, network rules, secrets, browser links and the live desktop.

## How is it different from a hosted sandbox service?

kumoba runs on hardware you choose: your laptop, your servers or your cloud. There is no account to create, and your code, files and secrets stay on those machines. You run and update the daemon yourself, and one daemon holds as many sandboxes as its machine can; for more, put a [fleet](/guide/fleet) in front of several hosts.

## What runs where?

| Part | Runs |
| --- | --- |
| `kumoba` CLI, SDKs, your application | Wherever you like; they reach kumobad over a Unix socket, a loopback port or TLS |
| `kumobad` | On the machine with hardware virtualization |
| `kumoba-worker` | On the same machine, one process per running sandbox |
| `kumoba-guest` and your commands | Inside the sandbox's VM |

[How it works](/architecture) has the details, and [Run sandboxes on another machine](/guide/remote-daemon) shows how to keep your application and kumobad apart.

## Which platforms does it support?

| Host | Sandboxes |
| --- | --- |
| macOS 14 or later, Apple silicon | Linux; macOS too, with macOS 27 or later on the host ([macOS sandboxes](/guide/macos)) |
| Linux, x86_64 or arm64, glibc 2.28 or later, with `/dev/kvm` | Linux |

On a cloud VM, kumobad needs nested virtualization or a bare-metal instance. [Install options](/install) lists every way to install it.

## Can a sandbox reach the internet?

By default, yes: a new sandbox's network is `open`, which reaches the public internet. Set it to `allowlist` to allow only the hosts you name, or `blocked` for no network at all, when you create the sandbox or later. Private addresses are reachable only when the operator opens them, and cloud metadata addresses and the host's own addresses never are. See [Control network access](/guide/network).

## How does kumoba keep secrets safe?

The guest only ever sees a placeholder. The real value stays in kumobad's memory and goes only into HTTPS requests to the hosts you allow for that secret. See [How secrets work](/secrets).

## What is in the default image?

Debian 13 with Python, Node.js, Chromium, an xfce desktop and a `kumoba` user who owns `/workspace`. You can [build your own image](/images).

## Is it ready for production?

kumoba is alpha. Every release is installed and tested on real VMs, but the API, CLI, SDK and image format may change between 0.x releases. Pin a version with `KUMOBA_VERSION` for anything you depend on.

## What does it cost?

kumoba is free and open source under Apache-2.0. You pay only for the machines you run it on. libkrun is Apache-2.0, and libkrunfw ships a GPL-2.0 Linux kernel.
