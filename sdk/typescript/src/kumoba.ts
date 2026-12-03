import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { Api, type CreateRequest, toInfo } from "./api.js";
import { KumobaError } from "./errors.js";
import {
  CLEANUP_TIMEOUT_MS,
  deadline,
  failedHost,
  isSecure,
  parseEndpoint,
  shownUrl,
  type TlsOptions,
  withDeadline,
} from "./http.js";
import { toNetwork } from "./network.js";
import { collectRun, execRequest, Sandbox, type SandboxContext } from "./sandbox.js";
import type {
  AccessEntry,
  AccessLogOptions,
  CallOptions,
  Capacity,
  CreateOptions,
  DrainOptions,
  EventsOptions,
  EventsPage,
  HostInfo,
  ImportOptions,
  ListOptions,
  PruneOptions,
  PruneResult,
  RunOptions,
  RunResult,
} from "./types.js";

export type OneShotOptions = RunOptions &
  Pick<CreateOptions, "image" | "cpu" | "memoryMib" | "labels" | "network" | "waitMs">;

export type ListPage = { sandboxes: Sandbox[]; truncated: boolean };

export type KumobaOptions = {
  /**
   * `unix:///path/to/kumobad.sock`, `http://127.0.0.1:<port>`, or `https://<host>:<port>` for a
   * kumobad on another machine that serves TLS.
   * Defaults to `KUMOBA_URL`, then the socket of a zero-config kumobad in `~/.kumoba`.
   */
  url?: string;
  /**
   * Bearer token, the contents of the daemon's token file.
   * Defaults to `KUMOBA_TOKEN`, `KUMOBA_TOKEN_FILE`, then `~/.kumoba/token`.
   */
  token?: string;
  /**
   * PEM certificates of the CA that signed an `https://` daemon's certificate, trusted instead of
   * the public CAs. For an `https://` URL, defaults to the contents of the file `KUMOBA_CA_FILE` names.
   */
  ca?: string | Buffer;
  /**
   * PEM client certificate for a daemon that requires mutual TLS. For an `https://` URL, defaults
   * to the contents of the file `KUMOBA_CERT_FILE` names.
   */
  cert?: string | Buffer;
  /** PEM private key of `cert`. For an `https://` URL, defaults to the file `KUMOBA_KEY_FILE` names. */
  key?: string | Buffer;
  /**
   * Base URL browsers reach kumobad's preview listener at, used for `expose()` and `liveView()` links
   * instead of the link kumobad returns. Defaults to `KUMOBA_PUBLIC_URL` when `url` is not passed either.
   */
  publicUrl?: string;
  /** Guest user that commands and file operations act as. Per-sandbox `user` overrides it. Defaults to `KUMOBA_USER`. */
  defaultUser?: string;
  /** Environment to read the defaults from. Defaults to `process.env`. */
  env?: NodeJS.ProcessEnv;
};

export type GetOptions = CallOptions & {
  /** Guest user that commands and file operations act as. */
  user?: string;
};

type ResolvedOptions = {
  url: string;
  token: string;
  tls: TlsOptions;
  publicUrl?: string;
  defaultUser?: string;
};

const TLS_FILES = ["KUMOBA_CA_FILE", "KUMOBA_CERT_FILE", "KUMOBA_KEY_FILE"] as const;

function pemFile(
  given: string | Buffer | undefined,
  variable: (typeof TLS_FILES)[number],
  env: NodeJS.ProcessEnv
): string | Buffer | undefined {
  if (given !== undefined) return given;
  const file = env[variable];
  if (file === undefined) return undefined;
  try {
    return readFileSync(file);
  } catch (cause) {
    throw new KumobaError(`Cannot read ${variable} ${file}`, { code: "config_invalid", cause });
  }
}

const OLDER_DAEMON_RECHECK_MS = 10 * 60 * 1000;

function refusesStartOnCreate(error: unknown): boolean {
  return (
    error instanceof KumobaError &&
    error.status === 400 &&
    error.message.includes("unknown field `start`")
  );
}

function kumobaHome(env: NodeJS.ProcessEnv): string {
  return env.KUMOBA_HOME ?? join(homedir(), ".kumoba");
}

