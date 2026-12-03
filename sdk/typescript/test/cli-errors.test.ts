import { readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { Readable } from "node:stream";
import { afterEach, describe, expect, it } from "vitest";
import { type Io, LOCAL_HELP, main } from "../src/cli.js";
import { type CommandSpec, missing, parseArgs, UsageError } from "../src/cli-args.js";
import { ERROR_TABLE, errorsHelp, hint, VERSION } from "../src/cli-errors.js";

type Case = {
  name: string;
  args: string[];
  env?: Record<string, string | null>;
  catalog?: boolean;
  unreachable?: boolean;
  hangup?: boolean;
  response?: { status: number; headers?: Record<string, string>; body: unknown };
  messagePrefix?: string;
  stderr?: string;
  neverShows?: string;
  exit: number;
  error: { code: string; reason?: string; message?: string; hint: string; status?: number };
  jsonHint?: string;
};

const fixture = (name: string) =>
  readFileSync(new URL(`./fixtures/${name}`, import.meta.url), "utf8");
const catalog = JSON.parse(fixture("commands.json")) as { commands: CommandSpec[] };
const cases = (
  JSON.parse(fixture("cli-errors.json").replaceAll("<version>", VERSION)) as { cases: Case[] }
).cases;

let servers: Server[] = [];

afterEach(async () => {
  await Promise.all(
    servers.map((server) => new Promise((resolve) => server.close(() => resolve(undefined))))
  );
  servers = [];
});

async function fakeDaemon(test: Case): Promise<string> {
  const server = createServer((request, response) => {
    request.resume();
    if (test.hangup) {
      request.socket.destroy();
      return;
    }
    if (request.url === "/v1/commands" && test.catalog !== false) {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ version: "fake", ...catalog }));
      return;
    }
    const reply = test.response ?? { status: 500, body: {} };
    response.writeHead(reply.status, reply.headers ?? {});
    response.end(typeof reply.body === "string" ? reply.body : JSON.stringify(reply.body));
  });
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return `http://127.0.0.1:${String((server.address() as AddressInfo).port)}`;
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
          expect(lines[0]?.endsWith(tag), plain.stderr).toBe(true);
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
