export type NetworkMode = "open" | "allowlist" | "blocked";

/** The network policy as the daemon stores it. */
export type Network = { mode: NetworkMode; hosts: string[] };

/**
 * How a new sandbox may reach the network.
 * - `"open"` lets it reach any public host (private and link-local ranges are always blocked).
 * - `"blocked"` gives it no network at all.
 * - `{ allow: [...] }` permits only the listed hosts: names, `*.example.com` subdomains,
 *   IP addresses and CIDR ranges, on ports 80 and 443 or the one given as `:port`
 *   (`git.example.com:7999`, `10.20.0.0/16`, `[2001:db8::/32]:443`).
 */
export type NetworkOption = "open" | "blocked" | { allow: string[] };

export type SandboxState = "started" | "stopped" | "destroyed";

export type SandboxInfo = {
  id: string;
  image: string;
  labels: Record<string, string>;
  cpu: number;
  memoryMib: number;
  autoStopMinutes: number;
  autoDeleteMinutes: number | null;
  network: Network;
  state: SandboxState;
  createdAt: Date;
  /** When it last finished booting. Absent until its first start. */
  startedAt?: Date;
  /** When it last stopped, only while it is stopped. kumobad keeps it across restarts. */
  stoppedAt?: Date;
  /**
   * When its network policy last changed, the `at` of that change's `network_changed` event.
   * Absent until the first change, and from kumobad 0.12 and earlier.
   */
  networkChangedAt?: Date;
  lastActivityAt: Date;
  /**
   * Operations open in the sandbox now: commands, shells, file transfers and preview or
   * live view connections. While any is open kumobad does not auto-stop it. Absent from
   * kumobad 0.9 and earlier.
   */
  activeOperations?: number;
  /** How many of `activeOperations` are preview or live view connections. */
  openPreviews?: number;
};

/**
 * Cancellation and a time limit for one SDK call. Neither is set by default, so a call
 * waits as long as the daemon takes, which for `create()` includes a full boot.
 */
export type CallOptions = {
  /** Abort the call; it throws a `KumobaError` with code `aborted` and `cause` set to `signal.reason`. */
  signal?: AbortSignal | undefined;
  /**
   * Give up after this many milliseconds with a `KumobaError` with code `timeout` and
   * `retryable: true`. It bounds the whole call, every request it makes included, until
   * its promise settles.
   */
  timeoutMs?: number | undefined;
};

export type CreateOptions = CallOptions & {
  /** Image name as registered with kumobad (`KUMOBAD_IMAGES`). Defaults to `"default"`. */
  image?: string;
  /** Virtual CPUs. Defaults to 2. */
  cpu?: number;
  /** Guest memory in MiB. Defaults to 4096. */
  memoryMib?: number;
  /** Free-form labels; `list({ labels })` filters on them. */
  labels?: Record<string, string>;
  /** Minutes of inactivity before kumobad stops the VM. 0 disables auto-stop. Defaults to 15. */
  autoStopMinutes?: number;
  /** Minutes a stopped sandbox is kept before kumobad deletes it. `null` keeps it forever. */
  autoDeleteMinutes?: number | null;
  network?: NetworkOption;
  /** Guest user that `run` and `files` act as unless a call overrides it. Defaults to root. */
  user?: string;
  /** Boot the VM right away. Defaults to true. */
  start?: boolean;
  waitMs?: number;
};

export type MaxRunningSource =
  | { mode: "fixed" }
  | {
      mode: "auto";
      hostMemoryMib: number;
      memoryFrom: "host" | "cgroup";
      reservedMib: number;
      sandboxMib: number;
      hostCpus?: number | undefined;
      cpusFrom?: "host" | "cgroup" | undefined;
      sandboxCpus?: number | undefined;
    };

export type DiskUsage = {
  freeBytes: number;
  totalBytes: number;
  stoppedSandboxBytes: number;
  minFreeBytes: number;
};

