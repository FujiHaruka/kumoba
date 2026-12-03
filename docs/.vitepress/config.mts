import { execFileSync } from "node:child_process";
import { copyFileSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { type DefaultTheme, defineConfigWithTheme, type HeadConfig } from "vitepress";

const cargo = readFileSync(new URL("../../Cargo.toml", import.meta.url), "utf8");
const version = /^\[workspace\.package\][^[]*?^version = "((\d+)\.(\d+)\.\d+[^"]*)"/m.exec(cargo);
if (!version) throw new Error("no [workspace.package] version in Cargo.toml");
const release = `v${version[2]}.${version[3]}`;
const fullVersion = version[1];

const repo = "https://github.com/Parassharmaa/kumoba";
const site = "https://kumoba.dev";
const ogImage = `${site}/og.png`;

function fullGitHistory(): boolean {
  try {
    return execFileSync("git", ["rev-parse", "--is-shallow-repository"], { encoding: "utf8" }).trim() === "false";
  } catch {
    return false;
  }
}

function pagePath(relativePath: string): string {
  return relativePath.replace(/(^|\/)index\.md$/, "$1").replace(/\.md$/, "").replace(/\/$/, "");
}

function pageUrl(path: string): string {
  return path ? `${site}/${path}` : `${site}/`;
}
const repoFiles: Record<string, string> = {
  LICENSE: `${repo}/blob/main/LICENSE`,
  NOTICE: `${repo}/blob/main/NOTICE`,
  "CHANGELOG.md": "/changelog",
  "CONTRIBUTING.md": "/contributing",
  "SECURITY.md": "/security",
  "sdk/typescript": `${repo}/tree/main/sdk/typescript`,
  "crates/kumoba/examples/hello.rs": `${repo}/blob/main/crates/kumoba/examples/hello.rs`,
};

function siteLink(href: string): string {
  if (/^[a-z]+:/i.test(href) || href.startsWith("#") || href.startsWith("/")) return href;
  const [path, hash] = href.split("#");
  const target =
    repoFiles[path] ?? (path.startsWith("docs/") ? `/${path.slice(5).replace(/\.md$/, "")}` : href);
  return hash ? `${target}#${hash}` : target;
}

