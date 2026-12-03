import { readFileSync } from "node:fs";

export const VERSION: string = (
  JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as {
    version: string;
  }
).version;

export const plainWord = (token: string): boolean => /^[A-Za-z0-9_./:-]{1,64}$/.test(token);

export type ErrorEntry = {
  code: string;
  reason: string | undefined;
  meaning: string;
  next: string;
  withoutId?: string;
};

export const ERROR_TABLE: ErrorEntry[] = [
  {
    code: "usage",
    reason: undefined,
    meaning:
      "The command line is wrong: an unknown command, argument or option, a missing argument, or a value of the wrong type.",
    next: "`kumoba <command> --help` shows the arguments",
  },
  {
    code: "config_invalid",
    reason: "no_token",
    meaning:
      "kumoba has no token: KUMOBA_TOKEN is unset, and the token file is missing or empty, as before kumobad first ran.",
    next: "start kumobad once so it writes the token file, or set KUMOBA_TOKEN or KUMOBA_TOKEN_FILE",
  },
  {
    code: "config_invalid",
    reason: undefined,
    meaning:
      "A connection setting is wrong: a bad KUMOBA_URL, http:// to another machine, a TLS variable without an https:// URL, or a TLS file that cannot be read.",
    next: "fix the setting the message names; `kumoba help` lists the variables",
  },
  {
    code: "unreachable",
    reason: undefined,
    meaning:
      "kumobad cannot be reached at KUMOBA_URL, or it closed the connection before it began to answer the request for its command list, so no command was sent.",
    next: "start it with `kumobad`, or point KUMOBA_URL at a running daemon",
  },
  {
    code: "unauthorized",
    reason: undefined,
    meaning: "kumobad refused the token.",
    next: "kumoba sent the token from <token>; it must match the daemon's token file",
  },
  {
    code: "not_found",
    reason: "sandbox_not_found",
    meaning: "No sandbox has that id on this daemon.",
    next: "`kumoba list` shows the sandboxes on this daemon",
  },
  {
    code: "not_found",
    reason: undefined,
    meaning: "No such sandbox or route. A daemon older than this CLI may not have the route.",
    next: "`kumoba list` shows the sandboxes; `kumoba version` shows both versions",
  },
  {
    code: "invalid_request",
    reason: "unknown_image",
    meaning: "The daemon has no image by that name.",
    next: "`kumoba images` lists them",
  },
  {
    code: "invalid_request",
    reason: "invalid_cursor",
    meaning: "The daemon cannot read the cursor, such as one from another daemon.",
    next: "run `kumoba <command>` without --cursor to start from the beginning",
  },
  {
    code: "invalid_request",
    reason: undefined,
    meaning: "The daemon refused a value; the message names it.",
    next: "`kumoba <command> --help` shows the arguments",
  },
  {
    code: "conflict",
    reason: "not_started",
    meaning: "The sandbox is stopped, and the call needs it started.",
    next: "start it with `kumoba start <id>`",
    withoutId: "`kumoba list` shows which sandboxes are started",
  },
  {
    code: "conflict",
    reason: "busy",
    meaning: "Another call holds the sandbox's disk, such as an export, a start or a stop.",
    next: "retry shortly; `kumoba get <id>` shows activeOperations",
    withoutId: "retry shortly",
  },
  {
    code: "conflict",
    reason: "no_matching_host",
    meaning:
      "From a fleet: no available host that serves the image has every placement label the call asked for.",
    next: "change or drop --placement; `kumobad fleet list` on the fleet shows each host's labels",
  },
  {
    code: "conflict",
    reason: undefined,
    meaning: "The sandbox is in the wrong state for the call.",
    next: "`kumoba get <id>` shows its state",
    withoutId: "`kumoba list` shows each sandbox's state",
  },
  {
    code: "draining",
    reason: undefined,
    meaning:
      "The host is draining: its operator stopped it from creating sandboxes, and with --strict from starting them.",
    next: "the host was drained on purpose; create the sandbox on another host, or wait or ask its operator",
  },
  {
    code: "not_idle",
    reason: undefined,
    meaning: "A stop with --if-idle-for-ms found the sandbox in use, so it kept running.",
    next: "retry later, or `kumoba stop <id>` stops it anyway",
    withoutId: "retry later",
  },
  {
    code: "capacity",
    reason: undefined,
    meaning: "Every running slot is in use.",
    next: "retry <retry>, or `kumoba capacity` shows the slots in use",
  },
  {
    code: "exceeds_host_memory",
    reason: undefined,
    meaning: "The sandbox asks for more memory than the host's whole memory budget.",
    next: "ask for less with --memory-mib; `kumoba capacity` shows the budget",
  },
  {
    code: "disk_full",
    reason: undefined,
    meaning: "The host is short of free disk for this sandbox.",
    next: "`kumoba prune-stopped --older-than-ms 0 --dry-run` lists stopped sandboxes to delete",
  },
  {
    code: "guest_error",
    reason: undefined,
    meaning:
      "The command or file operation failed inside the sandbox, or the image lacks what the call needs.",
    next: "`kumoba get <id>` shows the sandbox; the message is the guest's",
    withoutId: "the message is the guest's",
  },
  {
    code: "command_failed",
    reason: undefined,
    meaning: "The command could not run in the sandbox.",
    next: "`kumoba get <id>` shows whether the sandbox is still started",
    withoutId: "the message says why",
  },
  {
    code: "request_timeout",
    reason: undefined,
    meaning: "The request body did not arrive in time.",
    next: "retry",
  },
  {
    code: "request_too_large",
    reason: undefined,
    meaning: "The request body is over its limit.",
    next: "send a smaller body",
  },
  {
    code: "forbidden",
    reason: undefined,
    meaning:
      "This host takes calls only from paired clients, and the connection presented no client certificate.",
    next: "set KUMOBA_CERT_FILE and KUMOBA_KEY_FILE to a client certificate the host's client CA signed, as pairing with a code from `kumobad host pair-code` gives",
  },
  {
    code: "upgrade_required",
    reason: "daemon_too_old",
    meaning: "kumobad is older than this CLI: it does not describe its commands.",
    next: "upgrade kumobad to <version> or later",
  },
  {
    code: "upgrade_required",
    reason: undefined,
    meaning: "This CLI and the daemon do not speak the same version of the call.",
    next: "`kumoba version` shows both versions; upgrade the older one",
  },
  {
    code: "bad_gateway",
    reason: undefined,
    meaning: "The app or live view in the sandbox could not be reached.",
    next: "retry once the app in the sandbox answers",
  },
  {
    code: "gateway_timeout",
    reason: undefined,
    meaning: "The app in the sandbox sent no response in time.",
    next: "retry once the app in the sandbox answers",
  },
  {
    code: "host_unavailable",
    reason: "outcome_unknown",
    meaning:
      "From a fleet: the host took the call, but its answer was lost, so the call may or may not have taken effect there.",
    next: "the command may have run; check its effect before running it again",
  },
  {
    code: "host_unavailable",
    reason: "may_exist",
    meaning:
      "From a fleet: the host took the create, but its answer was lost, so the sandbox may exist on that host.",
    next: "the sandbox may exist on that host; look for it with `kumoba list`, by its labels if it has any, before you try again",
  },
  {
    code: "host_unavailable",
    reason: undefined,
    meaning: "From a fleet: the sandbox's host, or every host that could take it, is unavailable.",
    next: "retry later",
  },
  {
    code: "unavailable",
    reason: undefined,
    meaning: "kumobad is shutting down.",
    next: "retry once it is back; `kumobad` starts it",
  },
  {
    code: "internal",
    reason: "outcome_unknown",
    meaning:
      "kumobad lost track of the call partway, so it may or may not have taken effect, as when the sandbox's worker ends during a command.",
    next: "the command may have run; check its effect before running it again",
  },
  {
    code: "internal",
    reason: undefined,
    meaning: "kumobad failed.",
    next: "retry; the daemon's log has the details",
  },
  {
    code: "protocol",
    reason: "outcome_unknown",
    meaning:
      "kumobad took the request, then the connection or its reply broke, so the call may or may not have taken effect.",
    next: "the command may have run; check its effect before running it again",
  },
  {
    code: "protocol",
    reason: undefined,
    meaning: "The daemon's reply was cut short or could not be read.",
    next: "retry; `kumoba version` shows whether this CLI and the daemon differ",
  },
  {
    code: "daemon_error",
    reason: undefined,
    meaning: "The daemon answered with an error that has no code.",
    next: "`kumoba version` shows whether this CLI and the daemon differ",
  },
  {
    code: "no_preview_url",
    reason: undefined,
    meaning: "The daemon returned no browser link, since it has no preview listener.",
    next: "start kumobad with KUMOBAD_PREVIEW_LISTEN or KUMOBAD_PREVIEW_URL set",
  },
  {
    code: "open_failed",
    reason: undefined,
    meaning: "The CLI could not start the browser opener (open or xdg-open).",
    next: "open the url in the printed JSON yourself",
  },
  {
    code: "cli_error",
    reason: undefined,
    meaning: "The CLI itself failed, such as writing -o FILE.",
    next: "the message says what failed",
  },
];

