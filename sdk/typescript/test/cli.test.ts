import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { type Io, main, owedNote } from "../src/cli.js";
import { type CommandSpec, parseArgs } from "../src/cli-args.js";
import { Kumoba } from "../src/index.js";
import { encodeFrame, FrameParser } from "../src/terminal.js";
import { type FakeKumobad, startFakeKumobad } from "./fake-kumobad.js";

const catalog = JSON.parse(
  readFileSync(new URL("./fixtures/commands.json", import.meta.url), "utf8")
) as { commands: CommandSpec[] };
const spec = (name: string) =>
  catalog.commands.find((command) => command.name === name) as CommandSpec;

let fake: FakeKumobad;
let out: Buffer[];
let err: string[];
let opened: string[];
let stdin: Buffer | undefined;

const io = (env: NodeJS.ProcessEnv = { KUMOBA_URL: fake.url, KUMOBA_TOKEN: fake.token }): Io => ({
  env,
  stdout: (chunk) => out.push(Buffer.from(chunk)),
  stderr: (chunk) => err.push(String(chunk)),
  stdin: () => stdin ?? Buffer.alloc(0),
  stdinIsTty: stdin === undefined,
  stdoutIsTty: false,
  open: (url) => opened.push(url),
  terminal: {
    input: Readable.from(stdin === undefined ? [] : [stdin]),
    isTty: false,
    setRaw: () => {},
    size: () => undefined,
    onResize: () => () => {},
    release: () => {},
  },
});
const text = () => Buffer.concat(out).toString("utf8");

beforeEach(async () => {
  fake = await startFakeKumobad();
  out = [];
  err = [];
  opened = [];
  stdin = undefined;
});

afterEach(async () => {
  await fake.close();
});

describe("terminal frames", () => {
  it("round-trip in any chunking", () => {
    const frames = [
      { type: "data", data: Buffer.from("ls -la\r") },
      { type: "resize", rows: 40, cols: 120 },
      { type: "eof" },
      { type: "exit", code: -1 },
    ] as const;
    const wire = Buffer.concat(frames.map((frame) => encodeFrame(frame)));
    const parser = new FrameParser();
    const seen = [...wire].flatMap((byte) => parser.push(Buffer.from([byte])));
    expect(seen).toEqual(frames);
  });

  it("rejects unknown frames", () => {
    expect(() => new FrameParser().push(Buffer.from([9, 0, 0, 0, 0]))).toThrow(/invalid/);
  });
});

