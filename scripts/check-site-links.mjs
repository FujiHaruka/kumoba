import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const [appDir, publicDir] = process.argv.slice(2);
if (!appDir || !publicDir) {
  console.error("usage: check-site-links.mjs <.next/server/app> <public>");
  process.exit(2);
}

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    return entry.isDirectory() ? walk(path) : [path];
  });
}

function routeOf(file) {
  const rel = relative(appDir, file).split("\\").join("/").replace(/\.html$/, "");
  return rel === "index" ? "/" : `/${rel}`;
}

const pages = new Map();
for (const file of walk(appDir)) {
  if (!file.endsWith(".html")) continue;
  const route = routeOf(file);
  if (route.startsWith("/_")) continue;
  const html = readFileSync(file, "utf8");
  const ids = new Set([...html.matchAll(/\sid="([^"]+)"/g)].map((match) => decodeEntities(match[1])));
  pages.set(route, { html, ids });
}

const files = new Set();
for (const file of walk(appDir)) {
  if (file.endsWith(".body")) files.add(`/${relative(appDir, file).split("\\").join("/").replace(/\.body$/, "")}`);
}
for (const file of walk(publicDir)) files.add(`/${relative(publicDir, file).split("\\").join("/")}`);

function decodeEntities(value) {
  return value.replace(/&amp;/g, "&").replace(/&quot;/g, '"').replace(/&#x27;|&#39;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">");
}

function exists(path) {
  if (pages.has(path) || files.has(path)) return true;
  if (path.endsWith(".md")) {
    const page = path.slice(0, -3);
    return pages.has(page === "/index" ? "/" : page);
  }
  return path.startsWith("/api/");
}

const problems = [];
for (const [route, { html }] of pages) {
  for (const match of html.matchAll(/<a\s[^>]*?href="([^"]+)"/g)) {
    const href = decodeEntities(match[1]);
    if (/^[a-z][a-z0-9+.-]*:/i.test(href) || href.startsWith("//")) continue;
    const url = new URL(href, `https://kumoba.dev${route}`);
    const path = decodeURIComponent(url.pathname).replace(/(.)\/$/, "$1");
    if (!exists(path)) {
      problems.push(`${route}: ${href} (no such page)`);
      continue;
    }
    const hash = decodeURIComponent(url.hash.slice(1));
    if (hash && pages.has(path) && !pages.get(path).ids.has(hash)) problems.push(`${route}: ${href} (no #${hash} on ${path})`);
  }
}

if (problems.length) {
  console.error(`${problems.length} dead links:`);
  for (const problem of [...new Set(problems)].sort()) console.error(`  ${problem}`);
  process.exit(1);
}
console.log(`${pages.size} pages, no dead links`);
