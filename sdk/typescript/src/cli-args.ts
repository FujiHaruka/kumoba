import { readFileSync } from "node:fs";
import { closest, plainWord as plain } from "./cli-errors.js";

export type JsonSchema = {
  type?: string | string[];
  enum?: unknown[];
  items?: JsonSchema;
  properties?: Record<string, JsonSchema>;
  additionalProperties?: unknown;
  required?: string[];
  description?: string;
  default?: unknown;
  pattern?: string;
  examples?: unknown[];
  minItems?: number;
};

export type CommandSpec = {
  name: string;
  summary: string;
  method: string;
  path: string;
  positional: string[];
  rest: string | null;
  input: "none" | "json" | "bytes";
  output: "json" | "events" | "bytes" | "terminal";
  in: Record<string, "path" | "query" | "body" | "bytes">;
  inputSchema: JsonSchema;
};

export type Catalog = { version: string; commands: CommandSpec[] };

export type Parsed = {
  values: Record<string, unknown>;
  bytes?: Buffer;
  help: boolean;
  quiet: boolean;
  json: boolean;
  open: boolean;
  output?: string;
};

export class UsageError extends Error {
  constructor(
    message: string,
    readonly suggestion?: string
  ) {
    super(message);
  }
}

export const said = (token: string): string => (plain(token) ? token : "...");

export const saidPath = (path: string): string =>
  /^[A-Za-z0-9_./:-]{1,4096}$/.test(path) ? path : "...";

const secret = (name: string): boolean => {
  const head = (name.split(".")[0] ?? "").replace(/[^A-Za-z0-9]/g, "").toLowerCase();
  return head === "env" || head === "secrets";
};

const shown = (name: string, value: string): string =>
  secret(name) || !plain(value) ? `${name}=...` : `${name}=${value}`;

const got = (name: string, value: string): string =>
  secret(name) || !plain(value) ? "" : `, got ${value}`;

const notJson = (name: string): UsageError => new UsageError(`${name}: not valid JSON`);

export function quote(token: string): string {
  if (/^[A-Za-z0-9_@%+=:,./-]+$/.test(token)) return token;
  return `'${token.replaceAll("'", "'\\''")}'`;
}

export const camel = (name: string): string =>
  name.replace(/-([a-z0-9])/g, (_, letter: string) => letter.toUpperCase());

export const kebab = (name: string): string =>
  name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);

export function types(schema: JsonSchema): string[] {
  if (typeof schema.type === "string") return [schema.type];
  if (Array.isArray(schema.type)) return schema.type;
  return schema.enum ? ["string"] : [];
}

const primary = (schema: JsonSchema): string =>
  types(schema).find((kind) => kind !== "null") ?? "string";

function property(root: JsonSchema, path: string[]): JsonSchema | undefined {
  let schema: JsonSchema | undefined = root;
  for (const name of path) schema = schema?.properties?.[name];
  return schema;
}

export function readSource(value: string, stdin: () => Buffer): Buffer {
  if (value === "@-") return stdin();
  if (value.startsWith("@@")) return Buffer.from(value.slice(1));
  if (value.startsWith("@")) {
    try {
      return readFileSync(value.slice(1));
    } catch (error) {
      const path = value.slice(1);
      const why = (error as Error).message.split(", ")[0] ?? "";
      throw new UsageError(`cannot read ${saidPath(path)}: ${why}`);
    }
  }
  return Buffer.from(value);
}

const TRUE_WORDS = ["true", "1", "yes"];
const FALSE_WORDS = ["false", "0", "no"];
const BOOLEAN_WORDS = [...TRUE_WORDS, ...FALSE_WORDS];

function scalar(schema: JsonSchema, raw: string, name: string): unknown {
  if (raw === "null" && types(schema).includes("null")) return null;
  const invalid = (kind: string) => new UsageError(`${name} must be ${kind}${got(name, raw)}`);
  switch (primary(schema)) {
    case "integer":
      if (!/^-?\d+$/.test(raw)) throw invalid("an integer");
      return Number(raw);
    case "number":
      if (raw.trim() === "" || Number.isNaN(Number(raw))) throw invalid("a number");
      return Number(raw);
    case "boolean":
      if (TRUE_WORDS.includes(raw)) return true;
      if (FALSE_WORDS.includes(raw)) return false;
      throw invalid("true or false");
    default:
      if (schema.enum && !schema.enum.includes(raw)) {
        throw new UsageError(`${name} must be one of ${schema.enum.map(String).join(", ")}`);
      }
      if (schema.pattern !== undefined && !new RegExp(schema.pattern, "u").test(raw)) {
        const example = schema.examples?.[0];
        const expected =
          typeof example === "string" ? `look like ${example}` : `match ${schema.pattern}`;
        throw new UsageError(`${name} must ${expected}${got(name, raw)}`);
      }
      return raw;
  }
}