describe("argument parsing", () => {
  it("maps positionals, flags, key=value pairs and the trailing list", () => {
    const parsed = parseArgs(spec("exec"), [
      "sbx-1",
      "--timeout-ms",
      "5000",
      "env=A=1",
      "--env",
      "B=2",
      "--",
      "python3",
      "-c",
      "print(1)",
    ]);
    expect(parsed.values).toEqual({
      id: "sbx-1",
      timeoutMs: 5000,
      env: { A: "1", B: "2" },
      argv: ["python3", "-c", "print(1)"],
    });
  });

  it("builds nested objects from dotted keys and checks enums and types", () => {
    const parsed = parseArgs(spec("create"), [
      "--image",
      "test",
      "--network.mode",
      "allowlist",
      "network.hosts=a.com,b.com",
      "--memory-mib=512",
    ]);
    expect(parsed.values).toEqual({
      image: "test",
      network: { mode: "allowlist", hosts: ["a.com", "b.com"] },
      memoryMib: 512,
    });
    expect(() => parseArgs(spec("create"), ["--network.mode", "sometimes"])).toThrow(/one of/);
    expect(() => parseArgs(spec("create"), ["--cpu", "two"])).toThrow(/integer/);
    expect(() => parseArgs(spec("create"), ["--nope", "1"])).toThrow(/unknown option/);
  });

  it("takes a boolean flag without a value", () => {
    const parsed = parseArgs(spec("update"), [
      "sbx-1",
      "--network.mode",
      "allowlist",
      "--network.hosts",
      "pypi.org",
      "--drop-unreachable-secrets",
    ]);
    expect(parsed.values).toMatchObject({
      network: { mode: "allowlist", hosts: ["pypi.org"] },
      dropUnreachableSecrets: true,
    });
  });

  it("checks strings against the schema's pattern and lists against minItems", () => {
    const parsed = parseArgs(spec("list"), ["--label", "task:fix-tests", "label=url:http://x:1"]);
    expect(parsed.values).toEqual({ label: ["task:fix-tests", "url:http://x:1"] });
    for (const malformed of [":v", "task"]) {
      expect(() => parseArgs(spec("list"), ["--label", malformed])).toThrow(
        new RegExp(`^label must look like task:fix-tests, got ${malformed}$`)
      );
    }
    expect(() => parseArgs(spec("list"), ["--label", "task=fix-tests"])).toThrow(
      /^label must look like task:fix-tests$/
    );
    for (const tokens of [
      ["--label", ""],
      ["--label", " , "],
      ["--label", "[]"],
      ["--args", '{"label":[]}'],
    ]) {
      expect(() => parseArgs(spec("list"), tokens)).toThrow(/^label /);
    }
    expect(parseArgs(spec("list"), ["--args", '{"label":["task:x"]}']).values).toEqual({
      label: ["task:x"],
    });
    expect(parseArgs(spec("create"), ["network.hosts="]).values).toEqual({
      network: { hosts: [] },
    });
  });

  it("takes address, range and port entries in a host list", () => {
    expect(
      parseArgs(spec("create"), [
        "--network.hosts",
        "10.20.0.0/16,git.example.com:7999,[2001:db8::/32]:443",
      ]).values
    ).toEqual({
      network: { hosts: ["10.20.0.0/16", "git.example.com:7999", "[2001:db8::/32]:443"] },
    });
    expect(parseArgs(spec("create"), ["--network.hosts", '["[2001:db8::7]:8443"]']).values).toEqual(
      { network: { hosts: ["[2001:db8::7]:8443"] } }
    );
  });
});

