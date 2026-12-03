import { createPrivateKey, createPublicKey, X509Certificate } from "node:crypto";
import { readFileSync } from "node:fs";
import { isIP } from "node:net";
import { userInfo } from "node:os";
import { join } from "node:path";
import { createSecureContext } from "node:tls";
import { KumobaError } from "./errors.js";
import { shownUrl, type TlsOptions } from "./http.js";

export type Connection = { url: string; token: string; tls: TlsOptions; tokenSource: string };

const TLS_FILES = ["KUMOBA_CA_FILE", "KUMOBA_CERT_FILE", "KUMOBA_KEY_FILE"] as const;

const invalid = (message: string) => new KumobaError(message, { code: "config_invalid" });

function home(env: NodeJS.ProcessEnv, userHome: () => string): string {
  if (env.KUMOBA_HOME !== undefined) return env.KUMOBA_HOME;
  if (env.HOME) return join(env.HOME, ".kumoba");
  let found = "";
  try {
    found = userHome();
  } catch {}
  if (!found) throw invalid("cannot find the home directory: set KUMOBA_HOME");
  return join(found, ".kumoba");
}

const PEM_KINDS = new Set([
  "CERTIFICATE",
  "PUBLIC KEY",
  "RSA PRIVATE KEY",
  "PRIVATE KEY",
  "EC PRIVATE KEY",
  "X509 CRL",
  "CERTIFICATE REQUEST",
  "ECHCONFIG",
]);
const PRIVATE_KEYS = new Set(["RSA PRIVATE KEY", "PRIVATE KEY", "EC PRIVATE KEY"]);

type PemItem = { kind: string; der: Buffer };

class PemProblem extends Error {}

function base64(body: string): Buffer {
  const bad = () => new PemProblem("bad base64 in a PEM block");
  const pads: boolean[] = [];
  for (const character of body) {
    if ("\t\n\v\f\r ".includes(character)) continue;
    if (character === "=") pads.push(true);
    else if (/^[A-Za-z0-9+/]$/.test(character)) pads.push(false);
    else throw bad();
  }
  let used = pads.length === 0 ? 0 : pads.length - 8 * Math.floor((pads.length - 1) / 8);
  if (pads.slice(0, pads.length - used).includes(true)) throw bad();
  let tail = pads.slice(pads.length - used);
  if (used > 4) {
    if (tail.slice(0, 4).includes(true)) throw bad();
    tail = tail.slice(4);
    used -= 4;
  }
  const mask = tail.map((pad) => (pad ? "1" : "0")).join("");
  const allowed = ["", "0000", "0001", "000", "0011", "00"];
  if (!allowed.includes(mask)) throw bad();
  return Buffer.from(body.replace(/[^A-Za-z0-9+/]/g, ""), "base64");
}

function pemItems(text: string, last?: (kind: string) => boolean): PemItem[] {
  const items: PemItem[] = [];
  let label: string | undefined;
  let body = "";
  for (const line of text.match(/[^\r\n]*[\r\n]|[^\r\n]+$/g) ?? []) {
    if (line.startsWith("-----BEGIN ")) {
      let trailer = 0;
      let at = line.length;
      for (let index = line.length - 1; index >= 0; index -= 1) {
        const character = line[index];
        if (character === "-") {
          trailer += 1;
          at = index;
        } else if (character !== "\n" && character !== "\r" && character !== " ") break;
      }
      if (trailer !== 5) throw new PemProblem("a PEM block has a malformed BEGIN line");
      label = line.slice(11, at);
      continue;
    }
    const end = `-----END ${label ?? ""}`;
    if (label !== undefined && line.startsWith(end) && line.slice(end.length).startsWith("-----")) {
      if (PEM_KINDS.has(label)) {
        items.push({ kind: label, der: base64(body) });
        if (last?.(label)) return items;
      }
      label = undefined;
      body = "";
      continue;
    }
    if (label !== undefined) body += line;
  }
  if (label !== undefined) throw new PemProblem("a PEM block has no END line");
  return items;
}