export type Failure = {
  exit: number;
  status?: number;
  code: string;
  reason?: string;
  message: string;
  retryAfter?: number;
  suggestion?: string;
};

export type Context = {
  command?: string;
  id?: string;
  tokenSource?: string;
};

const ANY_TOKEN = "KUMOBA_TOKEN, KUMOBA_TOKEN_FILE or $KUMOBA_HOME/token";

function lookup(code: string, reason: string | undefined): ErrorEntry | undefined {
  return (
    ERROR_TABLE.find(
      (entry) => entry.code === code && entry.reason !== undefined && entry.reason === reason
    ) ?? ERROR_TABLE.find((entry) => entry.code === code && entry.reason === undefined)
  );
}

export function hint(failure: Failure, context: Context): string | undefined {
  const entry = lookup(failure.code, failure.reason);
  if (!entry) return undefined;
  const id = context.id !== undefined && plainWord(context.id) ? context.id : undefined;
  const template = id === undefined && entry.withoutId !== undefined ? entry.withoutId : entry.next;
  let next: string;
  if (context.command !== undefined) next = template.replaceAll("<command>", context.command);
  else if (template.includes("<command>")) next = "`kumoba help` lists commands";
  else next = template;
  const retry = failure.retryAfter === undefined ? "shortly" : `in ${String(failure.retryAfter)} s`;
  next = next
    .replaceAll("<retry>", retry)
    .replaceAll("<version>", VERSION)
    .replaceAll("<token>", context.tokenSource ?? ANY_TOKEN);
  if (id !== undefined) next = next.replaceAll("<id>", id);
  return failure.suggestion === undefined ? next : `${failure.suggestion} ${next}`;
}