export function resolveOptions(options: KumobaOptions): ResolvedOptions {
  const env = options.env ?? process.env;
  const home = kumobaHome(env);
  const url = options.url ?? env.KUMOBA_URL ?? `unix://${join(home, "kumobad.sock")}`;
  const tokenFile = env.KUMOBA_TOKEN_FILE ?? join(home, "token");
  let token = options.token ?? env.KUMOBA_TOKEN;
  if (!token && existsSync(tokenFile)) token = readFileSync(tokenFile, "utf8").trim();
  if (!token)
    throw new KumobaError(
      `No kumobad token: pass { token }, set KUMOBA_TOKEN or KUMOBA_TOKEN_FILE, or start kumobad once so it writes ${tokenFile}`,
      { code: "config_invalid", reason: "no_token" }
    );
  const publicUrl =
    options.publicUrl ?? (options.url === undefined ? env.KUMOBA_PUBLIC_URL : undefined);
  const defaultUser = options.defaultUser ?? env.KUMOBA_USER;
  const secure = isSecure(parseEndpoint(url));
  if (!secure && options.url === undefined) {
    const variable = TLS_FILES.find((name) => env[name] !== undefined);
    if (variable) {
      throw new KumobaError(
        `${variable} is set, but it applies only to an https:// kumobad URL, and the URL is ${shownUrl(url)}: use https:// or unset ${variable}`,
        { code: "config_invalid" }
      );
    }
  }
  const files = secure ? env : {};
  const tls: TlsOptions = {
    ca: pemFile(options.ca, "KUMOBA_CA_FILE", files),
    cert: pemFile(options.cert, "KUMOBA_CERT_FILE", files),
    key: pemFile(options.key, "KUMOBA_KEY_FILE", files),
  };
  if ((tls.cert === undefined) !== (tls.key === undefined)) {
    throw new KumobaError(
      "A client certificate needs both cert and key (KUMOBA_CERT_FILE and KUMOBA_KEY_FILE)",
      { code: "config_invalid" }
    );
  }
  return {
    url,
    token,
    tls,
    ...(publicUrl ? { publicUrl } : {}),
    ...(defaultUser ? { defaultUser } : {}),
  };
}

/** Entry point. Talks to one kumobad daemon. */
export class Kumoba {
  private readonly api: Api;
  private readonly defaultUser: string | undefined;
  private readonly publicUrl: string | null;
  private twoCallCreateUntil = 0;

  /**
   * With no options, connects to the kumobad that `KUMOBA_URL` names or, failing that,
   * to a zero-config kumobad in `~/.kumoba`.
   */
  constructor(options: KumobaOptions = {}) {
    const resolved = resolveOptions(options);
    this.api = new Api(resolved.url, resolved.token, resolved.tls);
    this.defaultUser = resolved.defaultUser;
    this.publicUrl = resolved.publicUrl ?? null;
  }

  /** Same as `new Kumoba({ env })`: configure from `KUMOBA_*` variables with `~/.kumoba` defaults. */
  static fromEnv(env: NodeJS.ProcessEnv = process.env): Kumoba {
    return new Kumoba({ env });
  }

  private context(user: string | undefined): SandboxContext {
    return { api: this.api, defaultUser: user ?? this.defaultUser, publicUrl: this.publicUrl };
  }

  /**
   * Run one command in a fresh sandbox that kumobad deletes as soon as the command ends.
   * A string runs through `/bin/sh -c`; an array is the program and its arguments.
   */
  async run(command: string | readonly string[], options: OneShotOptions = {}): Promise<RunResult> {
    const request = {
      ...execRequest(command, options, options.user ?? this.defaultUser),
      ...(options.image !== undefined ? { image: options.image } : {}),
      ...(options.cpu !== undefined ? { cpu: options.cpu } : {}),
      ...(options.memoryMib !== undefined ? { memoryMib: options.memoryMib } : {}),
      ...(options.labels !== undefined ? { labels: options.labels } : {}),
      ...(options.network !== undefined ? { network: toNetwork(options.network) } : {}),
      ...(options.waitMs !== undefined ? { waitMs: options.waitMs } : {}),
    };
    return collectRun((onEvent) => this.api.run(request, onEvent, options.signal), options);
  }

  /** Names of the images kumobad can boot. */
  async images(options: CallOptions = {}): Promise<string[]> {
    return withDeadline(options, (signal) => this.api.images(signal));
  }

  async capacity(options: CallOptions = {}): Promise<Capacity> {
    const capacity = await withDeadline(options, (signal) => this.api.capacity(signal));
    this.twoCallCreateUntil = 0;
    return capacity;
  }

