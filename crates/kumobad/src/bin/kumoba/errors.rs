use crate::client::Failure;

pub struct Entry {
    pub code: &'static str,
    pub reason: Option<&'static str>,
    pub meaning: &'static str,
    pub next: &'static str,
    pub without_id: Option<&'static str>,
}

const fn entry(
    code: &'static str,
    reason: Option<&'static str>,
    meaning: &'static str,
    next: &'static str,
) -> Entry {
    Entry {
        code,
        reason,
        meaning,
        next,
        without_id: None,
    }
}

const fn about_a_sandbox(
    code: &'static str,
    reason: Option<&'static str>,
    meaning: &'static str,
    next: &'static str,
    without_id: &'static str,
) -> Entry {
    Entry {
        code,
        reason,
        meaning,
        next,
        without_id: Some(without_id),
    }
}

pub const TABLE: &[Entry] = &[
    entry(
        "usage",
        None,
        "The command line is wrong: an unknown command, argument or option, a missing argument, or a value of the wrong type.",
        "`kumoba <command> --help` shows the arguments",
    ),
    entry(
        "config_invalid",
        None,
        "The connection settings are wrong: no token yet, a bad KUMOBA_URL, or a TLS file that cannot be read.",
        "fix the setting the message names; `kumoba help` lists the variables",
    ),
    entry(
        "unreachable",
        None,
        "kumobad cannot be reached at KUMOBA_URL, or it closed the connection.",
        "start it with `kumobad`, or point KUMOBA_URL at a running daemon",
    ),
    entry(
        "unauthorized",
        None,
        "kumobad refused the token.",
        "kumoba sent the token from <token>; it must match the daemon's token file",
    ),
    entry(
        "not_found",
        Some("sandbox_not_found"),
        "No sandbox has that id on this daemon.",
        "`kumoba list` shows the sandboxes on this daemon",
    ),
    entry(
        "not_found",
        None,
        "No such sandbox or route. A daemon older than this CLI may not have the route.",
        "`kumoba list` shows the sandboxes; `kumoba version` shows both versions",
    ),
    entry(
        "invalid_request",
        Some("unknown_image"),
        "The daemon has no image by that name.",
        "`kumoba images` lists them",
    ),
    entry(
        "invalid_request",
        Some("invalid_cursor"),
        "The daemon cannot read the cursor, such as one from another daemon.",
        "run `kumoba <command>` without --cursor to start from the beginning",
    ),
    entry(
        "invalid_request",
        None,
        "The daemon refused a value; the message names it.",
        "`kumoba <command> --help` shows the arguments",
    ),
    about_a_sandbox(
        "conflict",
        Some("not_started"),
        "The sandbox is stopped, and the call needs it started.",
        "start it with `kumoba start <id>`",
        "`kumoba list` shows which sandboxes are started",
    ),
    about_a_sandbox(
        "conflict",
        Some("busy"),
        "Another call holds the sandbox's disk, such as an export, a start or a stop.",
        "retry shortly; `kumoba get <id>` shows activeOperations",
        "retry shortly",
    ),
    about_a_sandbox(
        "conflict",
        None,
        "The sandbox is in the wrong state for the call.",
        "`kumoba get <id>` shows its state",
        "`kumoba list` shows each sandbox's state",
    ),
    entry(
        "draining",
        None,
        "The host is draining: it creates no sandboxes, and with --strict starts none.",
        "use another host, or resume this one with `kumoba undrain`",
    ),
    about_a_sandbox(
        "not_idle",
        None,
        "A stop with --if-idle-for-ms found the sandbox in use, so it kept running.",
        "retry later, or `kumoba stop <id>` stops it anyway",
        "retry later",
    ),
    entry(
        "capacity",
        None,
        "Every running slot is in use.",
        "retry <retry>, or `kumoba capacity` shows the slots in use",
    ),
    entry(
        "exceeds_host_memory",
        None,
        "The sandbox asks for more memory than the host's whole memory budget.",
        "ask for less with --memory-mib; `kumoba capacity` shows the budget",
    ),
    entry(
        "disk_full",
        None,
        "The host is short of free disk for this sandbox.",
        "`kumoba prune-stopped --older-than-ms 0 --dry-run` lists stopped sandboxes to delete",
    ),
    about_a_sandbox(
        "guest_error",
        None,
        "The command or file operation failed inside the sandbox, or the image lacks what the call needs.",
        "`kumoba get <id>` shows the sandbox; the message is the guest's",
        "the message is the guest's",
    ),
    about_a_sandbox(
        "command_failed",
        None,
        "The command could not run in the sandbox.",
        "`kumoba get <id>` shows whether the sandbox is still started",
        "the message says why",
    ),
    entry(
        "request_timeout",
        None,
        "The request body did not arrive in time.",
        "retry",
    ),
    entry(
        "request_too_large",
        None,
        "The request body is over its limit.",
        "send a smaller body",
    ),
    about_a_sandbox(
        "forbidden",
        None,
        "A preview token is invalid or expired.",
        "`kumoba expose <id>` makes a new link",
        "make a new link with `kumoba expose`",
    ),
    entry(
        "upgrade_required",
        None,
        "This CLI and the daemon do not speak the same version of the call.",
        "`kumoba version` shows both versions; upgrade the older one",
    ),
    entry(
        "bad_gateway",
        None,
        "The app or live view in the sandbox could not be reached.",
        "retry once the app in the sandbox answers",
    ),
    entry(
        "gateway_timeout",
        None,
        "The app in the sandbox sent no response in time.",
        "retry once the app in the sandbox answers",
    ),
    entry(
        "host_unavailable",
        None,
        "From a fleet: the sandbox's host, or every host that could take it, is unavailable.",
        "retry later",
    ),
    entry(
        "unavailable",
        None,
        "kumobad is shutting down.",
        "retry once it is back; `kumobad` starts it",
    ),
    entry(
        "internal",
        None,
        "kumobad failed.",
        "retry; the daemon's log has the details",
    ),
    entry(
        "protocol",
        None,
        "The daemon's reply was cut short or could not be read.",
        "retry; `kumoba version` shows whether this CLI and the daemon differ",
    ),
    entry(
        "daemon_error",
        None,
        "The daemon answered with an error that has no code.",
        "`kumoba version` shows whether this CLI and the daemon differ",
    ),
    entry(
        "no_preview_url",
        None,
        "The daemon returned no browser link, since it has no preview listener.",
        "start kumobad with KUMOBAD_PREVIEW_LISTEN or KUMOBAD_PREVIEW_URL set",
    ),
    entry(
        "open_failed",
        None,
        "The CLI could not start the browser opener (open or xdg-open).",
        "open the url in the printed JSON yourself",
    ),
    entry(
        "cli_error",
        None,
        "The CLI itself failed, such as writing -o FILE.",
        "the message says what failed",
    ),
];

