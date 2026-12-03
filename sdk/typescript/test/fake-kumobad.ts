import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { createServer as createTlsServer } from "node:https";
import { tmpdir } from "node:os";
import path from "node:path";
import type { Duplex } from "node:stream";
import type { TLSSocket } from "node:tls";
import { encodeFrame, FrameParser } from "../src/terminal.js";

const catalogFixture = JSON.parse(
  readFileSync(new URL("./fixtures/commands.json", import.meta.url), "utf8")
) as { commands: unknown[] };

export type FakeSandbox = {
  id: string;
  image: string;
  labels: Record<string, string>;
  cpu: number;
  memoryMib: number;
  autoStopMinutes: number;
  autoDeleteMinutes: number | null;
  network: { mode: string; hosts: string[] };
  createdAtMs: number;
  lastActivityAtMs: number;
  activeOperations?: number;
  openPreviews?: number;
  state: "started" | "stopped" | "destroyed";
  files: Map<string, Buffer>;
  secrets: { name: string; envVars: string[]; hosts: string[] }[];
};

export type FakeExecCall = {
  sandboxId: string;
  argv: string[];
  cwd?: string;
  env?: Record<string, string>;
  timeoutMs: number;
  user?: string;
};

export type FakeExecReply =
  | { stdout?: string; stderr?: string; exitCode?: number; timedOut?: boolean; signal?: number }
  | { error: string; code?: string; reason?: string }
  | { stdout?: string; cut: "before" | "hang" | "drop" | "end" };

function errorEvent(reply: { error: string; code?: string; reason?: string }) {
  return {
    type: "error",
    message: reply.error,
    ...(reply.code === undefined ? {} : { error: reply.code }),
    ...(reply.reason === undefined ? {} : { reason: reply.reason }),
  };
}

export type FakeAccessEntry = {
  sandboxId: string;
  labels: Record<string, string>;
  host: string;
  port: number;
  decision: string;
  bytesIn: number;
  bytesOut: number;
  startedAtMs: number;
  completedAtMs: number;
  dropped?: number;
};

export type FakeEvent = {
  type: string;
  sandboxId: string;
  labels: Record<string, string>;
  atMs: number;
  reason?: string;
  dropped?: number;
  secrets?: string[];
  previousMode?: string;
  mode?: string;
  revoked?: boolean;
};

export type FakeKumobad = {
  url: string;
  httpUrl: string;
  httpsUrl: string;
  mtlsUrl: string;
  tlsRefusals: string[];
  previewUrl: string | null | undefined;
  token: string;
  sandboxes: Map<string, FakeSandbox>;
  accessEntries: FakeAccessEntry[];
  accessPageSize: number;
  events: FakeEvent[];
  eventQueries: string[];
  execs: FakeExecCall[];
  listFilters: string[][];
  listLimits: (string | null)[];
  listIdle: [string | null, string | null][];
  stopIdle: (string | null)[];
  listCap: number;
  downloadCut: { bytes: number; finish: "end" | "abort" | "hang" } | undefined;
  downloadsClosed: number;
  imagesCut: boolean;
  shellDrop: boolean;
  watchLinks: boolean;
  desktop: "linux" | "linux-vnc-only" | "macos";
  desktopRequests: unknown[];
  stall: (method: string, path: string) => boolean;
  stalled: string[];
  stalledClosed: number;
  maxRunning: number;
  maxRunningSource: unknown;
  capacityExtra: Record<string, unknown>;
  createRefusal: { status: number; body: unknown } | undefined;
  createDrop: boolean;
  createGarbled: boolean;
  uploadCut: boolean;
  pruneQueries: string[];
  pruneReply: unknown;
  pruneStatus: number;
  olderDaemon: boolean;
  draining: { strict: boolean } | undefined;
  createBodies: Record<string, unknown>[];
  imports: { body: Buffer; host: string | null }[];
  onExec: (call: FakeExecCall) => FakeExecReply;
  close(): Promise<void>;
};

async function body(request: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const chunk of request) {
    if (chunk instanceof Uint8Array) chunks.push(Buffer.from(chunk));
  }
  return Buffer.concat(chunks);
}

function send(response: ServerResponse, status: number, value: unknown): void {
  response.writeHead(status, { "content-type": "application/json" });
  response.end(JSON.stringify(value));
}

