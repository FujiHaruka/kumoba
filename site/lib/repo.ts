import { readFileSync } from "node:fs";
import { join } from "node:path";

export const repoRoot = join(process.cwd(), "..");
export const repoUrl = "https://github.com/Parassharmaa/kumoba";
export const siteUrl = "https://kumoba.dev";

function readVersion(): string {
  const cargo = readFileSync(join(repoRoot, "Cargo.toml"), "utf8");
  const match = /^\[workspace\.package\][^[]*?^version = "(\d+\.\d+\.\d+[^"]*)"/m.exec(cargo);
  if (!match) throw new Error("no [workspace.package] version in Cargo.toml");
  return match[1];
}

export const version = readVersion();
export const release = `v${version.split(".").slice(0, 2).join(".")}`;