#[derive(Default)]
pub struct Context {
    pub command: Option<String>,
    pub id: Option<String>,
    pub token_source: Option<String>,
}

fn lookup(code: &str, reason: Option<&str>) -> Option<&'static Entry> {
    TABLE
        .iter()
        .find(|entry| entry.code == code && entry.reason.is_some() && entry.reason == reason)
        .or_else(|| {
            TABLE
                .iter()
                .find(|entry| entry.code == code && entry.reason.is_none())
        })
}

pub fn hint(failure: &Failure, context: &Context) -> Option<String> {
    let entry = lookup(&failure.code, failure.reason.as_deref())?;
    let template = match (context.id.as_deref(), entry.without_id) {
        (None, Some(without_id)) => without_id,
        _ => entry.next,
    };
    let next = match context.command.as_deref() {
        Some(command) => template.replace("<command>", command),
        None if template.contains("<command>") => "`kumoba help` lists commands".to_string(),
        None => template.to_string(),
    };
    let retry = failure.retry_after.map_or_else(
        || "shortly".to_string(),
        |seconds| format!("in {seconds} s"),
    );
    let next = next.replace("<retry>", &retry).replace(
        "<token>",
        context
            .token_source
            .as_deref()
            .unwrap_or("KUMOBA_TOKEN, KUMOBA_TOKEN_FILE or $KUMOBA_HOME/token"),
    );
    let next = match context.id.as_deref() {
        Some(id) => next.replace("<id>", id),
        None => next,
    };
    Some(match &failure.suggestion {
        Some(suggestion) => format!("{suggestion} {next}"),
        None => next,
    })
}

pub fn plain(failure: &Failure, hint: Option<&str>) -> String {
    let mut text = format!("kumoba: {} [{}]\n", failure.message, failure.code);
    if let Some(hint) = hint {
        text.push_str(&format!("hint: {hint}\n"));
    }
    text
}

pub fn json(failure: &Failure, hint: Option<&str>) -> String {
    let quote = |text: &str| serde_json::to_string(text).expect("json string");
    let mut fields = vec![format!("\"code\":{}", quote(&failure.code))];
    if let Some(reason) = &failure.reason {
        fields.push(format!("\"reason\":{}", quote(reason)));
    }
    fields.push(format!("\"message\":{}", quote(&failure.message)));
    if let Some(hint) = hint {
        fields.push(format!("\"hint\":{}", quote(hint)));
    }
    if let Some(status) = failure.status {
        fields.push(format!("\"status\":{status}"));
    }
    format!("{{\"error\":{{{}}}}}\n", fields.join(","))
}

pub fn help() -> String {
    let mut text = String::from(
        "Errors\n\n\
On failure kumoba prints `kumoba: <message> [<code>]` on stderr, then `hint: <next step>`.\n\
With --json anywhere before --, it prints one JSON object on stderr instead:\n  \
{\"error\":{\"code\":\"...\",\"reason\":\"...\",\"message\":\"...\",\"hint\":\"...\",\"status\":404}}\n\
reason is set when one code covers several cases, and status when kumobad answered.\n\n",
    );
    for entry in TABLE {
        let name = match entry.reason {
            Some(reason) => format!("{} ({reason})", entry.code),
            None => entry.code.to_string(),
        };
        let next = entry
            .next
            .replace("<retry>", "after the Retry-After seconds")
            .replace(
                "<token>",
                "KUMOBA_TOKEN, KUMOBA_TOKEN_FILE or $KUMOBA_HOME/token",
            );
        text.push_str(&format!(
            "  {name}\n      {}\n      Next: {next}.\n",
            entry.meaning
        ));
    }
    text
}
