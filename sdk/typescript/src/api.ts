import type { IncomingMessage } from "node:http";
import type { Readable } from "node:stream";
import { z } from "zod";
import { KumobaError } from "./errors.js";
import { type Body, checkedDownload, failedHostSchema, Http, type TlsOptions } from "./http.js";
import type { Network, SandboxInfo, Secret } from "./types.js";

const networkSchema = z.object({
  mode: z.enum(["open", "allowlist", "blocked"]),
  hosts: z.array(z.string()),
});

const summarySchema = z.object({
  id: z.string(),
  image: z.string(),
  labels: z.record(z.string(), z.string()),
  cpu: z.number(),
  memoryMib: z.number(),
  autoStopMinutes: z.number(),
  autoDeleteMinutes: z.number().nullable(),
  network: networkSchema,
  createdAtMs: z.number(),
  startedAtMs: z.number().optional(),
  stoppedAtMs: z.number().optional(),
  networkChangedAtMs: z.number().optional(),
  lastActivityAtMs: z.number(),
  activeOperations: z.number().optional(),
  openPreviews: z.number().optional(),
  state: z.enum(["started", "stopped", "destroyed"]),
});

const updatedSchema = summarySchema.extend({ droppedSecrets: z.array(z.string()).optional() });
const listSchema = z.object({ sandboxes: z.array(summarySchema), truncated: z.boolean() });
const imagesSchema = z.object({ images: z.array(z.string()) });
const maxRunningSourceSchema = z.discriminatedUnion("mode", [
  z.object({ mode: z.literal("fixed") }),
  z.object({
    mode: z.literal("auto"),
    hostMemoryMib: z.number(),
    memoryFrom: z.enum(["host", "cgroup"]),
    reservedMib: z.number(),
    sandboxMib: z.number(),
    hostCpus: z.number().optional(),
    cpusFrom: z.enum(["host", "cgroup"]).optional(),
    sandboxCpus: z.number().optional(),
  }),
]);
const diskSchema = z.object({
  freeBytes: z.number(),
  totalBytes: z.number(),
  stoppedSandboxBytes: z.number(),
  minFreeBytes: z.number(),
});
const capacitySchema = z.object({
  running: z.number(),
  maxRunning: z.number(),
  maxRunningSource: maxRunningSourceSchema.optional().catch(undefined),
  macosRunning: z.number().optional(),
  macosMaxRunning: z.number().optional(),
  memoryMibInUse: z.number().optional(),
  memoryMibBudget: z.number().optional(),
  disk: diskSchema.optional(),
  draining: z.boolean().optional(),
  drainStrict: z.boolean().optional(),
});
const prunedSchema = z.object({
  dryRun: z.boolean(),
  sandboxes: z.array(
    z.object({
      id: z.string(),
      createdAtMs: z.number(),
      stoppedAtMs: z.number().nullish(),
      bytes: z.number(),
    })
  ),
  freedBytes: z.number(),
  hosts: z.array(z.object({ hostId: z.string(), freedBytes: z.number() })).optional(),
  failedHosts: z.array(failedHostSchema).optional(),
});
const drainSchema = z.object({ draining: z.boolean(), strict: z.boolean().optional() });
const shapeSchema = z.object({ cpu: z.number(), memoryMib: z.number() });
const hostInfoSchema = z.object({
  hostId: z.string(),
  hostname: z.string(),
  version: z.string(),
  guestProtocolVersion: z.number(),
  diskMode: z.enum(["reflink", "layer", "copy"]).optional().catch(undefined),
  images: z.array(
    z.object({
      name: z.string(),
      kind: z.enum(["linux", "macos"]).optional().catch(undefined),
      digest: z.string().nullable(),
      baseReady: z.boolean().optional(),
    })
  ),
  platform: z.object({
    os: z.string(),
    arch: z.string(),
    hypervisor: z.string(),
    hypervisorAvailable: z.boolean(),
    cpus: z.number(),
    memoryMib: z.number(),
  }),
  limits: z.object({
    maxRunning: z.number(),
    macosMaxRunning: z.number().optional(),
    defaults: shapeSchema,
    max: shapeSchema,
  }),
  labels: z.record(z.string(), z.string()),
  draining: z.boolean().optional(),
  drainStrict: z.boolean().optional(),
  disk: diskSchema.optional(),
});

