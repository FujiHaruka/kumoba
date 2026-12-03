import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer as createHttpsServer } from "node:https";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { parseEndpoint } from "../src/http.js";
import { Kumoba, KumobaError, type Sandbox } from "../src/index.js";
import { toArgv } from "../src/shell.js";
import { type FakeKumobad, startFakeKumobad } from "./fake-kumobad.js";

let fake: FakeKumobad;
let kumoba: Kumoba;

beforeEach(async () => {
  fake = await startFakeKumobad();
  kumoba = new Kumoba({ url: fake.url, token: fake.token });
});

afterEach(async () => {
  await fake.close();
});

describe("Kumoba", () => {
  it("creates a started sandbox with sensible defaults", async () => {
    const sandbox = await kumoba.create();
    expect(sandbox.state).toBe("started");
    expect(sandbox.info).toMatchObject({
      image: "default",
      cpu: 2,
      memoryMib: 4096,
      autoStopMinutes: 15,
      autoDeleteMinutes: null,
      network: { mode: "open", hosts: [] },
    });
    expect(sandbox.info.createdAt).toBeInstanceOf(Date);
  });

  it("maps the network shorthand and honours start: false", async () => {
    const blocked = await kumoba.create({ network: "blocked", start: false });
    expect(blocked.state).toBe("stopped");
    expect(blocked.info.network).toEqual({ mode: "blocked", hosts: [] });
    const allow = await kumoba.create({ network: { allow: ["api.github.com"] } });
    expect(allow.info.network).toEqual({ mode: "allowlist", hosts: ["api.github.com"] });
  });

  it("lists by label, gets by id and reports missing sandboxes", async () => {
    await kumoba.create({ labels: { team: "a" } });
    const b = await kumoba.create({ labels: { team: "b" } });
    expect((await kumoba.list({ labels: { team: "b" } })).map((s) => s.id)).toEqual([b.id]);
    expect((await kumoba.get(b.id)).labels).toEqual({ team: "b" });
    expect(await kumoba.find("nope")).toBeUndefined();
    await expect(kumoba.get("nope")).rejects.toMatchObject({ notFound: true, status: 404 });
  });

  it("lists the newest sandboxes first and keeps them when the limit cuts the list", async () => {
    const [first, second, third] = [
      await kumoba.create({ labels: { batch: "order" } }),
      await kumoba.create({ labels: { batch: "order" } }),
      await kumoba.create({ labels: { batch: "order" } }),
    ];
    const list = (limit: number) =>
      kumoba.list({ labels: { batch: "order" }, limit }).then((all) => all.map((s) => s.id));
    expect(await list(10)).toEqual([third.id, second.id, first.id]);
    expect(await list(2)).toEqual([third.id, second.id]);
  });

  it("lists every matching sandbox when no limit is given", async () => {
    for (let index = 0; index < 101; index += 1)
      await kumoba.create({ labels: { job: "cleanup" } });
    await kumoba.create({ labels: { job: "other" } });
    expect(await kumoba.list({ labels: { job: "cleanup" } })).toHaveLength(101);
    expect(await kumoba.list({ labels: { job: "cleanup" }, limit: 100 })).toHaveLength(100);
  });

  it("reports whether a bounded page left sandboxes out", async () => {
    for (let index = 0; index < 3; index += 1) await kumoba.create({ labels: { job: "page" } });
    const page = (limit?: number) =>
      kumoba
        .listPage({ labels: { job: "page" }, ...(limit === undefined ? {} : { limit }) })
        .then(({ sandboxes, truncated }) => ({ count: sandboxes.length, truncated }));
    expect(await page(2)).toEqual({ count: 2, truncated: true });
    expect(await page(3)).toEqual({ count: 3, truncated: false });
    expect(await page(0)).toEqual({ count: 0, truncated: true });
    expect(await page()).toEqual({ count: 3, truncated: false });
    expect(fake.listLimits.at(-1)).toBeNull();
  });

  it("throws instead of returning part of the list when the daemon still cuts it", async () => {
    for (let index = 0; index < 3; index += 1) await kumoba.create({ labels: { job: "cap" } });
    fake.listCap = 2;
    await expect(kumoba.list({ labels: { job: "cap" } })).rejects.toMatchObject({
      code: "list_truncated",
      retryable: false,
    });
    expect(await kumoba.list({ labels: { job: "cap" }, limit: 2 })).toHaveLength(2);
    expect(await kumoba.listPage({ labels: { job: "cap" } })).toMatchObject({ truncated: true });
  });

  it.each([-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 60])(
    "refuses a limit of %s before asking the daemon",
    async (limit) => {
      await expect(kumoba.listPage({ limit })).rejects.toMatchObject({ code: "invalid_request" });
      await expect(kumoba.list({ limit })).rejects.toMatchObject({ code: "invalid_request" });
      expect(fake.listLimits).toEqual([]);
    }
  );

  it("lists by a label whose value has a colon and refuses keys the filter cannot express", async () => {
    const url = await kumoba.create({ labels: { url: "http://x:1" } });
    await kumoba.create({ labels: { url: "http://y:1" } });
    expect((await kumoba.list({ labels: { url: "http://x:1" } })).map((s) => s.id)).toEqual([
      url.id,
    ]);
    fake.listFilters = [];
    for (const key of ["", "a:b"]) {
      await expect(kumoba.list({ labels: { team: "a", [key]: "c" } })).rejects.toMatchObject({
        code: "invalid_request",
      });
    }
    expect(fake.listFilters).toEqual([]);
  });

  it("rejects a wrong token with a KumobaError", async () => {
    const wrong = new Kumoba({ url: fake.url, token: "bad" });
    await expect(wrong.images()).rejects.toBeInstanceOf(KumobaError);
    await expect(wrong.images()).rejects.toMatchObject({ status: 401, code: "unauthorized" });
  });

  it("reads configuration from the environment", () => {
    const client = Kumoba.fromEnv({ KUMOBA_URL: fake.url, KUMOBA_TOKEN: fake.token });
    expect(client).toBeInstanceOf(Kumoba);
    expect(() => Kumoba.fromEnv({ KUMOBA_HOME: "/nonexistent-kumoba-home" })).toThrow(
      /No kumobad token/
    );
  });

  it("finds a zero-config kumobad through its home directory", async () => {
    const home = mkdtempSync(join(tmpdir(), "kumoba-home-"));
    try {
      writeFileSync(join(home, "token"), `${fake.token}\n`);
      const client = new Kumoba({ url: fake.url, env: { KUMOBA_HOME: home } });
      expect(await client.images()).toEqual(await kumoba.images());
      expect(() => new Kumoba({ env: { KUMOBA_HOME: home } })).not.toThrow();
      const explicit = new Kumoba({
        url: "unix:///elsewhere/kumobad.sock",
        token: fake.token,
        env: { KUMOBA_PUBLIC_URL: "http://other.example" },
      });
      expect(explicit).toBeInstanceOf(Kumoba);
    } finally {
      rmSync(home, { recursive: true, force: true });
    }
  });

  it("deletes the sandbox when `await using` goes out of scope", async () => {
    let id = "";
    {
      await using sandbox = await kumoba.create();
      id = sandbox.id;
      expect(fake.sandboxes.has(id)).toBe(true);
    }
    expect(fake.sandboxes.has(id)).toBe(false);
  });
});

describe("host info", () => {
  it("reads the host's identity, images, limits and labels", async () => {
    fake.maxRunning = 3;
    const info = await kumoba.info();
    expect(info).toMatchObject({
      hostId: "3f9a0c2e7b1d4e65",
      guestProtocolVersion: 3,
      limits: { maxRunning: 3, max: { cpu: 8, memoryMib: 16384 } },
      labels: { zone: "a" },
    });
    expect(info.images.find((image) => image.digest === null)?.name).toBe("test");
    expect(info.diskMode).toBe("layer");
    expect(info.images.map((image) => image.baseReady)).toEqual([true, undefined]);
    expect(info.limits.macosMaxRunning).toBeUndefined();
  });

  it("exports a stopped sandbox and imports the archive", async () => {
    const sandbox = await kumoba.create({ start: false });
    const chunks: Buffer[] = [];
    for await (const chunk of await sandbox.export()) chunks.push(chunk as Buffer);
    const archive = Buffer.concat(chunks);
    expect(archive.toString()).toBe(`archive of ${sandbox.id}`);
    const imported = await kumoba.import(archive, { host: "rack-2" });
    expect(imported.id).not.toBe(sandbox.id);
    expect(imported.info.state).toBe("stopped");
    expect(fake.imports).toEqual([{ body: archive, host: "rack-2" }]);
    const streamed = await kumoba.import(
      (async function* () {
        yield Buffer.from("part one, ");
        yield Buffer.from("part two");
      })()
    );
    expect(streamed.info.labels).toEqual({ from: "part one, part two" });
    expect(fake.imports[1]?.host).toBeNull();
  });

  it("refuses to export a running sandbox", async () => {
    const sandbox = await kumoba.create();
    await expect(sandbox.export()).rejects.toMatchObject({ status: 409 });
  });

  it("throws not_found against a kumobad without the route", async () => {
    fake.olderDaemon = true;
    await expect(kumoba.info()).rejects.toMatchObject({ status: 404, code: "not_found" });
  });
});