function cutStream(
  response: ServerResponse,
  reply: Extract<FakeExecReply, { cut: string }>,
  lead: unknown[]
): void {
  if (reply.cut === "before") return;
  response.writeHead(200, { "content-type": "application/x-ndjson" });
  const lines = [
    ...lead,
    ...(reply.stdout
      ? [{ type: "stdout", data: Buffer.from(reply.stdout).toString("base64") }]
      : []),
  ];
  response.write(lines.map((line) => `${JSON.stringify(line)}\n`).join(""), () => {
    if (reply.cut === "drop") response.destroy();
    else if (reply.cut === "end") response.end();
  });
}

function link(fake: FakeKumobad, path: string) {
  if (fake.previewUrl === undefined) return { path };
  return { url: fake.previewUrl === null ? null : `${fake.previewUrl}${path}`, path };
}

function refuseDraining(response: ServerResponse): void {
  send(response, 409, {
    error: "draining",
    message: "kumobad is draining and creates no sandboxes",
  });
}

function running(fake: FakeKumobad): number {
  return [...fake.sandboxes.values()].filter((each) => each.state === "started").length;
}

function capacityExhausted(response: ServerResponse): void {
  response.writeHead(429, { "content-type": "application/json", "retry-after": "5" });
  response.end(
    JSON.stringify({ error: "capacity", message: "running sandbox capacity exhausted" })
  );
}

function summary(sandbox: FakeSandbox) {
  const { files: _files, secrets: _secrets, ...rest } = sandbox;
  return rest;
}