const execEventSchema = z.discriminatedUnion("type", [
  z.object({ type: z.enum(["stdout", "stderr"]), data: z.string() }),
  z.object({
    type: z.literal("exit"),
    exitCode: z.number().nullable(),
    timedOut: z.boolean(),
    signal: z.number().optional(),
  }),
  z.object({
    type: z.literal("error"),
    message: z.string(),
    error: z.string().optional(),
    reason: z.string().optional(),
  }),
  z.object({ type: z.literal("sandbox"), id: z.string() }),
]);

const entriesSchema = z.object({
  entries: z.array(
    z.object({
      name: z.string(),
      kind: z.enum(["file", "directory", "other"]),
      size: z.number(),
    })
  ),
});

const accessEntrySchema = z.object({
  sandboxId: z.string(),
  labels: z.record(z.string(), z.string()),
  host: z.string(),
  port: z.number(),
  decision: z.string(),
  bytesIn: z.number(),
  bytesOut: z.number(),
  startedAtMs: z.number(),
  completedAtMs: z.number(),
  dropped: z.number().optional(),
});
const accessLogSchema = z.object({
  entries: z.array(accessEntrySchema),
  truncated: z.boolean(),
  nextCursor: z.string().nullable().optional(),
});

const eventSchema = z.object({
  type: z.string(),
  sandboxId: z.string(),
  labels: z.record(z.string(), z.string()),
  atMs: z.number(),
  reason: z.string().optional(),
  dropped: z.number().optional(),
  secrets: z.array(z.string()).optional(),
  previousMode: z.string().optional(),
  mode: z.string().optional(),
  revoked: z.boolean().optional(),
});
const eventsSchema = z.object({
  events: z.array(eventSchema),
  truncated: z.boolean(),
  nextCursor: z.string().nullable(),
  reset: z.boolean().optional(),
  gap: z.boolean().optional(),
});

const previewSchema = z.object({
  url: z.string().nullish(),
  path: z.string(),
  expiresAtMs: z.number(),
});
const desktopSchema = previewSchema.extend({
  viewer: z.enum(["stream", "vnc"]),
  watchUrl: z.string().nullish(),
  watchPath: z.string().optional(),
});
const mountedSchema = z.object({ mountedEnvVars: z.array(z.string()) });
const deletedSchema = z.object({ deletedNames: z.array(z.string()) });
const anySchema = z.unknown();

export type Summary = z.infer<typeof summarySchema>;
export type Updated = z.infer<typeof updatedSchema>;
export type CapacitySummary = z.infer<typeof capacitySchema>;
export type HostInfoSummary = z.infer<typeof hostInfoSchema>;
export type DrainSummary = z.infer<typeof drainSchema>;
export type PrunedSummary = z.infer<typeof prunedSchema>;
export type AccessEntrySummary = z.infer<typeof accessEntrySchema>;
export type EventSummary = z.infer<typeof eventSchema>;
export type ExecEvent = z.infer<typeof execEventSchema>;

export type CreateRequest = {
  image: string;
  labels: Record<string, string>;
  cpu: number;
  memoryMib: number;
  autoStopMinutes: number;
  autoDeleteMinutes: number | null;
  network: Network;
  start?: boolean;
  waitMs?: number;
};

export type ExecRequest = {
  argv: string[];
  cwd?: string;
  env?: Record<string, string>;
  timeoutMs: number;
  user?: string;
};

export type RunRequest = ExecRequest & {
  image?: string;
  cpu?: number;
  memoryMib?: number;
  labels?: Record<string, string>;
  network?: Network;
  waitMs?: number;
};

const MAX_EXEC_LINE = 1024 * 1024;

