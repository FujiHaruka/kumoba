import type { SceneName } from "@/components/home/scenes/registry";
import type { Lang } from "./i18n";

type Section = { scene: SceneName; title: string; body: string; alt: string };

export type HomeCopy = {
  title: string;
  description: string;
  badge: string;
  heading: string;
  tagline: string;
  primary: { text: string; url: string };
  secondary: { text: string; url: string };
  heroAlt: string;
  demoTitle: string;
  demoBody: string;
  demoLabel: string;
  sections: Section[];
  sceneLabels: Record<string, string>;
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
    demoTitle: "See it run",
    demoBody: "A real session on an Apple silicon Mac: Python in a fresh VM, a sandbox that stays around, and its desktop in the browser.",
    demoLabel: "A terminal runs Python in a fresh kumoba VM, creates and starts a sandbox, runs commands in it, then opens its desktop in the browser, where a terminal is typed into through the live view",
    heroAlt: "A field of small cubes where one cube at a time rises and lights up, like a sandbox booting, then settles",
    sections: [
      {
        scene: "strata",
        title: "Real VMs",
        body: "Each sandbox has its own kernel, not a shared one.",
        alt: "Three stacked plates labelled kernel, guest and desktop that slowly separate and close",
      },
      {
        scene: "fanout",
        title: "Built for agents",
        body: "A CLI and SDKs where every command has a JSON Schema and returns the guest's exit code.",
        alt: "An agent node sending pulses along curves to a grid of tiles that light up as each pulse lands",
      },
      {
        scene: "boundary",
        title: "Safe by default",
        body: "Egress allowlists, secrets that never enter the VM, and a log of every connection.",
        alt: "A sandbox inside a dashed boundary, with dots that stop at the edge except at a few allowed gaps",
      },
      {
        scene: "timeline",
        title: "Fast",
        body: "A sandbox boots and runs its first command in about half a second on an Apple silicon Mac.",
        alt: "Three blocks labelled create, boot and first command filling in one after another",
      },
      {
        scene: "desktop",
        title: "Live desktop",
        body: "Watch and drive a sandbox's desktop from your browser in kumoba's own viewer. Linux and macOS sandboxes both have it.",
        alt: "A sandbox desktop with moving windows and a cursor, mirrored onto a smaller plate labelled your browser",
      },
      {
        scene: "anywhere",
        title: "Runs anywhere",
        body: "Your laptop, your servers, your cloud. Apache-2.0.",
        alt: "A laptop, a server and a cloud stack on one base plate, each lighting up in turn",
      },
    ],
    sceneLabels: { fastTime: "about half a second", fastWhere: "on an Apple silicon Mac" },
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
    demoTitle: "実際の動き",
    demoBody: "Apple silicon Macでの実際の操作です。新しいVMでPythonを実行し、残しておくサンドボックスで作業し、そのデスクトップをブラウザで開きます。",
    demoLabel: "ターミナルで新しいkumobaのVMでPythonを実行し、サンドボックスを作って起動してコマンドを実行し、そのデスクトップをブラウザで開いて、ライブビュー越しにターミナルへ入力する様子",
    heroAlt: "小さな立方体が並び、サンドボックスの起動のように1つずつ持ち上がって光り、元に戻る図",
    sections: [
      {
        scene: "strata",
        title: "本物のVM",
        body: "サンドボックスごとに独自のカーネルを持ちます。",
        alt: "kernel、guest、desktopと書かれた3枚の板がゆっくり離れては重なる図",
      },
      {
        scene: "fanout",
        title: "エージェント向け",
        body: "CLIとSDKのすべてのコマンドにJSON Schemaがあり、ゲストの終了コードを返します。",
        alt: "エージェントから曲線に沿ってパルスが送られ、届いたタイルが光る図",
      },
      {
        scene: "boundary",
        title: "安全なデフォルト",
        body: "通信先の許可リスト、VMに入らないシークレット、すべての接続の記録。",
        alt: "点線の境界の中にサンドボックスがあり、点は許可されたすき間以外では境界で止まる図",
      },
      {
        scene: "timeline",
        title: "高速",
        body: "サンドボックスは、Apple silicon Macで約0.5秒で起動し、最初のコマンドを実行します。",
        alt: "create、boot、first commandと書かれた3つの区間が順に満ちていく図",
      },
      {
        scene: "desktop",
        title: "ライブデスクトップ",
        body: "kumoba独自のビューアで、ブラウザからサンドボックスのデスクトップを見て操作できます。LinuxとmacOSのどちらのサンドボックスでも使えます。",
        alt: "2つのウィンドウと動くカーソルがあるデスクトップと、同じ画面を映す小さなブラウザの図",
      },
      {
        scene: "anywhere",
        title: "どこでも動く",
        body: "ノートPC、サーバー、クラウド。Apache-2.0です。",
        alt: "ノートPC、サーバー、クラウドが1枚の台の上に並び、順に光る図",
      },
    ],
    sceneLabels: { fastTime: "約0.5秒", fastWhere: "Apple silicon Macの場合" },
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

export const installCommand = "curl -fsSL https://kumoba.dev/install.sh | bash";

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
