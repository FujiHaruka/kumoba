import {
  type ClientRequest,
  request as httpRequest,
  type IncomingHttpHeaders,
  type IncomingMessage,
  type RequestOptions,
} from "node:http";
import { request as httpsRequest } from "node:https";
import { isIP } from "node:net";
import { type Duplex, Readable, Transform } from "node:stream";
import { pipeline } from "node:stream/promises";
import { TLSSocket } from "node:tls";
import { z } from "zod";
import { KumobaError } from "./errors.js";
import type { CallOptions, PruneFailedHost } from "./types.js";

export type Endpoint = { socketPath: string } | { host: string; port: number; secure?: boolean };

export type TlsOptions = {
  ca?: string | Buffer | undefined;
  cert?: string | Buffer | undefined;
  key?: string | Buffer | undefined;
};

export type Body = AsyncIterable<Uint8Array> | Iterable<Uint8Array>;

export type HttpInit = {
  method: string;
  path: string;
  json?: unknown;
  body?: Body;
  signal?: AbortSignal | undefined;
};

const MAX_TIMEOUT_MS = 2 ** 31 - 1;
export const CLEANUP_TIMEOUT_MS = 10_000;

class Timeout {
  constructor(readonly ms: number) {}
}

export type Deadline = { signal: AbortSignal | undefined; clear(): void };

export function deadline(options: CallOptions | undefined): Deadline {
  const signal = options?.signal;
  const timeoutMs = options?.timeoutMs;
  if (timeoutMs === undefined) return { signal, clear: () => undefined };
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0 || timeoutMs > MAX_TIMEOUT_MS) {
    throw new KumobaError(
      `timeoutMs must be a number of milliseconds above 0 and up to ${String(MAX_TIMEOUT_MS)}, got ${String(timeoutMs)}`,
      { code: "invalid_request" }
    );
  }
  const timer = new AbortController();
  const handle = setTimeout(() => timer.abort(new Timeout(timeoutMs)), timeoutMs);
  handle.unref();
  return {
    signal: signal ? AbortSignal.any([signal, timer.signal]) : timer.signal,
    clear: () => clearTimeout(handle),
  };
}

export async function withDeadline<T>(
  options: CallOptions | undefined,
  call: (signal: AbortSignal | undefined) => Promise<T>
): Promise<T> {
  const limit = deadline(options);
  try {
    return await call(limit.signal);
  } finally {
    limit.clear();
  }
}

const MAX_JSON_BYTES = 16 * 1024 * 1024;

export const failedHostSchema = z.object({
  hostId: z.string(),
  message: z.string(),
  status: z.number().optional(),
  mayHavePruned: z.boolean().optional(),
});

export function failedHost({
  hostId,
  message,
  status,
  mayHavePruned,
}: z.infer<typeof failedHostSchema>): PruneFailedHost {
  return {
    hostId,
    message,
    ...(status === undefined ? {} : { status }),
    ...(mayHavePruned === undefined ? {} : { mayHavePruned }),
  };
}

const errorSchema = z.object({
  error: z.string().optional(),
  reason: z.string().optional(),
  message: z.string().optional(),
  diskFullHosts: z.array(z.string()).optional(),
  mayHavePruned: z.boolean().optional(),
  mayExist: z.boolean().optional(),
  failedHosts: z.array(failedHostSchema).optional(),
});

export function shownUrl(url: string): string {
  if (url.startsWith("unix://")) return url;
  const split = url.indexOf("://");
  if (split < 0) return "...";
  const scheme = url.slice(0, split);
  if (!/^[A-Za-z][A-Za-z0-9+.-]*$/.test(scheme)) return "...";
  const hidden = `${scheme.toLowerCase()}://...`;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return hidden;
  }
  const userless = parsed.username === "" && parsed.password === "";
  if (parsed.hostname === "" || (userless && url.slice(split + 3).includes("@"))) return hidden;
  return `${parsed.protocol}//${parsed.host}`;
}