export function toInfo(summary: Summary): SandboxInfo {
  const {
    createdAtMs,
    startedAtMs,
    stoppedAtMs,
    networkChangedAtMs,
    lastActivityAtMs,
    activeOperations,
    openPreviews,
    ...rest
  } = summary;
  return {
    ...rest,
    ...(activeOperations === undefined ? {} : { activeOperations }),
    ...(openPreviews === undefined ? {} : { openPreviews }),
    createdAt: new Date(createdAtMs),
    ...(startedAtMs === undefined ? {} : { startedAt: new Date(startedAtMs) }),
    ...(stoppedAtMs === undefined ? {} : { stoppedAt: new Date(stoppedAtMs) }),
    ...(networkChangedAtMs === undefined ? {} : { networkChangedAt: new Date(networkChangedAtMs) }),
    lastActivityAt: new Date(lastActivityAtMs),
  };
}

function wholeNumber(name: string, value: number): string {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new KumobaError(`${name} must be a whole number of 0 or more, got ${String(value)}`, {
      code: "invalid_request",
    });
  }
  return String(value);
}

function sandboxPath(id: string, suffix = "", query?: URLSearchParams): string {
  const base = `/v1/sandboxes/${encodeURIComponent(id)}${suffix}`;
  return query ? `${base}?${query.toString()}` : base;
}

function fileQuery(path: string, user: string | undefined): URLSearchParams {
  const query = new URLSearchParams({ path });
  if (user) query.set("user", user);
  return query;
}

/** Thin, typed wrapper over every kumobad route. `Kumoba` and `Sandbox` build on it. */
export class Api {
  readonly http: Http;

  constructor(url: string, token: string, tls: TlsOptions = {}) {
    this.http = new Http(url, token, tls);
  }

  async images(signal?: AbortSignal): Promise<string[]> {
    return (await this.http.json(imagesSchema, { method: "GET", path: "/v1/images", signal }))
      .images;
  }

  async capacity(signal?: AbortSignal): Promise<CapacitySummary> {
    return this.http.json(capacitySchema, { method: "GET", path: "/v1/capacity", signal });
  }

  async info(signal?: AbortSignal): Promise<HostInfoSummary> {
    return this.http.json(hostInfoSchema, { method: "GET", path: "/v1/info", signal });
  }

  async drain(strict: boolean, signal?: AbortSignal): Promise<DrainSummary> {
    const path = strict ? "/v1/drain?strict=true" : "/v1/drain";
    return this.http.json(drainSchema, { method: "POST", path, signal });
  }

  async pruneStopped(
    olderThanMs: number,
    dryRun: boolean,
    signal?: AbortSignal,
    host?: string
  ): Promise<PrunedSummary> {
    const query = new URLSearchParams({ olderThanMs: String(olderThanMs) });
    if (dryRun) {
      query.set("dryRun", "true");
    }
    if (host !== undefined) {
      query.set("host", host);
    }
    return this.http.json(prunedSchema, {
      method: "POST",
      path: `/v1/sandboxes/prune-stopped?${query}`,
      signal,
    });
  }

  async undrain(signal?: AbortSignal): Promise<DrainSummary> {
    return this.http.json(drainSchema, { method: "DELETE", path: "/v1/drain", signal });
  }

  async create(request: CreateRequest, signal?: AbortSignal): Promise<Summary> {
    return this.http.json(summarySchema, {
      method: "POST",
      path: "/v1/sandboxes",
      json: request,
      signal,
    });
  }

  async get(id: string, signal?: AbortSignal): Promise<Summary> {
    return this.http.json(summarySchema, { method: "GET", path: sandboxPath(id), signal });
  }

  async list(
    labels: Record<string, string>,
    limit: number | undefined,
    signal?: AbortSignal,
    idle?: { idleForMs?: number | undefined }
  ): Promise<{ sandboxes: Summary[]; truncated: boolean }> {
    const query = new URLSearchParams();
    if (idle) {
      query.set("idle", "true");
      if (idle.idleForMs !== undefined) {
        query.set("idleForMs", wholeNumber("idleForMs", idle.idleForMs));
      }
    }
    if (limit !== undefined) {
      query.set("limit", wholeNumber("limit", limit));
    }
    for (const [key, value] of Object.entries(labels)) {
      if (key === "" || key.includes(":")) {
        throw new KumobaError(
          `label filter keys must be non-empty and contain no ":", got ${JSON.stringify(key)}`,
          { code: "invalid_request" }
        );
      }
      query.append("label", `${key}:${value}`);
    }
    return this.http.json(listSchema, {
      method: "GET",
      path: `/v1/sandboxes?${query.toString()}`,
      signal,
    });
  }

