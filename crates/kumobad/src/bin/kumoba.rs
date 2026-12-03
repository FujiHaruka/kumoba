#[cfg(verus_keep_ghost)]
use vstd::prelude::*;
#[path = "kumoba/args.rs"]
mod args;
#[path = "kumoba/client.rs"]
mod client;
#[path = "../dial.rs"]
mod dial;
#[path = "kumoba/errors.rs"]
mod errors;
#[path = "kumoba/session.rs"]
mod session;
#[path = "../terminal.rs"]
mod terminal;

use base64::{Engine, engine::general_purpose::STANDARD};
use client::{Connection, CopyError, Failure};
use errors::Context;
use http_body_util::BodyExt;
use serde_json::Value;
use std::io::{IsTerminal, Write};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CUT_OFF: i32 = 141;
const CATALOG_LIMIT: usize = 16 << 20;

macro_rules! say {
    ($($arg:tt)*) => {
        emit(&format!($($arg)*))
    };
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

const LOCAL_HELP: &str = "\
Local commands:
  help [command]       this page, or one command's arguments
  help errors          every error code, what it means and what to do next
  commands [--json]    every command the daemon serves; --json prints the full schemas
  version              this CLI's version and the daemon's

Arguments are positional values, key=value pairs or --kebab-case flags, coerced through
each command's schema. key=@file reads a value from a file, key=@- from stdin, and @@
escapes a literal @. Lists take a,b or repeated flags; maps take repeated key=value.
Everything after -- goes to the command's trailing list, such as the program to run.
--args '{...}' passes the arguments as one JSON object, -q prints only ids, --json prints
compact JSON, -o FILE writes binary output to a file, --open opens a returned url in the
browser (desktop live views and exposed ports). These four also work before the command.

Connection: KUMOBA_URL (default unix://$KUMOBA_HOME/kumobad.sock, or https://host:port for a
daemon on another machine), KUMOBA_TOKEN or KUMOBA_TOKEN_FILE (default $KUMOBA_HOME/token),
KUMOBA_HOME (default ~/.kumoba). Over https, KUMOBA_CA_FILE trusts a private CA instead of
the public ones, and KUMOBA_CERT_FILE with KUMOBA_KEY_FILE presents a client certificate.

Errors print `kumoba: <message> [<code>]` on stderr and a `hint:` line naming the next
command to run. With --json, an error is one JSON object on stderr instead: {\"error\":
{\"code\", \"reason\", \"message\", \"hint\", \"status\"}}. `kumoba help errors` lists every code.

Exit status: the guest command's own for exec and run, 1 when kumobad rejects a request,
2 for a usage error, a bad connection setting or an -o FILE that cannot be written, 3 when
kumobad cannot be reached, has no token yet, or is too old to describe its commands.";

fn main() {
    let tokens: Vec<String> = std::env::args().skip(1).collect();
    let json = wants_json(&tokens);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut context = Context::default();
    let code = match runtime.block_on(run(
        tokens,
        &mut context,
        |name| std::env::var_os(name),
        std::env::home_dir,
    )) {
        Ok(code) => code,
        Err(failure) => {
            eprint!("{}", report(&failure, &context, json));
            failure.exit_code()
        }
    };
    std::process::exit(code);
}

fn wants_json(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|token| *token != "--")
        .any(|token| token == "--json")
}

fn report(failure: &Failure, context: &Context, json: bool) -> String {
    let hint = errors::hint(failure, context);
    if json {
        errors::json(failure, hint.as_deref())
    } else {
        errors::plain(failure, hint.as_deref())
    }
}

fn hoist(tokens: Vec<String>) -> Vec<String> {
    let mut globals = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        match tokens[index].as_str() {
            "--json" | "-q" | "--quiet" | "--open" => {
                globals.push(tokens[index].clone());
                index += 1;
            }
            "-o" | "--output" if index + 1 < tokens.len() => {
                globals.extend_from_slice(&tokens[index..index + 2]);
                index += 2;
            }
            token if token.starts_with("--output=") => {
                globals.push(tokens[index].clone());
                index += 1;
            }
            _ => break,
        }
    }
    if globals.is_empty() {
        return tokens;
    }
    let Some(command) = tokens.get(index) else {
        return Vec::new();
    };
    let mut hoisted = vec![command.clone()];
    hoisted.extend(globals);
    hoisted.extend_from_slice(&tokens[index + 1..]);
    hoisted
}

async fn catalog(connection: &Connection) -> Result<Value, Failure> {
    let response = match connection.send("GET", "/v1/commands", None).await {
        Err(failure) if failure.code == "protocol" => {
            return Err(Failure::unreachable(format!(
                "Cannot reach kumobad at {}: it closed the connection before it answered",
                connection.display
            )));
        }
        Err(failure) if failure.status == Some(404) => {
            return Err(Failure {
                reason: Some("daemon_too_old".into()),
                ..Failure::new(
                    3,
                    "upgrade_required",
                    format!(
                        "kumobad at {} does not describe its commands; upgrade it to {VERSION} or later",
                        connection.display
                    ),
                )
            });
        }
        other => other?,
    };
    let bytes = client::read_all(response, CATALOG_LIMIT).await?;
    serde_json::from_slice(&bytes).map_err(|error| {
        Failure::failed(
            "protocol",
            format!("kumobad sent an unreadable catalog: {error}"),
        )
    })
}

fn find<'a>(catalog: &'a Value, name: &str) -> Option<&'a Value> {
    catalog["commands"]
        .as_array()?
        .iter()
        .find(|command| command["name"] == name)
}