export async function startFakeKumobad(): Promise<FakeKumobad> {
  const directory = mkdtempSync(path.join(tmpdir(), "fake-kumobad-"));
  const socketPath = path.join(directory, "kumobad.sock");
  let counter = 0;
  const fake: FakeKumobad = {
    url: `unix://${socketPath}`,
    httpUrl: "",
    httpsUrl: "",
    mtlsUrl: "",
    tlsRefusals: [],
    previewUrl: "http://127.0.0.1:7789",
    token: "fake-token-0123456789abcdef0123456789",
    sandboxes: new Map(),
    accessEntries: [],
    accessPageSize: 1000,
    events: [],
    eventQueries: [],
    execs: [],
    listFilters: [],
    listLimits: [],
    listIdle: [],
    stopIdle: [],
    listCap: Number.POSITIVE_INFINITY,
    downloadCut: undefined,
    downloadsClosed: 0,
    imagesCut: false,
    shellDrop: false,
    watchLinks: false,
    desktop: "linux",
    desktopRequests: [],
    stall: () => false,
    stalled: [],
    stalledClosed: 0,
    maxRunning: Number.POSITIVE_INFINITY,
    maxRunningSource: undefined,
    capacityExtra: {},
    createRefusal: undefined,
    createDrop: false,
    createGarbled: false,
    uploadCut: false,
    pruneQueries: [],
    pruneReply: { dryRun: false, sandboxes: [], freedBytes: 0 },
    pruneStatus: 200,
    olderDaemon: false,
    draining: undefined,
    createBodies: [],
    imports: [],
    onExec: () => ({ stdout: "", exitCode: 0 }),
    close: async () => {
      const closed = Promise.all(
        [server, ...tcps].map((each) => new Promise<void>((resolve) => each.close(() => resolve())))
      );
      server.closeAllConnections();
      for (const each of tcps) each.closeAllConnections();
      await closed;
      rmSync(directory, { recursive: true, force: true });
    },
  };

  const server: Server = createServer((request, response) => {
    (async () => {
      if (request.headers.authorization !== `Bearer ${fake.token}`) {
        send(response, 401, { error: "unauthorized" });
        return;
      }
      const url = new URL(request.url ?? "/", "http://fake");
      const parts = url.pathname.split("/").filter(Boolean);
      const method = request.method ?? "GET";
      if (fake.stall(method, url.pathname)) {
        fake.stalled.push(`${method} ${url.pathname}`);
        response.on("close", () => {
          fake.stalledClosed += 1;
        });
        return;
      }
      const sandbox = parts[2] ? fake.sandboxes.get(parts[2]) : undefined;
      if (method === "GET" && url.pathname === "/v1/access-log") {
        const sinceMs = Number(url.searchParams.get("sinceMs"));
        const untilMs = Number(url.searchParams.get("untilMs"));
        const limit = Math.min(Number(url.searchParams.get("limit")), fake.accessPageSize);
        const cursor = url.searchParams.get("cursor");
        const start = cursor === null ? 0 : Number(cursor) + 1;
        const matched = fake.accessEntries
          .map((entry, index) => ({ entry, index }))
          .slice(start)
          .filter(({ entry }) => entry.completedAtMs >= sinceMs && entry.completedAtMs < untilMs);
        const page = matched.slice(0, limit);
        const truncated = matched.length > limit;
        send(response, 200, {
          entries: page.map(({ entry }) => entry),
          truncated,
          nextCursor: truncated ? String(page.at(-1)?.index) : null,
        });
        return;
      }
      if (method === "GET" && url.pathname === "/v1/events") {
        fake.eventQueries.push(url.search);
        const cursor = url.searchParams.get("cursor");
        const limit = Number(url.searchParams.get("limit") ?? 1000);
        const start = cursor === null ? 0 : Number(cursor) + 1;
        const page = fake.events.slice(start, start + limit);
        const last = start + page.length - 1;
        send(response, 200, {
          events: page,
          truncated: start + limit < fake.events.length,
          nextCursor: last >= 0 ? String(last) : cursor,
          ...(cursor === "gone" ? { gap: true } : {}),
        });
        return;
      }
      if (method === "GET" && url.pathname === "/v1/commands") {
        send(response, 200, { version: "fake", ...catalogFixture });
        return;
      }
      if (method === "POST" && url.pathname === "/v1/run") {
        if (fake.draining) {
          refuseDraining(response);
          return;
        }
        const call = JSON.parse((await body(request)).toString()) as Omit<
          FakeExecCall,
          "sandboxId"
        >;
        const exec = { sandboxId: "run", ...call };
        fake.execs.push(exec);
        const reply = fake.onExec(exec);
        if ("cut" in reply) {
          cutStream(response, reply, [{ type: "sandbox", id: "run" }]);
          return;
        }
        response.writeHead(200, { "content-type": "application/x-ndjson" });
        const lines = [
          { type: "sandbox", id: "run" },
          ...("error" in reply
            ? [errorEvent(reply)]
            : [
                ...(reply.stdout
                  ? [{ type: "stdout", data: Buffer.from(reply.stdout).toString("base64") }]
                  : []),
                { type: "exit", exitCode: reply.exitCode ?? 0, timedOut: false },
              ]),
        ];
        response.end(lines.map((line) => `${JSON.stringify(line)}\n`).join(""));
        return;
      }
      if (method === "GET" && url.pathname === "/v1/images") {
        if (fake.imagesCut) {
          response.writeHead(200, { "content-type": "application/json", "content-length": "64" });
          response.write('{"images":["def', () => response.destroy());
          return;
        }
        send(response, 200, { images: ["default", "test"] });
        return;
      }
      if (method === "GET" && url.pathname === "/v1/info" && !fake.olderDaemon) {
        send(response, 200, {
          hostId: "3f9a0c2e7b1d4e65",
          hostname: "kumoba-1",
          version: "0.9.0",
          guestProtocolVersion: 3,
          diskMode: "layer",
          images: [
            { name: "default", digest: `sha256:${"a".repeat(64)}`, baseReady: true },
            { name: "test", digest: null },
          ],
          platform: {
            os: "linux",
            arch: "x86_64",
            hypervisor: "kvm",
            hypervisorAvailable: true,
            cpus: 16,
            memoryMib: 65536,
          },
          limits: {
            maxRunning: fake.maxRunning,
            defaults: { cpu: 2, memoryMib: 4096 },
            max: { cpu: 8, memoryMib: 16384 },
          },
          labels: { zone: "a" },
          draining: fake.draining !== undefined,
          drainStrict: fake.draining?.strict === true,
        });
        return;
      }
      if (method === "POST" && url.pathname === "/v1/sandboxes/prune-stopped") {
        fake.pruneQueries.push(url.search);
        send(response, fake.pruneStatus, fake.pruneReply);
        return;
      }
      if (url.pathname === "/v1/drain" && (method === "POST" || method === "DELETE")) {
        fake.draining =
          method === "POST" ? { strict: url.searchParams.get("strict") === "true" } : undefined;
        send(response, 200, {
          draining: method === "POST",
          ...(fake.draining ? { strict: fake.draining.strict } : {}),
        });
        return;
      }
      if (method === "GET" && url.pathname === "/v1/capacity" && !fake.olderDaemon) {
        send(response, 200, {
          running: running(fake),
          maxRunning: fake.maxRunning,
          maxRunningSource: fake.maxRunningSource,
          ...fake.capacityExtra,
          draining: fake.draining !== undefined,
          drainStrict: fake.draining?.strict === true,
        });
        return;
      }
      if (method === "POST" && url.pathname === "/v1/sandboxes/import") {
        const archive = await body(request);
        fake.imports.push({ body: archive, host: url.searchParams.get("host") });
        counter += 1;
        const imported: FakeSandbox = {
          id: `sbx-${counter}`,
          image: "default",
          labels: { from: archive.toString("utf8") },
          cpu: 2,
          memoryMib: 4096,
          autoStopMinutes: 0,
          autoDeleteMinutes: null,
          network: { mode: "open", hosts: [] },
          createdAtMs: Date.now() + counter,
          lastActivityAtMs: Date.now(),
          state: "stopped",
          files: new Map(),
          secrets: [],
        };
        fake.sandboxes.set(imported.id, imported);
        send(response, 200, summary(imported));
        return;
      }
      if (method === "GET" && sandbox && parts[3] === "export") {
        if (sandbox.state !== "stopped") {
          send(response, 409, {
            error: "conflict",
            message: "stop the sandbox before exporting it",
          });
          return;
        }
        const archive = Buffer.from(`archive of ${sandbox.id}`);
        response.writeHead(200, {
          "content-type": "application/vnd.kumoba.sandbox",
          "content-length": String(archive.length),
          "x-file-size": String(archive.length),
        });
        response.end(archive);
        return;
      }
      if (method === "POST" && url.pathname === "/v1/sandboxes") {
        const raw = JSON.parse((await body(request)).toString()) as Record<string, unknown>;
        fake.createBodies.push(raw);
        const input = raw as Partial<FakeSandbox>;
        const unknown = ["start", "waitMs"].find((field) => field in raw);
        if (fake.olderDaemon && unknown !== undefined) {
          send(response, 400, {
            error: "invalid_request",
            message: `unknown field \`${unknown}\`, expected one of \`image\`, \`labels\` at line 1 column 9`,
          });
          return;
        }
        if (fake.draining) {
          refuseDraining(response);
          return;
        }
        if (raw.start === true && running(fake) >= fake.maxRunning) {
          capacityExhausted(response);
          return;
        }
        if (fake.createRefusal) {
          send(response, fake.createRefusal.status, fake.createRefusal.body);
          return;
        }
        if (fake.createDrop) {
          response.socket?.destroy();
          return;
        }
        if (fake.createGarbled) {
          response.writeHead(200, { "content-type": "application/json" });
          response.end("not json");
          return;
        }
        counter += 1;
        const created: FakeSandbox = {
          id: `sbx-${counter}`,
          image: input.image ?? "default",
          labels: input.labels ?? {},
          cpu: input.cpu ?? 2,
          memoryMib: input.memoryMib ?? 4096,
          autoStopMinutes: input.autoStopMinutes ?? 0,
          autoDeleteMinutes: input.autoDeleteMinutes ?? null,
          network: input.network ?? { mode: "open", hosts: [] },
          createdAtMs: Date.now() + counter,
          lastActivityAtMs: Date.now(),
          state: raw.start === true ? "started" : "stopped",
          files: new Map(),
          secrets: [],
        };
        fake.sandboxes.set(created.id, created);
        send(response, 200, summary(created));
        return;
      }
      if (method === "GET" && url.pathname === "/v1/sandboxes") {
        const raw = url.searchParams.getAll("label");
        fake.listFilters.push(raw);
        const malformed = raw.find((filter) => filter.indexOf(":") < 1);
        if (malformed !== undefined) {
          send(response, 400, {
            error: "invalid_request",
            message: `label filter must be key:value, got ${JSON.stringify(malformed)}`,
          });
          return;
        }
        const filters = raw.map((filter) => {
          const split = filter.indexOf(":");
          return [filter.slice(0, split), filter.slice(split + 1)] as const;
        });
        fake.listLimits.push(url.searchParams.get("limit"));
        fake.listIdle.push([url.searchParams.get("idle"), url.searchParams.get("idleForMs")]);
        const idle = url.searchParams.get("idle") === "true";
        const idleForMs = Number(url.searchParams.get("idleForMs") ?? 0);
        const limit = Math.min(Number(url.searchParams.get("limit") ?? 1000), fake.listCap);
        const matched = [...fake.sandboxes.values()]
          .filter((candidate) => filters.every(([key, value]) => candidate.labels[key] === value))
          .filter(
            (candidate) =>
              !idle ||
              (candidate.state === "started" &&
                (candidate.activeOperations ?? 0) === 0 &&
                Date.now() - candidate.lastActivityAtMs >= idleForMs)
          )
          .sort(
            (left, right) =>
              right.createdAtMs - left.createdAtMs ||
              (left.id < right.id ? -1 : left.id > right.id ? 1 : 0)
          );
        send(response, 200, {
          sandboxes: matched.slice(0, limit).map(summary),
          truncated: matched.length > limit,
        });
        return;
      }
      if (method === "POST" && url.pathname === "/v1/secrets/delete") {
        const { names } = JSON.parse((await body(request)).toString()) as { names: string[] };
        const deleted = new Set<string>();
        for (const candidate of fake.sandboxes.values()) {
          for (const secret of candidate.secrets)
            if (names.includes(secret.name)) deleted.add(secret.name);
          candidate.secrets = candidate.secrets.filter((secret) => !names.includes(secret.name));
        }
        send(response, 200, { deletedNames: [...deleted] });
        return;
      }
      if (!sandbox) {
        send(response, 404, { error: "not_found", message: "sandbox not found" });
        return;
      }
      const action = parts[3];
      if (method === "GET" && action === undefined) {
        send(response, 200, summary(sandbox));
      } else if (method === "PATCH" && action === undefined) {
        const patch = JSON.parse((await body(request)).toString()) as Partial<FakeSandbox> & {
          dropUnreachableSecrets?: boolean;
        };
        if (patch.dropUnreachableSecrets && !patch.network) {
          send(response, 400, {
            error: "invalid_request",
            message: "dropUnreachableSecrets needs network",
          });
          return;
        }
        if (patch.labels) sandbox.labels = patch.labels;
        if (patch.autoStopMinutes !== undefined) sandbox.autoStopMinutes = patch.autoStopMinutes;
        if (patch.network) {
          const network = patch.network;
          const reaches = (host: string) =>
            network.mode === "open" ||
            (network.mode === "allowlist" && network.hosts.includes(host));
          const unreachable = sandbox.secrets.filter((secret) => !secret.hosts.some(reaches));
          if (unreachable.length > 0 && !patch.dropUnreachableSecrets) {
            send(response, 400, {
              error: "invalid_request",
              message: `the new network reaches none of the hosts of secret ${unreachable.map((secret) => secret.name).join(", ")}; remove it first, or add dropUnreachableSecrets to remove it in the same call`,
            });
            return;
          }
          sandbox.network = network;
          sandbox.secrets = sandbox.secrets.filter((secret) => !unreachable.includes(secret));
          if (patch.dropUnreachableSecrets) {
            send(response, 200, {
              ...summary(sandbox),
              droppedSecrets: unreachable.map((secret) => secret.name),
            });
            return;
          }
        }
        send(response, 200, summary(sandbox));
      } else if (method === "DELETE" && action === undefined) {
        fake.sandboxes.delete(sandbox.id);
        send(response, 200, { deleted: true });
      } else if (
        method === "POST" &&
        action === "start" &&
        sandbox.state !== "started" &&
        fake.draining?.strict
      ) {
        send(response, 409, {
          error: "draining",
          message: "kumobad is draining strictly and starts no stopped sandboxes",
        });
      } else if (
        method === "POST" &&
        action === "start" &&
        sandbox.state !== "started" &&
        running(fake) >= fake.maxRunning
      ) {
        capacityExhausted(response);
      } else if (method === "POST" && action === "stop" && url.searchParams.has("ifIdleForMs")) {
        const idleForMs = Number(url.searchParams.get("ifIdleForMs"));
        fake.stopIdle.push(url.searchParams.get("ifIdleForMs"));
        if (
          sandbox.state === "started" &&
          ((sandbox.activeOperations ?? 0) > 0 || Date.now() - sandbox.lastActivityAtMs < idleForMs)
        ) {
          send(response, 409, {
            error: "not_idle",
            message:
              "the sandbox has open operations or was active recently, so it was left running",
          });
        } else {
          sandbox.state = "stopped";
          send(response, 200, summary(sandbox));
        }
      } else if (method === "POST" && (action === "start" || action === "stop")) {
        sandbox.state = action === "start" ? "started" : "stopped";
        send(response, 200, summary(sandbox));
      } else if (method === "PUT" && action === "secrets") {
        const input = JSON.parse((await body(request)).toString()) as {
          secrets: { name: string; envVars: string[]; hosts: string[] }[];
        };
        sandbox.secrets = input.secrets;
        send(response, 200, { mountedEnvVars: input.secrets.flatMap((secret) => secret.envVars) });
      } else if (method === "POST" && action === "preview") {
        const { port } = JSON.parse((await body(request)).toString()) as { port: number };
        send(response, 200, {
          ...link(fake, `/v1/preview/token-${String(port)}/`),
          expiresAtMs: Date.now() + 60_000,
        });
      } else if (method === "POST" && action === "desktop") {
        const asked = JSON.parse((await body(request)).toString()) as {
          ttlSeconds: number;
          viewer?: string;
        };
        fake.desktopRequests.push(asked);
        const vnc =
          fake.desktop === "linux-vnc-only" || (fake.desktop === "linux" && asked.viewer === "vnc");
        if (vnc) {
          send(response, 200, {
            ...link(
              fake,
              "/v1/preview/token-6080/vnc.html?autoconnect=1&resize=remote&path=v1%2Fpreview%2Ftoken-6080%2F"
            ),
            expiresAtMs: Date.now() + asked.ttlSeconds * 1000,
            viewer: "vnc",
          });
          return;
        }
        send(response, 200, {
          ...link(fake, `/v1/preview/token-${fake.desktop === "macos" ? "host" : "6090"}/`),
          expiresAtMs: Date.now() + asked.ttlSeconds * 1000,
          viewer: "stream",
          ...(fake.watchLinks
            ? (({ url, path }) => ({ watchUrl: url, watchPath: path }))(
                link(fake, "/v1/preview/token-watch/")
              )
            : {}),
        });
      } else if (method === "POST" && action === "exec") {
        const call = JSON.parse((await body(request)).toString()) as Omit<
          FakeExecCall,
          "sandboxId"
        >;
        const exec = { sandboxId: sandbox.id, ...call };
        fake.execs.push(exec);
        const reply = fake.onExec(exec);
        if ("cut" in reply) {
          cutStream(response, reply, []);
          return;
        }
        response.writeHead(200, { "content-type": "application/x-ndjson" });
        if ("error" in reply) {
          response.end(`${JSON.stringify(errorEvent(reply))}\n`);
          return;
        }
        const lines = [
          ...(reply.stdout
            ? [{ type: "stdout", data: Buffer.from(reply.stdout).toString("base64") }]
            : []),
          ...(reply.stderr
            ? [{ type: "stderr", data: Buffer.from(reply.stderr).toString("base64") }]
            : []),
          {
            type: "exit",
            exitCode: reply.timedOut ? null : (reply.exitCode ?? 0),
            timedOut: reply.timedOut ?? false,
            ...(reply.signal !== undefined ? { signal: reply.signal } : {}),
          },
        ];
        response.end(lines.map((line) => `${JSON.stringify(line)}\n`).join(""));
      } else if (action === "files" && parts[4] === "list") {
        const directoryPath = url.searchParams.get("path") ?? "/";
        const prefix = `${directoryPath.replace(/\/$/, "")}/`;
        const names = new Map<string, { kind: string; size: number }>();
        for (const [filePath, content] of sandbox.files) {
          if (!filePath.startsWith(prefix)) continue;
          const [name, ...rest] = filePath.slice(prefix.length).split("/");
          if (name)
            names.set(
              name,
              rest.length > 0
                ? { kind: "directory", size: 0 }
                : { kind: "file", size: content.length }
            );
        }
        send(response, 200, {
          entries: [...names]
            .map(([name, entry]) => ({ name, ...entry }))
            .sort((a, b) => a.name.localeCompare(b.name)),
        });
      } else if (action === "files" && method === "PUT") {
        const filePath = url.searchParams.get("path") ?? "";
        sandbox.files.set(filePath, await body(request));
        if (fake.uploadCut) {
          response.writeHead(200, { "content-type": "application/json", "content-length": "50" });
          response.write("{", () => response.destroy());
          return;
        }
        send(response, 200, { written: sandbox.files.get(filePath)?.length });
      } else if (action === "files" && method === "GET") {
        const content = sandbox.files.get(url.searchParams.get("path") ?? "");
        if (!content) {
          send(response, 422, { error: "guest_error", message: "No such file or directory" });
          return;
        }
        const cut = fake.downloadCut;
        response.on("close", () => {
          fake.downloadsClosed += 1;
        });
        response.writeHead(200, {
          "content-type": "application/octet-stream",
          "x-file-size": String(content.length),
          ...(cut && cut.finish !== "end" ? { "content-length": String(content.length) } : {}),
        });
        response.write(content.subarray(0, cut?.bytes ?? content.length), () => {
          if (cut?.finish === "abort") response.destroy();
          else if (cut?.finish !== "hang") response.end();
        });
      } else {
        send(response, 404, { error: "not_found", message: "route not found" });
      }
    })().catch(() => response.destroy());
  });
  server.on("upgrade", (request, socket, head) => {
    if (
      request.headers.authorization !== `Bearer ${fake.token}` ||
      !/^\/v1\/sandboxes\/[^/]+\/shell$/.test(request.url ?? "")
    ) {
      socket.end("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
      return;
    }
    let skip = Number(request.headers["content-length"] ?? 0);
    const parser = new FrameParser();
    socket.write(
      "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: kumoba-shell.v1\r\n\r\n"
    );
    const handle = (chunk: Buffer) => {
      const rest = chunk.subarray(Math.min(skip, chunk.length));
      skip -= chunk.length - rest.length;
      for (const frame of parser.push(rest)) {
        if (frame.type === "data") {
          socket.write(
            encodeFrame({ type: "data", data: Buffer.from(frame.data.toString().toUpperCase()) })
          );
        } else if (frame.type === "eof") {
          if (fake.shellDrop) socket.destroy();
          else socket.end(encodeFrame({ type: "exit", code: 3 }));
        }
      }
    };
    if (head.length > 0) handle(head);
    socket.on("data", handle);
  });
  await new Promise<void>((resolve) => server.listen(socketPath, resolve));
  const forward = (each: Server): Server =>
    each
      .on("request", (request: IncomingMessage, response: ServerResponse) =>
        server.emit("request", request, response)
      )
      .on("upgrade", (request: IncomingMessage, socket: Duplex, head: Buffer) =>
        server.emit("upgrade", request, socket, head)
      );
  const pem = (name: string) => readFileSync(new URL(`./fixtures/tls/${name}`, import.meta.url));
  const identity = { cert: pem("server.pem"), key: pem("server-key.pem") };
  const tcps = [
    forward(createServer()),
    forward(createTlsServer(identity)),
    forward(
      createTlsServer({
        ...identity,
        ca: pem("ca.pem"),
        requestCert: true,
        rejectUnauthorized: false,
      })
    ).on("secureConnection", (socket: TLSSocket) => {
      if (socket.authorized) return;
      const presented = Object.keys(socket.getPeerCertificate()).length > 0;
      fake.tlsRefusals.push(
        presented
          ? `untrusted client certificate: ${String(socket.authorizationError)}`
          : "no client certificate"
      );
      socket.destroy();
    }),
  ];
  const urls: string[] = [];
  for (const [index, each] of tcps.entries()) {
    await new Promise<void>((resolve) => each.listen(0, "127.0.0.1", resolve));
    const address = each.address();
    if (address === null || typeof address === "string") throw new Error("no tcp address");
    urls.push(`${index === 0 ? "http" : "https"}://127.0.0.1:${String(address.port)}`);
  }
  [fake.httpUrl, fake.httpsUrl, fake.mtlsUrl] = urls as [string, string, string];
  return fake;
}