  /**
   * What this kumobad host is: its stable id, versions, images with content digests, platform,
   * limits and labels. An image's `digest` is `null` while kumobad is still hashing it.
   */
  async info(options: CallOptions = {}): Promise<HostInfo> {
    return withDeadline(options, (signal) => this.api.info(signal));
  }

  /**
   * Take this host out of service: creates and one-shot runs fail with code `draining` while
   * running sandboxes carry on. `strict: true` also refuses to start stopped sandboxes.
   */
  async drain(options: DrainOptions = {}): Promise<void> {
    await withDeadline(options, (signal) => this.api.drain(options.strict ?? false, signal));
  }

  async pruneStopped(options: PruneOptions): Promise<PruneResult> {
    const pruned = await withDeadline(options, (signal) =>
      this.api.pruneStopped(options.olderThanMs, options.dryRun ?? false, signal, options.host)
    );
    return {
      dryRun: pruned.dryRun,
      freedBytes: pruned.freedBytes,
      sandboxes: pruned.sandboxes.map(({ id, createdAtMs, stoppedAtMs, bytes }) => ({
        id,
        createdAt: new Date(createdAtMs),
        ...(stoppedAtMs == null ? {} : { stoppedAt: new Date(stoppedAtMs) }),
        bytes,
      })),
      ...(pruned.hosts === undefined ? {} : { hosts: pruned.hosts }),
      ...(pruned.failedHosts === undefined
        ? {}
        : { failedHosts: pruned.failedHosts.map(failedHost) }),
    };
  }

  /** Put a draining host back in service. */
  async undrain(options: CallOptions = {}): Promise<void> {
    await withDeadline(options, (signal) => this.api.undrain(signal));
  }

  /** Create a sandbox and, unless `start: false`, boot it. */
  async create(options: CreateOptions = {}): Promise<Sandbox> {
    return withDeadline(options, async (signal) => {
      const request: CreateRequest = {
        image: options.image ?? "default",
        labels: options.labels ?? {},
        cpu: options.cpu ?? 2,
        memoryMib: options.memoryMib ?? 4096,
        autoStopMinutes: options.autoStopMinutes ?? 15,
        autoDeleteMinutes:
          options.autoDeleteMinutes === undefined ? null : options.autoDeleteMinutes,
        network: toNetwork(options.network),
      };
      const waitMs = options.waitMs !== undefined ? { waitMs: options.waitMs } : {};
      const start = options.start ?? true;
      if (start && Date.now() >= this.twoCallCreateUntil) {
        try {
          const summary = await this.api.create({ ...request, start: true, ...waitMs }, signal);
          return new Sandbox(this.context(options.user), toInfo(summary));
        } catch (error) {
          if (!refusesStartOnCreate(error)) throw error;
          this.twoCallCreateUntil = Date.now() + OLDER_DAEMON_RECHECK_MS;
        }
      }
      const summary = await this.api.create({ ...request, ...waitMs }, signal);
      const sandbox = new Sandbox(this.context(options.user), toInfo(summary));
      if (start) {
        try {
          await sandbox.start({ signal });
        } catch (error) {
          await sandbox.delete({ timeoutMs: CLEANUP_TIMEOUT_MS }).catch(() => undefined);
          throw error;
        }
      }
      return sandbox;
    });
  }

  /**
   * Create a stopped sandbox from an archive `Sandbox.export()` wrote. It gets a new id, the
   * archive's labels and settings and its own full copy of the disk. `host` names the host under
   * a fleet. Throws `invalid_request` for an archive that is damaged or from another guest
   * protocol or architecture, `disk_full` and `exceeds_host_memory` like `create()`.
   */
  async import(
    archive: Uint8Array | AsyncIterable<Uint8Array>,
    options: ImportOptions = {}
  ): Promise<Sandbox> {
    const body = archive instanceof Uint8Array ? [archive] : archive;
    const summary = await withDeadline(options, (signal) =>
      this.api.importSandbox(body, options.host, signal)
    );
    return new Sandbox(this.context(options.user), toInfo(summary));
  }

  /** Reconnect to an existing sandbox by id. Throws a `KumobaError` with `notFound` when it is gone. */
  async get(id: string, options: GetOptions = {}): Promise<Sandbox> {
    const summary = await withDeadline(options, (signal) => this.api.get(id, signal));
    return new Sandbox(this.context(options.user), toInfo(summary));
  }