export type Capacity = {
  running: number;
  maxRunning: number;
  maxRunningSource?: MaxRunningSource | undefined;
  macosRunning?: number | undefined;
  macosMaxRunning?: number | undefined;
  memoryMibInUse?: number | undefined;
  memoryMibBudget?: number | undefined;
  disk?: DiskUsage | undefined;
  draining?: boolean | undefined;
  drainStrict?: boolean | undefined;
};

export type DrainOptions = CallOptions & { strict?: boolean };

export type ImportOptions = CallOptions & { host?: string | undefined; user?: string | undefined };

export type SandboxShape = { cpu: number; memoryMib: number };

export type HostInfo = {
  hostId: string;
  hostname: string;
  version: string;
  guestProtocolVersion: number;
  diskMode?: "reflink" | "layer" | "copy" | undefined;
  /** `digest` is `sha256:<hex>` of the image's content, or `null` while it is being hashed. */
  images: {
    name: string;
    kind?: "linux" | "macos" | undefined;
    digest: string | null;
    baseReady?: boolean | undefined;
  }[];
  platform: {
    os: string;
    arch: string;
    hypervisor: string;
    hypervisorAvailable: boolean;
    cpus: number;
    memoryMib: number;
  };
  limits: {
    maxRunning: number;
    macosMaxRunning?: number | undefined;
    defaults: SandboxShape;
    max: SandboxShape;
  };
  labels: Record<string, string>;
  draining?: boolean | undefined;
  drainStrict?: boolean | undefined;
  disk?: DiskUsage | undefined;
};

export type PruneOptions = CallOptions & { olderThanMs: number; dryRun?: boolean; host?: string };

export type PrunedSandbox = {
  id: string;
  createdAt: Date;
  stoppedAt?: Date;
  bytes: number;
};

export type PrunedHost = { hostId: string; freedBytes: number };

export type PruneFailedHost = {
  hostId: string;
  message: string;
  status?: number;
  mayHavePruned?: boolean;
};

export type PruneResult = {
  dryRun: boolean;
  sandboxes: PrunedSandbox[];
  freedBytes: number;
  hosts?: PrunedHost[];
  failedHosts?: PruneFailedHost[];
};

export type StopOptions = CallOptions & {
  /**
   * Stop only if the sandbox has no open operation and no activity for this many
   * milliseconds when kumobad takes it, the test `list({ idle: true })` uses. Otherwise
   * the call throws a `KumobaError` with code `not_idle`, which is not retryable, and the
   * sandbox keeps running. kumobad 0.10 and earlier refuse it with `invalid_request`.
   */
  ifIdleForMs?: number;
};

export type ListOptions = CallOptions & {
  labels?: Record<string, string>;
  limit?: number;
  /**
   * Only started sandboxes with no open operation, the test auto-stop uses. kumobad 0.9 and
   * earlier refuse it with `invalid_request`.
   */
  idle?: boolean;
  /** With `idle`, only those with no activity for at least this many milliseconds. */
  idleForMs?: number;
};

export type UpdateOptions = CallOptions & {
  labels?: Record<string, string>;
  autoStopMinutes?: number;
  /**
   * New network policy. On a started sandbox it applies at once, whatever mode it started with:
   * new connections follow it and open connections it no longer allows are closed.
   */
  network?: NetworkOption;
  /**
   * With `network`, remove in the same call every secret the new policy no longer reaches,
   * so a client can narrow the network without first removing those secrets. The result lists
   * them in `droppedSecrets`. Without it such a change throws `invalid_request` and nothing
   * changes. kumobad 0.12 and earlier refuse it with `invalid_request`.
   */
  dropUnreachableSecrets?: boolean;
};

export type UpdateResult = SandboxInfo & {
  /** Only with `dropUnreachableSecrets`: the names of the secrets the update removed. */
  droppedSecrets?: string[];
};