export default defineConfigWithTheme<DefaultTheme.Config & { release: string }>({
  title: "kumoba",
  description: "Fast sandboxes for AI agents: real VMs that boot in under a second",
  base: "/",
  cleanUrls: true,
  lastUpdated: fullGitHistory(),
  metaChunk: true,
  head: [
    ["link", { rel: "icon", href: "/favicon.svg", type: "image/svg+xml" }],
    ["meta", { name: "theme-color", content: "#ffffff", media: "(prefers-color-scheme: light)" }],
    ["meta", { name: "theme-color", content: "#0b0f12", media: "(prefers-color-scheme: dark)" }],
    ["meta", { property: "og:type", content: "website" }],
    ["meta", { property: "og:site_name", content: "kumoba" }],
    ["meta", { property: "og:image", content: ogImage }],
    ["meta", { property: "og:image:width", content: "1200" }],
    ["meta", { property: "og:image:height", content: "630" }],
    ["meta", { property: "og:image:alt", content: "kumoba: fast sandboxes for AI agents" }],
    ["meta", { name: "twitter:card", content: "summary_large_image" }],
    ["meta", { name: "twitter:image", content: ogImage }],
  ],
  srcExclude: ["README.md"],
  sitemap: {
    hostname: site,
    transformItems: (items) => items.map((item) => ({ ...item, url: item.url.replace(/(.)\/$/, "$1") })),
  },
  transformHead({ pageData, siteConfig, title, description }) {
    const path = pagePath(pageData.relativePath);
    const english = path.replace(/^ja(\/|$)/, "");
    const japanese = english ? `ja/${english}` : "ja";
    const pages = new Set(siteConfig.pages.map(pagePath));
    const head: HeadConfig[] = [
      ["link", { rel: "canonical", href: pageUrl(path) }],
      ["meta", { property: "og:url", content: pageUrl(path) }],
      ["meta", { property: "og:title", content: title }],
      ["meta", { property: "og:description", content: description }],
      ["meta", { property: "og:locale", content: path === "ja" || path.startsWith("ja/") ? "ja_JP" : "en_US" }],
      ["meta", { name: "twitter:title", content: title }],
      ["meta", { name: "twitter:description", content: description }],
    ];
    if (pages.has(english) && pages.has(japanese)) {
      head.push(
        ["link", { rel: "alternate", hreflang: "en", href: pageUrl(english) }],
        ["link", { rel: "alternate", hreflang: "ja", href: pageUrl(japanese) }],
        ["link", { rel: "alternate", hreflang: "x-default", href: pageUrl(english) }],
      );
    }
    return head;
  },
  buildEnd(siteConfig) {
    copyFileSync(new URL("../../scripts/install.sh", import.meta.url), join(siteConfig.outDir, "install.sh"));
  },
  markdown: {
    config(md) {
      md.core.ruler.push("kumoba-version", (state) => {
        for (const token of state.tokens) {
          token.content = token.content.replaceAll("@version@", fullVersion);
          for (const child of token.children ?? []) {
            child.content = child.content.replaceAll("@version@", fullVersion);
          }
        }
      });
      md.core.ruler.push("kumoba-links", (state) => {
        for (const token of state.tokens) {
          for (const child of token.children ?? []) {
            if (child.type === "link_open") {
              const href = child.attrGet("href");
              if (href) child.attrSet("href", siteLink(href));
            }
          }
        }
      });
    },
  },
  locales: {
    root: {
      label: "English",
      lang: "en",
      themeConfig: {
        nav: [
          { text: "Guide", link: "/getting-started" },
          { text: "CLI", link: "/cli" },
          { text: "HTTP API", link: "/http-api" },
          {
            text: `${release} · alpha`,
            items: [
              { text: "Changelog", link: "/changelog" },
              { text: "Releases", link: `${repo}/releases` },
              { text: "npm", link: "https://www.npmjs.com/package/kumoba" },
              { text: "crates.io", link: "https://crates.io/crates/kumobad" },
            ],
          },
        ],
        sidebar: [
          {
            text: "Tutorial",
            items: [
              { text: "Getting started", link: "/getting-started" },
              { text: "Install options", link: "/install" },
            ],
          },
          {
            text: "How-to guides",
            items: [
              { text: "Run code once", link: "/guide/run-code" },
              { text: "Work in a sandbox", link: "/guide/sandboxes" },
              { text: "Open a shell", link: "/guide/shell" },
              { text: "Open the desktop live view", link: "/guide/desktop" },
              { text: "Use the live view in any container", link: "/guide/live-view-anywhere" },
              { text: "Run macOS in a sandbox", link: "/guide/macos" },
              { text: "Open a web app", link: "/guide/expose" },
              { text: "Control network access", link: "/guide/network" },
              { text: "Use a secret token", link: "/guide/secrets" },
              { text: "Run kumobad as a service", link: "/service" },
              { text: "Run sandboxes on another machine", link: "/guide/remote-daemon" },
              { text: "Run a fleet of hosts", link: "/guide/fleet" },
              { text: "Upgrade or uninstall", link: "/guide/upgrade" },
              { text: "Troubleshooting", link: "/troubleshooting" },
            ],
          },
          {
            text: "Reference",
            items: [
              { text: "CLI", link: "/cli" },
              { text: "TypeScript SDK", link: "/typescript" },
              { text: "Rust", link: "/rust" },
              { text: "HTTP API", link: "/http-api" },
              { text: "Configuration", link: "/configuration" },
              { text: "Images", link: "/images" },
              { text: "Changelog", link: "/changelog" },
            ],
          },
          {
            text: "Explanation",
            items: [
              { text: "How it works", link: "/architecture" },
              { text: "How secrets work", link: "/secrets" },
              { text: "Security model", link: "/security" },
            ],
          },
          {
            text: "Project",
            items: [
              { text: "Contributing", link: "/contributing" },
              { text: "Releasing", link: "/releasing" },
            ],
          },
        ],
        editLink: { pattern: `${repo}/edit/main/docs/:path`, text: "Edit this page on GitHub" },
        footer: {
          message: "Alpha software: APIs, file formats and images may change between releases. Apache-2.0.",
          copyright: "kumoba contributors",
        },
      },
    },
    ja: {
      label: "日本語",
      lang: "ja",
      link: "/ja/",
      description: "AIエージェントのための高速サンドボックス",
      themeConfig: {
        nav: [
          { text: "ガイド", link: "/ja/getting-started" },
          { text: "CLI(英語)", link: "/cli" },
          {
            text: `${release} · アルファ版`,
            items: [
              { text: "変更履歴(英語)", link: "/changelog" },
              { text: "リリース", link: `${repo}/releases` },
              { text: "npm", link: "https://www.npmjs.com/package/kumoba" },
              { text: "crates.io", link: "https://crates.io/crates/kumobad" },
            ],
          },
        ],
        sidebar: [
          {
            text: "チュートリアル",
            items: [{ text: "はじめに", link: "/ja/getting-started" }],
          },
          {
            text: "ハウツー",
            items: [
              { text: "コードを1回だけ実行する", link: "/ja/guide/run-code" },
              { text: "シェルを開く", link: "/ja/guide/shell" },
              { text: "デスクトップのライブビューを開く", link: "/ja/guide/desktop" },
              { text: "どのコンテナでもライブビューを使う", link: "/ja/guide/live-view-anywhere" },
              { text: "サンドボックスで macOS を動かす", link: "/ja/guide/macos" },
              { text: "別のマシンでサンドボックスを動かす", link: "/ja/guide/remote-daemon" },
              { text: "複数のホストをフリートで動かす", link: "/ja/guide/fleet" },
              { text: "トラブルシューティング", link: "/ja/troubleshooting" },
            ],
          },
          {
            text: "英語のドキュメント",
            items: [
              { text: "サンドボックスで作業する", link: "/guide/sandboxes" },
              { text: "Webアプリを開く", link: "/guide/expose" },
              { text: "ネットワークを制御する", link: "/guide/network" },
              { text: "シークレットを使う", link: "/guide/secrets" },
              { text: "CLIリファレンス", link: "/cli" },
              { text: "HTTP API", link: "/http-api" },
              { text: "設定", link: "/configuration" },
              { text: "仕組み", link: "/architecture" },
              { text: "セキュリティモデル", link: "/security" },
            ],
          },
        ],
        editLink: { pattern: `${repo}/edit/main/docs/:path`, text: "GitHubでこのページを編集" },
        docFooter: { prev: "前のページ", next: "次のページ" },
        outline: { label: "目次" },
        lastUpdated: { text: "最終更新" },
        returnToTopLabel: "トップに戻る",
        sidebarMenuLabel: "メニュー",
        darkModeSwitchLabel: "表示モード",
        langMenuLabel: "言語",
        footer: {
          message: "アルファ版です。API、ファイル形式、イメージはリリース間で変わる可能性があります。Apache-2.0。",
          copyright: "kumoba contributors",
        },
      },
    },
  },
  themeConfig: {
    release,
    logo: { src: "/favicon.svg", width: 22, height: 22, alt: "" },
    socialLinks: [{ icon: "github", link: repo }],
    search: {
      provider: "local",
      options: {
        locales: {
          ja: { translations: { button: { buttonText: "検索", buttonAriaLabel: "検索" } } },
        },
      },
    },
  },
});