export function parseEndpoint(url: string): Endpoint {
  if (url.startsWith("unix://")) return { socketPath: url.slice("unix://".length) };
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    throw new KumobaError(`Invalid kumobad URL: ${shownUrl(url)}`, { code: "config_invalid" });
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new KumobaError(
      "kumobad URL must be unix:///path/to/kumobad.sock, http://127.0.0.1:port or https://host:port",
      {
        code: "config_invalid",
      }
    );
  }
  const host = parsed.hostname.replace(/^\[(.*)\]$/, "$1");
  if (parsed.protocol === "https:") return { host, port: Number(parsed.port || 443), secure: true };
  if (!loopback(host)) {
    throw new KumobaError(
      `kumobad URL ${shownUrl(url)} would send the token unencrypted to another machine: use https://host:port, or http:// only to 127.0.0.1 or localhost`,
      { code: "config_invalid" }
    );
  }
  return { host, port: Number(parsed.port || 80) };
}

function loopback(host: string): boolean {
  if (host === "localhost" || host === "::1") return true;
  return isIP(host) === 4 && host.startsWith("127.");
}

export function isSecure(endpoint: Endpoint): boolean {
  return "host" in endpoint && endpoint.secure === true;
}

export async function readBody(
  stream: AsyncIterable<unknown>,
  maxBytes = MAX_JSON_BYTES
): Promise<Buffer> {
  const chunks: Uint8Array[] = [];
  let total = 0;
  for await (const chunk of stream) {
    if (!(chunk instanceof Uint8Array)) {
      throw new KumobaError("kumobad returned a non-binary chunk", {
        status: 502,
        code: "protocol",
        retryable: true,
      });
    }
    total += chunk.byteLength;
    if (total > maxBytes) {
      throw new KumobaError(`kumobad response exceeds ${String(maxBytes)} bytes`, {
        status: 413,
        code: "response_too_large",
      });
    }
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function downloadBroken(received: number, declared: number | undefined, cause?: unknown) {
  const of = declared === undefined ? "" : ` of ${String(declared)}`;
  return new KumobaError(`kumobad download ended after ${String(received)}${of} bytes`, {
    status: 502,
    code: "protocol",
    retryable: true,
    ...(cause === undefined ? {} : { cause }),
  });
}

export function checkedDownload(response: IncomingMessage, signal?: AbortSignal): Readable {
  const header = response.headers["x-file-size"];
  const declared = typeof header === "string" && /^\d+$/.test(header) ? Number(header) : undefined;
  let received = 0;
  const counter = new Transform({
    transform(chunk: Buffer, _encoding, done) {
      received += chunk.byteLength;
      done(null, chunk);
    },
    flush(done) {
      done(
        declared !== undefined && received < declared ? downloadBroken(received, declared) : null
      );
    },
  });
  response.on("error", (cause) =>
    counter.destroy(
      signal?.aborted ? abortedError(signal) : downloadBroken(received, declared, cause)
    )
  );
  counter.on("close", () => {
    if (!response.complete) response.destroy();
  });
  return response.pipe(counter);
}

function safeJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

const REFUSED_BY_TLS =
  /^ERR_SSL_(?:SSLV3|TLSV1|TLSV13)_ALERT_(?:BAD_CERTIFICATE|UNSUPPORTED_CERTIFICATE|CERTIFICATE_REVOKED|CERTIFICATE_EXPIRED|CERTIFICATE_UNKNOWN|UNKNOWN_CA|ACCESS_DENIED|CERTIFICATE_REQUIRED|HANDSHAKE_FAILURE)$/;

function connection(outgoing: ClientRequest): () => boolean {
  let connected = false;
  outgoing.on("socket", (socket) => {
    if (!socket.connecting) connected = true;
    else {
      socket.once(socket instanceof TLSSocket ? "secureConnect" : "connect", () => {
        connected = true;
      });
    }
  });
  return () => connected;
}

type Stage = "send" | "reply";

async function* watched(body: Body, source: { error?: unknown }): AsyncGenerator<Uint8Array> {
  try {
    for await (const chunk of body) yield chunk;
  } catch (error) {
    source.error = error;
    throw error;
  }
}

export class Http {
  readonly endpoint: Endpoint;
  private readonly display: string;

  constructor(
    url: string,
    private readonly token: string,
    private readonly tls: TlsOptions = {},
    private readonly forCli = false
  ) {
    this.endpoint = parseEndpoint(url);
    this.display = shownUrl(url);
    const given = (["ca", "cert", "key"] as const).find((name) => tls[name] !== undefined);
    if (given && !isSecure(this.endpoint)) {
      throw new KumobaError(
        `\`${given}\` applies only to an https:// kumobad URL, and the URL is ${this.display}`,
        { code: "config_invalid" }
      );
    }
  }

  private request(options: RequestOptions): ClientRequest {
    const endpoint = this.endpoint;
    const fresh = this.forCli ? { agent: false } : {};
    if ("socketPath" in endpoint) {
      return httpRequest({ ...options, ...fresh, socketPath: endpoint.socketPath });
    }
    const target = { ...options, ...fresh, host: endpoint.host, port: endpoint.port };
    if (!endpoint.secure) return httpRequest(target);
    const { ca, cert, key } = this.tls;
    return httpsRequest({
      ...target,
      ...(ca === undefined ? {} : { ca }),
      ...(cert === undefined ? {} : { cert }),
      ...(key === undefined ? {} : { key }),
    });
  }

  private sendFailure(
    cause: unknown,
    connected: boolean,
    method: string,
    signal: AbortSignal | undefined
  ): KumobaError {
    if (signal?.aborted) return abortedError(signal);
    if (cause instanceof KumobaError) return cause;
    const code = (cause as NodeJS.ErrnoException | undefined)?.code ?? "";
    if (connected && !REFUSED_BY_TLS.test(code)) return this.lost(cause, method, "send");
    return wrapTransportError(cause, this.display);
  }

  async open(init: HttpInit): Promise<IncomingMessage> {
    if (init.signal?.aborted) throw abortedError(init.signal);
    const headers: Record<string, string> = { authorization: `Bearer ${this.token}` };
    const payload = init.json === undefined ? undefined : Buffer.from(JSON.stringify(init.json));
    if (payload) {
      headers["content-type"] = "application/json";
      headers["content-length"] = String(payload.length);
    }
    const options: RequestOptions = {
      method: init.method,
      path: init.path,
      headers,
      ...(init.signal ? { signal: init.signal } : {}),
    };
    const response = await new Promise<IncomingMessage>((resolve, reject) => {
      const outgoing = this.request(options);
      const connected = connection(outgoing);
      const source: { error?: unknown } = {};
      const fail = (cause: unknown) => {
        if (init.signal?.aborted) reject(abortedError(init.signal));
        else if ("error" in source && cause === source.error) reject(cause);
        else reject(this.sendFailure(cause, connected(), init.method, init.signal));
      };
      outgoing.on("response", resolve);
      outgoing.on("error", fail);
      if (init.body) pipeline(Readable.from(watched(init.body, source)), outgoing).catch(fail);
      else outgoing.end(payload);
    });
    const status = response.statusCode ?? 500;
    if (status < 400) return response;
    const body = await this.body(response, init.signal, init.method);
    throw responseError(status, body, response.headers);
  }

  lostAfter(cause: unknown, signal: AbortSignal | undefined, method: string): KumobaError {
    if (signal?.aborted) return abortedError(signal);
    if (cause instanceof KumobaError) return cause;
    return this.lost(cause, method, "reply");
  }

  private lost(cause: unknown, method: string, stage: Stage): KumobaError {
    const safe = method === "GET";
    const unknown = safe ? {} : { reason: "outcome_unknown" };
    if (this.forCli) {
      const detail = (cause instanceof Error ? cause.message : String(cause)).trim();
      const message =
        stage === "send"
          ? `kumobad at ${this.display} closed the connection after it received the request`
          : `reading the kumobad response failed: ${detail}`;
      return new KumobaError(message, {
        status: 502,
        code: "protocol",
        retryable: safe,
        ...unknown,
        cause,
      });
    }
    const error = wrapTransportError(cause, this.display, "lost");
    if (safe) return error;
    return new KumobaError(error.message, {
      status: error.status,
      code: error.code,
      retryable: false,
      ...unknown,
      cause,
    });
  }

  async upgrade(
    path: string,
    json: unknown,
    protocol: string
  ): Promise<{ socket: Duplex; head: Buffer }> {
    const payload = Buffer.from(JSON.stringify(json));
    return new Promise((resolve, reject) => {
      const outgoing = this.request({
        method: "POST",
        path,
        headers: {
          authorization: `Bearer ${this.token}`,
          "content-type": "application/json",
          "content-length": String(payload.length),
          connection: "Upgrade",
          upgrade: protocol,
        },
      });
      const connected = connection(outgoing);
      outgoing.on("upgrade", (_response, socket, head) => resolve({ socket, head }));
      outgoing.on("response", (response) => {
        this.body(response, undefined, "POST").then(
          (body) => reject(responseError(response.statusCode ?? 500, body, response.headers)),
          reject
        );
      });
      outgoing.on("error", (cause) =>
        reject(this.sendFailure(cause, connected(), "POST", undefined))
      );
      outgoing.end(payload);
    });
  }

  async json<T>(schema: z.ZodType<T>, init: HttpInit): Promise<T> {
    const response = await this.open(init);
    const text = (await this.body(response, init.signal, init.method)).toString("utf8");
    const value = safeJson(text);
    const result = schema.safeParse(value);
    if (!result.success) {
      const unknown = value === undefined && init.method !== "GET";
      throw new KumobaError(`kumobad returned an unexpected ${init.method} ${init.path} response`, {
        status: 502,
        code: "protocol",
        ...(unknown ? { reason: "outcome_unknown" } : {}),
        cause: result.error,
      });
    }
    return result.data;
  }

  async body(response: IncomingMessage, signal?: AbortSignal, method = "GET"): Promise<Buffer> {
    try {
      return await readBody(response);
    } catch (cause) {
      throw this.lostAfter(cause, signal, method);
    }
  }
}

export function abortedError(signal: AbortSignal): KumobaError {
  const reason: unknown = signal.reason;
  if (reason instanceof Timeout) {
    return new KumobaError(`kumoba call timed out after ${String(reason.ms)} ms`, {
      code: "timeout",
      retryable: true,
    });
  }
  return new KumobaError("kumoba request was aborted", {
    code: "aborted",
    retryable: false,
    cause: signal.reason,
  });
}

function retryAfter(headers: IncomingHttpHeaders): number | undefined {
  const value = headers["retry-after"]?.trim();
  return value !== undefined && /^\d+$/.test(value) ? Number(value) : undefined;
}

function responseError(status: number, body: Buffer, headers: IncomingHttpHeaders): KumobaError {
  const text = body.toString("utf8");
  const parsed = errorSchema.safeParse(safeJson(text));
  const message = parsed.success
    ? (parsed.data.message ?? parsed.data.error ?? text)
    : text || `kumobad responded ${String(status)}`;
  const code = parsed.success ? (parsed.data.error ?? "daemon_error") : "daemon_error";
  const { diskFullHosts, mayHavePruned, mayExist, failedHosts } = parsed.success ? parsed.data : {};
  const reason = parsed.success
    ? (parsed.data.reason ?? (mayExist === true ? "may_exist" : undefined))
    : undefined;
  const unknown = reason === "outcome_unknown" || reason === "may_exist";
  const retryable = (status === 429 || status >= 500) && code !== "disk_full" && !unknown;
  const seconds = retryAfter(headers);
  return new KumobaError(message, {
    status,
    code,
    retryable,
    ...(reason === undefined ? {} : { reason }),
    ...(seconds === undefined ? {} : { retryAfterSeconds: seconds }),
    ...(diskFullHosts === undefined ? {} : { diskFullHosts }),
    ...(mayHavePruned === undefined ? {} : { mayHavePruned }),
    ...(failedHosts === undefined ? {} : { failedHosts: failedHosts.map(failedHost) }),
  });
}

function wrapTransportError(
  cause: unknown,
  where: string,
  stage: "connect" | "lost" = "connect"
): KumobaError {
  const message = (cause instanceof Error ? cause.message : String(cause)).trim();
  const detail = message || ((cause as NodeJS.ErrnoException | undefined)?.code ?? "");
  const lead = stage === "connect" ? "Cannot reach" : "Lost the connection to";
  return new KumobaError(`${lead} kumobad at ${where}: ${detail}`, {
    status: 503,
    code: "unreachable",
    retryable: true,
    cause,
  });
}