function parseJson(raw: string, name: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    throw notJson(name);
  }
}

function coerce(
  schema: JsonSchema,
  raw: string,
  name: string,
  current: unknown,
  stdin: () => Buffer
): unknown {
  const kind = primary(schema);
  if (kind === "object" && !raw.startsWith("@") && !raw.trimStart().startsWith("{")) {
    const split = raw.indexOf("=");
    if (split < 0) throw new UsageError(`${name} takes JSON or key=value pairs${got(name, raw)}`);
    const base = current && typeof current === "object" ? (current as Record<string, unknown>) : {};
    return {
      ...base,
      [raw.slice(0, split)]: readSource(raw.slice(split + 1), stdin).toString("utf8"),
    };
  }
  const text = readSource(raw, stdin).toString("utf8");
  if (kind === "array") {
    if (text.trimStart().startsWith("[")) return parseJson(text, name);
    const items = schema.items ?? {};
    if (["object", "array"].includes(primary(items))) {
      throw new UsageError(`${name} takes a JSON array`);
    }
    const existing = Array.isArray(current) ? current : [];
    const parts = text
      .split(/[,\n]/)
      .map((part) => part.trim())
      .filter(Boolean);
    return [...existing, ...parts.map((part) => scalar(items, part, name))];
  }
  if (kind === "object") return parseJson(text, name);
  return scalar(schema, text, name);
}

function insert(values: Record<string, unknown>, path: string[], value: unknown): void {
  let target = values;
  for (const name of path.slice(0, -1)) {
    const next = target[name];
    if (!next || typeof next !== "object" || Array.isArray(next)) target[name] = {};
    target = target[name] as Record<string, unknown>;
  }
  target[path[path.length - 1] as string] = value;
}

function get(values: Record<string, unknown>, path: string[]): unknown {
  let target: unknown = values;
  for (const name of path) {
    if (!target || typeof target !== "object") return undefined;
    target = (target as Record<string, unknown>)[name];
  }
  return target;
}

function shortList(
  schema: JsonSchema,
  values: Record<string, unknown>,
  prefix: string
): string | undefined {
  for (const [name, property] of Object.entries(schema.properties ?? {})) {
    const dotted = prefix === "" ? name : `${prefix}.${name}`;
    const value = values[name];
    if (Array.isArray(value)) {
      const min = property.minItems;
      if (min !== undefined && value.length < min) {
        return `${kebab(dotted)} needs at least ${String(min)} ${min === 1 ? "value" : "values"}`;
      }
    } else if (value && typeof value === "object") {
      const error = shortList(property, value as Record<string, unknown>, dotted);
      if (error !== undefined) return error;
    }
  }
  return undefined;
}

export function bytesField(spec: CommandSpec): string | undefined {
  return Object.entries(spec.in).find(([, place]) => place === "bytes")?.[0];
}

function argumentNames(schema: JsonSchema): string[] {
  const out: string[] = [];
  const walk = (node: JsonSchema, prefix: string) => {
    for (const [name, property] of Object.entries(node.properties ?? {})) {
      const dotted = `${prefix}${kebab(name)}`;
      walk(property, `${dotted}.`);
      out.push(dotted);
    }
  };
  walk(schema, "");
  return out.sort();
}

function unknownKey(spec: CommandSpec, key: string, shape: (name: string) => string) {
  const name = closest(key, argumentNames(spec.inputSchema));
  return name === undefined ? undefined : `did you mean \`${shape(name)}\`?`;
}

function extraPositional(
  spec: CommandSpec,
  tokens: readonly string[],
  at: number,
  echo: readonly string[],
  parsed: Parsed
): UsageError {
  const token = tokens[at] as string;
  const named = plain(token) ? token : undefined;
  const trailing =
    spec.rest && !tokens.includes("--")
      ? `did you mean \`${[
          "kumoba",
          spec.name,
          ...echo,
          "--",
          named ?? "...",
          ...(named !== undefined && at + 1 < tokens.length ? ["..."] : []),
        ]
          .map(quote)
          .join(" ")}\`?`
      : undefined;
  if (spec.positional.length > 0) {
    const takes = spec.positional.map((name) => `<${name}>`).join(" ");
    const what =
      named === undefined ? "unexpected positional value" : `unexpected argument ${named}`;
    return new UsageError(`${what}: ${spec.name} takes only ${takes}`, trailing);
  }
  const message =
    named === undefined
      ? `${spec.name} takes no positional value`
      : `${spec.name} takes no positional value, got ${named}`;
  if (trailing !== undefined) return new UsageError(message, trailing);
  const bytes = bytesField(spec);
  const guess = (spec.inputSchema.required ?? []).find(
    (name) => name !== spec.rest && name !== bytes && !(name in parsed.values)
  );
  return new UsageError(
    message,
    guess === undefined ? undefined : `did you mean \`${shown(kebab(guess), token)}\`?`
  );
}