describe("kumoba CLI", () => {
  it("lists the daemon's commands", async () => {
    expect(await main([], io())).toBe(0);
    expect(text()).toContain("Commands served by kumobad fake");
    expect(text()).toMatch(/ {2}exec {13}Run a command/);
  });

  it("prints a command's arguments from its schema", async () => {
    expect(await main(["exec", "--help"], io())).toBe(0);
    expect(text()).toContain("kumoba exec <id> [--flag value | key=value ...] -- <argv...>");
    expect(text()).toContain("--timeout-ms <integer>");
  });

  it("creates with -q, then streams exec output and returns the guest's exit code", async () => {
    expect(await main(["create", "--image", "test", "-q"], io())).toBe(0);
    const id = text().trim();
    expect(fake.sandboxes.has(id)).toBe(true);
    out = [];
    fake.onExec = () => ({ stdout: "hello\n", stderr: "warn\n", exitCode: 7 });
    expect(await main(["exec", id, "--", "sh", "-c", "exit 7"], io())).toBe(7);
    expect(text()).toBe("hello\n");
    expect(err.join("")).toBe("warn\n");
    expect(fake.execs.at(-1)).toMatchObject({ sandboxId: id, argv: ["sh", "-c", "exit 7"] });
  });

  it("creates a started sandbox with --start and reads the running capacity", async () => {
    fake.maxRunning = 1;
    expect(
      await main(["create", "--image", "test", "--start", "-q", "--wait-ms", "2000"], io())
    ).toBe(0);
    expect(fake.createBodies.at(-1)).toMatchObject({ start: true, waitMs: 2000 });
    out = [];
    expect(await main(["capacity"], io())).toBe(0);
    expect(JSON.parse(text())).toEqual({
      running: 1,
      maxRunning: 1,
      draining: false,
      drainStrict: false,
    });
    expect(await main(["create", "--image", "test", "--start", "-q"], io())).not.toBe(0);
    expect(err.join("")).toContain("capacity");
    expect(fake.sandboxes.size).toBe(1);
  });

  it("drains with --strict and undrains", async () => {
    expect(await main(["drain", "--strict"], io())).toBe(0);
    expect(JSON.parse(text())).toEqual({ draining: true, strict: true });
    expect(fake.draining).toEqual({ strict: true });
    out = [];
    expect(await main(["undrain"], io())).toBe(0);
    expect(fake.draining).toBeUndefined();
  });

  it("prunes one host of a fleet with --host", async () => {
    expect(
      await main(["prune-stopped", "--older-than-ms", "0", "--dry-run", "--host", "h1"], io())
    ).toBe(0);
    expect(fake.pruneQueries).toEqual(["?olderThanMs=0&dryRun=true&host=h1"]);
  });

  it("prints the host's info", async () => {
    expect(await main(["info"], io())).toBe(0);
    expect(JSON.parse(text())).toMatchObject({ hostId: "3f9a0c2e7b1d4e65", labels: { zone: "a" } });
  });

  it("runs a one-shot command through /v1/run", async () => {
    fake.onExec = () => ({ stdout: "aarch64\n", exitCode: 0 });
    expect(await main(["run", "--image", "test", "--", "uname", "-m"], io())).toBe(0);
    expect(text()).toBe("aarch64\n");
    expect(fake.execs.at(-1)).toMatchObject({
      sandboxId: "run",
      argv: ["uname", "-m"],
      image: "test",
    });
  });

  it("writes a file from stdin and reads it back", async () => {
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    stdin = Buffer.from("from stdin");
    expect(await main(["write-file", sandbox.id, "--path", "/tmp/a.txt"], io())).toBe(0);
    stdin = undefined;
    out = [];
    expect(await main(["read-file", sandbox.id, "path=/tmp/a.txt"], io())).toBe(0);
    expect(text()).toBe("from stdin");
  });

  it("fails read-file when the download ends before the declared size", async () => {
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    fake.sandboxes.get(sandbox.id)?.files.set("/tmp/a.bin", Buffer.alloc(10, 1));
    fake.downloadCut = { bytes: 3, finish: "end" };
    expect(await main(["read-file", sandbox.id, "path=/tmp/a.bin"], io())).toBe(1);
    expect(err.join("")).toMatch(/3 of 10 bytes/);
    const directory = mkdtempSync(join(tmpdir(), "kumoba-cli-"));
    const file = join(directory, "a.bin");
    try {
      fake.downloadCut = { bytes: 3, finish: "abort" };
      expect(await main(["read-file", sandbox.id, "path=/tmp/a.bin", "-o", file], io())).toBe(1);
      expect(existsSync(file)).toBe(false);
      fake.downloadCut = undefined;
      expect(await main(["read-file", sandbox.id, "path=/tmp/a.bin", "-o", file], io())).toBe(0);
      expect(readFileSync(file)).toEqual(Buffer.alloc(10, 1));
      fake.downloadCut = { bytes: 3, finish: "hang" };
      const missing = join(directory, "no-such-dir", "a.bin");
      expect(await main(["read-file", sandbox.id, "path=/tmp/a.bin", "-o", missing], io())).toBe(2);
      expect(err.join("")).toContain(`kumoba: cannot write ${missing}: `);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("opens a returned url with --open", async () => {
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    const args = ["expose", sandbox.id, "--port", "8080", "--ttl-seconds", "60", "--open"];
    expect(await main(args, io())).toBe(0);
    expect(opened).toEqual(["http://127.0.0.1:7789/v1/preview/token-8080/"]);
    opened = [];
    fake.previewUrl = null;
    expect(await main(args, io())).toBe(1);
    expect(err.join("")).toContain("no browser URL");
    expect(opened).toEqual([]);
  });

  it("relays a shell through the upgraded connection and returns its exit status", async () => {
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    stdin = Buffer.from("echo hi\n");
    expect(await main(["shell", sandbox.id], io())).toBe(3);
    expect(text()).toBe("ECHO HI\n");
  });

  it("says a shell may have run when its connection ends before the shell exits", async () => {
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    fake.shellDrop = true;
    stdin = Buffer.from("echo hi\n");
    expect(await main(["shell", sandbox.id], io())).toBe(1);
    expect(err.join("")).toContain(
      "kumoba: the shell connection ended before the shell exited [protocol]\nhint: the command may have run"
    );
  });

  it("relays a shell over https to a daemon that requires a client certificate", async () => {
    const fixture = (name: string) => new URL(`./fixtures/tls/${name}`, import.meta.url).pathname;
    const sandbox = await new Kumoba({ url: fake.url, token: fake.token }).create({
      image: "test",
    });
    const env = {
      KUMOBA_URL: fake.mtlsUrl,
      KUMOBA_TOKEN: fake.token,
      KUMOBA_CA_FILE: fixture("ca.pem"),
      KUMOBA_CERT_FILE: fixture("client.pem"),
      KUMOBA_KEY_FILE: fixture("client-key.pem"),
    };
    stdin = Buffer.from("echo hi\n");
    expect(await main(["shell", sandbox.id], io(env))).toBe(3);
    expect(text()).toBe("ECHO HI\n");
    out = [];
    const { KUMOBA_CERT_FILE: _cert, KUMOBA_KEY_FILE: _key, ...withoutIdentity } = env;
    expect(await main(["images"], io(withoutIdentity))).toBe(3);
    expect(err.join("")).toContain("Cannot reach kumobad at https://127.0.0.1:");
    expect(fake.tlsRefusals).toEqual(["no client certificate"]);
  });

  it("lists by label and refuses a malformed label filter before asking the daemon", async () => {
    expect(
      await main(["create", "--image", "test", "--labels", "task=fix-tests", "-q"], io())
    ).toBe(0);
    const id = text().trim();
    expect(await main(["create", "--image", "test", "--labels", "task=other", "-q"], io())).toBe(0);
    out = [];
    expect(await main(["list", "--label", "task:fix-tests", "-q"], io())).toBe(0);
    expect(text().trim()).toBe(id);
    out = [];
    expect(await main(["list", "--label", "task=fix-tests", "-q"], io())).toBe(2);
    expect(text()).toBe("");
    expect(err.join("")).toContain("label must look like task:fix-tests");
    for (const tokens of [
      ["--label", ""],
      ["--label", "[]"],
      ["--args", '{"label":[]}'],
    ]) {
      expect(await main(["list", ...tokens, "-q"], io())).toBe(2);
    }
    expect(text()).toBe("");
    expect(fake.listFilters).toEqual([["task:fix-tests"]]);
  });

  it("says on stderr when -q prints only part of the matching sandboxes", async () => {
    for (let index = 0; index < 2; index += 1) {
      expect(await main(["create", "--image", "test", "--labels", "job=q", "-q"], io())).toBe(0);
    }
    out = [];
    expect(await main(["list", "--label", "job:q", "--limit", "1", "-q"], io())).toBe(0);
    expect(text().trim().split("\n")).toHaveLength(1);
    expect(err.join("")).toContain("--limit");
    out = [];
    err = [];
    expect(await main(["list", "--label", "job:q", "-q"], io())).toBe(0);
    expect(text().trim().split("\n")).toHaveLength(2);
    expect(err).toEqual([]);
  });

  it("separates usage errors, daemon errors and an unreachable daemon", async () => {
    expect(await main(["exec"], io())).toBe(2);
    expect(err.join("")).toContain("missing id, argv");
    expect(await main(["teleport"], io())).toBe(2);
    expect(await main(["get", "missing"], io())).toBe(1);
    const unreachable = io({ KUMOBA_URL: "unix:///nonexistent/kumobad.sock", KUMOBA_TOKEN: "t" });
    expect(await main(["images"], unreachable)).toBe(3);
    expect(err.join("")).toContain("start it with `kumobad`");
  });
});

describe("pages hosts still owe", () => {
  it("names the hosts that did not answer and the cursor to resume with", () => {
    expect(
      owedNote({ entries: [], truncated: false, nextCursor: "c1", unavailableHosts: ["h2"] })
    ).toBe("h2 did not answer; pass --cursor c1 later to read what they still owe");
    expect(owedNote({ sandboxes: [], truncated: true, unavailableHosts: ["h2", "h3"] })).toBe(
      "h2, h3 did not answer, so this is incomplete"
    );
    expect(owedNote({ entries: [], nextCursor: "c" })).toBeUndefined();
  });
});