fn unknown_command(catalog: &Value, name: &str, next: Option<&str>) -> Failure {
    let mut names: Vec<&str> = catalog["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|command| command["name"].as_str())
        .chain(["help", "version"])
        .collect();
    names.sort_unstable();
    names.dedup();
    let guess = next
        .filter(|word| names.contains(word))
        .or_else(|| args::closest(name, names.iter().copied()))
        .or_else(|| next.and_then(|word| args::closest(word, names.iter().copied())));
    let message = if args::plain(name) {
        format!("unknown command {name}")
    } else {
        "unknown command".to_string()
    };
    Failure::usage(message).suggest(guess.map(|guess| format!("did you mean `kumoba {guess}`?")))
}

fn words(tokens: &[String]) -> Vec<&str> {
    let mut words = Vec::new();
    let mut index = 1;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        index += 1;
        match token {
            "--" => break,
            "-o" | "--output" => index += 1,
            _ if token.starts_with('-') => {}
            _ => words.push(token),
        }
    }
    words
}

async fn run(
    tokens: Vec<String>,
    context: &mut Context,
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
    user_home: fn() -> Option<std::path::PathBuf>,
) -> Result<i32, Failure> {
    let tokens = hoist(tokens);
    let first = tokens.first().map(String::as_str);
    let words = words(&tokens);
    let topic = words.first().copied();
    if matches!(first, Some("version" | "--version" | "-V")) {
        say!("kumoba {VERSION}");
        if let Ok(connection) = Connection::from_lookup(&lookup, user_home)
            && let Ok(catalog) = catalog(&connection).await
        {
            say!(
                "kumobad {}",
                catalog["version"].as_str().unwrap_or("unknown")
            );
        }
        return Ok(0);
    }
    if first == Some("help") && topic == Some("errors") {
        say!("{}", errors::help().trim_end());
        return Ok(0);
    }
    let wants_help = matches!(first, None | Some("help" | "--help" | "-h"));
    let connection = match Connection::from_lookup(&lookup, user_home) {
        Ok(connection) => connection,
        Err(failure) if wants_help && tokens.len() <= 1 => {
            print_overview(None, Some(&failure));
            return Ok(0);
        }
        Err(failure) => return Err(failure),
    };
    context.token_source = Some(connection.token_source.clone());
    let catalog = match catalog(&connection).await {
        Ok(catalog) => catalog,
        Err(failure) if wants_help && tokens.len() <= 1 => {
            print_overview(None, Some(&failure));
            return Ok(0);
        }
        Err(failure) => return Err(failure),
    };
    match first {
        None | Some("--help" | "-h") => {
            print_overview(Some((&catalog, &connection)), None);
            Ok(0)
        }
        Some("help") => match topic {
            Some(name) => {
                let command = find(&catalog, name)
                    .ok_or_else(|| unknown_command(&catalog, name, words.get(1).copied()))?;
                print_command(command);
                Ok(0)
            }
            None => {
                print_overview(Some((&catalog, &connection)), None);
                Ok(0)
            }
        },
        Some("commands") if find(&catalog, "commands").is_some() => {
            if tokens.iter().any(|token| token == "--json") {
                say!("{}", serde_json::to_string_pretty(&catalog).expect("json"));
            } else {
                for command in catalog["commands"].as_array().into_iter().flatten() {
                    say!(
                        "{:<16} {}",
                        command["name"].as_str().unwrap_or(""),
                        command["summary"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(0)
        }
        Some(name) => {
            let spec =
                find(&catalog, name).ok_or_else(|| unknown_command(&catalog, name, topic))?;
            context.command = Some(name.to_string());
            invoke(&connection, spec, &tokens[1..], context).await
        }
    }
}

fn print_overview(found: Option<(&Value, &Connection)>, failure: Option<&Failure>) {
    say!("kumoba {VERSION}: command line for a kumobad sandbox daemon\n");
    say!("Usage: kumoba <command> [arguments]   kumoba <command> --help\n");
    match found {
        Some((catalog, connection)) => {
            say!(
                "Commands served by kumobad {} at {}:",
                catalog["version"].as_str().unwrap_or("unknown"),
                connection.display
            );
            for command in catalog["commands"].as_array().into_iter().flatten() {
                let name = command["name"].as_str().unwrap_or("");
                if name == "commands" {
                    continue;
                }
                say!(
                    "  {:<16} {}",
                    name,
                    command["summary"].as_str().unwrap_or("")
                );
            }
        }
        None => {
            let message = failure.map_or("", Failure::message);
            let hint = failure
                .and_then(|failure| errors::hint(failure, &Context::default()))
                .map(|hint| format!("\n  hint: {hint}"))
                .unwrap_or_default();
            say!(
                "The command list comes from the daemon, which is not reachable now:\n  {message}{hint}\n"
            );
        }
    }
    say!("\n{LOCAL_HELP}");
}

fn type_label(schema: &Value) -> String {
    if let Some(Value::Array(values)) = schema.get("enum") {
        return values
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("|");
    }
    let kinds = args::types(schema);
    let kind = kinds
        .iter()
        .find(|kind| **kind != "null")
        .unwrap_or(&"string");
    match *kind {
        "array" => format!("{}[]", type_label(&schema["items"])),
        "object" if schema.get("properties").is_none() => "key=value".into(),
        other => other.into(),
    }
}

fn rows(
    schema: &Value,
    prefix: &str,
    required: &[&str],
    rest: Option<&str>,
    out: &mut Vec<(String, String, String)>,
) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (name, property) in properties {
        let dotted = format!("{prefix}{}", args::kebab(name));
        if property.get("properties").is_some() {
            rows(property, &format!("{dotted}."), &[], None, out);
            continue;
        }
        let mut note = property["description"].as_str().unwrap_or("").to_string();
        match property.get("default") {
            None | Some(Value::Null) => {}
            Some(Value::Object(map)) if map.is_empty() => {}
            Some(Value::Array(list)) if list.is_empty() => {}
            Some(default) => note = format!("{note} (default {default})"),
        }
        if rest == Some(name.as_str()) {
            note = format!("{note}; or everything after --");
        }
        let flag = if required.contains(&name.as_str()) {
            "required"
        } else {
            "optional"
        };
        out.push((
            format!("--{dotted} <{}>", type_label(property)),
            flag.into(),
            note,
        ));
    }
}

fn print_command(spec: &Value) {
    let name = spec["name"].as_str().unwrap_or("");
    say!(
        "kumoba {name}: {}\n",
        spec["summary"].as_str().unwrap_or("")
    );
    let mut usage = format!("kumoba {name}");
    for positional in spec["positional"].as_array().into_iter().flatten() {
        usage.push_str(&format!(" <{}>", positional.as_str().unwrap_or("")));
    }
    usage.push_str(" [--flag value | key=value ...]");
    if let Some(rest) = spec["rest"].as_str() {
        usage.push_str(&format!(" -- <{}...>", args::kebab(rest)));
    }
    say!("Usage\n  {usage}\n");
    let required: Vec<&str> = spec["inputSchema"]["required"]
        .as_array()
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut table = Vec::new();
    rows(
        &spec["inputSchema"],
        "",
        &required,
        spec["rest"].as_str(),
        &mut table,
    );
    if !table.is_empty() {
        let width = table.iter().map(|row| row.0.len()).max().unwrap_or(0);
        say!("Arguments");
        for (flag, status, note) in table {
            say!("  {flag:<width$}  {status:<8}  {note}");
        }
    }
    let output = match spec["output"].as_str() {
        Some("terminal") => "an interactive terminal; it exits with the shell's status",
        Some("events") => "the command's stdout and stderr, and its exit status",
        Some("bytes") => "the raw bytes, on stdout or into -o FILE",
        _ => "JSON",
    };
    say!(
        "\nPrints {output}. {} {}",
        spec["method"].as_str().unwrap_or(""),
        spec["path"].as_str().unwrap_or("")
    );
}

fn query_value(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().flat_map(query_value).collect(),
        Value::String(text) => vec![text.clone()],
        Value::Null => vec![],
        other => vec![other.to_string()],
    }
}

async fn invoke(
    connection: &Connection,
    spec: &Value,
    tokens: &[String],
    context: &mut Context,
) -> Result<i32, Failure> {
    let command = args::Command::new(spec);
    let mut parsed = command
        .parse(tokens)
        .map_err(|mistake| Failure::usage(mistake.message).suggest(mistake.suggestion))?;
    context.id = parsed
        .values
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if parsed.help {
        print_command(spec);
        return Ok(0);
    }
    if command.bytes_field.is_some() && parsed.bytes.is_none() && !std::io::stdin().is_terminal() {
        parsed.bytes = Some(args::Payload::Stdin);
    }
    let missing = command.missing(&parsed);
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|name| args::kebab(name)).collect();
        return Err(Failure::usage(format!("missing {}", names.join(", "))));
    }
    let mut path = spec["path"].as_str().unwrap_or("").to_string();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut body = serde_json::Map::new();
    for (name, value) in &parsed.values {
        match spec["in"][name].as_str() {
            Some("path") => {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string);
                let encoded: String =
                    url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
                path = path.replace(&format!("{{{name}}}"), &encoded);
            }
            Some("query") => {
                for item in query_value(value) {
                    query.append_pair(name, &item);
                }
            }
            _ => {
                body.insert(name.clone(), value.clone());
            }
        }
    }
    let query = query.finish();
    if !query.is_empty() {
        path = format!("{path}?{query}");
    }
    let payload = match spec["input"].as_str() {
        Some("bytes") => Some((
            "application/octet-stream",
            parsed
                .bytes
                .take()
                .unwrap_or(args::Payload::Bytes(Vec::new())),
        )),
        Some("json") => Some((
            "application/json",
            args::Payload::Bytes(serde_json::to_vec(&body).expect("json body")),
        )),
        _ => None,
    };
    if spec["output"] == "terminal" {
        let mut body = body;
        if let Some((rows, cols)) = session::window_size() {
            body.entry("rows").or_insert(Value::from(rows));
            body.entry("cols").or_insert(Value::from(cols));
        }
        let payload = serde_json::to_vec(&body).expect("json body");
        return session::run(connection, &path, payload).await;
    }
    let method = spec["method"].as_str().unwrap_or("GET");
    let response = connection.send(method, &path, payload).await?;
    match spec["output"].as_str() {
        Some("events") => stream_events(response).await,
        Some("bytes") => save_bytes(response, parsed.output.as_deref()).await,
        _ => {
            let unknown = |failure: Failure| client::maybe_ran(method, failure);
            let bytes = client::read_all(response, usize::MAX)
                .await
                .map_err(unknown)?;
            let value: Value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).map_err(|_| {
                    unknown(Failure::failed(
                        "protocol",
                        "kumobad answered with a reply that is not JSON",
                    ))
                })?
            };
            print_json(&value, &parsed);
            if parsed.open {
                open_url(&value)?;
            }
            Ok(0)
        }
    }
}

