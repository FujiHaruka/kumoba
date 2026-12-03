import { readFileSync } from "node:fs";
import { isIP } from "node:net";
import { join } from "node:path";
import { createSecureContext } from "node:tls";
import { KumobaError } from "./errors.js";
import type { TlsOptions } from "./http.js";

export type Connection = { url: string; token: string; tls: TlsOptions; tokenSource: string };

const TLS_FILES = ["KUMOBA_CA_FILE", "KUMOBA_CERT_FILE", "KUMOBA_KEY_FILE"] as const;

const invalid = (message: string) => new KumobaError(message, { code: "config_invalid" });

function home(env: NodeJS.ProcessEnv): string {
  if (env.KUMOBA_HOME !== undefined) return env.KUMOBA_HOME;
  return env.HOME === undefined ? ".kumoba" : join(env.HOME, ".kumoba");
}

function pem(
  env: NodeJS.ProcessEnv,
  variable: (typeof TLS_FILES)[number],
  item?: RegExp
): string | undefined {
  const file = env[variable];
  if (file === undefined) return undefined;
  let text: string;
  try {
    text = readFileSync(file, "utf8");
  } catch (error) {
    throw invalid(`cannot read ${variable} ${file}: I/O error: ${(error as Error).message}`);
  }
  if (item !== undefined && !item.test(text)) {
    throw invalid(`cannot read ${variable} ${file}: no items found`);
  }
  return text;
}

function tlsFiles(url: string, parsed: URL, env: NodeJS.ProcessEnv): TlsOptions {
  if (parsed.hostname === "")
    throw invalid(`KUMOBA_URL ${url} is not a valid https://host:port URL`);
  const ca = pem(env, "KUMOBA_CA_FILE");
  if (ca !== undefined && !ca.includes("-----BEGIN CERTIFICATE-----")) {
    throw invalid("KUMOBA_CA_FILE holds no PEM certificate");
  }
  const cert = pem(env, "KUMOBA_CERT_FILE");
  const key = pem(env, "KUMOBA_KEY_FILE", /-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----/);
  if ((cert === undefined) !== (key === undefined)) {
    throw invalid("set both KUMOBA_CERT_FILE and KUMOBA_KEY_FILE to present a client certificate");
  }
  if (cert !== undefined && key !== undefined) {
    const unusable = (why: string) =>
      invalid(`KUMOBA_CERT_FILE and KUMOBA_KEY_FILE do not form a usable pair: ${why}`);
    if (!cert.includes("-----BEGIN CERTIFICATE-----")) throw unusable("no certificate");
    try {
      createSecureContext({ cert, key });
    } catch (error) {
      throw unusable((error as Error).message);
    }
  }
  return {
    ...(ca === undefined ? {} : { ca }),
    ...(cert === undefined ? {} : { cert }),
    ...(key === undefined ? {} : { key }),
  };
}

function loopback(host: string): boolean {
  return host === "localhost" || host === "::1" || (isIP(host) === 4 && host.startsWith("127."));
}

function endpointTls(url: string, env: NodeJS.ProcessEnv): TlsOptions {
  const unknown = () =>
    invalid(
      `KUMOBA_URL must be unix:///path/to/kumobad.sock, http://127.0.0.1:port or https://host:port, got ${url}`
    );
  let parsed: URL | undefined;
  if (!url.startsWith("unix://")) {
    try {
      parsed = new URL(url);
    } catch {
      throw unknown();
    }
  }
  if (parsed?.protocol === "https:") return tlsFiles(url, parsed, env);
  const stray = TLS_FILES.find((name) => env[name] !== undefined);
  if (stray !== undefined) {
    throw invalid(
      `${stray} is set, but it applies only to an https:// KUMOBA_URL, and KUMOBA_URL is ${url}: use https:// or unset ${stray}`
    );
  }
  if (parsed === undefined) return {};
  if (parsed.protocol !== "http:" || parsed.hostname === "") throw unknown();
  if (!loopback(parsed.hostname.replace(/^\[(.*)\]$/, "$1"))) {
    throw invalid(
      `KUMOBA_URL ${url} would send the token unencrypted to another machine: use https://host:port (kumobad serves it with KUMOBAD_TLS_CERT and KUMOBAD_TLS_KEY), or http:// only to 127.0.0.1 or localhost`
    );
  }
  return {};
}

export function connection(env: NodeJS.ProcessEnv): Connection {
  const root = home(env);
  const url = env.KUMOBA_URL ?? `unix://${join(root, "kumobad.sock")}`;
  const tls = endpointTls(url, env);
  if (env.KUMOBA_TOKEN) return { url, token: env.KUMOBA_TOKEN, tls, tokenSource: "KUMOBA_TOKEN" };
  const named = env.KUMOBA_TOKEN_FILE;
  const file = named ?? join(root, "token");
  let token = "";
  try {
    token = readFileSync(file, "utf8").trim();
  } catch {}
  if (!token) {
    throw new KumobaError(
      `No kumobad token at ${file}: start kumobad once so it writes one, or set KUMOBA_TOKEN or KUMOBA_TOKEN_FILE`,
      { code: "config_invalid", reason: "no_token" }
    );
  }
  return {
    url,
    token,
    tls,
    tokenSource: named === undefined ? file : `KUMOBA_TOKEN_FILE (${named})`,
  };
}