export type RunOptions = {
  /** Working directory inside the guest. */
  cwd?: string;
  env?: Record<string, string>;
  /** Kill the command after this long. Defaults to 10 minutes. */
  timeoutMs?: number;
  /** Guest user to run as. Overrides the sandbox default. */
  user?: string;
  /** Called with decoded text as stdout arrives. */
  onStdout?: (text: string) => void;
  /** Called with decoded text as stderr arrives. */
  onStderr?: (text: string) => void;
  /** Abort the request; the daemon kills the guest process group and `run` throws a `KumobaError` with code `aborted`. */
  signal?: AbortSignal;
  /** Bytes of stdout and of stderr to keep in the result. Defaults to 1 MiB each. */
  maxOutputBytes?: number;
};

export type RunResult = {
  /** Process exit code, or `null` when it timed out or was killed by the daemon. */
  exitCode: number | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
  /** Signal number when the process died from a signal. */
  signal?: number;
  /** True when `exitCode === 0`. */
  ok: boolean;
  /** True when stdout or stderr exceeded `maxOutputBytes` and was cut. */
  truncated: boolean;
};

export type FileEntry = {
  name: string;
  kind: "file" | "directory" | "other";
  size: number;
};

export type FileOptions = CallOptions & {
  /** Guest user to act as. Overrides the sandbox default. */
  user?: string;
};

export type ReadOptions = FileOptions & {
  /** Refuse files larger than this. Defaults to 64 MiB. */
  maxBytes?: number;
};

export type Secret = {
  name: string;
  value: string;
  /** Hosts whose HTTPS requests receive the real value. */
  hosts: string[];
  /** Environment variables that carry the placeholder inside the guest. */
  envVars: string[];
};

export type ExposeOptions = CallOptions & {
  /** Seconds the link stays valid (1 to 3600). Defaults to 600. */
  ttlSeconds?: number;
};

export type Exposed = {
  /** Path on the daemon, `/v1/preview/<token>/` (`/v1/preview/<hostId>/<token>/` from a fleet). */
  path: string;
  /** Full URL for a browser: under `publicUrl` when set, otherwise kumobad's link, or `null` when it has none. */
  url: string | null;
  expiresAt: Date;
};

export type ScreenshotOptions = CallOptions & {
  format?: "png" | "jpeg";
  /** JPEG quality, 1 to 100. Defaults to 75. */
  quality?: number;
  /** Resize factor, for example 0.5. Defaults to 1. */
  scale?: number;
  /** Draw the mouse cursor. Defaults to false. */
  cursor?: boolean;
};

export type MouseButton = "left" | "middle" | "right";

export type AccessibilityNode = {
  role?: string | undefined;
  name?: string | undefined;
  states?: string[] | undefined;
  bounds?:
    | {
        x?: number | undefined;
        y?: number | undefined;
        width?: number | undefined;
        height?: number | undefined;
      }
    | undefined;
  children?: AccessibilityNode[] | undefined;
};

export type DisplayInfo = { width: number; height: number };

/**
 * What happened to a proxied connection. Newer daemons may report values this SDK does
 * not know yet; those come through as plain strings.
 */
export type AccessDecision =
  | "allowed"
  | "denied"
  | "failed"
  | "revoked"
  | "dropped"
  | (string & {});

/** One proxied connection attempt, as recorded by kumobad's egress broker. */
export type AccessEntry = {
  sandboxId: string;
  /** Labels the sandbox carried when the connection was made. */
  labels: Record<string, string>;
  host: string;
  port: number;
  /**
   * `denied` covers allowlist misses and attempts at private or metadata addresses.
   * `failed` means the destination was allowed but could not be reached: the DNS lookup
   * failed or timed out, or the connection or the upstream proxy failed.
   * `revoked` means it was allowed, then closed because the sandbox's network changed.
   * `dropped` is a marker, not a connection: `dropped` says how many records from this
   * sandbox were not kept because it exceeded 10000 per hour or the daemon fell behind.
   */
  decision: AccessDecision;
  /** Bytes sent to the guest. */
  bytesIn: number;
  /** Bytes sent by the guest. */
  bytesOut: number;
  startedAt: Date;
  completedAt: Date;
  /** Records not kept, only on `dropped` markers. */
  dropped?: number;
};