async fn save_bytes(
    response: hyper::Response<hyper::body::Incoming>,
    output: Option<&str>,
) -> Result<i32, Failure> {
    let Some(file) = output else {
        return match client::copy_body(response, &mut std::io::stdout()).await {
            Ok(()) | Err(CopyError::Write(_)) => Ok(0),
            Err(CopyError::Read(failure)) => Err(failure),
        };
    };
    let cannot_write = |error: std::io::Error| {
        Failure::new(
            2,
            "cli_error",
            format!("cannot write {}: {error}", args::said_path(file)),
        )
    };
    let mut sink = std::fs::File::create(file).map_err(cannot_write)?;
    let result = client::copy_body(response, &mut sink).await;
    drop(sink);
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            if std::fs::symlink_metadata(file).is_ok_and(|metadata| metadata.is_file()) {
                let _ = std::fs::remove_file(file);
            }
            Err(match error {
                CopyError::Read(failure) => failure,
                CopyError::Write(error) => cannot_write(error),
            })
        }
    }
}

fn open_url(value: &Value) -> Result<(), Failure> {
    let Some(url) = value.get("url").and_then(Value::as_str) else {
        return Err(Failure::failed(
            "no_preview_url",
            "kumobad returned no browser URL",
        ));
    };
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .status()
        .map_err(|error| Failure::failed("open_failed", format!("cannot run {opener}: {error}")))?;
    Ok(())
}