function pem(
  env: NodeJS.ProcessEnv,
  variable: (typeof TLS_FILES)[number],
  last?: (kind: string) => boolean
): { text: string; items: PemItem[] } | undefined {
  const file = env[variable];
  if (file === undefined) return undefined;
  let text: string;
  try {
    text = readFileSync(file, "utf8");
  } catch (error) {
    throw invalid(`cannot read ${variable} ${file}: I/O error: ${(error as Error).message}`);
  }
  try {
    return { text, items: pemItems(text, last) };
  } catch (error) {
    if (!(error instanceof PemProblem)) throw error;
    throw invalid(`cannot read ${variable} ${file}: ${error.message}`);
  }
}

function certificates(items: PemItem[]): X509Certificate[] {
  const found: X509Certificate[] = [];
  for (const item of items) {
    if (item.kind !== "CERTIFICATE") continue;
    try {
      found.push(new X509Certificate(item.der));
    } catch {}
  }
  return found;
}

function tlsFiles(url: string, parsed: URL, env: NodeJS.ProcessEnv): TlsOptions {
  if (parsed.hostname === "")
    throw invalid(`KUMOBA_URL ${shownUrl(url)} is not a valid https://host:port URL`);
  const ca = pem(env, "KUMOBA_CA_FILE");
  if (ca !== undefined && certificates(ca.items).length === 0) {
    throw invalid("KUMOBA_CA_FILE holds no PEM certificate");
  }
  const cert = pem(env, "KUMOBA_CERT_FILE");
  const key = pem(env, "KUMOBA_KEY_FILE", (kind) => PRIVATE_KEYS.has(kind));
  if (key !== undefined && !key.items.some((item) => PRIVATE_KEYS.has(item.kind))) {
    throw invalid(`cannot read KUMOBA_KEY_FILE ${env.KUMOBA_KEY_FILE ?? ""}: no items found`);
  }
  if ((cert === undefined) !== (key === undefined)) {
    throw invalid("set both KUMOBA_CERT_FILE and KUMOBA_KEY_FILE to present a client certificate");
  }
  if (cert !== undefined && key !== undefined) {
    if (!cert.items.some((item) => item.kind === "CERTIFICATE")) {
      throw invalid(`cannot read KUMOBA_CERT_FILE ${env.KUMOBA_CERT_FILE ?? ""}: no items found`);
    }
    const unusable = (why: string) =>
      invalid(`KUMOBA_CERT_FILE and KUMOBA_KEY_FILE do not form a usable pair: ${why}`);
    const leaf = certificates(cert.items)[0];
    let matches = true;
    try {
      const own = createPublicKey(createPrivateKey(key.text)).export({
        type: "spki",
        format: "der",
      });
      matches =
        leaf === undefined || leaf.publicKey.export({ type: "spki", format: "der" }).equals(own);
    } catch {}
    if (!matches) throw unusable("the key does not match the certificate");
    try {
      createSecureContext({ cert: cert.text, key: key.text });
    } catch (error) {
      throw unusable((error as Error).message);
    }
  }
  return {
    ...(ca === undefined ? {} : { ca: ca.text }),
    ...(cert === undefined ? {} : { cert: cert.text }),
    ...(key === undefined ? {} : { key: key.text }),
  };
}

function loopback(host: string): boolean {
  return host === "localhost" || host === "::1" || (isIP(host) === 4 && host.startsWith("127."));
}

function endpointTls(url: string, env: NodeJS.ProcessEnv): TlsOptions {
  const unknown = () =>
    invalid(
      `KUMOBA_URL must be unix:///path/to/kumobad.sock, http://127.0.0.1:port or https://host:port, got ${shownUrl(url)}`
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
      `${stray} is set, but it applies only to an https:// KUMOBA_URL, and KUMOBA_URL is ${shownUrl(url)}: use https:// or unset ${stray}`
    );
  }
  if (parsed === undefined) return {};
  if (parsed.protocol !== "http:" || parsed.hostname === "") throw unknown();
  if (!loopback(parsed.hostname.replace(/^\[(.*)\]$/, "$1"))) {
    throw invalid(
      `KUMOBA_URL ${shownUrl(url)} would send the token unencrypted to another machine: use https://host:port (kumobad serves it with KUMOBAD_TLS_CERT and KUMOBAD_TLS_KEY), or http:// only to 127.0.0.1 or localhost`
    );
  }
  return {};
}

export function connection(
  env: NodeJS.ProcessEnv,
  userHome: () => string = () => userInfo().homedir
): Connection {
  const root = home(env, userHome);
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