  /** Like `get`, but resolves to `undefined` instead of throwing when the sandbox does not exist. */
  async find(id: string, options: GetOptions = {}): Promise<Sandbox | undefined> {
    try {
      return await this.get(id, options);
    } catch (error) {
      if (error instanceof KumobaError && error.notFound) return undefined;
      throw error;
    }
  }

  /**
   * Sandboxes whose labels include every entry of `labels`, newest first. Without
   * `limit` it returns every match, or throws a `KumobaError` with code
   * `list_truncated` if the daemon still cut the list. With `limit` it returns at
   * most that many and does not say whether more matched; use `listPage` for that.
   */
  async list(options: ListOptions = {}): Promise<Sandbox[]> {
    if (options.limit !== undefined) return (await this.listPage(options)).sandboxes;
    const page = await this.listPage({ ...options, limit: Number.MAX_SAFE_INTEGER });
    if (page.truncated) {
      throw new KumobaError(
        `kumobad returned ${String(page.sandboxes.length)} sandboxes and said more matched; use listPage() to read a bounded page`,
        { code: "list_truncated" }
      );
    }
    return page.sandboxes;
  }

  /**
   * At most `limit` matching sandboxes, newest first (the daemon's default of 1000
   * when `limit` is left out), and whether more matched.
   */
  async listPage(options: ListOptions = {}): Promise<ListPage> {
    if (options.idleForMs !== undefined && !options.idle) {
      throw new KumobaError("idleForMs needs idle: true", { code: "invalid_request" });
    }
    const { sandboxes, truncated } = await withDeadline(options, (signal) =>
      this.api.list(
        options.labels ?? {},
        options.limit,
        signal,
        options.idle ? { idleForMs: options.idleForMs } : undefined
      )
    );
    return {
      sandboxes: sandboxes.map((summary) => new Sandbox(this.context(undefined), toInfo(summary))),
      truncated,
    };
  }

  /**
   * Every proxied connection attempt across all sandboxes in a time window, oldest
   * first. kumobad keeps 72 hours; pages past `limit` are fetched automatically.
   */
  async *accessLog(options: AccessLogOptions = {}): AsyncGenerator<AccessEntry, void, undefined> {
    const untilMs = (options.until ?? new Date()).getTime();
    const sinceMs = (options.since ?? new Date(untilMs - 2 * 3_600_000)).getTime();
    const limit = options.limit ?? 10_000;
    const { signal, clear } = deadline(options);
    try {
      let cursor: string | undefined;
      for (;;) {
        const page = await this.api.accessLog(
          { sinceMs, untilMs, limit, ...(cursor ? { cursor } : {}) },
          signal
        );
        for (const entry of page.entries) {
          const { startedAtMs, completedAtMs, dropped, ...rest } = entry;
          yield {
            ...rest,
            startedAt: new Date(startedAtMs),
            completedAt: new Date(completedAtMs),
            ...(dropped === undefined ? {} : { dropped }),
          };
        }
        if (!page.truncated || !page.nextCursor) return;
        cursor = page.nextCursor;
      }
    } finally {
      clear();
    }
  }

  /**
   * One page of sandbox lifecycle events across every sandbox, oldest first. kumobad keeps
   * 72 hours, deleted sandboxes included. Poll with the returned `nextCursor` to follow
   * new events; cursors stay valid across daemon restarts.
   */
  async events(options: EventsOptions = {}): Promise<EventsPage> {
    const page = await withDeadline(options, (signal) =>
      this.api.events({ cursor: options.cursor, limit: options.limit }, signal)
    );
    return {
      events: page.events.map(
        ({ atMs, reason, dropped, secrets, previousMode, mode, revoked, ...rest }) => ({
          ...rest,
          at: new Date(atMs),
          ...(reason === undefined ? {} : { reason }),
          ...(dropped === undefined ? {} : { dropped }),
          ...(secrets === undefined ? {} : { secrets }),
          ...(previousMode === undefined ? {} : { previousMode }),
          ...(mode === undefined ? {} : { mode }),
          ...(revoked === undefined ? {} : { revoked }),
        })
      ),
      truncated: page.truncated,
      nextCursor: page.nextCursor,
      reset: page.reset ?? false,
      gap: page.gap ?? false,
    };
  }

  /** Forget secrets by name across every sandbox. Returns the names that existed. */
  async deleteSecrets(names: readonly string[], options: CallOptions = {}): Promise<string[]> {
    return withDeadline(options, (signal) => this.api.deleteSecrets(names, signal));
  }
}