export function plain(failure: Failure, hintText: string | undefined): string {
  const [first, ...more] = failure.message.split("\n");
  const lines = [
    `kumoba: ${first ?? ""} [${failure.code}]`,
    ...more.map((line) => (line === "" ? "" : `  ${line}`)),
  ];
  if (hintText !== undefined) lines.push(`hint: ${hintText}`);
  return `${lines.join("\n")}\n`;
}

export function json(failure: Failure, hintText: string | undefined): string {
  return `${JSON.stringify({
    error: {
      code: failure.code,
      ...(failure.reason === undefined ? {} : { reason: failure.reason }),
      message: failure.message,
      ...(hintText === undefined ? {} : { hint: hintText }),
      ...(failure.status === undefined ? {} : { status: failure.status }),
    },
  })}\n`;
}

export function errorsHelp(): string {
  const lines = [
    "Errors",
    "",
    "On failure kumoba prints `kumoba: <message> [<code>]` on stderr, then `hint: <next step>`.",
    "With --json anywhere before --, it prints one JSON object on stderr instead:",
    '  {"error":{"code":"...","reason":"...","message":"...","hint":"...","status":404}}',
    "reason is set when one code covers several cases, and status when kumobad answered.",
    "A message of several lines, such as a boot failure quoting a log, keeps [<code>] on its",
    "first line and indents the rest by two spaces.",
    "",
  ];
  for (const entry of ERROR_TABLE) {
    const name = entry.reason === undefined ? entry.code : `${entry.code} (${entry.reason})`;
    const next = entry.next
      .replaceAll("<retry>", "after the Retry-After seconds")
      .replaceAll("<version>", "this CLI's version")
      .replaceAll("<token>", ANY_TOKEN);
    lines.push(`  ${name}`, `      ${entry.meaning}`, `      Next: ${next}.`);
  }
  return `${lines.join("\n")}\n`;
}

export function distance(left: string, right: string): number {
  const a = [...left];
  const b = [...right];
  const table = Array.from({ length: a.length + 1 }, (_, i) =>
    Array.from({ length: b.length + 1 }, (_, j) => (i === 0 ? j : j === 0 ? i : 0))
  );
  const at = (i: number, j: number) => (table[i] as number[])[j] as number;
  for (let i = 1; i <= a.length; i += 1) {
    for (let j = 1; j <= b.length; j += 1) {
      const cost = a[i - 1] === b[j - 1] ? 0 : 1;
      let best = Math.min(at(i - 1, j) + 1, at(i, j - 1) + 1, at(i - 1, j - 1) + cost);
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) {
        best = Math.min(best, at(i - 2, j - 2) + 1);
      }
      (table[i] as number[])[j] = best;
    }
  }
  return at(a.length, b.length);
}

export function closest(word: string, candidates: Iterable<string>): string | undefined {
  const length = [...word].length;
  const limit = Math.max(1, Math.floor(length / 4));
  let best: [number, number, string] | undefined;
  for (const candidate of candidates) {
    const prefix =
      (length >= 3 && candidate.startsWith(word)) ||
      ([...candidate].length >= 3 && word.startsWith(candidate));
    const far = distance(word, candidate);
    if (!prefix && far > limit) continue;
    const key: [number, number, string] = [prefix ? 0 : 1, far, candidate];
    if (
      best === undefined ||
      key[0] < best[0] ||
      (key[0] === best[0] && (key[1] < best[1] || (key[1] === best[1] && key[2] < best[2])))
    ) {
      best = key;
    }
  }
  return best?.[2];
}
