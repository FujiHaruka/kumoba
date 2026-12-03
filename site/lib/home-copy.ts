import type { Lang } from "./i18n";

type Feature = { title: string; details: string };

export type HomeCopy = {
  title: string;
  description: string;
  badge: string;
  heading: string;
  tagline: string;
  primary: { text: string; url: string };
  secondary: { text: string; url: string };
  terminalLabel: string;
  featuresTitle: string;
  features: Feature[];
  codeTitle: string;
  codeBody: string;
  codeLinks: { text: string; url: string }[];
  quickstartTitle: string;
  macos: string;
  guide: { before: string; link: string; after: string; url: string };
  footer: string;
};

export const homeCopy: Record<Lang, HomeCopy> = {
  en: {
    title: "kumoba | Fast sandboxes for AI agents",
    description: "Fast sandboxes for AI agents. Each sandbox is a real VM that boots in under a second, on your laptop, your servers or your cloud.",
    badge: "alpha",
    heading: "Fast sandboxes for AI agents",
    tagline: "Real VMs that boot in under a second. Run them on your laptop, your servers or your cloud.",
    primary: { text: "Get started", url: "/getting-started" },
    secondary: { text: "CLI reference", url: "/cli" },
    terminalLabel: "A terminal that installs kumoba, starts the daemon, runs code in a sandbox and opens its desktop",
    featuresTitle: "Why kumoba",
    features: [
      { title: "Fast", details: "Create, boot, run and delete in about half a second." },
      { title: "Real VMs", details: "Each sandbox has its own kernel, not a shared one." },
      { title: "Built for agents", details: "A CLI and SDKs where every command has a JSON Schema." },
      { title: "Safe by default", details: "Egress allowlists, hidden secrets, a log of every connection." },
      { title: "Live desktop", details: "Watch and drive a sandbox's desktop from your browser in kumoba's own viewer, on Linux and macOS sandboxes." },
      { title: "Runs anywhere", details: "Your laptop, your servers, your cloud. Apache-2.0." },
    ],
    codeTitle: "Use it from code",
    codeBody: "Install the SDK with `npm install kumoba`. `new Kumoba()` finds the daemon by itself, and `run` returns the guest's exit code, stdout and stderr.",
    codeLinks: [
      { text: "TypeScript SDK", url: "/typescript" },
      { text: "Rust", url: "/rust" },
      { text: "HTTP API", url: "/http-api" },
    ],
    quickstartTitle: "Quick start",
    macos: "On macOS install libkrun first:",
    guide: { before: "The ", link: "getting started guide", after: " walks through the rest.", url: "/getting-started" },
    footer: "Alpha software: APIs, file formats and images may change between releases. Apache-2.0.",
  },
  ja: {
    title: "kumoba | AIエージェントのための高速サンドボックス",
    description: "AIエージェントのための高速サンドボックスです。1秒未満で起動する本物のVMを、ノートPCでも、サーバーでも、クラウドでも動かせます。",
    badge: "アルファ版",
    heading: "AIエージェントのための高速サンドボックス",
    tagline: "1秒未満で起動する本物のVMです。ノートPCでも、サーバーでも、クラウドでも動きます。",
    primary: { text: "はじめに", url: "/ja/getting-started" },
    secondary: { text: "CLI(英語)", url: "/cli" },
    terminalLabel: "kumobaをインストールし、デーモンを起動し、サンドボックスでコードを実行してデスクトップを開くターミナル",
    featuresTitle: "kumobaの特長",
    features: [
      { title: "高速", details: "作成、起動、実行、削除までが約0.5秒です。" },
      { title: "本物のVM", details: "サンドボックスごとに独自のカーネルを持ちます。" },
      { title: "エージェント向け", details: "CLIとSDKのすべてのコマンドにJSON Schemaがあります。" },
      { title: "安全なデフォルト", details: "通信先の許可リスト、見えないシークレット、すべての接続の記録。" },
      { title: "ライブデスクトップ", details: "kumoba独自のビューアで、ブラウザからサンドボックスのデスクトップを見て操作できます。LinuxとmacOSのどちらのサンドボックスでも使えます。" },
      { title: "どこでも動く", details: "ノートPC、サーバー、クラウド。Apache-2.0です。" },
    ],
    codeTitle: "コードから使う",
    codeBody: "`npm install kumoba`でSDKをインストールします。`new Kumoba()`はデーモンを自動で見つけ、`run`はゲストの終了コード、標準出力、標準エラー出力を返します。",
    codeLinks: [
      { text: "TypeScript SDK(英語)", url: "/typescript" },
      { text: "Rust(英語)", url: "/rust" },
      { text: "HTTP API(英語)", url: "/http-api" },
    ],
    quickstartTitle: "クイックスタート",
    macos: "macOSでは先にlibkrunをインストールしてください:",
    guide: { before: "続きは", link: "はじめに", after: "で説明しています。", url: "/ja/getting-started" },
    footer: "アルファ版です。API、ファイル形式、イメージはリリース間で変わる可能性があります。Apache-2.0。",
  },
};

export const terminalLines: { kind: "cmd" | "out" | "note"; text: string }[] = [
  { kind: "cmd", text: "curl -fsSL https://kumoba.dev/install.sh | bash" },
  { kind: "cmd", text: "kumobad &" },
  { kind: "cmd", text: "kumoba run -- python3 -c 'print(21 * 2)'" },
  { kind: "out", text: "42" },
  { kind: "note", text: "# a sandbox that stays around" },
  { kind: "cmd", text: "id=$(kumoba create --image default -q)" },
  { kind: "cmd", text: 'kumoba start "$id" -q' },
  { kind: "cmd", text: 'kumoba exec "$id" -- pip install requests' },
  { kind: "note", text: "# the desktop, live in your browser" },
  { kind: "cmd", text: 'kumoba desktop "$id" --user kumoba --open' },
];

export const quickstart = `curl -fsSL https://kumoba.dev/install.sh | bash
export PATH="$HOME/.kumoba/bin:$PATH"
kumobad &
kumoba run -- python3 -c 'print(21 * 2)'`;

export const macosInstall = "brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd";

export const sdkSample = `import { Kumoba } from "kumoba";

const kumoba = new Kumoba();

const once = await kumoba.run("python3 --version");
console.log(once.stdout);

const sandbox = await kumoba.create({ user: "kumoba" });
await sandbox.files.write("/workspace/a.txt", "hello");
console.log((await sandbox.run("cat /workspace/a.txt")).stdout);
await sandbox.delete();`;