describe("drain", () => {
  it("refuses new sandboxes with code draining until undrained", async () => {
    fake.maxRunning = 3;
    const stopped = await kumoba.create({ start: false });
    await kumoba.drain();
    expect(await kumoba.capacity()).toMatchObject({ draining: true });
    expect((await kumoba.info()).draining).toBe(true);
    for (const attempt of [() => kumoba.create(), () => kumoba.run("true")]) {
      const refused = await attempt().catch((error: unknown) => error);
      expect(refused).toBeInstanceOf(KumobaError);
      expect(refused).toMatchObject({ status: 409, code: "draining", retryable: false });
    }
    expect(fake.sandboxes.size).toBe(1);
    await stopped.start();
    await stopped.stop();
    await kumoba.drain({ strict: true });
    expect(await kumoba.capacity()).toMatchObject({ draining: true, drainStrict: true });
    expect(await kumoba.info()).toMatchObject({ draining: true, drainStrict: true });
    await expect(stopped.start()).rejects.toMatchObject({ code: "draining" });
    await kumoba.undrain();
    expect(await kumoba.capacity()).toMatchObject({ draining: false, drainStrict: false });
    await kumoba.create();
    expect(fake.sandboxes.size).toBe(2);
  });
});

describe("running capacity", () => {
  it("refuses a create at the running limit without creating a sandbox", async () => {
    fake.maxRunning = 1;
    await kumoba.create();
    const refused = await kumoba.create().catch((error: unknown) => error);
    expect(refused).toBeInstanceOf(KumobaError);
    expect(refused).toMatchObject({ status: 429, code: "capacity", retryable: true });
    expect(fake.sandboxes.size).toBe(1);
    expect(fake.createBodies).toHaveLength(2);
    expect(fake.createBodies.every((each) => each.start === true)).toBe(true);
  });

  it("reads the slots in use and the limit", async () => {
    fake.maxRunning = 3;
    await kumoba.create();
    await kumoba.create({ start: false });
    expect(await kumoba.capacity()).toEqual({
      running: 1,
      maxRunning: 3,
      draining: false,
      drainStrict: false,
    });
  });

  it("says how an automatic limit was derived", async () => {
    const source = {
      mode: "auto",
      hostMemoryMib: 65536,
      memoryFrom: "host",
      reservedMib: 2048,
      sandboxMib: 8192,
      hostCpus: 4,
      cpusFrom: "cgroup",
      sandboxCpus: 2,
    } as const;
    fake.maxRunning = 2;
    fake.maxRunningSource = source;
    expect(await kumoba.capacity()).toEqual({
      running: 0,
      maxRunning: 2,
      maxRunningSource: source,
      draining: false,
      drainStrict: false,
    });
    fake.maxRunningSource = { mode: "fixed" };
    expect((await kumoba.capacity()).maxRunningSource).toEqual({ mode: "fixed" });
  });

  it("keeps an automatic limit from a kumobad that does not count CPUs", async () => {
    const source = {
      mode: "auto",
      hostMemoryMib: 65536,
      memoryFrom: "cgroup",
      reservedMib: 2048,
      sandboxMib: 8192,
    } as const;
    fake.maxRunning = 7;
    fake.maxRunningSource = source;
    expect((await kumoba.capacity()).maxRunningSource).toEqual(source);
  });

  it("reads the memory in use and the memory budget", async () => {
    fake.maxRunning = 8;
    fake.capacityExtra = { memoryMibInUse: 14336, memoryMibBudget: 14336 };
    expect(await kumoba.capacity()).toMatchObject({
      running: 0,
      maxRunning: 8,
      memoryMibInUse: 14336,
      memoryMibBudget: 14336,
    });
    fake.capacityExtra = { memoryMibInUse: 512 };
    const counted = await kumoba.capacity();
    expect(counted.memoryMibInUse).toBe(512);
    expect(counted).not.toHaveProperty("memoryMibBudget");
  });

  it("does not retry a sandbox larger than the host's memory budget", async () => {
    fake.createRefusal = {
      status: 422,
      body: { error: "exceeds_host_memory", message: "more than this host's budget of 14336 MiB" },
    };
    const refused = await kumoba.create({ memoryMib: 16384 }).catch((error: unknown) => error);
    expect(refused).toMatchObject({ status: 422, code: "exceeds_host_memory", retryable: false });
    expect(fake.sandboxes.size).toBe(0);
  });

  it("reads the free disk and what stopped sandboxes hold", async () => {
    const disk = {
      freeBytes: 5_000_000_000,
      totalBytes: 100_000_000_000,
      stoppedSandboxBytes: 20_000_000_000,
      minFreeBytes: 2_147_483_648,
    };
    fake.maxRunning = 4;
    fake.capacityExtra = { disk };
    expect((await kumoba.capacity()).disk).toEqual(disk);
  });

  it("refuses a create short of disk without retrying it", async () => {
    fake.createRefusal = {
      status: 507,
      body: { error: "disk_full", message: "not enough free disk" },
    };
    const refused = await kumoba.create().catch((error: unknown) => error);
    expect(refused).toMatchObject({ status: 507, code: "disk_full", retryable: false });
    expect((refused as KumobaError).diskFullHosts).toBeUndefined();
    expect(fake.sandboxes.size).toBe(0);
  });

  it("passes an error from the upload's own source through unchanged", async () => {
    const sandbox = await kumoba.create();
    for (let round = 0; round < 3; round += 1) {
      const missing = await sandbox.files
        .upload("/nonexistent/kumoba-upload", "/x")
        .catch((error: unknown) => error);
      expect(missing).not.toBeInstanceOf(KumobaError);
      expect((missing as NodeJS.ErrnoException).code).toBe("ENOENT");
    }
    const own = new Error("my source broke");
    const broken = (async function* () {
      yield* [];
      throw own;
    })();
    expect(await sandbox.files.write("/x", broken).catch((error: unknown) => error)).toBe(own);
    const later = new Error("my source broke later");
    const midway = (async function* () {
      yield Buffer.from("a");
      await new Promise((resolve) => setTimeout(resolve, 50));
      throw later;
    })();
    expect(await sandbox.files.write("/x", midway).catch((error: unknown) => error)).toBe(later);
  });

  it("flags a write whose reply breaks off, since the write is not a read", async () => {
    const sandbox = await kumoba.create();
    fake.uploadCut = true;
    expect(await sandbox.files.write("/x", "hi").catch((error: unknown) => error)).toMatchObject({
      code: "unreachable",
      reason: "outcome_unknown",
      retryable: false,
    });
  });

  it("flags a create answered with something other than JSON", async () => {
    fake.createGarbled = true;
    const garbled = await kumoba.create().catch((error: unknown) => error);
    expect(garbled).toMatchObject({ code: "protocol", reason: "outcome_unknown" });
  });

  it("does not flag a create that never connected", async () => {
    const refused = await new Kumoba({ url: "http://127.0.0.1:1", token: "t" })
      .create()
      .catch((error: unknown) => error);
    expect(refused).toMatchObject({ code: "unreachable", retryable: true });
    expect((refused as KumobaError).reason).toBeUndefined();
    expect((refused as KumobaError).message).toMatch(/^Cannot reach kumobad/);
  });

  it("does not flag a create that TLS refused for its client certificate", async () => {
    const pem = (name: string) =>
      readFileSync(fileURLToPath(new URL(`./fixtures/tls/${name}`, import.meta.url)));
    const server = createHttpsServer(
      {
        cert: pem("server.pem"),
        key: pem("server-key.pem"),
        ca: pem("ca.pem"),
        requestCert: true,
        rejectUnauthorized: true,
        minVersion: "TLSv1.3",
      },
      (_request, response) => response.end("{}")
    );
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    try {
      const port = (server.address() as AddressInfo).port;
      const refused = await new Kumoba({
        url: `https://127.0.0.1:${String(port)}`,
        token: "t",
        ca: pem("ca.pem"),
      })
        .create()
        .catch((error: unknown) => error);
      expect(refused).toMatchObject({ code: "unreachable", retryable: true });
      expect((refused as KumobaError).reason).toBeUndefined();
    } finally {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
  });

  it("never marks a create the connection dropped after sending as retryable", async () => {
    fake.createDrop = true;
    const lost = await kumoba.create().catch((error: unknown) => error);
    expect(lost).toMatchObject({
      code: "unreachable",
      reason: "outcome_unknown",
      retryable: false,
    });
    fake.createDrop = false;
    fake.imagesCut = true;
    expect(await kumoba.images().catch((error: unknown) => error)).toMatchObject({
      code: "unreachable",
      retryable: true,
    });
  });

  it("never marks a fleet call that may have taken effect as retryable", async () => {
    for (const body of [
      { error: "host_unavailable", message: "lost", mayExist: true },
      { error: "host_unavailable", reason: "may_exist", message: "lost", mayExist: true },
      { error: "host_unavailable", reason: "outcome_unknown", message: "lost" },
    ]) {
      fake.createRefusal = { status: 503, body };
      const refused = await kumoba.create().catch((error: unknown) => error);
      expect(refused).toMatchObject({ status: 503, code: "host_unavailable", retryable: false });
      expect((refused as KumobaError).reason).toBe(body.reason ?? "may_exist");
    }
    fake.createRefusal = { status: 503, body: { error: "host_unavailable", message: "down" } };
    expect(await kumoba.create().catch((error: unknown) => error)).toMatchObject({
      retryable: true,
    });
  });

  it("says when a fleet prune that failed may still have deleted sandboxes", async () => {
    fake.pruneStatus = 503;
    fake.pruneReply = {
      error: "host_unavailable",
      message: "host h2 is unavailable; some of its stopped sandboxes may already be deleted",
      mayHavePruned: true,
    };
    const one = await kumoba
      .pruneStopped({ olderThanMs: 0, host: "h2" })
      .catch((error: unknown) => error);
    expect(one).toMatchObject({ status: 503, code: "host_unavailable", mayHavePruned: true });
    fake.pruneReply = {
      error: "host_unavailable",
      message: "no host in this fleet confirmed a prune, but some may have pruned",
      dryRun: false,
      sandboxes: [],
      freedBytes: 0,
      hosts: [],
      failedHosts: [{ hostId: "h2", message: "lost", mayHavePruned: true }],
    };
    const every = await kumoba.pruneStopped({ olderThanMs: 0 }).catch((error: unknown) => error);
    expect((every as KumobaError).failedHosts).toEqual([
      { hostId: "h2", message: "lost", mayHavePruned: true },
    ]);
    expect((every as KumobaError).mayHavePruned).toBeUndefined();
  });

  it("names the fleet hosts short of disk so the caller can prune one", async () => {
    fake.createRefusal = {
      status: 507,
      body: { error: "disk_full", message: "short of disk: h1", diskFullHosts: ["h1"] },
    };
    const refused = await kumoba.create().catch((error: unknown) => error);
    expect(refused).toMatchObject({ code: "disk_full", diskFullHosts: ["h1"] });
    const [host] = (refused as KumobaError).diskFullHosts ?? [];
    await kumoba.pruneStopped({ olderThanMs: 0, ...(host === undefined ? {} : { host }) });
    expect(fake.pruneQueries).toEqual(["?olderThanMs=0&host=h1"]);
  });

  it("prunes stopped sandboxes, asking for a dry run only when told to", async () => {
    fake.pruneReply = {
      dryRun: true,
      sandboxes: [
        { id: "a", createdAtMs: 1_000, stoppedAtMs: 2_000, bytes: 4096 },
        { id: "b", createdAtMs: 3_000, stoppedAtMs: null, bytes: 8192 },
      ],
      freedBytes: 12_288,
    };
    const listed = await kumoba.pruneStopped({ olderThanMs: 86_400_000, dryRun: true });
    expect(listed).toEqual({
      dryRun: true,
      freedBytes: 12_288,
      sandboxes: [
        { id: "a", createdAt: new Date(1_000), stoppedAt: new Date(2_000), bytes: 4096 },
        { id: "b", createdAt: new Date(3_000), bytes: 8192 },
      ],
    });
    await kumoba.pruneStopped({ olderThanMs: 0 });
    expect(fake.pruneQueries).toEqual(["?olderThanMs=86400000&dryRun=true", "?olderThanMs=0"]);
  });

  it("prunes one host of a fleet, or every host and the ones that did not prune", async () => {
    fake.pruneReply = {
      dryRun: false,
      sandboxes: [{ id: "h1.a", createdAtMs: 1_000, stoppedAtMs: 2_000, bytes: 4096 }],
      freedBytes: 4096,
      hosts: [{ hostId: "h1", freedBytes: 4096 }],
    };
    const one = await kumoba.pruneStopped({ olderThanMs: 0, host: "h1" });
    expect(one).toEqual({
      dryRun: false,
      freedBytes: 4096,
      sandboxes: [
        { id: "h1.a", createdAt: new Date(1_000), stoppedAt: new Date(2_000), bytes: 4096 },
      ],
      hosts: [{ hostId: "h1", freedBytes: 4096 }],
    });
    fake.pruneReply = {
      dryRun: false,
      sandboxes: [],
      freedBytes: 0,
      hosts: [{ hostId: "h1", freedBytes: 0 }],
      failedHosts: [
        { hostId: "h2", message: "host h2 is unavailable", mayHavePruned: true },
        { hostId: "h3", message: "route not found", status: 404 },
      ],
    };
    const every = await kumoba.pruneStopped({ olderThanMs: 0 });
    expect(fake.pruneQueries).toEqual(["?olderThanMs=0&host=h1", "?olderThanMs=0"]);
    expect(every.failedHosts).toEqual([
      { hostId: "h2", message: "host h2 is unavailable", mayHavePruned: true },
      { hostId: "h3", message: "route not found", status: 404 },
    ]);
  });

  it("reads the limit when the daemon reports a derivation it does not know", async () => {
    fake.maxRunning = 5;
    fake.maxRunningSource = { mode: "fleet", hosts: 3 };
    expect(await kumoba.capacity()).toEqual({
      running: 0,
      maxRunning: 5,
      draining: false,
      drainStrict: false,
    });
  });

  it("asks only for a stopped sandbox when start is false", async () => {
    await kumoba.create({ start: false });
    expect(fake.createBodies[0]).not.toHaveProperty("start");
  });

  it("passes waitMs to create and run", async () => {
    await kumoba.create({ waitMs: 30_000 });
    await kumoba.run("true", { waitMs: 5_000 });
    expect(fake.createBodies[0]).toMatchObject({ start: true, waitMs: 30_000 });
    expect(fake.execs[0]).toMatchObject({ waitMs: 5_000 });
  });

  it("creates then starts on an older daemon and remembers it", async () => {
    fake.olderDaemon = true;
    const first = await kumoba.create();
    const second = await kumoba.create();
    expect([first.state, second.state]).toEqual(["started", "started"]);
    expect(fake.createBodies.map((each) => "start" in each)).toEqual([true, false, false]);
  });

  it("asks an upgraded daemon to start on create again after ten minutes", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      fake.olderDaemon = true;
      await kumoba.create();
      fake.olderDaemon = false;
      vi.setSystemTime(Date.now() + 9 * 60_000);
      await kumoba.create();
      vi.setSystemTime(Date.now() + 2 * 60_000);
      await kumoba.create();
      expect(fake.createBodies.map((each) => "start" in each)).toEqual([true, false, false, true]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks to start on create again once capacity() answers", async () => {
    fake.maxRunning = 4;
    fake.olderDaemon = true;
    await kumoba.create();
    fake.olderDaemon = false;
    await kumoba.capacity();
    await kumoba.create();
    expect(fake.createBodies.map((each) => "start" in each)).toEqual([true, false, true]);
  });

  it("still deletes the copy it could not start on an older daemon", async () => {
    fake.olderDaemon = true;
    fake.maxRunning = 1;
    await kumoba.create();
    await expect(kumoba.create()).rejects.toMatchObject({ code: "capacity" });
    expect(fake.sandboxes.size).toBe(1);
  });

  it("tells an older daemon's caller that it cannot wait for a slot", async () => {
    fake.olderDaemon = true;
    await expect(kumoba.create({ waitMs: 1_000 })).rejects.toMatchObject({
      status: 400,
      message: expect.stringContaining("waitMs"),
    });
    expect(fake.sandboxes.size).toBe(0);
  });
});

describe("over TLS", () => {
  const fixture = (name: string) =>
    fileURLToPath(new URL(`./fixtures/tls/${name}`, import.meta.url));
  const pem = (name: string) => readFileSync(fixture(name));

  it("reaches an https daemon whose certificate a private CA signed", async () => {
    const client = new Kumoba({ url: fake.httpsUrl, token: fake.token, ca: pem("ca.pem") });
    expect(await client.images()).toEqual(await kumoba.images());
    const sandbox = await client.create();
    expect(fake.sandboxes.has(sandbox.id)).toBe(true);
  });

  it("refuses a certificate from a CA it does not trust", async () => {
    for (const ca of [undefined, pem("other-ca.pem")]) {
      const client = new Kumoba({
        url: fake.httpsUrl,
        token: fake.token,
        ...(ca ? { ca } : {}),
      });
      await expect(client.images()).rejects.toMatchObject({ code: "unreachable" });
    }
  });

  it("still sends and needs the token", async () => {
    const client = new Kumoba({ url: fake.httpsUrl, token: "bad", ca: pem("ca.pem") });
    await expect(client.images()).rejects.toMatchObject({ status: 401, code: "unauthorized" });
  });

  it("presents a client certificate to a daemon that requires mutual TLS", async () => {
    const signed = new Kumoba({
      url: fake.mtlsUrl,
      token: fake.token,
      ca: pem("ca.pem"),
      cert: pem("client.pem"),
      key: pem("client-key.pem"),
    });
    expect(await signed.images()).toEqual(await kumoba.images());
    const stranger = new Kumoba({
      url: fake.mtlsUrl,
      token: fake.token,
      ca: pem("ca.pem"),
      cert: pem("stranger.pem"),
      key: pem("stranger-key.pem"),
    });
    await expect(stranger.images()).rejects.toMatchObject({ code: "unreachable" });
    expect(fake.tlsRefusals).toEqual([expect.stringMatching(/^untrusted client certificate: /)]);
    const none = new Kumoba({ url: fake.mtlsUrl, token: fake.token, ca: pem("ca.pem") });
    await expect(none.images()).rejects.toMatchObject({ code: "unreachable" });
    expect(fake.tlsRefusals.at(-1)).toBe("no client certificate");
  });

  it("reads the CA and client certificate from the files KUMOBA_*_FILE name", async () => {
    const client = Kumoba.fromEnv({
      KUMOBA_URL: fake.mtlsUrl,
      KUMOBA_TOKEN: fake.token,
      KUMOBA_CA_FILE: fixture("ca.pem"),
      KUMOBA_CERT_FILE: fixture("client.pem"),
      KUMOBA_KEY_FILE: fixture("client-key.pem"),
    });
    expect(await client.images()).toEqual(await kumoba.images());
    const https = { KUMOBA_URL: fake.httpsUrl, KUMOBA_TOKEN: fake.token };
    expect(() => Kumoba.fromEnv({ ...https, KUMOBA_CA_FILE: fixture("missing.pem") })).toThrow(
      /KUMOBA_CA_FILE/
    );
    expect(() => Kumoba.fromEnv({ ...https, KUMOBA_CERT_FILE: fixture("client.pem") })).toThrow(
      /KUMOBA_KEY_FILE/
    );
  });

  it("treats a TLS file variable that is set but empty as set, as the CLI does", () => {
    for (const variable of ["KUMOBA_CA_FILE", "KUMOBA_CERT_FILE", "KUMOBA_KEY_FILE"]) {
      expect(() =>
        Kumoba.fromEnv({ KUMOBA_URL: fake.httpUrl, KUMOBA_TOKEN: fake.token, [variable]: "" })
      ).toThrow(new RegExp(`^${variable} is set, but it applies only to an https://`));
      expect(() =>
        Kumoba.fromEnv({ KUMOBA_URL: fake.httpsUrl, KUMOBA_TOKEN: fake.token, [variable]: "" })
      ).toThrow(new RegExp(`Cannot read ${variable}`));
    }
  });

  it("leaves the TLS file variables alone when the caller passes a socket or http url", async () => {
    const env = {
      KUMOBA_CA_FILE: fixture("ca.pem"),
      KUMOBA_CERT_FILE: fixture("client.pem"),
      KUMOBA_KEY_FILE: fixture("client-key.pem"),
    };
    for (const url of [fake.url, fake.httpUrl]) {
      const client = new Kumoba({ url, token: fake.token, env });
      expect(await client.images()).toEqual(await kumoba.images());
    }
    const remote = new Kumoba({ url: fake.mtlsUrl, token: fake.token, env });
    expect(await remote.images()).toEqual(await kumoba.images());
  });

  it("refuses TLS files and options for a daemon on a socket or plain http", () => {
    for (const url of [fake.url, fake.httpUrl]) {
      for (const variable of ["KUMOBA_CA_FILE", "KUMOBA_CERT_FILE", "KUMOBA_KEY_FILE"]) {
        expect(() =>
          Kumoba.fromEnv({
            KUMOBA_URL: url,
            KUMOBA_TOKEN: fake.token,
            [variable]: fixture("ca.pem"),
          })
        ).toThrow(new RegExp(`^${variable} is set, but it applies only to an https://`));
      }
      for (const option of ["ca", "cert", "key"] as const) {
        expect(
          () =>
            new Kumoba({
              url,
              token: fake.token,
              cert: pem("client.pem"),
              key: pem("client-key.pem"),
              [option]: pem("ca.pem"),
            })
        ).toThrow(/applies only to an https:\/\/ kumobad URL/);
      }
    }
  });

  it("refuses plain http to another machine, which would send the token unencrypted", async () => {
    for (const url of ["http://192.0.2.10:7788", "http://sandboxes.example.com:7788"]) {
      expect(() => new Kumoba({ url, token: fake.token })).toThrow(/unencrypted/);
    }
    for (const url of ["http://localhost:1", "http://127.0.0.2:1", "http://[::1]:1"]) {
      expect(() => new Kumoba({ url, token: fake.token })).not.toThrow();
    }
    expect(await new Kumoba({ url: fake.httpUrl, token: fake.token }).images()).toEqual(
      await kumoba.images()
    );
  });

  it("reads the scheme case-insensitively, as URLs are", async () => {
    const upper = fake.httpsUrl.replace("https://", "HTTPS://");
    const client = new Kumoba({ url: upper, token: fake.token, ca: pem("ca.pem") });
    expect(await client.images()).toEqual(await kumoba.images());
  });

  it("reads https URLs with the default port and bracketed IPv6 hosts", () => {
    expect(parseEndpoint("https://kumoba.example.com")).toEqual({
      host: "kumoba.example.com",
      port: 443,
      secure: true,
    });
    expect(parseEndpoint("https://[fd00::1]:7788/")).toEqual({
      host: "fd00::1",
      port: 7788,
      secure: true,
    });
    expect(parseEndpoint("http://127.0.0.1:7788")).toEqual({ host: "127.0.0.1", port: 7788 });
    expect(() => parseEndpoint("ftp://x")).toThrow(/https:\/\/host:port/);
  });
});

describe("Sandbox.run", () => {
  it("runs strings through /bin/sh and resolves bare programs through PATH", async () => {
    expect(toArgv("echo hi")).toEqual(["/bin/sh", "-c", "echo hi"]);
    expect(toArgv(["/usr/bin/python3", "-c", "1"])).toEqual(["/usr/bin/python3", "-c", "1"]);
    expect(toArgv(["python3", "-c", "1"])).toEqual([
      "/bin/sh",
      "-c",
      'exec "$0" "$@"',
      "python3",
      "-c",
      "1",
    ]);
  });

  it("returns separated stdout and stderr with the exit code", async () => {
    fake.onExec = () => ({ stdout: "out\n", stderr: "err\n", exitCode: 3 });
    const sandbox = await kumoba.create({ user: "kumoba" });
    const result = await sandbox.run("false", {
      cwd: "/workspace",
      env: { A: "1" },
      timeoutMs: 5000,
    });
    expect(result).toMatchObject({
      stdout: "out\n",
      stderr: "err\n",
      exitCode: 3,
      ok: false,
      timedOut: false,
    });
    expect(fake.execs.at(-1)).toMatchObject({
      argv: ["/bin/sh", "-c", "false"],
      cwd: "/workspace",
      env: { A: "1" },
      timeoutMs: 5000,
      user: "kumoba",
    });
  });

  it("streams output, reports timeouts and caps retained output", async () => {
    fake.onExec = () => ({ stdout: "x".repeat(100), timedOut: true });
    const sandbox = await kumoba.create();
    const seen: string[] = [];
    const result = await sandbox.run("sleep 99", {
      onStdout: (text) => seen.push(text),
      maxOutputBytes: 10,
    });
    expect(seen.join("")).toHaveLength(100);
    expect(result).toMatchObject({ exitCode: null, timedOut: true, truncated: true, ok: false });
    expect(result.stdout).toHaveLength(10);
  });

  it("surfaces daemon-side launch failures as errors", async () => {
    fake.onExec = () => ({ error: "guest agent unreachable" });
    const sandbox = await kumoba.create();
    const failure = await sandbox.run("true").catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(KumobaError);
    expect(failure).toMatchObject({ code: "daemon_error", retryable: false });
    expect((failure as Error).message).toMatch(/guest agent unreachable/);
    await expect(kumoba.run("true")).rejects.toMatchObject({ code: "daemon_error" });
  });

  it("carries the code and reason of a stream error event", async () => {
    fake.onExec = () => ({
      error: "sandbox is not running",
      code: "conflict",
      reason: "not_started",
    });
    const sandbox = await kumoba.create();
    await expect(sandbox.run("sleep 9")).rejects.toMatchObject({
      code: "conflict",
      reason: "not_started",
    });
    fake.onExec = () => ({ error: "no such program", code: "guest_error" });
    const failure = await kumoba.run("nope").catch((error: unknown) => error);
    expect(failure).toMatchObject({ code: "guest_error" });
    expect((failure as KumobaError).reason).toBeUndefined();
  });
});

describe("run failures", () => {
  const failure = async (promise: Promise<unknown>) => {
    const error = await promise.then(
      () => undefined,
      (caught: unknown) => caught
    );
    expect(error).toBeInstanceOf(KumobaError);
    return error as KumobaError;
  };
  const execReceived = async () => {
    while (fake.execs.length === 0) await new Promise((resolve) => setTimeout(resolve, 5));
  };

  it("reports a cancelled run as aborted and not retryable, wherever it was cancelled", async () => {
    const sandbox = await kumoba.create();
    const reason = new Error("user cancelled");

    const early = new AbortController();
    early.abort(reason);
    const before = await failure(sandbox.run("true", { signal: early.signal }));
    expect(before).toMatchObject({ code: "aborted", retryable: false, cause: reason });

    fake.onExec = () => ({ cut: "before" });
    const waiting = new AbortController();
    const pending = sandbox.run("sleep 99", { signal: waiting.signal });
    await execReceived();
    waiting.abort(reason);
    expect(await failure(pending)).toMatchObject({
      code: "aborted",
      retryable: false,
      cause: reason,
    });

    fake.onExec = () => ({ stdout: "started\n", cut: "hang" });
    const streaming = new AbortController();
    const running = kumoba.run("sleep 99", {
      signal: streaming.signal,
      onStdout: () => streaming.abort(reason),
    });
    expect(await failure(running)).toMatchObject({
      code: "aborted",
      retryable: false,
      cause: reason,
    });
  });

  it("reports a connection lost mid-run as unreachable, and not retryable since it may have run", async () => {
    fake.onExec = () => ({ stdout: "started\n", cut: "drop" });
    const sandbox = await kumoba.create();
    const seen: string[] = [];
    const lost = await failure(sandbox.run("sleep 99", { onStdout: (text) => seen.push(text) }));
    expect(lost).toMatchObject({
      code: "unreachable",
      reason: "outcome_unknown",
      retryable: false,
    });
    expect(seen).toEqual(["started\n"]);
    expect(await failure(kumoba.run("sleep 99"))).toMatchObject({ code: "unreachable" });
  });

  it("reports a reply cut off mid-body as unreachable", async () => {
    fake.imagesCut = true;
    const lost = await failure(kumoba.images());
    expect(lost).toMatchObject({ code: "unreachable", retryable: true });
    expect(lost.message).toMatch(/^Lost the connection to kumobad/);
  });

  it("rejects a run whose output ends without an exit status", async () => {
    fake.onExec = () => ({ stdout: "partial", cut: "end" });
    const sandbox = await kumoba.create();
    const ended = { code: "protocol", reason: "outcome_unknown", retryable: false };
    expect(await failure(sandbox.run("true"))).toMatchObject(ended);
    expect(await failure(kumoba.run("true"))).toMatchObject(ended);
  });

  it("passes an error thrown by an output callback through unchanged", async () => {
    fake.onExec = () => ({ stdout: "x", exitCode: 0 });
    const sandbox = await kumoba.create();
    const own = new Error("callback broke");
    await expect(
      sandbox.run("true", {
        onStdout: () => {
          throw own;
        },
      })
    ).rejects.toBe(own);
  });

  it("refuses an empty command", async () => {
    const sandbox = await kumoba.create();
    expect(await failure(sandbox.run([]))).toMatchObject({ code: "invalid_request" });
  });
});

describe("Sandbox.files", () => {
  it("writes, reads, lists and streams", async () => {
    const sandbox = await kumoba.create({ user: "kumoba" });
    await sandbox.files.write("/workspace/a.txt", "hello");
    await sandbox.files.write("/workspace/b.bin", new Uint8Array([1, 2, 3]));
    expect(await sandbox.files.readText("/workspace/a.txt")).toBe("hello");
    expect([...(await sandbox.files.read("/workspace/b.bin"))]).toEqual([1, 2, 3]);
    expect(await sandbox.files.list("/workspace")).toEqual([
      { name: "a.txt", kind: "file", size: 5 },
      { name: "b.bin", kind: "file", size: 3 },
    ]);
    const chunks: Buffer[] = [];
    for await (const chunk of await sandbox.files.stream("/workspace/a.txt"))
      chunks.push(chunk as Buffer);
    expect(Buffer.concat(chunks).toString()).toBe("hello");
    await expect(sandbox.files.read("/missing")).rejects.toMatchObject({
      status: 422,
      code: "guest_error",
    });
  });

  it.each([
    ["ends cleanly", "end"],
    ["drops the connection", "abort"],
  ] as const)("rejects a download that %s before the declared file size", async (_name, finish) => {
    const sandbox = await kumoba.create();
    await sandbox.files.write("/workspace/c.bin", Buffer.alloc(10, 7));
    fake.downloadCut = { bytes: 3, finish };
    const truncated = { code: "protocol", retryable: true };
    await expect(sandbox.files.read("/workspace/c.bin")).rejects.toMatchObject(truncated);
    const consume = async () => {
      for await (const _chunk of await sandbox.files.stream("/workspace/c.bin"));
    };
    await expect(consume()).rejects.toMatchObject(truncated);
    const directory = mkdtempSync(join(tmpdir(), "kumoba-download-"));
    try {
      await expect(
        sandbox.files.download("/workspace/c.bin", join(directory, "c.bin"))
      ).rejects.toMatchObject(truncated);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
    fake.downloadCut = undefined;
    expect((await sandbox.files.read("/workspace/c.bin")).length).toBe(10);
  });

  it("closes the connection when a caller stops a stalled stream", async () => {
    const sandbox = await kumoba.create();
    await sandbox.files.write("/workspace/c.bin", Buffer.alloc(10, 7));
    fake.downloadCut = { bytes: 3, finish: "hang" };
    const closed = async (count: number) => {
      while (fake.downloadsClosed < count) await new Promise((resolve) => setTimeout(resolve, 5));
    };
    const unread = await sandbox.files.stream("/workspace/c.bin");
    unread.destroy();
    await closed(1);
    const reading = await sandbox.files.stream("/workspace/c.bin");
    const errors: unknown[] = [];
    reading.on("error", (error) => errors.push(error));
    await new Promise((resolve) => reading.once("data", resolve));
    reading.destroy(new Error("stopped"));
    await closed(2);
    await new Promise((resolve) => setImmediate(resolve));
    expect(errors).toMatchObject([{ message: "stopped" }]);
  });

  it("implements mkdir, remove and exists through the shell as the configured user", async () => {
    fake.onExec = (call) => ({ exitCode: call.argv[2]?.startsWith("test -e") ? 1 : 0 });
    const sandbox = await kumoba.create({ user: "kumoba" });
    await sandbox.files.mkdir("/workspace/it's");
    await sandbox.files.remove("/workspace/it's");
    expect(await sandbox.files.exists("/workspace/x")).toBe(false);
    expect(fake.execs.map((call) => call.argv[2])).toEqual([
      "mkdir -p -- '/workspace/it'\\''s'",
      "rm -rf -- '/workspace/it'\\''s'",
      "test -e '/workspace/x'",
    ]);
    expect(fake.execs.every((call) => call.user === "kumoba")).toBe(true);
  });

  it("raises a KumobaError carrying the result when mkdir or remove fails", async () => {
    fake.onExec = () => ({ stderr: "mkdir: Permission denied\n", exitCode: 1 });
    const sandbox = await kumoba.create();
    for (const attempt of [sandbox.files.mkdir("/root/x"), sandbox.files.remove("/root/x")]) {
      const error = await attempt.catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(KumobaError);
      expect(error).toMatchObject({
        code: "command_failed",
        retryable: false,
        message: expect.stringMatching(/exit 1: mkdir: Permission denied/),
        result: { exitCode: 1, ok: false },
      });
    }
  });
});

describe("Sandbox extras", () => {
  it("exposes ports with the link the daemon returns", async () => {
    const sandbox = await kumoba.create();
    const link = await sandbox.expose(8080, { ttlSeconds: 60 });
    expect(link.path).toBe("/v1/preview/token-8080/");
    expect(link.url).toBe("http://127.0.0.1:7789/v1/preview/token-8080/");
    expect(link.expiresAt).toBeInstanceOf(Date);
  });

  it("never builds a link from an http API URL", async () => {
    const overHttp = new Kumoba({ url: fake.httpUrl, token: fake.token });
    const sandbox = await overHttp.create();
    expect((await sandbox.expose(3000)).url).toBe("http://127.0.0.1:7789/v1/preview/token-3000/");
    fake.previewUrl = null;
    expect(await sandbox.expose(3000)).toMatchObject({
      path: "/v1/preview/token-3000/",
      url: null,
    });
    fake.previewUrl = undefined;
    expect(await sandbox.expose(3000)).toMatchObject({
      path: "/v1/preview/token-3000/",
      url: null,
    });
  });

  it("prefers publicUrl over the daemon's link", async () => {
    const sandbox = await kumoba.create();
    const withBase = new Kumoba({
      url: fake.url,
      token: fake.token,
      publicUrl: "https://kumoba.example.com/_sandbox/",
    });
    const other = await (await withBase.get(sandbox.id)).expose(3000);
    expect(other.url).toBe("https://kumoba.example.com/_sandbox/v1/preview/token-3000/");
    fake.previewUrl = undefined;
    expect((await (await withBase.get(sandbox.id)).desktop.liveView()).url).toBe(
      "https://kumoba.example.com/_sandbox/v1/preview/token-6090/"
    );
  });

  it("attaches secrets and deletes them globally", async () => {
    const sandbox = await kumoba.create();
    const mounted = await sandbox.setSecrets([
      {
        name: "openai",
        value: "sk-0123456789",
        hosts: ["api.openai.com"],
        envVars: ["OPENAI_API_KEY"],
      },
    ]);
    expect(mounted).toEqual(["OPENAI_API_KEY"]);
    expect(await kumoba.deleteSecrets(["openai", "ghost"])).toEqual(["openai"]);
  });

  it("drives the desktop helper and returns screenshot bytes", async () => {
    const png = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
    fake.onExec = (call) => {
      const command = call.argv[2] ?? "";
      const args = [...command.matchAll(/'([^']*)'/g)].map((match) => match[1] ?? "");
      if (args[0] === "screenshot") {
        fake.sandboxes.get(call.sandboxId)?.files.set(args[1] ?? "", png);
        return { stdout: '{"path":"x"}\n' };
      }
      if (args[0] === "display")
        return { stdout: '{"displays":[{"isActive":true,"width":1024,"height":768}]}\n' };
      if (args[0] === "start")
        return { stdout: '{"xvfb":true,"xfce4":true,"x11vnc":true,"novnc":true}\n' };
      if (args[0] === "status") return { stdout: '{"running":true}\n' };
      return { stdout: "" };
    };
    const sandbox = await kumoba.create({ user: "kumoba" });
    expect(await sandbox.desktop.start()).toMatchObject({ xvfb: true });
    expect(await sandbox.desktop.display()).toEqual({ width: 1024, height: 768 });
    expect([...(await sandbox.desktop.screenshot())]).toEqual([...png]);
    await sandbox.desktop.click(10, 20, { button: "right" });
    await sandbox.desktop.hotkey("ctrl+l");
    expect(fake.execs.map((call) => call.argv[2])).toEqual(
      expect.arrayContaining([
        "/usr/local/bin/kumoba-desktop 'click' '10' '20' 'right' '0'",
        "/usr/local/bin/kumoba-desktop 'hotkey' 'ctrl+l'",
      ])
    );
    fake.desktopRequests.length = 0;
    expect(await sandbox.desktop.liveView()).toMatchObject({
      path: "/v1/preview/token-6090/",
      url: "http://127.0.0.1:7789/v1/preview/token-6090/",
      viewer: "stream",
    });
    const vnc =
      "/v1/preview/token-6080/vnc.html?autoconnect=1&resize=remote&path=v1%2Fpreview%2Ftoken-6080%2F";
    expect(await sandbox.desktop.liveView({ viewer: "vnc", ttlSeconds: 60 })).toMatchObject({
      path: vnc,
      url: `http://127.0.0.1:7789${vnc}`,
      viewer: "vnc",
    });
    fake.desktop = "linux-vnc-only";
    expect(await sandbox.desktop.liveView()).toMatchObject({ path: vnc, viewer: "vnc" });
    expect(fake.desktopRequests).toEqual([
      { ttlSeconds: 600, user: "kumoba" },
      { ttlSeconds: 60, viewer: "vnc", user: "kumoba" },
      { ttlSeconds: 600, user: "kumoba" },
    ]);
  });

  it("raises a KumobaError when the desktop helper prints something unexpected", async () => {
    const sandbox = await kumoba.create();
    for (const stdout of ["Segmentation fault\n", '{"displays":"none"}\n']) {
      fake.onExec = () => ({ stdout });
      const error = await sandbox.desktop.display().catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(KumobaError);
      expect(error).toMatchObject({ code: "protocol" });
    }
  });

  it("asks kumobad for the live view of a sandbox with no desktop helper inside", async () => {
    fake.onExec = () => ({ stdout: "", exitCode: 127 });
    fake.desktop = "macos";
    const sandbox = await kumoba.create();
    const before = Date.now();
    const view = await sandbox.desktop.liveView({ ttlSeconds: 120 });
    expect(view).toMatchObject({
      path: "/v1/preview/token-host/",
      url: "http://127.0.0.1:7789/v1/preview/token-host/",
      viewer: "stream",
    });
    expect(view.expiresAt.getTime() - before).toBeGreaterThanOrEqual(120_000);
    expect(await sandbox.desktop.liveView({ viewer: "vnc" })).toMatchObject({
      path: "/v1/preview/token-host/",
      viewer: "stream",
    });
  });
});

describe("Desktop.liveView watchOnly", () => {
  it("returns the watch link kumobad signed, even where the desktop helper runs", async () => {
    fake.watchLinks = true;
    fake.onExec = () => ({ stdout: '{"running":true}\n' });
    const sandbox = await kumoba.create({ user: "kumoba" });
    const view = await sandbox.desktop.liveView({ watchOnly: true, ttlSeconds: 90 });
    expect(fake.desktopRequests).toEqual([{ ttlSeconds: 90, user: "kumoba" }]);
    expect(view).toMatchObject({
      path: "/v1/preview/token-watch/",
      url: "http://127.0.0.1:7789/v1/preview/token-watch/",
      viewer: "stream",
    });
    expect(await sandbox.desktop.liveView()).toMatchObject({ path: "/v1/preview/token-6090/" });
  });

  it("refuses rather than hand back a link that controls the desktop", async () => {
    fake.watchLinks = false;
    const sandbox = await kumoba.create();
    const error = await sandbox.desktop
      .liveView({ watchOnly: true })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(KumobaError);
    expect(error).toMatchObject({ code: "upgrade_required" });
    const vnc = await sandbox.desktop
      .liveView({ watchOnly: true, viewer: "vnc" })
      .catch((caught: unknown) => caught);
    expect(vnc).toMatchObject({ code: "invalid_request" });
  });
});

describe("Sandbox.update", () => {
  it("changes the network policy of a stopped sandbox", async () => {
    const sandbox = await kumoba.create({ start: false });
    await sandbox.update({ network: { allow: ["pypi.org", "*.github.com"] }, autoStopMinutes: 3 });
    expect(sandbox.info.network).toEqual({
      mode: "allowlist",
      hosts: ["pypi.org", "*.github.com"],
    });
    expect(sandbox.info.autoStopMinutes).toBe(3);
  });

  it("changes the network of a started sandbox whatever it started with", async () => {
    const sandbox = await kumoba.create({ network: { allow: ["pypi.org"] } });
    await sandbox.update({ network: "open" });
    expect(sandbox.info).toMatchObject({ state: "started", network: { mode: "open" } });
    await sandbox.update({ network: "blocked" });
    await sandbox.update({ network: { allow: ["10.20.0.0/16"] } });
    expect(sandbox.info.network).toEqual({ mode: "allowlist", hosts: ["10.20.0.0/16"] });
    const offline = await kumoba.create({ network: "blocked" });
    await offline.update({ network: { allow: ["pypi.org"] } });
    expect(offline.info).toMatchObject({
      state: "started",
      network: { mode: "allowlist", hosts: ["pypi.org"] },
    });
  });

  it("narrows the network and drops the secrets it no longer reaches in one call", async () => {
    const sandbox = await kumoba.create({ network: { allow: ["api.example.com", "pypi.org"] } });
    await sandbox.setSecrets([
      { name: "api", value: "api-secret-value", hosts: ["api.example.com"], envVars: ["API"] },
      { name: "pypi", value: "pypi-secret-value", hosts: ["pypi.org"], envVars: ["PYPI"] },
    ]);
    await expect(sandbox.update({ network: { allow: ["pypi.org"] } })).rejects.toMatchObject({
      status: 400,
      code: "invalid_request",
    });
    expect(sandbox.info.network.hosts).toEqual(["api.example.com", "pypi.org"]);
    const updated = await sandbox.update({
      network: { allow: ["pypi.org"] },
      dropUnreachableSecrets: true,
    });
    expect(updated.droppedSecrets).toEqual(["api"]);
    expect(updated.network).toEqual({ mode: "allowlist", hosts: ["pypi.org"] });
    expect(sandbox.info).not.toHaveProperty("droppedSecrets");
    expect(fake.sandboxes.get(sandbox.id)?.secrets.map((secret) => secret.name)).toEqual(["pypi"]);
    const labelled = await sandbox.update({ labels: { a: "b" } });
    expect(labelled).not.toHaveProperty("droppedSecrets");
    await expect(sandbox.update({ dropUnreachableSecrets: true })).rejects.toMatchObject({
      code: "invalid_request",
    });
  });
});

describe("idle sandboxes", () => {
  it("reports open operations and asks kumobad for idle ones only when told to", async () => {
    const watched = await kumoba.create({ labels: { role: "idle-test" } });
    const quiet = await kumoba.create({ labels: { role: "idle-test" } });
    const old = await kumoba.create({ labels: { role: "idle-test" } });
    const stored = (sandbox: Sandbox) => {
      const found = fake.sandboxes.get(sandbox.id);
      if (!found) throw new Error("missing");
      return found;
    };
    Object.assign(stored(watched), { state: "started", activeOperations: 1, openPreviews: 1 });
    Object.assign(stored(quiet), {
      state: "started",
      activeOperations: 0,
      openPreviews: 0,
      lastActivityAtMs: Date.now() - 60_000,
    });
    expect(stored(old)).not.toHaveProperty("activeOperations");
    const info = (await kumoba.get(watched.id)).info;
    expect([info.activeOperations, info.openPreviews]).toEqual([1, 1]);
    expect((await kumoba.get(old.id)).info).not.toHaveProperty("activeOperations");

    fake.listIdle = [];
    const idle = await kumoba.list({
      labels: { role: "idle-test" },
      idle: true,
      idleForMs: 30_000,
    });
    expect(idle.map((sandbox) => sandbox.id)).toEqual([quiet.id]);
    await kumoba.list({ labels: { role: "idle-test" } });
    await kumoba.listPage({ idle: true });
    expect(fake.listIdle).toEqual([
      ["true", "30000"],
      [null, null],
      ["true", null],
    ]);
    await expect(kumoba.list({ idle: true, idleForMs: -1 })).rejects.toMatchObject({
      code: "invalid_request",
    });
    const asked = fake.listIdle.length;
    for (const call of [
      () => kumoba.list({ idleForMs: 1000 }),
      () => kumoba.listPage({ idle: false, idleForMs: 1000 }),
    ]) {
      await expect(call()).rejects.toMatchObject({ code: "invalid_request" });
    }
    expect(fake.listIdle.length).toBe(asked);
  });

  it("stops a sandbox only while it is idle when asked to", async () => {
    const busy = await kumoba.create({ labels: { role: "stop-idle-test" } });
    const quiet = await kumoba.create({ labels: { role: "stop-idle-test" } });
    const stored = (sandbox: Sandbox) => {
      const found = fake.sandboxes.get(sandbox.id);
      if (!found) throw new Error("missing");
      return found;
    };
    Object.assign(stored(busy), { state: "started", activeOperations: 1 });
    Object.assign(stored(quiet), {
      state: "started",
      activeOperations: 0,
      lastActivityAtMs: Date.now() - 60_000,
    });
    fake.stopIdle = [];

    await expect(busy.stop({ ifIdleForMs: 0 })).rejects.toMatchObject({
      status: 409,
      code: "not_idle",
      retryable: false,
    });
    expect(stored(busy).state).toBe("started");
    await quiet.stop({ ifIdleForMs: 30_000 });
    expect(quiet.info.state).toBe("stopped");
    expect(fake.stopIdle).toEqual(["0", "30000"]);

    for (const ifIdleForMs of [-1, 1.5, Number.NaN]) {
      await expect(busy.stop({ ifIdleForMs })).rejects.toMatchObject({ code: "invalid_request" });
    }
    expect(fake.stopIdle).toEqual(["0", "30000"]);
    await busy.stop();
    expect(busy.info.state).toBe("stopped");
    expect(fake.stopIdle).toEqual(["0", "30000"]);
  });
});

describe("Kumoba.accessLog", () => {
  it("pages through the daemon's access log inside the window", async () => {
    const base = {
      sandboxId: "sbx-1",
      labels: { team: "a" },
      port: 443,
      decision: "allowed" as const,
      bytesIn: 10,
      bytesOut: 2,
    };
    fake.accessPageSize = 2;
    fake.accessEntries = [
      { ...base, host: "a.example", startedAtMs: 1, completedAtMs: 10 },
      { ...base, host: "b.example", startedAtMs: 2, completedAtMs: 20 },
      {
        ...base,
        host: "169.254.169.254",
        port: 80,
        decision: "denied",
        startedAtMs: 3,
        completedAtMs: 30,
      },
      {
        ...base,
        host: "silent.example",
        decision: "failed",
        bytesIn: 0,
        bytesOut: 0,
        startedAtMs: 31,
        completedAtMs: 36,
      },
      {
        ...base,
        host: "future.example",
        decision: "rerouted",
        startedAtMs: 37,
        completedAtMs: 38,
      },
      { ...base, host: "late.example", startedAtMs: 4, completedAtMs: 40 },
    ];
    const seen = [];
    for await (const entry of kumoba.accessLog({ since: new Date(5), until: new Date(40) }))
      seen.push(entry);
    expect(seen.map((entry) => [entry.host, entry.decision])).toEqual([
      ["a.example", "allowed"],
      ["b.example", "allowed"],
      ["169.254.169.254", "denied"],
      ["silent.example", "failed"],
      ["future.example", "rerouted"],
    ]);
    expect(seen[0]?.completedAt).toEqual(new Date(10));
  });
});

describe("Kumoba.events", () => {
  it("reads pages with the cursor the daemon returns and keeps it when caught up", async () => {
    fake.events = [
      { type: "created", sandboxId: "sbx-1", labels: { team: "a" }, atMs: 10 },
      { type: "started", sandboxId: "sbx-1", labels: { team: "a" }, atMs: 20 },
      {
        type: "stopped",
        sandboxId: "sbx-1",
        labels: { team: "a" },
        atMs: 30,
        reason: "auto_stop",
      },
      { type: "deleted", sandboxId: "sbx-0", labels: {}, atMs: 32, reason: "disk_pressure" },
      { type: "resized", sandboxId: "sbx-1", labels: {}, atMs: 35 },
      { type: "dropped", sandboxId: "sbx-2", labels: {}, atMs: 40, dropped: 3 },
      { type: "secrets_dropped", sandboxId: "sbx-1", labels: {}, atMs: 50, secrets: ["api"] },
      {
        type: "network_changed",
        sandboxId: "sbx-1",
        labels: {},
        atMs: 60,
        previousMode: "allowlist",
        mode: "allowlist",
        revoked: true,
      },
      {
        type: "network_changed",
        sandboxId: "sbx-1",
        labels: {},
        atMs: 70,
        previousMode: "allowlist",
        mode: "tunnel",
        revoked: false,
      },
    ];
    const first = await kumoba.events({ limit: 2 });
    expect(first.events.map((event) => [event.type, event.at])).toEqual([
      ["created", new Date(10)],
      ["started", new Date(20)],
    ]);
    expect(first.events[0]).not.toHaveProperty("reason");
    expect(first.truncated).toBe(true);
    const rest = await kumoba.events({ cursor: first.nextCursor ?? "", limit: 10 });
    expect(rest.events.map((event) => [event.type, event.reason, event.dropped])).toEqual([
      ["stopped", "auto_stop", undefined],
      ["deleted", "disk_pressure", undefined],
      ["resized", undefined, undefined],
      ["dropped", undefined, 3],
      ["secrets_dropped", undefined, undefined],
      ["network_changed", undefined, undefined],
      ["network_changed", undefined, undefined],
    ]);
    expect(rest.events[4]?.secrets).toEqual(["api"]);
    expect(rest.events[0]).not.toHaveProperty("secrets");
    expect(rest.events[5]).toEqual({
      type: "network_changed",
      sandboxId: "sbx-1",
      labels: {},
      at: new Date(60),
      previousMode: "allowlist",
      mode: "allowlist",
      revoked: true,
    });
    expect([rest.events[6]?.mode, rest.events[6]?.revoked]).toEqual(["tunnel", false]);
    for (const key of ["previousMode", "mode", "revoked"]) {
      expect(rest.events[0]).not.toHaveProperty(key);
    }
    expect(rest.truncated).toBe(false);
    const idle = await kumoba.events({ cursor: rest.nextCursor ?? "" });
    expect(idle).toEqual({
      events: [],
      truncated: false,
      nextCursor: rest.nextCursor,
      reset: false,
      gap: false,
    });
    expect(fake.eventQueries).toEqual([
      "?limit=2",
      `?cursor=${first.nextCursor}&limit=10`,
      `?cursor=${rest.nextCursor}`,
    ]);
    const expired = await kumoba.events({ cursor: "gone", limit: 1 });
    expect([expired.gap, expired.reset]).toEqual([true, false]);
  });

  it("reports when a stopped sandbox stopped", async () => {
    const sandbox = await kumoba.create();
    const stored = fake.sandboxes.get(sandbox.id);
    if (!stored) throw new Error("missing");
    Object.assign(stored, { startedAtMs: 5, stoppedAtMs: 9, networkChangedAtMs: 7 });
    const info = (await kumoba.get(sandbox.id)).info;
    expect([info.startedAt, info.stoppedAt]).toEqual([new Date(5), new Date(9)]);
    expect(info.networkChangedAt).toEqual(new Date(7));
    expect(sandbox.info).not.toHaveProperty("stoppedAt");
    expect(sandbox.info).not.toHaveProperty("networkChangedAt");
  });
});

describe("cancellation and timeouts", () => {
  type Call = { signal?: AbortSignal; timeoutMs?: number };
  type Target = { sandbox: Sandbox; local: string };
  const desktopOutput = (call: { argv: string[] }) => {
    const command = call.argv[2] ?? "";
    if (command.includes("'display'"))
      return { stdout: '{"displays":[{"isActive":true,"width":8,"height":8}]}\n' };
    if (command.includes("'position'")) return { stdout: '{"x":1,"y":2}\n' };
    if (command.includes("'status'") || command.includes("'restart'"))
      return { stdout: '{"running":true}\n' };
    if (command.includes("'start'")) return { stdout: '{"xvfb":true}\n' };
    return { stdout: "" };
  };
  const calls: [string, (target: Target, options: Call) => Promise<unknown>][] = [
    ["kumoba.images", (_t, o) => kumoba.images(o)],
    ["kumoba.create", (_t, o) => kumoba.create(o)],
    ["kumoba.get", (t, o) => kumoba.get(t.sandbox.id, o)],
    ["kumoba.find", (t, o) => kumoba.find(t.sandbox.id, o)],
    ["kumoba.list", (_t, o) => kumoba.list(o)],
    ["kumoba.listPage", (_t, o) => kumoba.listPage(o)],
    [
      "kumoba.accessLog",
      async (_t, o) => {
        for await (const _entry of kumoba.accessLog(o));
      },
    ],
    ["kumoba.events", (_t, o) => kumoba.events(o)],
    ["kumoba.deleteSecrets", (_t, o) => kumoba.deleteSecrets(["TOKEN"], o)],
    ["sandbox.refresh", (t, o) => t.sandbox.refresh(o)],
    ["sandbox.start", (t, o) => t.sandbox.start(o)],
    ["sandbox.stop", (t, o) => t.sandbox.stop(o)],
    ["sandbox.delete", (t, o) => t.sandbox.delete(o)],
    ["sandbox.update", (t, o) => t.sandbox.update({ labels: { a: "b" }, ...o })],
    ["sandbox.expose", (t, o) => t.sandbox.expose(8080, o)],
    [
      "sandbox.setSecrets",
      (t, o) =>
        t.sandbox.setSecrets([{ name: "T", value: "v", hosts: ["x.dev"], envVars: ["T"] }], o),
    ],
    ["files.write", (t, o) => t.sandbox.files.write("/w/a.txt", "hello", o)],
    ["files.read", (t, o) => t.sandbox.files.read("/w/b.txt", o)],
    ["files.readText", (t, o) => t.sandbox.files.readText("/w/b.txt", o)],
    ["files.stream", (t, o) => t.sandbox.files.stream("/w/b.txt", o)],
    ["files.list", (t, o) => t.sandbox.files.list("/w", o)],
    ["files.upload", (t, o) => t.sandbox.files.upload(join(t.local, "up.txt"), "/w/up.txt", o)],
    [
      "files.download",
      (t, o) => t.sandbox.files.download("/w/b.txt", join(t.local, "down.txt"), o),
    ],
    ["files.mkdir", (t, o) => t.sandbox.files.mkdir("/w/d", o)],
    ["files.remove", (t, o) => t.sandbox.files.remove("/w/d", o)],
    ["files.exists", (t, o) => t.sandbox.files.exists("/w/d", o)],
    ["desktop.start", (t, o) => t.sandbox.desktop.start(o)],
    ["desktop.status", (t, o) => t.sandbox.desktop.status("view", o)],
    ["desktop.restart", (t, o) => t.sandbox.desktop.restart("view", o)],
    ["desktop.display", (t, o) => t.sandbox.desktop.display(o)],
    ["desktop.screenshot", (t, o) => t.sandbox.desktop.screenshot(o)],
    ["desktop.click", (t, o) => t.sandbox.desktop.click(1, 2, o)],
    ["desktop.move", (t, o) => t.sandbox.desktop.move(1, 2, o)],
    ["desktop.drag", (t, o) => t.sandbox.desktop.drag({ x: 1, y: 2 }, { x: 3, y: 4 }, "left", o)],
    ["desktop.scroll", (t, o) => t.sandbox.desktop.scroll(1, 2, "down", 1, o)],
    ["desktop.position", (t, o) => t.sandbox.desktop.position(o)],
    ["desktop.type", (t, o) => t.sandbox.desktop.type("hi", o)],
    ["desktop.press", (t, o) => t.sandbox.desktop.press("a", [], o)],
    ["desktop.hotkey", (t, o) => t.sandbox.desktop.hotkey("ctrl+a", o)],
    ["desktop.accessibilityTree", (t, o) => t.sandbox.desktop.accessibilityTree(o)],
    ["desktop.liveView", (t, o) => t.sandbox.desktop.liveView(o)],
  ];

  let local: string;
  beforeEach(() => {
    local = mkdtempSync(join(tmpdir(), "kumoba-cancel-"));
    writeFileSync(join(local, "up.txt"), "up");
  });
  afterEach(() => {
    rmSync(local, { recursive: true, force: true });
  });

  const target = async (): Promise<Target> => {
    fake.onExec = desktopOutput;
    const sandbox = await kumoba.create();
    await sandbox.files.write("/w/b.txt", "content");
    return { sandbox, local };
  };
  const until = async (done: () => boolean) => {
    while (!done()) await new Promise((resolve) => setImmediate(resolve));
  };
  const outcome = async (promise: Promise<unknown>) => {
    const error = await promise.then(
      () => undefined,
      (caught: unknown) => caught
    );
    expect(error).toBeInstanceOf(KumobaError);
    return error as KumobaError;
  };

  it.each(calls)("%s sends nothing when its signal is already aborted", async (_name, call) => {
    const t = await target();
    let requests = 0;
    fake.stall = () => {
      requests += 1;
      return false;
    };
    const reason = new Error("not needed");
    const error = await outcome(call(t, { signal: AbortSignal.abort(reason) }));
    expect(error).toMatchObject({ code: "aborted", retryable: false, cause: reason });
    expect(requests).toBe(0);
  });

  it.each(calls)("%s stops waiting on a stalled daemon when aborted", async (_name, call) => {
    const t = await target();
    fake.stall = () => true;
    const controller = new AbortController();
    const reason = new Error("user cancelled");
    const pending = outcome(call(t, { signal: controller.signal }));
    await until(() => fake.stalled.length > 0);
    controller.abort(reason);
    expect(await pending).toMatchObject({ code: "aborted", retryable: false, cause: reason });
    await until(() => fake.stalledClosed === fake.stalled.length);
  });

  it.each(calls)("%s fails with a retryable timeout on a stalled daemon", async (_name, call) => {
    const t = await target();
    fake.stall = () => true;
    const error = await outcome(call(t, { timeoutMs: 150 }));
    expect(error).toMatchObject({ code: "timeout", retryable: true });
    expect(error.message).toMatch(/150 ms/);
    expect(fake.stalled.length).toBeGreaterThan(0);
    await until(() => fake.stalledClosed === fake.stalled.length);
  });

  it("leaves the cleanup of a cancelled create to the daemon that boots it", async () => {
    fake.stall = (method, path) => method === "POST" && path === "/v1/sandboxes";
    const controller = new AbortController();
    const pending = outcome(kumoba.create({ signal: controller.signal }));
    await until(() => fake.stalled.length === 1);
    controller.abort();
    expect(await pending).toMatchObject({ code: "aborted" });
    await until(() => fake.stalledClosed === 1);
    expect(await outcome(kumoba.create({ timeoutMs: 500 }))).toMatchObject({ code: "timeout" });
    await until(() => fake.stalledClosed === 2);
    expect(fake.stalled).toEqual(["POST /v1/sandboxes", "POST /v1/sandboxes"]);
  });

  it("deletes the sandbox when create is cancelled or times out while an older daemon boots it", async () => {
    fake.olderDaemon = true;
    fake.stall = (method, path) => method === "POST" && path.endsWith("/start");
    const controller = new AbortController();
    const pending = outcome(kumoba.create({ signal: controller.signal }));
    await until(() => fake.stalled.length === 1);
    controller.abort();
    expect(await pending).toMatchObject({ code: "aborted" });
    expect(fake.sandboxes.size).toBe(0);

    expect(await outcome(kumoba.create({ timeoutMs: 500 }))).toMatchObject({ code: "timeout" });
    expect(fake.stalled).toHaveLength(2);
    expect(fake.sandboxes.size).toBe(0);
  });

  it("gives up cleaning up after a cancelled call when the daemon does not answer", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      fake.olderDaemon = true;
      fake.stall = (method, path) =>
        method === "DELETE" || (method === "POST" && path.endsWith("/start"));
      const controller = new AbortController();
      const pending = outcome(kumoba.create({ signal: controller.signal }));
      await until(() => fake.stalled.length === 1);
      controller.abort();
      await until(() => fake.stalled.length === 2);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(await pending).toMatchObject({ code: "aborted" });
      expect(fake.stalled.map((request) => request.split(" ")[0])).toEqual(["POST", "DELETE"]);

      fake.stall = () => false;
      const t = await target();
      fake.stalled = [];
      fake.stall = (method) => method === "GET" || fake.stalled.length > 0;
      const screenshot = new AbortController();
      const capturing = outcome(t.sandbox.desktop.screenshot({ signal: screenshot.signal }));
      await until(() => fake.stalled.length === 1);
      screenshot.abort();
      await until(() => fake.stalled.length === 2);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(await capturing).toMatchObject({ code: "aborted" });
      expect(fake.stalled[1]).toBe(`POST /v1/sandboxes/${t.sandbox.id}/exec`);
    } finally {
      vi.useRealTimers();
    }
  });

  it("counts one deadline across every request a call makes", async () => {
    const t = await target();
    let execs = 0;
    fake.onExec = (call) => {
      execs += 1;
      return desktopOutput(call);
    };
    fake.stall = (method) => method === "GET";
    const error = await outcome(t.sandbox.desktop.screenshot({ timeoutMs: 500 }));
    expect(error).toMatchObject({ code: "timeout" });
    expect(execs).toBe(2);
    expect(fake.stalled).toEqual([`GET /v1/sandboxes/${t.sandbox.id}/files`]);
  });

  it("aborts a download partway through as aborted, not as a cut-off file", async () => {
    const t = await target();
    await t.sandbox.files.write("/w/c.bin", Buffer.alloc(10, 7));
    fake.downloadCut = { bytes: 3, finish: "hang" };
    expect(await outcome(t.sandbox.files.read("/w/c.bin", { timeoutMs: 300 }))).toMatchObject({
      code: "timeout",
    });
    const controller = new AbortController();
    const stream = await t.sandbox.files.stream("/w/c.bin", { signal: controller.signal });
    const failed = new Promise((resolve) => stream.once("error", resolve));
    await new Promise((resolve) => stream.once("data", resolve));
    controller.abort();
    expect(await failed).toMatchObject({ code: "aborted", retryable: false });
    await until(() => fake.downloadsClosed === 2);
  });

  it("leaves a stream it opened alone once the timeout for opening it has passed", async () => {
    const t = await target();
    const stream = await t.sandbox.files.stream("/w/b.txt", { timeoutMs: 300 });
    await new Promise((resolve) => setTimeout(resolve, 500));
    const chunks: Buffer[] = [];
    for await (const chunk of stream) chunks.push(chunk as Buffer);
    expect(Buffer.concat(chunks).toString()).toBe("content");
  });

  it("reports the caller's own timeout signal as aborted with its reason", async () => {
    const t = await target();
    fake.stall = () => true;
    const error = await outcome(t.sandbox.refresh({ signal: AbortSignal.timeout(20) }));
    expect(error).toMatchObject({ code: "aborted", cause: { name: "TimeoutError" } });
  });

  it.each([0, -1, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 31])(
    "refuses timeoutMs %s before sending anything",
    async (timeoutMs) => {
      const t = await target();
      let requests = 0;
      fake.stall = () => {
        requests += 1;
        return false;
      };
      expect(await outcome(t.sandbox.refresh({ timeoutMs }))).toMatchObject({
        code: "invalid_request",
      });
      expect(requests).toBe(0);
    }
  );
});
