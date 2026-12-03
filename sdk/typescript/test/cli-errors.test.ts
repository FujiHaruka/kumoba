import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { type AddressInfo, createServer as createNetServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { createSecureContext, TLSSocket } from "node:tls";
import { fileURLToPath } from "node:url";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { type Io, LOCAL_HELP, main } from "../src/cli.js";
import { type CommandSpec, missing, parseArgs, UsageError } from "../src/cli-args.js";
import { connection } from "../src/cli-config.js";
import { ERROR_TABLE, errorsHelp, hint, VERSION } from "../src/cli-errors.js";
import { Http, shownUrl } from "../src/http.js";
import { resolveOptions } from "../src/kumoba.js";

type Case = {
  name: string;
  args: string[];
  env?: Record<string, string | null>;
  catalog?: boolean;
  bigCatalog?: boolean;
  unreachable?: boolean;
  hangup?:
    | boolean
    | "command"
    | "reset"
    | "tls"
    | "tls-garbage"
    | "upload-reset"
    | "cut"
    | "gone"
    | "shell-drop";
  response?: { status: number; headers?: Record<string, string>; body: unknown };
  messagePrefix?: string;
  messageSuffix?: string;
  stderr?: string;
  neverShows?: string;
  exit: number;
  error: { code: string; reason?: string; message?: string; hint: string; status?: number };
  jsonHint?: string;
};

const fixture = (name: string) =>
  readFileSync(new URL(`./fixtures/${name}`, import.meta.url), "utf8");
const catalog = JSON.parse(fixture("commands.json")) as { commands: CommandSpec[] };
const fixtures = fileURLToPath(new URL("./fixtures", import.meta.url));
const scratch = mkdtempSync(join(tmpdir(), "kumoba-cli-errors-"));
const bigFile = join(scratch, "big.bin");
writeFileSync(bigFile, Buffer.alloc(8 << 20, "x"));
const cases = (
  JSON.parse(
    fixture("cli-errors.json")
      .replaceAll("<version>", VERSION)
      .replaceAll("<fixtures>", fixtures)
      .replaceAll("<bigfile>", bigFile)
  ) as { cases: Case[] }
).cases;

afterAll(() => rmSync(scratch, { recursive: true, force: true }));

let servers: { close: (done: () => void) => void }[] = [];
let sockets = new Set<Socket>();

afterEach(async () => {
  for (const socket of sockets) socket.destroy();
  sockets = new Set();
  await Promise.all(
    servers.map((server) => new Promise((resolve) => server.close(() => resolve(undefined))))
  );
  servers = [];
});

async function fakeDaemon(test: Case): Promise<string> {
  const raw = new WeakMap<object, Socket>();
  const handler = (request: IncomingMessage, response: ServerResponse) => {
    const command = request.url !== "/v1/commands";
    const mode = test.hangup;
    if (command && mode === "upload-reset") {
      request.once("data", () => (request.socket as Socket).resetAndDestroy());
      return;
    }
    request.resume();
    if (mode === true || (command && (mode === "command" || mode === "tls"))) {
      request.on("end", () => request.socket.destroy());
      return;
    }
    if (command && mode === "reset") {
      request.on("end", () => (request.socket as Socket).resetAndDestroy());
      return;
    }
    if (command && mode === "tls-garbage") {
      request.on("end", () =>
        raw.get(request.socket)?.write("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
      );
      return;
    }
    if (command && mode === "cut") {
      response.writeHead(test.response?.status ?? 503, {
        "content-type": "application/json",
        "content-length": "100",
      });
      response.write("{", () => request.socket.destroy());
      return;
    }
    if (request.url === "/v1/commands" && test.catalog !== false) {
      response.writeHead(200, { "content-type": "application/json" });
      const padding = test.bigCatalog ? " ".repeat(16 * 1024 * 1024) : "";
      response.end(`${padding}${JSON.stringify({ version: "fake", ...catalog })}`);
      if (mode === "gone") http.close();
      return;
    }
    const reply = test.response ?? { status: 500, body: {} };
    response.writeHead(reply.status, reply.headers ?? {});
    response.end(typeof reply.body === "string" ? reply.body : JSON.stringify(reply.body));
  };
  const http = createServer(handler);
  http.on("upgrade", (_request: IncomingMessage, socket: Socket) => {
    if (test.hangup === "shell-drop") {
      socket.end(
        "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: kumoba-shell.v1\r\n\r\n"
      );
    } else {
      socket.end(
        "HTTP/1.1 503 X\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{"
      );
    }
  });
  const tls = typeof test.hangup === "string" && test.hangup.startsWith("tls");
  const secureContext = createSecureContext({
    cert: readFileSync(join(fixtures, "tls/server.pem")),
    key: readFileSync(join(fixtures, "tls/server-key.pem")),
  });
  const server = tls
    ? createNetServer((socket) => {
        const secure = new TLSSocket(socket, { isServer: true, secureContext });
        raw.set(secure, socket);
        http.emit("connection", secure);
      })
    : http;
  server.on("connection", (socket: Socket) => sockets.add(socket));
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = String((server.address() as AddressInfo).port);
  return tls ? `https://localhost:${port}` : `http://127.0.0.1:${port}`;
}

async function attempt(test: Case, args: string[]): Promise<{ code: number; stderr: string }> {
  const url = test.unreachable ? "unix:///nonexistent/kumobad.sock" : await fakeDaemon(test);
  const env: NodeJS.ProcessEnv = { KUMOBA_URL: url, KUMOBA_TOKEN: "t" };
  for (const [name, value] of Object.entries(test.env ?? {})) {
    if (value === null) delete env[name];
    else env[name] = value;
  }
  const stderr: string[] = [];
  const io: Io = {
    env,
    home: () => "/nonexistent-home",
    stdout: () => {},
    stderr: (chunk) => stderr.push(String(chunk)),
    stdin: () => Buffer.alloc(0),
    stdinIsTty: true,
    stdoutIsTty: false,
    open: () => {},
    terminal: {
      input: Readable.from([]),
      isTty: false,
      setRaw: () => {},
      size: () => undefined,
      onResize: () => () => {},
      release: () => {},
    },
  };
  const code = await main(args, io);
  return { code, stderr: stderr.join("") };
}

describe("CLI errors", () => {
  for (const test of cases) {
    it(test.name, async () => {
      const plain = await attempt(test, test.args);
      expect(plain.code).toBe(test.exit);
      if (test.stderr !== undefined) {
        expect(plain.stderr).toBe(test.stderr);
      } else {
        const lines = plain.stderr.split("\n");
        const tag = ` [${test.error.code}]`;
        if (test.error.message !== undefined) {
          expect(lines[0]).toBe(`kumoba: ${test.error.message}${tag}`);
        } else if (test.messagePrefix !== undefined) {
          expect(lines[0]?.startsWith(`kumoba: ${test.messagePrefix}`), plain.stderr).toBe(true);
          expect(lines[0]?.endsWith(`${test.messageSuffix ?? ""}${tag}`), plain.stderr).toBe(true);
        } else {
          throw new Error("give message, messagePrefix or stderr");
        }
        expect(lines.slice(1)).toEqual([`hint: ${test.error.hint}`, ""]);
      }

      const flagged = await attempt(test, ["--json", ...test.args]);
      expect(flagged.code).toBe(test.exit);
      if (test.neverShows !== undefined) {
        expect(plain.stderr).not.toContain(test.neverShows);
        expect(flagged.stderr).not.toContain(test.neverShows);
      }
      expect(flagged.stderr.startsWith('{"error":{"code":')).toBe(true);
      expect(flagged.stderr.endsWith("}}\n")).toBe(true);
      const printed = JSON.parse(flagged.stderr) as { error: Record<string, unknown> };
      if (test.messagePrefix !== undefined) {
        expect(String(printed.error.message).startsWith(test.messagePrefix)).toBe(true);
        expect(String(printed.error.message).endsWith(test.messageSuffix ?? "")).toBe(true);
        delete printed.error.message;
      }
      const expected = {
        ...test.error,
        ...(test.jsonHint === undefined ? {} : { hint: test.jsonHint }),
      };
      expect(printed).toEqual({ error: expected });
    });
  }

  it("prints the same help texts as the native CLI", () => {
    expect(`${LOCAL_HELP}\n`).toBe(fixture("cli-local-help.txt"));
    expect(errorsHelp()).toBe(fixture("cli-errors-help.txt"));
  });

  it("names only command lines that parse, on a host and on a fleet", () => {
    const refusedByAFleet = ["info", "drain", "undrain"];
    const texts = [errorsHelp()];
    for (const entry of ERROR_TABLE) {
      const failure = {
        exit: 1,
        code: entry.code,
        message: "x",
        ...(entry.reason === undefined ? {} : { reason: entry.reason }),
      };
      for (const id of ["sbx-1", undefined]) {
        texts.push(
          hint(failure, {
            command: "events",
            tokenSource: "KUMOBA_TOKEN",
            ...(id === undefined ? {} : { id }),
          }) ?? ""
        );
      }
    }
    let checked = 0;
    for (const text of texts) {
      const quoted = text.split("`").filter((_, index) => index % 2 === 1);
      for (const line of quoted.filter((each) => each.startsWith("kumoba "))) {
        const tokens = line
          .replaceAll("<command>", "events")
          .replaceAll("<id>", "sbx-1")
          .split(" ")
          .slice(1);
        const name = tokens[0] as string;
        checked += 1;
        if (name === "help" || name === "version") continue;
        expect(refusedByAFleet, `a fleet refuses ${line}`).not.toContain(name);
        const spec = catalog.commands.find((command) => command.name === name);
        expect(spec, line).toBeDefined();
        const parsed = parseArgs(spec as CommandSpec, tokens.slice(1), () => Buffer.alloc(0));
        if (!parsed.help) expect(missing(spec as CommandSpec, parsed), line).toEqual([]);
      }
    }
    expect(checked).toBeGreaterThan(20);
  });

  it("suggests -- for a stray program without echoing values", () => {
    const spec = {
      name: "run",
      summary: "",
      method: "POST",
      path: "/v1/run",
      positional: [],
      rest: "argv",
      input: "json",
      output: "events",
      in: { argv: "body", secrets: "body", env: "body" },
      inputSchema: {
        type: "object",
        required: ["argv"],
        properties: {
          argv: { type: "array", items: { type: "string" } },
          env: { type: "object", additionalProperties: { type: "string" } },
          secrets: { type: "array", items: { type: "object" } },
        },
      },
    } satisfies CommandSpec;
    const tokens = ["--secrets", '[{"value":"s3cret"}]', "env=A=1", "--output=out", "echo", "it's"];
    expect(() => parseArgs(spec, tokens)).toThrow(
      expect.objectContaining({
        message: "run takes no positional value, got echo",
        suggestion: "did you mean `kumoba run --secrets ... env=... --output=out -- echo ...`?",
      })
    );
    expect(parseArgs(spec, ["--output=x.bin", "--", "ls"]).output).toBe("x.bin");
  });

  it("never echoes a secret from JSON it cannot parse", () => {
    const spec = catalog.commands.find((command) => command.name === "set-secrets") as CommandSpec;
    for (const tokens of [
      ["sbx-1", 'secrets=[{"value": s3cret}]'],
      ["--args", '{"id": "sbx-1", "secrets": [{"value": s3cret}]}'],
    ]) {
      expect(() => parseArgs(spec, tokens)).toThrow(UsageError);
      try {
        parseArgs(spec, tokens);
      } catch (error) {
        expect((error as Error).message).not.toContain("s3cret");
      }
    }
  });

  it("takes the default paths from the user record when HOME is unset", () => {
    const user = () => "/home/user";
    const url = (env: NodeJS.ProcessEnv) => connection({ KUMOBA_TOKEN: "t", ...env }, user).url;
    expect(url({})).toBe("unix:///home/user/.kumoba/kumobad.sock");
    expect(url({ HOME: "" })).toBe("unix:///home/user/.kumoba/kumobad.sock");
    expect(url({ HOME: "/h" })).toBe("unix:///h/.kumoba/kumobad.sock");
    expect(url({ KUMOBA_HOME: "/k" })).toBe("unix:///k/kumobad.sock");
    expect(() => connection({ KUMOBA_TOKEN: "t" }, () => "")).toThrow(
      "cannot find the home directory: set KUMOBA_HOME"
    );
  });

  it("shows a URL without its user, password, path or query", () => {
    for (const [given, shown] of [
      ["https://user:pw@host:7788/x?token=t#f", "https://host:7788"],
      ["http://127.0.0.1:7788", "http://127.0.0.1:7788"],
      ["https://[fd00::1]:7788/", "https://[fd00::1]:7788"],
      ["unix:///home/me/.kumoba/kumobad.sock", "unix:///home/me/.kumoba/kumobad.sock"],
      ["user:pw@host", "..."],
      ["ftp://x", "ftp://x"],
      ["HTTPS://LOCALHOST:7788", "https://localhost:7788"],
      ["https://u:p/S3CRET@host:7788", "https://..."],
      ["https://u:p?S3CRET@host:7788", "https://..."],
      ["https://u:p#S3CRET@host:7788", "https://..."],
      ["https://u:p@S3CRET@host:7788", "https://host:7788"],
      ["https://S3/CRET@host:7788", "https://..."],
      ["https://u:S3CRET@", "https://..."],
      ["not a url", "..."],
      ["s3 cret://u:p@host", "..."],
    ] as const) {
      expect(shownUrl(given), given).toBe(shown);
      expect(shownUrl(given), given).not.toContain("S3");
    }
  });

  it("never shows a password from the URL in the SDK's errors", () => {
    const message = (call: () => unknown) => {
      try {
        call();
      } catch (error) {
        return (error as Error).message;
      }
      return "";
    };
    for (const url of ["http://u:p@S3CRET@127.0.0.1:1", "http://u:S3CRET@127.0.0.1:1"]) {
      const env = { KUMOBA_URL: url, KUMOBA_TOKEN: "t", KUMOBA_CA_FILE: "/x" };
      const text = message(() => resolveOptions({ env }));
      expect(text).toContain("the URL is http://127.0.0.1:1:");
      expect(text).not.toContain("S3");
    }
    for (const url of ["http://u:p/S3CRET@x", "http://u:p?S3CRET@x", "http://u:p#S3CRET@x"]) {
      const text = message(() => new Http(url, "t"));
      expect(text).toBe("Invalid kumobad URL: http://...");
    }
    const far = message(() => new Http("http://u:S3CRET@192.168.1.20:7788", "t"));
    expect(far).toContain("kumobad URL http://192.168.1.20:7788 would send");
    expect(far).not.toContain("S3");
  });

  it("never shows a placeholder when the command had no id", () => {
    for (const entry of ERROR_TABLE) {
      const failure = {
        exit: 1,
        code: entry.code,
        message: "x",
        ...(entry.reason === undefined ? {} : { reason: entry.reason }),
      };
      const text = hint(failure, { command: "run", tokenSource: "KUMOBA_TOKEN" });
      expect(text, entry.code).not.toContain("<");
    }
  });

  it("lists every code offline with help errors", async () => {
    const out: string[] = [];
    const io = {
      env: { KUMOBA_URL: "unix:///nonexistent/kumobad.sock", KUMOBA_TOKEN: "t" },
      stdout: (chunk: string | Uint8Array) => out.push(String(chunk)),
      stderr: () => {},
    } as unknown as Io;
    expect(await main(["help", "errors"], io)).toBe(0);
    expect(out.join("")).toBe(errorsHelp());
  });
});
