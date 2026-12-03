import { readFileSync, statSync } from "node:fs";
import { dirname, posix, relative, resolve } from "node:path";
import type { Plugin } from "fumadocs-mdx";
import { repoRoot, repoUrl, version } from "./repo";

const sitePages: Record<string, string> = {
  "CHANGELOG.md": "/changelog",
  "CONTRIBUTING.md": "/contributing",
  "SECURITY.md": "/security",
  "docs/releasing.md": "/releasing",
};

const includePattern = /^<!--@include:\s*([^\s#{]+)(?:#([\w-]+))?(?:\{(\d+),(\d*)\})?\s*-->$/gm;

function extractRegion(text: string, region: string, file: string): string {
  const start = new RegExp(`^\\s*<!--\\s*#region\\s+${region}\\s*-->\\s*$`, "m").exec(text);
  const end = new RegExp(`^\\s*<!--\\s*#endregion\\s+${region}\\s*-->\\s*$`, "m").exec(text);
  if (!start || !end || end.index < start.index) throw new Error(`no region "${region}" in ${file}`);
  return text.slice(start.index + start[0].length, end.index).replace(/^\n+|\n+$/g, "");
}

function extractLines(text: string, from: string, to: string): string {
  const lines = text.split("\n");
  return lines.slice(Number(from) - 1, to ? Number(to) : undefined).join("\n").replace(/\n+$/, "");
}

function siteLink(href: string, file: string): string {
  if (/^[a-z]+:/i.test(href) || href.startsWith("#") || href.startsWith("/")) return href;
  const [path, hash] = href.split("#");
  const target = relative(repoRoot, resolve(dirname(file), path)).split("\\").join("/");
  if (target.startsWith("..")) throw new Error(`${file} links outside the repository: ${href}`);
  const page = /^site\/content\/docs\/(.+?)(\.ja)?\.md$/.exec(target);
  let url = sitePages[target] ?? (page ? `${page[2] ? "/ja" : ""}/${page[1]}` : undefined);
  if (!url) {
    const kind = statSync(resolve(repoRoot, target), { throwIfNoEntry: false })?.isDirectory() ? "tree" : "blob";
    url = `${repoUrl}/${kind}/main/${posix.normalize(target)}`;
  }
  return hash ? `${url}#${hash}` : url;
}

function rewriteLinks(markdown: string, file: string): string {
  return markdown
    .replace(/(\]\()([^)\s]+)(\))/g, (_, open, href, close) => `${open}${siteLink(href, file)}${close}`)
    .replace(/^(\[[^\]]+\]:\s+)(\S+)/gm, (_, label, href) => `${label}${siteLink(href, file)}`);
}

function expandIncludes(markdown: string, file: string, stack: string[]): string {
  return markdown.replace(includePattern, (_, path: string, region?: string, from?: string, to?: string) => {
    const target = resolve(dirname(file), path);
    if (stack.includes(target)) throw new Error(`circular include: ${[...stack, target].join(" -> ")}`);
    let text = readFileSync(target, "utf8");
    if (region) text = extractRegion(text, region, target);
    else if (from) text = extractLines(text, from, to ?? "");
    return expandIncludes(rewriteLinks(text, target), target, [...stack, target]);
  });
}

export function repoContent(): Plugin {
  return {
    name: "kumoba-repo-content",
    doc: {
      vfile(file) {
        const expanded = expandIncludes(String(file.value), file.path, [file.path]);
        file.value = expanded.replaceAll("@version@", version);
        return file;
      },
    },
  };
}