  async update(
    id: string,
    patch: {
      labels?: Record<string, string>;
      autoStopMinutes?: number;
      network?: Network;
      dropUnreachableSecrets?: boolean;
    },
    signal?: AbortSignal
  ): Promise<Updated> {
    return this.http.json(updatedSchema, {
      method: "PATCH",
      path: sandboxPath(id),
      json: patch,
      signal,
    });
  }

  async start(id: string, signal?: AbortSignal): Promise<Summary> {
    return this.http.json(summarySchema, {
      method: "POST",
      path: sandboxPath(id, "/start"),
      signal,
    });
  }

  async stop(
    id: string,
    {
      signal,
      ifIdleForMs,
    }: { signal?: AbortSignal | undefined; ifIdleForMs?: number | undefined } = {}
  ): Promise<Summary> {
    const query =
      ifIdleForMs === undefined
        ? undefined
        : new URLSearchParams({ ifIdleForMs: wholeNumber("ifIdleForMs", ifIdleForMs) });
    return this.http.json(summarySchema, {
      method: "POST",
      path: sandboxPath(id, "/stop", query),
      signal,
    });
  }

  async exportSandbox(id: string, signal?: AbortSignal): Promise<Readable> {
    const response = await this.http.open({
      method: "GET",
      path: sandboxPath(id, "/export"),
      signal,
    });
    return checkedDownload(response, signal);
  }

  async importSandbox(
    body: Body,
    host: string | undefined,
    signal?: AbortSignal
  ): Promise<Summary> {
    const query = host === undefined ? "" : `?host=${encodeURIComponent(host)}`;
    return this.http.json(summarySchema, {
      method: "POST",
      path: `/v1/sandboxes/import${query}`,
      body,
      signal,
    });
  }

  async delete(id: string, signal?: AbortSignal): Promise<void> {
    await this.http.json(anySchema, { method: "DELETE", path: sandboxPath(id), signal });
  }

  async accessLog(
    query: {
      sinceMs: number;
      untilMs: number;
      limit: number;
      cursor?: string;
    },
    signal?: AbortSignal
  ): Promise<{
    entries: AccessEntrySummary[];
    truncated: boolean;
    nextCursor?: string | null | undefined;
  }> {
    const params = new URLSearchParams({
      sinceMs: String(query.sinceMs),
      untilMs: String(query.untilMs),
      limit: String(query.limit),
    });
    if (query.cursor) params.set("cursor", query.cursor);
    return this.http.json(accessLogSchema, {
      method: "GET",
      path: `/v1/access-log?${params.toString()}`,
      signal,
    });
  }

  async events(
    query: { cursor?: string | undefined; limit?: number | undefined },
    signal?: AbortSignal
  ): Promise<{
    events: EventSummary[];
    truncated: boolean;
    nextCursor: string | null;
    reset?: boolean | undefined;
    gap?: boolean | undefined;
  }> {
    const params = new URLSearchParams();
    if (query.cursor) params.set("cursor", query.cursor);
    if (query.limit !== undefined) params.set("limit", String(query.limit));
    const search = params.toString();
    return this.http.json(eventsSchema, {
      method: "GET",
      path: search ? `/v1/events?${search}` : "/v1/events",
      signal,
    });
  }

  async preview(
    id: string,
    port: number,
    ttlSeconds: number,
    signal?: AbortSignal
  ): Promise<{ path: string; expiresAtMs: number }> {
    return this.http.json(previewSchema, {
      method: "POST",
      path: sandboxPath(id, "/preview"),
      json: { port, ttlSeconds },
      signal,
    });
  }