/**
 * Why a sandbox stopped. Newer daemons may report values this SDK does not know yet;
 * those come through as plain strings.
 */
export type StopReason = "api" | "auto_stop" | "guest_exit" | "crash" | "shutdown" | (string & {});

/**
 * Why kumobad deleted a sandbox by itself. Newer daemons may report values this SDK does
 * not know yet; those come through as plain strings.
 */
export type DeleteReason = "disk_pressure" | (string & {});

/**
 * What happened to a sandbox. Newer daemons may report values this SDK does not know
 * yet; those come through as plain strings.
 */
export type SandboxEventType =
  | "created"
  | "started"
  | "stopped"
  | "deleted"
  | "dropped"
  | "secrets_dropped"
  | "network_changed"
  | (string & {});

/** One change in a sandbox's life, as kumobad recorded it. */
export type SandboxEvent = {
  /**
   * `created`, `started` (finished booting), `stopped` or `deleted`, `network_changed` when
   * its network policy changed, or `secrets_dropped` when an update with
   * `dropUnreachableSecrets` removed secrets, named in `secrets`.
   * `dropped` is a marker, not a change: `dropped` says how many events for this sandbox
   * kumobad could not write.
   */
  type: SandboxEventType;
  sandboxId: string;
  /** Labels the sandbox carried at the time. */
  labels: Record<string, string>;
  /** When it happened. */
  at: Date;
  /**
   * On `stopped`: `api` (a stop or delete call), `auto_stop`, `guest_exit` (the guest
   * shut down cleanly), `crash` (the VM ended any other way, including while kumobad was
   * down) or `shutdown` (kumobad was stopping). On `deleted`: `disk_pressure` when kumobad
   * deleted an old stopped sandbox to make room for a create
   * (`KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS`); absent for a delete call, a prune or
   * `autoDeleteMinutes`.
   */
  reason?: StopReason | DeleteReason;
  /** Events not kept, only on `dropped` markers. */
  dropped?: number;
  /** Names of the secrets removed, only on `secrets_dropped`. */
  secrets?: string[];
  /** The network mode before the change, only on `network_changed`. */
  previousMode?: NetworkMode | (string & {});
  /** The network mode after the change, only on `network_changed`; it can equal `previousMode`. */
  mode?: NetworkMode | (string & {});
  /**
   * Only on `network_changed`: true when the change closed established connections the new
   * policy no longer allows, each with a `revoked` access log entry. Always false for a
   * stopped sandbox.
   */
  revoked?: boolean;
};

export type EventsOptions = CallOptions & {
  /** `nextCursor` from the previous page. Leave it out to start from the oldest kept event. */
  cursor?: string;
  /** Maximum events in this page, up to 10000. Defaults to 1000. */
  limit?: number;
};

export type EventsPage = {
  /**
   * Oldest first, in the order kumobad recorded them. That is not always `at` order: a
   * stop is stamped when the VM exited and can be recorded after a later event.
   */
  events: SandboxEvent[];
  /** More events are waiting past this page. */
  truncated: boolean;
  /**
   * Pass it back as `cursor` to read on; on a page with no events it is the cursor that
   * was passed in. `null` when the page is empty and there was no cursor to return, such
   * as before the first event.
   */
  nextCursor: string | null;
  /**
   * The cursor came from another event log, another host's or one whose state directory
   * was recreated, so this page starts from the oldest kept event instead.
   */
  reset: boolean;
  /**
   * Events after the cursor were deleted after 72 hours, so some were missed. Reported once:
   * `nextCursor` moves past them.
   */
  gap: boolean;
};

export type AccessLogOptions = CallOptions & {
  /** Start of the window. Defaults to two hours ago. */
  since?: Date;
  /** End of the window, exclusive. Defaults to now. */
  until?: Date;
  /** Maximum entries per page, up to 50000. Defaults to 10000. */
  limit?: number;
};
