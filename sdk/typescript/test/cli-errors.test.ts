import { readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { Readable } from "node:stream";
import { afterEach, describe, expect, it } from "vitest";
import { type Io, LOCAL_HELP, main } from "../src/cli.js";
import { ERROR_TABLE, errorsHelp, hint } from "../src/cli-errors.js";

type Case = {
  name: string;
  args: string[];
  catalog?: boolean;
  unreachable?: boolean;
  response?: { status: number; headers?: Record<string, string>; body: unknown };
  exit: number;
  error: { code: string; reason?: string; message?: string; hint: string; status?: number };
};

const fixture = (name: string) =>
  readFileSync(new URL(`./fixtures/${name}`, import.meta.url), "utf8");
const catalog = JSON.parse(fixture("commands.json")) as { commands: { name: string }[] };
const cases = (JSON.parse(fixture("cli-errors.json")) as { cases: Case[] }).cases;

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
  const stderr: string[] = [];
  const io: Io = {
    env: { KUMOBA_URL: url, KUMOBA_TOKEN: "t" },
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
      const lines = plain.stderr.split("\n").filter(Boolean);
      const tag = ` [${test.error.code}]`;
      if (test.error.message === undefined) {
        expect(lines[0]?.startsWith("kumoba: ") && lines[0].endsWith(tag)).toBe(true);
      } else {
        expect(lines[0]).toBe(`kumoba: ${test.error.message}${tag}`);
      }
      expect(lines.slice(1)).toEqual([`hint: ${test.error.hint}`]);

      const flagged = await attempt(test, ["--json", ...test.args]);
      expect(flagged.code).toBe(test.exit);
      expect(flagged.stderr.startsWith('{"error":{"code":')).toBe(true);
      expect(flagged.stderr.endsWith("}}\n")).toBe(true);
      const printed = JSON.parse(flagged.stderr) as { error: Record<string, unknown> };
      if (test.error.message === undefined) delete printed.error.message;
      expect(printed).toEqual({ error: test.error });
    });
  }

  it("prints the same help texts as the native CLI", () => {
    expect(`${LOCAL_HELP}\n`).toBe(fixture("cli-local-help.txt"));
    expect(errorsHelp()).toBe(fixture("cli-errors-help.txt"));
  });

  it("names only commands that exist in its hints", () => {
    const known = new Set([
      ...catalog.commands.map((command) => command.name),
      "help",
      "version",
      "<command>",
    ]);
    let named = 0;
    const texts = ERROR_TABLE.flatMap((entry) => [entry.next, entry.withoutId ?? ""]);
    for (const text of [...texts, errorsHelp()]) {
      for (const match of text.matchAll(/`kumoba ([^ `]+)/g)) {
        expect(known, text).toContain(match[1]);
        named += 1;
      }
    }
    expect(named).toBeGreaterThan(10);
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