export function parseArgs(
  spec: CommandSpec,
  tokens: readonly string[],
  stdin: () => Buffer = () => readFileSync(0)
): Parsed {
  const parsed: Parsed = { values: {}, help: false, quiet: false, json: false, open: false };
  const split = tokens.indexOf("--");
  const before = split < 0 ? tokens : tokens.slice(0, split);
  const rest = split < 0 ? undefined : tokens.slice(split + 1);
  const bytes = bytesField(spec);
  const echo: string[] = [];
  const pathOf = (key: string) => {
    const path = key.split(".").map(camel);
    return property(spec.inputSchema, path) ? path : undefined;
  };
  const set = (path: string[], raw: string) => {
    const name = path.join(".");
    if (name === bytes) {
      parsed.bytes = readSource(raw, stdin);
      return;
    }
    const schema = property(spec.inputSchema, path) as JsonSchema;
    insert(parsed.values, path, coerce(schema, raw, kebab(name), get(parsed.values, path), stdin));
  };
  let positional = 0;
  for (let index = 0; index < before.length; index += 1) {
    const token = before[index] as string;
    const next = () => {
      index += 1;
      const value = before[index];
      if (value === undefined) throw new UsageError(`${token} needs a value`);
      return value;
    };
    if (token === "--help" || token === "-h") {
      parsed.help = true;
      echo.push(token);
    } else if (token === "--quiet" || token === "-q") {
      parsed.quiet = true;
      echo.push(token);
    } else if (token === "--json") {
      parsed.json = true;
      echo.push(token);
    } else if (token === "--open") {
      parsed.open = true;
      echo.push(token);
    } else if (token === "--output" || token === "-o") {
      if (before[index + 1] === undefined) throw new UsageError("--output needs a file path");
      parsed.output = next();
      echo.push(token, said(parsed.output));
    } else if (token.startsWith("--output=")) {
      parsed.output = token.slice("--output=".length);
      echo.push(`--output=${said(parsed.output)}`);
    } else if (token === "--args") {
      if (before[index + 1] === undefined) throw new UsageError("--args needs a JSON object");
      const object = parseJson(readSource(next(), stdin).toString("utf8"), "--args");
      if (!object || typeof object !== "object" || Array.isArray(object)) {
        throw new UsageError("--args must be a JSON object");
      }
      Object.assign(parsed.values, object);
      echo.push(token, "...");
    } else if (token.startsWith("--")) {
      const flag = token.slice(2);
      const eq = flag.indexOf("=");
      const key = eq < 0 ? flag : flag.slice(0, eq);
      const path = pathOf(key);
      if (!path) {
        throw new UsageError(
          plain(key) ? `unknown option --${key}` : "unknown option",
          unknownKey(spec, key, (name) => `--${name}`)
        );
      }
      const schema = property(spec.inputSchema, path) as JsonSchema;
      let raw: string;
      if (eq >= 0) {
        raw = flag.slice(eq + 1);
        echo.push(`--${key}=...`);
      } else if (
        primary(schema) === "boolean" &&
        !BOOLEAN_WORDS.includes(before[index + 1] as string)
      ) {
        raw = "true";
        echo.push(token);
      } else {
        raw = next();
        echo.push(token, "...");
      }
      set(path, raw);
    } else {
      const eq = token.indexOf("=");
      const path = eq > 0 ? pathOf(token.slice(0, eq)) : undefined;
      if (path) {
        set(path, token.slice(eq + 1));
        echo.push(`${token.slice(0, eq)}=...`);
      } else {
        const name = spec.positional[positional];
        if (!name) {
          const key = eq > 0 ? token.slice(0, eq) : "";
          if (/^[A-Za-z][A-Za-z0-9._-]{0,63}$/.test(key)) {
            const value = token.slice(eq + 1);
            throw new UsageError(
              `unknown argument ${key}`,
              unknownKey(spec, key, (known) => shown(known, secret(key) ? "..." : value))
            );
          }
          throw extraPositional(spec, tokens, index, echo, parsed);
        }
        positional += 1;
        set([name], token);
        echo.push(said(token));
      }
    }
  }
  if (rest) {
    if (!spec.rest) throw new UsageError("this command takes no arguments after --");
    parsed.values[spec.rest] = [...rest];
  }
  const short = parsed.help ? undefined : shortList(spec.inputSchema, parsed.values, "");
  if (short !== undefined) throw new UsageError(short);
  return parsed;
}

export function missing(spec: CommandSpec, parsed: Parsed): string[] {
  const bytes = bytesField(spec);
  return (spec.inputSchema.required ?? []).filter((name) =>
    name === bytes ? parsed.bytes === undefined : !(name in parsed.values)
  );
}