  async desktop(
    id: string,
    ttlSeconds: number,
    viewer?: "stream" | "vnc",
    signal?: AbortSignal,
    user?: string
  ): Promise<z.infer<typeof desktopSchema>> {
    return this.http.json(desktopSchema, {
      method: "POST",
      path: sandboxPath(id, "/desktop"),
      json: {
        ttlSeconds,
        ...(viewer === undefined ? {} : { viewer }),
        ...(user === undefined ? {} : { user }),
      },
      signal,
    });
  }

  async putSecrets(
    id: string,
    secrets: readonly Secret[],
    signal?: AbortSignal
  ): Promise<string[]> {
    const result = await this.http.json(mountedSchema, {
      method: "PUT",
      path: sandboxPath(id, "/secrets"),
      json: { secrets },
      signal,
    });
    return result.mountedEnvVars;
  }

  async deleteSecrets(names: readonly string[], signal?: AbortSignal): Promise<string[]> {
    const result = await this.http.json(deletedSchema, {
      method: "POST",
      path: "/v1/secrets/delete",
      json: { names },
      signal,
    });
    return result.deletedNames;
  }

  async exec(
    id: string,
    request: ExecRequest,
    onEvent: (event: ExecEvent) => void,
    signal?: AbortSignal
  ): Promise<void> {
    await this.execEvents(sandboxPath(id, "/exec"), request, onEvent, signal);
  }

  async run(
    request: RunRequest,
    onEvent: (event: ExecEvent) => void,
    signal?: AbortSignal
  ): Promise<void> {
    await this.execEvents("/v1/run", request, onEvent, signal);
  }

  private async execEvents(
    path: string,
    request: ExecRequest | RunRequest,
    onEvent: (event: ExecEvent) => void,
    signal?: AbortSignal
  ): Promise<void> {
    const response = await this.http.open({ method: "POST", path, json: request, signal });
    for await (const line of this.lines(response, signal, "POST")) onEvent(parseEvent(line));
  }

  private async *lines(
    response: IncomingMessage,
    signal: AbortSignal | undefined,
    method: string
  ): AsyncGenerator<string> {
    let pending = "";
    const decoder = new TextDecoder();
    try {
      for await (const chunk of response) {
        if (!(chunk instanceof Uint8Array)) continue;
        pending += decoder.decode(chunk, { stream: true });
        if (pending.length > MAX_EXEC_LINE) {
          throw new KumobaError("kumobad exec event exceeds limit", {
            status: 502,
            code: "protocol",
          });
        }
        let newline = pending.indexOf("\n");
        while (newline >= 0) {
          const line = pending.slice(0, newline);
          pending = pending.slice(newline + 1);
          if (line.length > 0) yield line;
          newline = pending.indexOf("\n");
        }
      }
    } catch (cause) {
      throw this.http.lostAfter(cause, signal, method);
    }
  }

  async upload(
    id: string,
    path: string,
    body: Body,
    user: string | undefined,
    signal?: AbortSignal
  ): Promise<void> {
    const response = await this.http.open({
      method: "PUT",
      path: sandboxPath(id, "/files", fileQuery(path, user)),
      body,
      signal,
    });
    await this.http.body(response, signal, "PUT");
  }

  async download(
    id: string,
    path: string,
    user: string | undefined,
    signal?: AbortSignal
  ): Promise<Readable> {
    const response = await this.http.open({
      method: "GET",
      path: sandboxPath(id, "/files", fileQuery(path, user)),
      signal,
    });
    return checkedDownload(response, signal);
  }

  async listFiles(id: string, path: string, user: string | undefined, signal?: AbortSignal) {
    const result = await this.http.json(entriesSchema, {
      method: "GET",
      path: sandboxPath(id, "/files/list", fileQuery(path, user)),
      signal,
    });
    return result.entries;
  }
}

function parseEvent(line: string): ExecEvent {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    throw new KumobaError("kumobad sent a malformed exec event", { status: 502, code: "protocol" });
  }
  const parsed = execEventSchema.safeParse(value);
  if (!parsed.success) {
    throw new KumobaError("kumobad sent an unexpected exec event", {
      status: 502,
      code: "protocol",
      cause: parsed.error,
    });
  }
  return parsed.data;
}
