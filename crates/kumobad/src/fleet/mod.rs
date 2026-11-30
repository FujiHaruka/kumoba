mod health;
mod hosts;
mod merge;
mod place;
mod preview;
mod route;
#[cfg(test)]
mod tests;
mod upstream;

use crate::{listen, tokens::Tokens};
use health::{Registry, State};
use hosts::{Credentials, NewHost, Store};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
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
};

pub struct Fleet {
    registry: Registry,
    tokens: Arc<Tokens>,
    unhealthy_after: u32,
    public_url: RwLock<Option<String>>,
}

impl Fleet {
    fn new(registry: Registry, tokens: Arc<Tokens>, unhealthy_after: u32) -> Self {
        Self {
            registry,
            tokens,
            unhealthy_after,
            public_url: RwLock::new(None),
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
  kumobad fleet add --url URL --token-file FILE [--preview-url URL]
                    [--ca FILE | --fingerprint SHA256] [--cert FILE --key FILE]
                    [--label key=value]...
                         add a host; its id comes from its GET /v1/info
  kumobad fleet list     every host with its state, version, capacity and last error (JSON)
  kumobad fleet check    one line per host: state, transport, version, guest protocol,
                         hypervisor, images and running slots; exits 1 when one is not usable
  kumobad fleet drain HOST [--strict] | undrain HOST
                         drain or undrain one host for every client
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
    let result = match args.first().map(String::as_str) {
        None | Some("serve") => serve(&lookup).await,
        Some("--help" | "-h" | "help") => {
            print!("{USAGE}");
            Ok(0)
        }
        Some("add") => add(&lookup, &args[1..]).await,
        Some("list") => list(&lookup).await,
        Some("check") => check(&lookup).await,
        Some("remove") => with_host(&args[1..]).and_then(|host| {
            let store = open_store(&lookup)?;
            store.remove(host)?;
            println!("{}", json!({"removed": host}));
            Ok(0)
        }),
        Some("drain") => drain(&lookup, &args[1..], true).await,
        Some("undrain") => drain(&lookup, &args[1..], false).await,
        Some(other) => Err(format!(
            "unknown fleet command {other}; see kumobad fleet --help"
        )),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("kumobad fleet: {error}");
            1
        }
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
    if let Some(unknown) = args[1..].iter().find(|arg| *arg != "--strict" || !on) {
        return Err(format!("unknown option {unknown}"));
    }
    let registry = Registry::open(open_store(lookup)?)?;
    let host = registry
        .host(host_id)
        .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
    let upstream = host.upstream.as_ref().map_err(Clone::clone)?;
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
        .json(method, path, None)
        .await
        .map_err(|error| error.to_string())?;
    if status != 200 {
        return Err(format!(
            "host {host_id} answered {status}: {}",
            reply["message"].as_str().unwrap_or("")
        ));
    }
    println!("{}", json!({"hostId": host_id, "drain": reply}));
    Ok(0)
}

struct AddOptions {
    url: String,
    token_file: PathBuf,
    preview_url: Option<String>,
    ca: Option<PathBuf>,
    fingerprint: Option<String>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    labels: BTreeMap<String, String>,
}

fn parse_add(args: &[String]) -> Result<AddOptions, String> {
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    let mut labels = BTreeMap::new();
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let value = iter
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .clone();
        match flag.as_str() {
            "--label" => {
                let (key, value) = value
                    .split_once('=')
                    .ok_or_else(|| format!("--label {value}: write key=value"))?;
                labels.insert(key.to_string(), value.to_string());
            }
            "--url" | "--token-file" | "--preview-url" | "--ca" | "--fingerprint" | "--cert"
            | "--key" => {
                values.insert(&flag[2..], value);
            }
            other => return Err(format!("unknown option {other}; see kumobad fleet --help")),
        }
    }
    crate::model::check_label_keys(&labels)?;
    let mut take = |name: &str| values.remove(name);
    let options = AddOptions {
        url: take("url").ok_or("--url is required")?,
        token_file: take("token-file").ok_or("--token-file is required")?.into(),
        preview_url: take("preview-url"),
        ca: take("ca").map(PathBuf::from),
        fingerprint: take("fingerprint"),
        cert: take("cert").map(PathBuf::from),
        key: take("key").map(PathBuf::from),
        labels,
    };
    if options.ca.is_some() && options.fingerprint.is_some() {
        return Err("give --ca or --fingerprint, not both".into());
    }
    if options.cert.is_some() != options.key.is_some() {
        return Err("--cert and --key come together".into());
    }
    Ok(options)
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
        .json(hyper::Method::GET, "/v1/info", None)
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

async fn add(lookup: &impl Fn(&str) -> Option<OsString>, args: &[String]) -> Result<i32, String> {
    let options = parse_add(args)?;
    let credentials = Credentials {
        token: read_text(&options.token_file)?.trim().to_string(),
        ca_pem: options.ca.as_deref().map(read_text).transpose()?,
        fingerprint: options.fingerprint,
        cert_pem: options.cert.as_deref().map(read_text).transpose()?,
        key_pem: options.key.as_deref().map(read_text).transpose()?,
    };
    let info = identify(&options.url, options.preview_url.as_deref(), &credentials).await?;
    let host_id = info["hostId"]
        .as_str()
        .ok_or("the host's /v1/info has no hostId")?
        .to_string();
    let store = open_store(lookup)?;
    let record = store.add(NewHost {
        host_id,
        url: options.url,
        preview_url: options.preview_url,
        labels: options.labels,
        credentials,
    })?;
    println!(
        "{}",
        json!({"added": record.host_id, "url": record.url, "version": info["version"]})
    );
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
        "type": "kumobad",
        "event": "fleet_ready",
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
    crate::stderr::line(ready);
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
                    crate::stderr::line(json!({
                        "type": "kumobad",
                        "event": "fleet_host",
                        "hostId": host.record.host_id,
                        "state": state,
                        "error": host.describe(poller.unhealthy_after)["lastError"],
                    }));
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