fn ids(value: &Value) -> Vec<String> {
    if let Some(id) = value.get("id").and_then(Value::as_str) {
        return vec![id.to_string()];
    }
    value
        .as_object()
        .into_iter()
        .flat_map(|object| object.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn truncated_note(value: &Value) -> Option<String> {
    if value.get("truncated").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(match value.get("nextCursor").and_then(Value::as_str) {
        Some(cursor) => {
            format!("more matched than were listed; pass --cursor {cursor} for the next page")
        }
        None => "more matched than were listed; raise --limit to see them".to_string(),
    })
}

fn owed_note(value: &Value) -> Option<String> {
    let hosts: Vec<&str> = value
        .get("unavailableHosts")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if hosts.is_empty() {
        return None;
    }
    Some(match value.get("nextCursor").and_then(Value::as_str) {
        Some(cursor) => format!(
            "{} did not answer; pass --cursor {cursor} later to read what they still owe",
            hosts.join(", ")
        ),
        None => format!("{} did not answer, so this is incomplete", hosts.join(", ")),
    })
}

fn print_json(value: &Value, parsed: &args::Parsed) {
    if let Some(note) = owed_note(value) {
        eprintln!("kumoba: {note}");
    }
    if parsed.quiet {
        for id in ids(value) {
            say!("{id}");
        }
        if let Some(note) = truncated_note(value) {
            eprintln!("kumoba: {note}");
        }
    } else if parsed.json || !std::io::stdout().is_terminal() {
        say!("{value}");
    } else {
        say!("{}", serde_json::to_string_pretty(value).expect("json"));
    }
}

async fn stream_events(response: hyper::Response<hyper::body::Incoming>) -> Result<i32, Failure> {
    let mut body = response.into_body();
    let mut buffer = Vec::new();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| {
            client::maybe_ran(
                "POST",
                Failure::failed("protocol", format!("output stream broke: {error}")),
            )
        })?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buffer.extend_from_slice(&data);
        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            match event["type"].as_str() {
                Some(kind @ ("stdout" | "stderr")) => {
                    let data = STANDARD
                        .decode(event["data"].as_str().unwrap_or(""))
                        .unwrap_or_default();
                    let target: &mut dyn Write = if kind == "stdout" {
                        &mut stdout
                    } else {
                        &mut stderr
                    };
                    if target
                        .write_all(&data)
                        .and_then(|()| target.flush())
                        .is_err()
                    {
                        return Ok(CUT_OFF);
                    }
                }
                Some("exit") => {
                    if event["timedOut"] == true {
                        eprintln!("kumoba: command timed out");
                        return Ok(124);
                    }
                    let code = event["exitCode"].as_i64().unwrap_or(1);
                    return Ok(i32::try_from(code).unwrap_or(1));
                }
                Some("error") => {
                    return Err(Failure {
                        reason: event["reason"].as_str().map(str::to_string),
                        ..Failure::failed(
                            event["error"].as_str().unwrap_or("command_failed"),
                            event["message"].as_str().unwrap_or("command failed"),
                        )
                    });
                }
                _ => {}
            }
        }
    }
    Err(client::maybe_ran(
        "POST",
        Failure::failed("protocol", "output stream ended before the command exited"),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        Context, LOCAL_HELP, args, errors, find, hoist, owed_note, report, run, truncated_note,
        words,
    };
    use serde_json::Value;
    use std::{collections::HashMap, ffi::OsString, path::PathBuf};

    fn fixtures() -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/typescript/test/fixtures")
    }

    fn read_fixture(name: &str) -> String {
        let path = fixtures().join(name);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
    }

    async fn read_request(
        stream: &mut (impl tokio::io::AsyncRead + Unpin),
        whole: bool,
    ) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            let count = stream.read(&mut chunk).await.ok()?;
            if count == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..count]);
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..end]).to_string();
        let path = head.split_whitespace().nth(1).map(str::to_string);
        if !whole && path.as_deref() != Some("/v1/commands") {
            let _ = stream.read(&mut chunk).await;
            return path;
        }
        let length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buffer.len() < end + length {
            let count = stream.read(&mut chunk).await.ok()?;
            if count == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..count]);
        }
        path
    }

    async fn serve_catalog(stream: &mut (impl tokio::io::AsyncWrite + Unpin), catalog: &Value) {
        use tokio::io::AsyncWriteExt;
        let mut catalog = catalog.clone();
        catalog["version"] = "fake".into();
        let body = catalog.to_string();
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    async fn breaking_daemon(catalog: Value, case: Value) -> u16 {
        use tokio::io::AsyncWriteExt;
        let mode = case["hangup"].as_str().unwrap_or("").to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = mode.starts_with("tls").then(|| {
            use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
            let certs = CertificateDer::pem_file_iter(fixtures().join("tls/server.pem"))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let key = PrivateKeyDer::from_pem_file(fixtures().join("tls/server-key.pem")).unwrap();
            let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
            tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config))
        });
        let mut listener = Some(listener);
        tokio::spawn(async move {
            while let Some(Ok((mut stream, _))) = match listener.as_ref() {
                Some(listener) => Some(listener.accept().await),
                None => None,
            } {
                if mode == "gone" {
                    listener = None;
                }
                let catalog = catalog.clone();
                let acceptor = acceptor.clone();
                let case = case.clone();
                let mode = mode.clone();
                tokio::spawn(async move {
                    if let Some(acceptor) = acceptor {
                        let Ok(mut stream) = acceptor.accept(stream).await else {
                            return;
                        };
                        if read_request(&mut stream, true).await.as_deref() == Some("/v1/commands")
                        {
                            serve_catalog(&mut stream, &catalog).await;
                        } else if mode == "tls-garbage" {
                            let _ = stream
                                .get_mut()
                                .0
                                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                                .await;
                        }
                        return;
                    }
                    let whole = mode != "upload-reset";
                    if read_request(&mut stream, whole).await.as_deref() == Some("/v1/commands") {
                        serve_catalog(&mut stream, &catalog).await;
                        return;
                    }
                    if mode == "shell-drop" {
                        let _ = stream
                            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: kumoba-shell.v1\r\n\r\n")
                            .await;
                        return;
                    }
                    if mode == "cut" {
                        let status = case["response"]["status"].as_u64().unwrap_or(503);
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{{"
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        return;
                    }
                    let _ = stream.set_zero_linger();
                });
            }
        });
        port
    }

    async fn fake_daemon(catalog: Value, case: Value) -> u16 {
        use http_body_util::{BodyExt, Full};
        use hyper::body::Bytes;
        if [
            "reset",
            "tls",
            "tls-garbage",
            "upload-reset",
            "cut",
            "gone",
            "shell-drop",
        ]
        .iter()
        .any(|mode| case["hangup"] == *mode)
        {
            return breaking_daemon(catalog, case).await;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let catalog = catalog.clone();
                let case = case.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(
                        move |request: hyper::Request<hyper::body::Incoming>| {
                            let catalog = catalog.clone();
                            let case = case.clone();
                            async move {
                                let serves_catalog = case["catalog"] != false;
                                let asks_catalog = request.uri().path() == "/v1/commands";
                                let _ = request.into_body().collect().await;
                                if case["hangup"] == true
                                    || (case["hangup"] == "command" && !asks_catalog)
                                {
                                    return Err(std::io::Error::other("hang up"));
                                }
                                if asks_catalog && serves_catalog {
                                    let mut catalog = catalog;
                                    catalog["version"] = "fake".into();
                                    let padding = if case["bigCatalog"] == true {
                                        16 << 20
                                    } else {
                                        0
                                    };
                                    let text = format!("{}{catalog}", " ".repeat(padding));
                                    return hyper::Response::builder()
                                        .status(200)
                                        .body(Full::new(Bytes::from(text)))
                                        .map_err(std::io::Error::other);
                                }
                                let response = &case["response"];
                                let mut reply = hyper::Response::builder().status(
                                    u16::try_from(response["status"].as_u64().unwrap_or(500))
                                        .unwrap(),
                                );
                                for (name, value) in
                                    response["headers"].as_object().into_iter().flatten()
                                {
                                    reply = reply.header(name, value.as_str().unwrap_or(""));
                                }
                                let body = match &response["body"] {
                                    Value::String(text) => text.clone(),
                                    other => other.to_string(),
                                };
                                reply
                                    .body(Full::new(Bytes::from(body)))
                                    .map_err(std::io::Error::other)
                            }
                        },
                    );
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        port
    }

    async fn attempt(
        catalog: &Value,
        case: &Value,
        tokens: Vec<String>,
        json: bool,
    ) -> (i32, String) {
        let url = if case["unreachable"] == true {
            "unix:///nonexistent/kumobad.sock".to_string()
        } else {
            let scheme = if case["hangup"]
                .as_str()
                .is_some_and(|mode| mode.starts_with("tls"))
            {
                "https://localhost"
            } else {
                "http://127.0.0.1"
            };
            format!(
                "{scheme}:{}",
                fake_daemon(catalog.clone(), case.clone()).await
            )
        };
        let mut env: HashMap<String, OsString> = HashMap::from([
            ("KUMOBA_URL".to_string(), url.into()),
            ("KUMOBA_TOKEN".to_string(), "t".into()),
        ]);
        for (name, value) in case["env"].as_object().into_iter().flatten() {
            match value.as_str() {
                Some(value) => env.insert(name.clone(), value.into()),
                None => env.remove(name),
            };
        }
        let mut context = Context::default();
        let home = || Some(PathBuf::from("/nonexistent-home"));
        match run(tokens, &mut context, |name| env.get(name).cloned(), home).await {
            Ok(code) => (code, String::new()),
            Err(failure) => (failure.exit_code(), report(&failure, &context, json)),
        }
    }

    fn versioned(value: &Value, big: &std::path::Path) -> Value {
        match value {
            Value::String(text) => Value::String(
                text.replace("<version>", errors::VERSION)
                    .replace("<fixtures>", &fixtures().display().to_string())
                    .replace("<bigfile>", &big.display().to_string()),
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), versioned(value, big)))
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| versioned(item, big)).collect())
            }
            other => other.clone(),
        }
    }

    #[tokio::test]
    async fn errors_match_the_shared_fixture() {
        let cases: Value = serde_json::from_str(&read_fixture("cli-errors.json")).unwrap();
        let catalog: Value = serde_json::from_str(&read_fixture("commands.json")).unwrap();
        let big = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(big.path(), vec![b'x'; 8 << 20]).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let case = &versioned(case, big.path());
            let name = case["name"].as_str().unwrap();
            let args: Vec<String> = case["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_string())
                .collect();
            let expected = &case["error"];
            let prefix = case["messagePrefix"].as_str();
            let suffix = case["messageSuffix"].as_str();
            let exit = i32::try_from(case["exit"].as_i64().unwrap()).unwrap();
            let (code, plain) = attempt(&catalog, case, args.clone(), false).await;
            assert_eq!(code, exit, "{name}: {plain}");
            let hidden = case["neverShows"].as_str();
            if let Some(stderr) = case["stderr"].as_str() {
                assert_eq!(plain, stderr, "{name}");
            } else {
                let lines: Vec<&str> = plain.lines().collect();
                let tag = format!(" [{}]", expected["code"].as_str().unwrap());
                match (expected["message"].as_str(), prefix) {
                    (Some(message), _) => {
                        assert_eq!(lines[0], format!("kumoba: {message}{tag}"), "{name}");
                    }
                    (None, Some(prefix)) => assert!(
                        lines[0].starts_with(&format!("kumoba: {prefix}"))
                            && lines[0].ends_with(&format!("{}{tag}", suffix.unwrap_or(""))),
                        "{name}: {plain}"
                    ),
                    (None, None) => panic!("{name}: give message, messagePrefix or stderr"),
                }
                assert_eq!(
                    lines.get(1).copied(),
                    Some(format!("hint: {}", expected["hint"].as_str().unwrap()).as_str()),
                    "{name}"
                );
                assert_eq!(lines.len(), 2, "{name}: {plain}");
            }
            let mut flagged = vec!["--json".to_string()];
            flagged.extend(args);
            let (code, json) = attempt(&catalog, case, flagged, true).await;
            assert_eq!(code, exit, "{name}");
            if let Some(hidden) = hidden {
                assert!(
                    !plain.contains(hidden) && !json.contains(hidden),
                    "{name} shows {hidden}: {plain}{json}"
                );
            }
            assert!(
                json.starts_with("{\"error\":{\"code\":") && json.ends_with("}}\n"),
                "{name}: {json}"
            );
            let mut printed: Value = serde_json::from_str(&json).unwrap();
            if let Some(prefix) = prefix {
                let message = printed["error"]
                    .as_object_mut()
                    .unwrap()
                    .remove("message")
                    .unwrap();
                let message = message.as_str().unwrap();
                assert!(
                    message.starts_with(prefix) && message.ends_with(suffix.unwrap_or("")),
                    "{name}: {message}"
                );
            }
            let mut expected = expected.clone();
            if let Some(hint) = case.get("jsonHint") {
                expected["hint"] = hint.clone();
            }
            assert_eq!(printed, serde_json::json!({"error": expected}), "{name}");
        }
    }

    #[test]
    fn help_texts_match_the_shared_fixtures() {
        let texts = [
            ("cli-local-help.txt", format!("{LOCAL_HELP}\n")),
            ("cli-errors-help.txt", errors::help()),
        ];
        for (name, text) in texts {
            if std::env::var_os("UPDATE_FIXTURES").is_some() {
                std::fs::write(fixtures().join(name), &text).unwrap();
            }
            assert_eq!(
                read_fixture(name),
                text,
                "{name} is stale; rerun with UPDATE_FIXTURES=1"
            );
        }
    }

    fn hinted_command_lines(text: &str) -> Vec<String> {
        text.split('`')
            .skip(1)
            .step_by(2)
            .filter(|quoted| quoted.starts_with("kumoba "))
            .map(|quoted| {
                quoted
                    .replace("<command>", "events")
                    .replace("<id>", "sbx-1")
            })
            .collect()
    }

    #[test]
    fn every_command_line_a_hint_names_parses_on_a_host_and_on_a_fleet() {
        let catalog: Value = serde_json::from_str(&read_fixture("commands.json")).unwrap();
        let refused_by_a_fleet = ["info", "drain", "undrain"];
        let mut texts = vec![errors::help()];
        for entry in errors::TABLE {
            let mut failure = super::Failure::failed(entry.code, "x");
            failure.reason = entry.reason.map(str::to_string);
            for id in [Some("sbx-1".to_string()), None] {
                let context = Context {
                    command: Some("events".into()),
                    id,
                    token_source: Some("KUMOBA_TOKEN".into()),
                };
                texts.push(errors::hint(&failure, &context).unwrap());
            }
        }
        let mut checked = 0;
        for text in &texts {
            for line in hinted_command_lines(text) {
                let tokens: Vec<String> = line.split(' ').skip(1).map(str::to_string).collect();
                let name = tokens[0].as_str();
                checked += 1;
                if ["help", "version"].contains(&name) {
                    continue;
                }
                assert!(
                    !refused_by_a_fleet.contains(&name),
                    "a fleet refuses {line}: {text}"
                );
                let spec = find(&catalog, name).unwrap_or_else(|| panic!("no command {line}"));
                let command = args::Command::new(spec);
                let parsed = command
                    .parse(&tokens[1..])
                    .unwrap_or_else(|mistake| panic!("{line}: {}", mistake.message));
                assert!(
                    parsed.help || command.missing(&parsed).is_empty(),
                    "{line} misses {:?}",
                    command.missing(&parsed)
                );
            }
        }
        assert!(checked > 20, "{checked}");
    }

    #[test]
    fn json_a_command_cannot_parse_is_never_echoed() {
        let catalog: Value = serde_json::from_str(&read_fixture("commands.json")).unwrap();
        let command = args::Command::new(find(&catalog, "set-secrets").unwrap());
        for tokens in [
            ["sbx-1", r#"secrets=[{"value": s3cret}]"#],
            [
                "--args",
                r#"{"id": "sbx-1", "secrets": [{"value": s3cret}]}"#,
            ],
        ] {
            let tokens: Vec<String> = tokens.iter().map(ToString::to_string).collect();
            let message = command.parse(&tokens).err().unwrap_or_default().message;
            assert!(
                !message.is_empty() && !message.contains("s3cret"),
                "{message}"
            );
        }
    }

    #[test]
    fn topic_words_skip_flags_and_the_output_file() {
        let tokens = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(
            words(&tokens("help --json -o out sandbox list")),
            ["sandbox", "list"]
        );
        assert_eq!(words(&tokens("exec sbx-1 --output=x -- ls")), ["sbx-1"]);
    }

    #[test]
    fn a_hint_never_shows_a_placeholder_when_the_command_had_no_id() {
        let context = Context {
            command: Some("run".into()),
            id: None,
            token_source: Some("KUMOBA_TOKEN".into()),
        };
        for entry in errors::TABLE {
            let mut failure = super::Failure::failed(entry.code, "x");
            failure.reason = entry.reason.map(str::to_string);
            let hint = errors::hint(&failure, &context).unwrap();
            assert!(
                !hint.contains('<'),
                "{} {:?}: {hint}",
                entry.code,
                entry.reason
            );
        }
    }

    #[test]
    fn output_flags_before_the_command_move_behind_it() {
        let tokens = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(
            hoist(tokens("--json get sbx-1")),
            tokens("get --json sbx-1")
        );
        assert_eq!(
            hoist(tokens("-q -o out.png read-file sbx-1 --path /x")),
            tokens("read-file -q -o out.png sbx-1 --path /x")
        );
        assert_eq!(
            hoist(tokens("exec sbx-1 -- ls --json")),
            tokens("exec sbx-1 -- ls --json")
        );
        assert_eq!(
            hoist(tokens("--output=out.png read-file sbx-1")),
            tokens("read-file --output=out.png sbx-1")
        );
        assert!(hoist(tokens("--json")).is_empty());
    }

    #[test]
    fn hosts_that_did_not_answer_get_their_resume_cursor() {
        let owed = json!({"entries": [], "truncated": false, "nextCursor": "c1", "unavailableHosts": ["h2"]});
        assert_eq!(
            owed_note(&owed).unwrap(),
            "h2 did not answer; pass --cursor c1 later to read what they still owe"
        );
        let list = json!({"sandboxes": [], "truncated": true, "unavailableHosts": ["h2", "h3"]});
        assert!(
            owed_note(&list)
                .unwrap()
                .starts_with("h2, h3 did not answer")
        );
        assert_eq!(owed_note(&json!({"entries": [], "nextCursor": "c"})), None);
    }
    use serde_json::json;

    #[test]
    fn truncated_note_only_for_cut_replies() {
        let cut = json!({"sandboxes": [{"id": "a"}], "truncated": true});
        assert!(truncated_note(&cut).unwrap().contains("--limit"));
        let paged = json!({"entries": [], "truncated": true, "nextCursor": "7"});
        assert!(truncated_note(&paged).unwrap().contains("--cursor 7"));
        for whole in [
            json!({"sandboxes": [], "truncated": false}),
            json!({"entries": [], "truncated": false, "nextCursor": null}),
            json!({"id": "a"}),
            json!(null),
        ] {
            assert_eq!(truncated_note(&whole), None);
        }
    }
}
