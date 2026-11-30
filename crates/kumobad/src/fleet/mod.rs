mod health;
mod hosts;
mod merge;
mod pairing;
mod place;
mod preview;
mod route;
#[cfg(test)]
mod tests;
mod upstream;

use crate::{listen, stderr::Level, tokens::Tokens};
use health::{Registry, State};
use hosts::{Credentials, NewHost, Store};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

pub const SETTINGS: listen::Settings = listen::Settings {
    prefix: "KUMOBA_FLEET",
    name: "kumobad fleet",
    socket: "fleet.sock",
    listen: "127.0.0.1:7798",
    preview_listen: "127.0.0.1:7799",
    host_files: false,
};

pub struct Fleet {
    registry: Registry,
    tokens: Arc<Tokens>,
    unhealthy_after: u32,
    read_timeout: Duration,
    public_url: RwLock<Option<String>>,
    refused: std::sync::atomic::AtomicU64,
}

impl Fleet {
    fn new(registry: Registry, tokens: Arc<Tokens>, unhealthy_after: u32) -> Self {
        Self {
            registry,
            tokens,
            unhealthy_after,
            read_timeout: upstream::READ_TIMEOUT,
            public_url: RwLock::new(None),
            refused: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn public_link(&self, path: &str) -> Option<String> {
        self.public_url
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|base| format!("{base}{path}"))
    }

    fn describe_hosts(&self) -> Vec<Value> {
        self.registry.describe(self.unhealthy_after)
    }
}

struct Paths {
    home: PathBuf,
    hosts: PathBuf,
    key: PathBuf,
    token: PathBuf,
}

fn paths(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<Paths, String> {
    let home = crate::home()?;
    let fleet = home.join("fleet");
    let path = |name: &str, default: PathBuf| lookup(name).map_or(default, PathBuf::from);
    Ok(Paths {
        hosts: path("KUMOBA_FLEET_HOSTS", fleet.join("hosts.json")),
        key: path("KUMOBA_FLEET_KEY_FILE", fleet.join("key")),
        token: path("KUMOBA_FLEET_TOKEN_FILE", fleet.join("token")),
        home,
    })
}

fn number<T: std::str::FromStr>(
    lookup: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    default: T,
    valid: impl Fn(&T) -> bool,
) -> Result<T, String> {
    match lookup(name).map(OsString::into_string) {
        None => Ok(default),
        Some(Ok(text)) => text
            .trim()
            .parse()
            .ok()
            .filter(|value| valid(value))
            .ok_or_else(|| format!("invalid {name} {text:?}")),
        Some(Err(_)) => Err(format!("{name} is not valid UTF-8")),
    }
}

pub const USAGE: &str = "\
kumobad fleet: one kumobad API in front of many kumobad hosts

  kumobad fleet [serve]  serve the fleet API and previews
  kumobad fleet add CODE [--url URL] [--preview-url URL] [--name NAME] [--label key=value]...
                         pair with a host by the code `kumobad host init` or
                         `kumobad host pair-code` printed on it; --url when the fleet
                         reaches the host at another address than the code names
  kumobad fleet add --code-file FILE [--url URL] [--preview-url URL] [--name NAME]
                    [--label key=value]...
                         the same, reading the code from FILE, or from stdin when FILE
                         is -; scripts should use this, since a code in the arguments
                         shows in ps and shell history
  kumobad fleet add --url URL --token-file FILE [--preview-url URL]
                    [--ca FILE | --fingerprint SHA256] [--cert FILE --key FILE]
                    [--label key=value]...
                         add a host with credentials you copied yourself
  kumobad fleet repair HOST CODE [--url URL] [--preview-url URL] [--name NAME]
  kumobad fleet repair HOST --code-file FILE [--url URL] [--preview-url URL] [--name NAME]
                         pair an existing host again with a new code, replacing the
                         fleet's credentials for it; its labels are kept
  kumobad fleet list     every host with its state, version, capacity and last error (JSON)
  kumobad fleet check    one line per host: state, transport, version, guest protocol,
                         hypervisor, images and running slots; exits 1 when one is not usable
  kumobad fleet drain HOST [--strict] [--move-stopped] | undrain HOST
                         drain or undrain one host for every client; --move-stopped
                         then moves each of its stopped sandboxes to another host
  kumobad fleet move SANDBOX [HOST]
                         move a stopped sandbox to HOST, or to the active host with the
                         most free slots: export it, import it there, then delete the
                         original. It gets a new id, which the command prints
  kumobad fleet remove HOST

Environment, all optional:
  KUMOBA_FLEET_HOSTS     hosts file (default $KUMOBA_HOME/fleet/hosts.json)
  KUMOBA_FLEET_KEY_FILE  key that encrypts the host credentials in the hosts file
                         (default $KUMOBA_HOME/fleet/key, created)
  KUMOBA_FLEET_TOKEN_FILE  bearer token of the fleet API (default
                         $KUMOBA_HOME/fleet/token, created)
  KUMOBA_FLEET_SOCKET, KUMOBA_FLEET_LISTEN, KUMOBA_FLEET_PREVIEW_LISTEN,
  KUMOBA_FLEET_PREVIEW_URL, KUMOBA_FLEET_TLS_CERT, KUMOBA_FLEET_TLS_KEY,
  KUMOBA_FLEET_TLS_CLIENT_CA
                         as the KUMOBAD_ settings, with $KUMOBA_HOME/fleet.sock and
                         127.0.0.1:7798 and :7799 as the defaults
  KUMOBA_FLEET_POLL_MS   how often each host is checked (default 2000)
  KUMOBA_FLEET_UNHEALTHY_AFTER  failed checks in a row before a host takes no
                         sandboxes and its ids answer host_unavailable (default 3)
";

pub async fn main(args: &[String]) -> i32 {
    let lookup = |name: &str| std::env::var_os(name);
    let serving = matches!(args.first().map(String::as_str), None | Some("serve"));
    let interactive = std::io::stdin().is_terminal();
    let result = match args.first().map(String::as_str) {
        None | Some("serve") => serve(&lookup).await,
        Some("--help" | "-h" | "help") => {
            print!("{USAGE}");
            Ok(0)
        }
        Some("add") => add(&lookup, &args[1..], std::io::stdin(), interactive).await,
        Some("repair") => repair(&lookup, &args[1..], std::io::stdin(), interactive).await,
        Some("list") => list(&lookup).await,
        Some("check") => check(&lookup).await,
        Some("remove") => with_host(&args[1..]).and_then(|host| {
            let store = open_store(&lookup)?;
            store.remove(host)?;
            println!("{}", json!({"removed": host}));
            Ok(0)
        }),
        Some("drain") => drain(&lookup, &args[1..], true).await,
        Some("move") => move_command(&lookup, &args[1..]).await,
        Some("undrain") => drain(&lookup, &args[1..], false).await,
        Some(other) => Err(format!(
            "unknown fleet command {other}; see kumobad fleet --help"
        )),
    };
    match result {
        Ok(code) => code,
        Err(error) if serving => {
            crate::fatal(&error);
            1
        }
        Err(error) => {
            eprintln!("kumobad fleet: {error}");
            1
        }
    }
}

fn host_level(state: State) -> Level {
    match state {
        State::Active | State::Draining => Level::Info,
        State::Unhealthy | State::Refused => Level::Warn,
    }
}

fn open_store(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<Store, String> {
    let paths = paths(lookup)?;
    Store::open(paths.hosts, &paths.key)
}

fn with_host(args: &[String]) -> Result<&str, String> {
    args.first()
        .map(String::as_str)
        .ok_or_else(|| "name the host by its id; kumobad fleet list shows them".into())
}

async fn polled(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<Vec<Value>, String> {
    let registry = Registry::open(open_store(lookup)?)?;
    registry.poll_all().await;
    Ok(registry.describe(1))
}

async fn list(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<i32, String> {
    let hosts = polled(lookup).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"hosts": hosts})).expect("json")
    );
    Ok(0)
}

fn check_line(host: &Value) -> (bool, String) {
    let state = host["state"].as_str().unwrap_or("unhealthy");
    let usable = matches!(state, "active" | "draining");
    let url = host["url"].as_str().unwrap_or("");
    let id = host["hostId"].as_str().unwrap_or("?");
    if !usable {
        return (
            false,
            format!(
                "{id} {url}: FAIL {state} ({})",
                host["lastError"].as_str().unwrap_or("no answer")
            ),
        );
    }
    let transport = if url.starts_with("https://") {
        "tls"
    } else if url.starts_with("unix://") {
        "socket"
    } else {
        "plain"
    };
    let capacity = &host["capacity"];
    let images: Vec<&str> = host["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    (
        true,
        format!(
            "{id} {url}: {state} {transport} version={} guest={} hypervisor={} images={} running={}/{}",
            host["version"].as_str().unwrap_or("?"),
            host["guestProtocolVersion"],
            if host["hypervisorAvailable"] == true {
                "yes"
            } else {
                "no"
            },
            images.join(","),
            capacity["running"],
            capacity["maxRunning"],
        ),
    )
}

async fn check(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<i32, String> {
    let mut failed = false;
    for host in polled(lookup).await? {
        let (usable, line) = check_line(&host);
        failed |= !usable;
        println!("{line}");
    }
    Ok(i32::from(failed))
}

async fn drain(
    lookup: &impl Fn(&str) -> Option<OsString>,
    args: &[String],
    on: bool,
) -> Result<i32, String> {
    let host_id = with_host(args)?;
    let strict = args[1..].iter().any(|arg| arg == "--strict");
    let move_stopped = args[1..].iter().any(|arg| arg == "--move-stopped");
    if let Some(unknown) = args[1..]
        .iter()
        .find(|arg| !on || !matches!(arg.as_str(), "--strict" | "--move-stopped"))
    {
        return Err(format!("unknown option {unknown}"));
    }
    let registry = Registry::open(open_store(lookup)?)?;
    registry.poll_all().await;
    let host = registry
        .host(host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    let upstream = host
        .upstream(MOVE_UNHEALTHY_AFTER)
        .map_err(|error| error.to_string())?;
    let (method, path) = if on {
        (
            hyper::Method::POST,
            if strict {
                "/v1/drain?strict=true"
            } else {
                "/v1/drain"
            },
        )
    } else {
        (hyper::Method::DELETE, "/v1/drain")
    };
    let (status, reply) = upstream
        .json(method, path, None, upstream::READ_TIMEOUT)
        .await
        .map_err(|error| error.to_string())?;
    if status != 200 {
        return Err(format!(
            "host {host_id} answered {status}: {}",
            reply["message"].as_str().unwrap_or("")
        ));
    }
    println!("{}", json!({"hostId": host_id, "drain": reply}));
    if !move_stopped {
        return Ok(0);
    }
    registry.poll_all().await;
    let (lines, failed) = move_stopped_off(&registry, host_id).await?;
    for line in lines {
        println!("{line}");
    }
    Ok(i32::from(failed))
}

const LIST_PAGE: usize = 1000;

async fn move_stopped_off(
    registry: &Registry,
    host_id: &str,
) -> Result<(Vec<Value>, bool), String> {
    let host = registry
        .host(host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    let mut tried = std::collections::HashSet::new();
    let mut assigned = BTreeMap::new();
    let mut lines = Vec::new();
    let mut failed = false;
    loop {
        let upstream = host
            .upstream(MOVE_UNHEALTHY_AFTER)
            .map_err(|error| error.to_string())?;
        let (status, listed) = upstream
            .json(
                hyper::Method::GET,
                &format!("/v1/sandboxes?limit={LIST_PAGE}"),
                None,
                upstream::READ_TIMEOUT,
            )
            .await
            .map_err(|error| error.to_string())?;
        if status != 200 {
            return Err(format!(
                "host {host_id} did not list its sandboxes ({status})"
            ));
        }
        let mut moved_any = false;
        for sandbox in listed["sandboxes"].as_array().into_iter().flatten() {
            let (Some(id), Some("stopped")) = (sandbox["id"].as_str(), sandbox["state"].as_str())
            else {
                continue;
            };
            if !tried.insert(id.to_string()) {
                continue;
            }
            match relocate(registry, host_id, id, None, &mut assigned).await {
                Ok(moved) => {
                    moved_any = true;
                    lines.push(moved);
                }
                Err(error) => {
                    failed = true;
                    lines.push(json!({"from": route::join(host_id, id), "error": error}));
                }
            }
        }
        if listed["truncated"] != true || !moved_any {
            if listed["truncated"] == true {
                failed = true;
                lines.push(json!({
                    "hostId": host_id,
                    "error": format!("more than {LIST_PAGE} sandboxes are left on the host, none of them movable now; run the command again once more of them have stopped"),
                }));
            }
            return Ok((lines, failed));
        }
    }
}

async fn move_command(
    lookup: &impl Fn(&str) -> Option<OsString>,
    args: &[String],
) -> Result<i32, String> {
    let (sandbox, target) = match args {
        [sandbox] => (sandbox, None),
        [sandbox, host] => (sandbox, Some(host.as_str())),
        _ => return Err("usage: kumobad fleet move SANDBOX [HOST]".into()),
    };
    let (host_id, sandbox_id) = route::split(sandbox)
        .ok_or_else(|| format!("{sandbox} is not a fleet sandbox id (HOST.SANDBOX)"))?;
    let registry = Registry::open(open_store(lookup)?)?;
    registry.poll_all().await;
    let moved = relocate(&registry, host_id, sandbox_id, target, &mut BTreeMap::new()).await?;
    println!("{moved}");
    Ok(0)
}

async fn reply_value(
    host: &health::Host,
    response: hyper::Response<hyper::body::Incoming>,
) -> (u16, Value) {
    let status = response.status().as_u16();
    let value = host
        .collect(MOVE_UNHEALTHY_AFTER, response.into_body())
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    (status, value)
}

async fn find_copy(registry: &Registry, source: &str, key: &str) -> Option<String> {
    for host in registry.hosts().iter() {
        if host.record.host_id == source {
            continue;
        }
        let Ok(upstream) = host.upstream(MOVE_UNHEALTHY_AFTER) else {
            continue;
        };
        let Ok((200, listed)) = upstream
            .json(
                hyper::Method::GET,
                "/v1/sandboxes?limit=100000",
                None,
                upstream::READ_TIMEOUT,
            )
            .await
        else {
            continue;
        };
        let found = listed["sandboxes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|sandbox| sandbox["movedFrom"] == key)
            .and_then(|sandbox| sandbox["id"].as_str());
        if let Some(id) = found {
            return Some(route::join(&host.record.host_id, id));
        }
    }
    None
}

enum Attempt {
    Copied(String, u64),
    Next(String),
    Failed(String),
}

async fn copy_to(
    source: &health::Host,
    sandbox_id: &str,
    marker: u64,
    key: &str,
    destination: &Arc<health::Host>,
    assigned: &BTreeMap<String, u64>,
) -> Attempt {
    let from = route::join(&source.record.host_id, sandbox_id);
    let to_host = &destination.record.host_id;
    let upstream = match source.upstream(MOVE_UNHEALTHY_AFTER) {
        Ok(upstream) => upstream,
        Err(error) => return Attempt::Failed(error.to_string()),
    };
    let request = match hyper::Request::get(format!("/v1/sandboxes/{sandbox_id}/export"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
    {
        Ok(request) => request,
        Err(error) => return Attempt::Failed(error.to_string()),
    };
    let export = match upstream.send(request).await {
        Ok(export) => export,
        Err(error) => return Attempt::Failed(error.to_string()),
    };
    if !export.status().is_success() {
        let (status, reply) = reply_value(source, export).await;
        return Attempt::Failed(format!(
            "host {} would not export {sandbox_id} ({status}): {}",
            source.record.host_id,
            reply["message"].as_str().unwrap_or("")
        ));
    }
    let length = export
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let exported = export
        .headers()
        .get(crate::http::STOP_MARKER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if exported != Some(marker) {
        return Attempt::Failed(format!("{from} changed while the move began; run it again"));
    }
    if !place::room_for(destination, assigned, length) {
        return Attempt::Next(format!(
            "host {to_host} has no room for the {length}-byte archive"
        ));
    }
    let imported = match place::send_import(
        destination,
        MOVE_UNHEALTHY_AFTER,
        export.into_body(),
        Some(key),
    )
    .await
    {
        Ok(imported) => imported,
        Err(error) => {
            return Attempt::Next(format!("host {to_host} did not answer the import: {error}"));
        }
    };
    let status = imported.status().as_u16();
    let reply: Value = http_body_util::BodyExt::collect(imported.into_body())
        .await
        .ok()
        .and_then(|collected| serde_json::from_slice(&collected.to_bytes()).ok())
        .unwrap_or(Value::Null);
    match reply["id"].as_str() {
        Some(to) if (200..300).contains(&status) => Attempt::Copied(to.to_string(), length),
        _ => Attempt::Next(format!(
            "host {to_host} did not import {from} ({status}): {}",
            reply["message"].as_str().unwrap_or("")
        )),
    }
}

async fn relocate(
    registry: &Registry,
    host_id: &str,
    sandbox_id: &str,
    target: Option<&str>,
    assigned: &mut BTreeMap<String, u64>,
) -> Result<Value, String> {
    let from = route::join(host_id, sandbox_id);
    if target == Some(host_id) {
        return Err(format!("{from} is already on {host_id}"));
    }
    let source = registry
        .host(host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    let upstream = source
        .upstream(MOVE_UNHEALTHY_AFTER)
        .map_err(|error| error.to_string())?;
    let (status, summary) = upstream
        .json(
            hyper::Method::GET,
            &format!("/v1/sandboxes/{sandbox_id}"),
            None,
            upstream::READ_TIMEOUT,
        )
        .await
        .map_err(|error| error.to_string())?;
    if status != 200 {
        return Err(format!(
            "host {host_id} would not export {sandbox_id} ({status}): {}",
            summary["message"].as_str().unwrap_or("")
        ));
    }
    if summary["state"] != "stopped" {
        return Err(format!("{from} is not stopped; stop it and move it again"));
    }
    let marker = summary["stoppedAtMs"].as_u64().unwrap_or(0);
    let key = format!("{from}@{marker}");
    let candidates = match target {
        Some(target) => vec![
            registry
                .host(target)
                .ok_or_else(|| format!("no host {target} in this fleet"))?,
        ],
        None => place::import_targets(
            &registry.hosts(),
            MOVE_UNHEALTHY_AFTER,
            Some(source.as_ref()),
            assigned,
            0,
        )
        .map_err(|error| error.to_string())?,
    };
    let mut copied = find_copy(registry, host_id, &key).await;
    let mut sent = 0;
    let mut why = Vec::new();
    for destination in &candidates {
        if copied.is_some() {
            break;
        }
        match copy_to(&source, sandbox_id, marker, &key, destination, assigned).await {
            Attempt::Copied(to, length) => {
                copied = Some(to);
                sent = length;
            }
            Attempt::Next(reason) => {
                copied = find_copy(registry, host_id, &key).await;
                why.push(reason);
            }
            Attempt::Failed(reason) => return Err(reason),
        }
    }
    let Some(to) = copied else {
        return Err(format!("{from} stays on {host_id}: {}", why.join("; ")));
    };
    let (to_host, to_id) = route::split(&to)
        .map(|(host, id)| (host.to_string(), id.to_string()))
        .ok_or_else(|| format!("the new copy has an unexpected id {to}"))?;
    *assigned.entry(to_host.clone()).or_default() += sent.max(1);
    settle(registry, host_id, sandbox_id, marker, &to_host, &to_id).await
}

async fn settle(
    registry: &Registry,
    host_id: &str,
    sandbox_id: &str,
    marker: u64,
    to_host: &str,
    to_id: &str,
) -> Result<Value, String> {
    let from = route::join(host_id, sandbox_id);
    let to = route::join(to_host, to_id);
    let source = registry
        .host(host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    let deleted = match source.upstream(MOVE_UNHEALTHY_AFTER) {
        Ok(upstream) => upstream
            .json(
                hyper::Method::DELETE,
                &format!("/v1/sandboxes/{sandbox_id}?ifStoppedAtMs={marker}"),
                None,
                upstream::READ_TIMEOUT,
            )
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    match deleted {
        Ok((200, _)) => Ok(json!({"from": from, "to": to})),
        Ok((409, _)) => {
            let removed = match registry.host(to_host) {
                Some(copy) => match copy.upstream(MOVE_UNHEALTHY_AFTER) {
                    Ok(upstream) => matches!(
                        upstream
                            .json(
                                hyper::Method::DELETE,
                                &format!("/v1/sandboxes/{to_id}"),
                                None,
                                upstream::READ_TIMEOUT,
                            )
                            .await,
                        Ok((200, _))
                    ),
                    Err(_) => false,
                },
                None => false,
            };
            Err(if removed {
                format!(
                    "{from} changed after it was exported, so it stays on {host_id} and the copy {to} was removed; move it again"
                )
            } else {
                format!(
                    "{from} changed after it was exported, so it stays on {host_id}; the copy {to} could not be removed, so both exist"
                )
            })
        }
        Ok((status, reply)) => Err(format!(
            "{from} is now {to}, but deleting the original failed ({status}): {}",
            reply["message"].as_str().unwrap_or("")
        )),
        Err(error) => Err(format!(
            "{from} is now {to}, but deleting the original failed: {error}"
        )),
    }
}

const MOVE_UNHEALTHY_AFTER: u32 = 1;

#[derive(Default)]
struct AddOptions {
    code: Option<String>,
    code_file: Option<PathBuf>,
    url: Option<String>,
    token_file: Option<PathBuf>,
    preview_url: Option<String>,
    ca: Option<PathBuf>,
    fingerprint: Option<String>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    name: Option<String>,
    labels: BTreeMap<String, String>,
}

fn parse_add(args: &[String], labels_allowed: bool) -> Result<AddOptions, String> {
    let mut options = AddOptions::default();
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        if pairing::is_code(flag) && options.code.is_none() {
            options.code = Some(flag.trim().to_string());
            continue;
        }
        let value = iter
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .clone();
        let slot = match flag.as_str() {
            "--label" if labels_allowed => {
                let (key, value) = value
                    .split_once('=')
                    .ok_or_else(|| format!("--label {value}: write key=value"))?;
                options.labels.insert(key.to_string(), value.to_string());
                continue;
            }
            "--url" => &mut options.url,
            "--preview-url" => &mut options.preview_url,
            "--fingerprint" => &mut options.fingerprint,
            "--name" => &mut options.name,
            "--code-file" if pairing::is_code(&value) => {
                return Err(
                    "--code-file takes a file path; pipe the code in with --code-file -".into(),
                );
            }
            "--code-file" => {
                options.code_file = Some(value.into());
                continue;
            }
            "--token-file" => {
                options.token_file = Some(value.into());
                continue;
            }
            "--ca" => {
                options.ca = Some(value.into());
                continue;
            }
            "--cert" => {
                options.cert = Some(value.into());
                continue;
            }
            "--key" => {
                options.key = Some(value.into());
                continue;
            }
            other => return Err(format!("unknown option {other}; see kumobad fleet --help")),
        };
        *slot = Some(value);
    }
    crate::model::check_label_keys(&options.labels)?;
    let manual = [
        ("--token-file", options.token_file.is_some()),
        ("--ca", options.ca.is_some()),
        ("--fingerprint", options.fingerprint.is_some()),
        ("--cert", options.cert.is_some()),
        ("--key", options.key.is_some()),
    ];
    if options.code.is_some() && options.code_file.is_some() {
        return Err("give the pairing code as an argument or with --code-file, not both".into());
    }
    if options.code.is_some() || options.code_file.is_some() {
        if let Some((flag, _)) = manual.iter().find(|(_, set)| *set) {
            return Err(format!(
                "{flag} does not go with a pairing code: the code brings the host's certificate and pairing brings the rest"
            ));
        }
        return Ok(options);
    }
    if options.name.is_some() {
        return Err("--name goes with a pairing code".into());
    }
    if options.url.is_none() || options.token_file.is_none() {
        return Err(
            "give the pairing code `kumobad host init` printed on the host, as an argument or with --code-file, or --url and --token-file"
                .into(),
        );
    }
    if options.ca.is_some() && options.fingerprint.is_some() {
        return Err("give --ca or --fingerprint, not both".into());
    }
    if options.cert.is_some() != options.key.is_some() {
        return Err("--cert and --key come together".into());
    }
    Ok(options)
}

const CODE_FILE_LIMIT: u64 = 64 * 1024;

fn read_code(
    mut options: AddOptions,
    stdin: impl Read,
    interactive: bool,
) -> Result<AddOptions, String> {
    let Some(path) = options.code_file.take() else {
        return Ok(options);
    };
    let from_stdin = path == Path::new("-");
    if from_stdin && interactive {
        eprintln!("kumobad fleet: paste the pairing code, then press Ctrl-D");
    }
    let mut text = Vec::new();
    let read = if from_stdin {
        stdin.take(CODE_FILE_LIMIT + 1).read_to_end(&mut text)
    } else {
        std::fs::File::open(&path)
            .and_then(|file| file.take(CODE_FILE_LIMIT + 1).read_to_end(&mut text))
    };
    read.map_err(|error| {
        if from_stdin {
            format!("cannot read the pairing code from stdin: {error}")
        } else {
            format!("cannot read {}: {error}", path.display())
        }
    })?;
    if text.len() as u64 > CODE_FILE_LIMIT {
        return Err(if from_stdin {
            "the pairing code on stdin is too large".into()
        } else {
            "the pairing code file is too large".into()
        });
    }
    let text = String::from_utf8_lossy(&text);
    options.code = Some(text.trim_start_matches('\u{feff}').trim().to_string());
    Ok(options)
}

fn options_from(
    args: &[String],
    labels_allowed: bool,
    stdin: impl Read,
    interactive: bool,
) -> Result<AddOptions, String> {
    let options = read_code(parse_add(args, labels_allowed)?, stdin, interactive)?;
    if let Some(code) = &options.code {
        pairing::decode(code)?;
    }
    Ok(options)
}

struct Reached {
    host_id: String,
    url: String,
    preview_url: Option<String>,
    credentials: Credentials,
    info: Value,
    certificate_expires_at_ms: Option<u64>,
    issued: Option<String>,
}

impl Reached {
    fn blame(&self, error: String) -> String {
        match &self.issued {
            Some(issued) => format!(
                "{error}. Pairing already spent the code and the host issued {issued} to this fleet; it stays valid until it expires or `kumobad host init --force` on the host replaces its client CA"
            ),
            None => error,
        }
    }
}

fn endpoints(
    options: &AddOptions,
    code: &pairing::Code,
    saved: Option<&hosts::HostRecord>,
) -> (String, Option<String>) {
    let url = options.url.clone().unwrap_or_else(|| code.url.clone());
    let preview_url = options
        .preview_url
        .clone()
        .or_else(|| code.preview_url.clone())
        .or_else(|| saved.and_then(|record| record.preview_url.clone()));
    (url, preview_url)
}

fn check_before_pairing(
    store: &Store,
    code: &pairing::Code,
    url: &str,
    preview_url: Option<&str>,
    repairing: Option<&str>,
) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!(
            "{url}: pairing needs an https:// URL, since the code's fingerprint is checked only over TLS"
        ));
    }
    if let Some(preview_url) = preview_url {
        upstream::Target::new(preview_url, &Credentials::default(), false)
            .map_err(|error| format!("the preview URL is not usable: {error}"))?;
    }
    for record in store.load()? {
        if Some(record.host_id.as_str()) == repairing {
            continue;
        }
        let Ok(saved) = store.credentials(&record) else {
            continue;
        };
        let same = saved
            .fingerprint
            .as_deref()
            .and_then(|known| upstream::parse_fingerprint(known).ok())
            .zip(upstream::parse_fingerprint(&code.fingerprint).ok())
            .is_some_and(|(known, offered)| known == offered);
        if same {
            return Err(match repairing {
                Some(host_id) => format!(
                    "that code is for host {}, not {host_id}: nothing was paired",
                    record.host_id
                ),
                None => format!(
                    "that code is for host {}, already in this fleet: use `kumobad fleet repair {} <code>` to pair it again; nothing was paired",
                    record.host_id, record.host_id
                ),
            });
        }
    }
    Ok(())
}

async fn reach(
    store: &Store,
    options: &AddOptions,
    repairing: Option<&hosts::HostRecord>,
) -> Result<Reached, String> {
    let (url, preview_url, credentials, paired) = match &options.code {
        Some(code) => {
            let code = pairing::decode(code)?;
            let (url, preview_url) = endpoints(options, &code, repairing);
            check_before_pairing(
                store,
                &code,
                &url,
                preview_url.as_deref(),
                repairing.map(|record| record.host_id.as_str()),
            )?;
            let paired = pairing::pair(&code, &url, options.name.as_deref()).await?;
            (url, preview_url, paired.credentials.clone(), Some(paired))
        }
        None => {
            let read = |path: &Option<PathBuf>| path.as_deref().map(read_text).transpose();
            let credentials = Credentials {
                token: read(&options.token_file)?
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                ca_pem: read(&options.ca)?,
                fingerprint: options.fingerprint.clone(),
                cert_pem: read(&options.cert)?,
                key_pem: read(&options.key)?,
            };
            let url = options.url.clone().unwrap_or_default();
            (url, options.preview_url.clone(), credentials, None)
        }
    };
    let mut reached = Reached {
        host_id: String::new(),
        url,
        preview_url,
        credentials,
        info: Value::Null,
        certificate_expires_at_ms: paired.as_ref().map(|paired| paired.not_after_ms),
        issued: paired.as_ref().map(pairing::Paired::describe),
    };
    let info = identify(
        &reached.url,
        reached.preview_url.as_deref(),
        &reached.credentials,
    )
    .await
    .map_err(|error| reached.blame(error))?;
    let host_id = info["hostId"]
        .as_str()
        .ok_or_else(|| reached.blame("the host's /v1/info has no hostId".into()))?
        .to_string();
    if let Some(paired) = &paired
        && paired.host_id != host_id
    {
        return Err(reached.blame(format!(
            "pairing answered for host {}, but {} reports hostId {host_id}",
            paired.host_id, reached.url
        )));
    }
    reached.host_id = host_id;
    reached.info = info;
    Ok(reached)
}

async fn add_host(store: &Store, options: AddOptions) -> Result<Value, String> {
    let reached = reach(store, &options, None).await?;
    let record = store
        .add(NewHost {
            host_id: reached.host_id.clone(),
            url: reached.url.clone(),
            preview_url: reached.preview_url.clone(),
            labels: options.labels,
            credentials: reached.credentials.clone(),
        })
        .map_err(|error| reached.blame(error))?;
    Ok(json!({
        "added": record.host_id,
        "url": record.url,
        "version": reached.info["version"],
        "clientCertificateExpiresAtMs": reached.certificate_expires_at_ms,
    }))
}

async fn repair_host(store: &Store, host_id: &str, options: AddOptions) -> Result<Value, String> {
    let existing = store
        .load()?
        .into_iter()
        .find(|record| record.host_id == host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    if options.code.is_none() {
        return Err(
            "give the new pairing code: kumobad fleet repair HOST CODE, or HOST --code-file FILE"
                .into(),
        );
    }
    let reached = reach(store, &options, Some(&existing)).await?;
    if reached.host_id != host_id {
        return Err(reached.blame(format!(
            "that code pairs host {}, not {host_id}: use `kumobad fleet add` for another host",
            reached.host_id
        )));
    }
    store
        .replace(
            host_id,
            &reached.url,
            reached.preview_url.clone(),
            &reached.credentials,
        )
        .map_err(|error| reached.blame(error))?;
    Ok(json!({
        "repaired": host_id,
        "url": reached.url,
        "version": reached.info["version"],
        "clientCertificateExpiresAtMs": reached.certificate_expires_at_ms,
    }))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))
}

pub async fn identify(
    url: &str,
    preview_url: Option<&str>,
    credentials: &Credentials,
) -> Result<Value, String> {
    let upstream = upstream::Upstream::new("new-host", url, preview_url, credentials)?;
    let (status, info) = upstream
        .json(hyper::Method::GET, "/v1/info", None, upstream::READ_TIMEOUT)
        .await
        .map_err(|error| error.to_string())?;
    if status == 404 {
        return Err(health::no_info());
    }
    if status != 200 {
        return Err(format!(
            "{url} answered GET /v1/info with {status}: {}",
            info["message"].as_str().unwrap_or("")
        ));
    }
    let version = info["version"].as_str().unwrap_or("unknown");
    health::check_version(health::VERSION, version)?;
    Ok(info)
}

async fn add(
    lookup: &impl Fn(&str) -> Option<OsString>,
    args: &[String],
    stdin: impl Read,
    interactive: bool,
) -> Result<i32, String> {
    let options = options_from(args, true, stdin, interactive)?;
    let store = open_store(lookup)?;
    println!("{}", add_host(&store, options).await?);
    Ok(0)
}

async fn repair(
    lookup: &impl Fn(&str) -> Option<OsString>,
    args: &[String],
    stdin: impl Read,
    interactive: bool,
) -> Result<i32, String> {
    let host_id = with_host(args)?;
    let options = options_from(&args[1..], false, stdin, interactive)?;
    let store = open_store(lookup)?;
    println!("{}", repair_host(&store, host_id, options).await?);
    Ok(0)
}

async fn serve(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<i32, String> {
    let hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .map_err(|error| error.to_string())?;
    let paths = paths(lookup)?;
    let network = listen::network(&SETTINGS, lookup, &paths.home)?;
    let poll = Duration::from_millis(number(lookup, "KUMOBA_FLEET_POLL_MS", 2000u64, |ms| {
        *ms >= 100
    })?);
    let unhealthy_after = number(lookup, "KUMOBA_FLEET_UNHEALTHY_AFTER", 3u32, |n| *n > 0)?;
    std::fs::create_dir_all(paths.home.join("fleet"))
        .map_err(|error| format!("cannot create {}: {error}", paths.home.display()))?;
    let tokens = Arc::new(Tokens::open(paths.token.clone(), true, None)?);
    let registry = Registry::open(Store::open(paths.hosts.clone(), &paths.key)?)?;
    registry.poll_all().await;
    let fleet = Arc::new(Fleet::new(registry, tokens.clone(), unhealthy_after));
    let open_files = listen::raise_open_file_limit();
    let prepared = listen::prepare(network)?;
    let tls = prepared.tls();
    tokio::spawn(crate::reload_on_hangup(hangup, move || {
        crate::reload(tls.as_deref(), &tokens);
    }));
    let listening = prepared.bind().await?;
    *fleet
        .public_url
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = listening.preview_url.clone();
    let mut ready = json!({
        "version": health::VERSION,
        "socket": listening.socket,
        "listen": listening.listen,
        "previewListen": listening.preview_listen,
        "previewUrl": listening.preview_url,
        "tokenFile": paths.token,
        "hostsFile": paths.hosts,
        "hosts": fleet.describe_hosts().iter().map(|host| json!({"hostId": host["hostId"], "state": host["state"]})).collect::<Vec<_>>(),
    });
    if let Some(mode) = listening.tls {
        ready["tls"] = json!(mode);
    }
    crate::stderr::event(Level::Info, "fleet_ready", ready);
    let socket = listening.socket.clone();
    let poller = fleet.clone();
    tokio::spawn(async move {
        let mut states: BTreeMap<String, State> = BTreeMap::new();
        loop {
            tokio::time::sleep(poll).await;
            poller.registry.poll_all().await;
            for host in poller.registry.hosts().iter() {
                let state = host.state(poller.unhealthy_after);
                if states.insert(host.record.host_id.clone(), state) != Some(state) {
                    crate::stderr::event(
                        host_level(state),
                        "fleet_host",
                        json!({
                            "hostId": host.record.host_id,
                            "state": state,
                            "error": host.describe(poller.unhealthy_after)["lastError"],
                        }),
                    );
                }
            }
        }
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| error.to_string())?;
    let serving = listening.serve(fleet, listen::Limits::for_open_files(open_files));
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    serving.stop();
    if let Some(path) = &socket {
        let _ = std::fs::remove_file(path);
    }
    Ok(0)
}
