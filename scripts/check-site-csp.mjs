import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const [dist, configPath] = process.argv.slice(2);
if (!dist || !configPath) {
  console.error("usage: check-site-csp.mjs <dist> <vercel.json>");
  process.exit(2);
}

const config = JSON.parse(readFileSync(configPath, "utf8"));
const policy = config.headers
  .flatMap((rule) => rule.headers)
  .find((header) => header.key === "Content-Security-Policy")?.value;
if (!policy) {
  console.error(`${configPath} sets no Content-Security-Policy`);
  process.exit(1);
}
const scriptSrc = policy.split(";").map((part) => part.trim()).find((part) => part.startsWith("script-src "));
const allowed = new Set(scriptSrc?.split(/\s+/).filter((source) => source.startsWith("'sha256-")) ?? []);

function htmlFiles(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return htmlFiles(path);
    return entry.name.endsWith(".html") ? [path] : [];
  });
}

const found = new Map();
for (const file of htmlFiles(dist)) {
  const html = readFileSync(file, "utf8");
  for (const match of html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g)) {
    const hash = `'sha256-${createHash("sha256").update(match[1]).digest("base64")}'`;
    if (!found.has(hash)) found.set(hash, file);
  }
}

const missing = [...found.keys()].filter((hash) => !allowed.has(hash));
const stale = [...allowed].filter((hash) => !found.has(hash));
if (missing.length || stale.length) {
  console.error(`the inline scripts no longer match script-src in ${configPath}`);
  for (const hash of missing) console.error(`  missing ${hash} (first seen in ${found.get(hash)})`);
  for (const hash of stale) console.error(`  unused  ${hash}`);
  console.error(`set script-src to: 'self' ${[...found.keys()].join(" ")}`);
  process.exit(1);
}
console.log(`${found.size} inline scripts match the Content-Security-Policy`);
