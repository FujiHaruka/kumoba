mod access_log;
mod catalog;
mod dial;
mod events;
mod fleet;
mod host;
mod host_tls;
mod hourly;
mod http;
mod listen;
mod max_running;
mod metrics;
mod model;
mod pairing;
mod preview;
mod service;
mod stderr;
mod terminal;
#[cfg(test)]
mod testing;
mod tls;
mod tokens;
mod warm;

use kumoba::{AccessSink, ExitSink, Runtime, RuntimeConfig};
use service::{Service, ServiceConfig};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use stderr::Level;

struct Options {
    home: PathBuf,
    egress: kumoba::EgressConfig,
    state_dir: PathBuf,
    worker: PathBuf,
    view: PathBuf,
    images: BTreeMap<String, PathBuf>,
    network: listen::Network,
    tokens: tokens::Tokens,
    token_file: PathBuf,
    token_file_next: Option<PathBuf>,
    max_running: max_running::MaxRunning,
    memory_budget: Option<max_running::MemoryBudget>,
    min_free_disk_bytes: u64,
    prune_stopped_on_disk_pressure_ms: Option<u64>,
    labels: BTreeMap<String, String>,
    drain: service::Drain,
    disk_mode: Option<kumoba::DiskMode>,
}

fn home() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("KUMOBA_HOME") {
        return Ok(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".kumoba"))
        .ok_or_else(|| "set KUMOBA_HOME or HOME".to_string())
}

fn env_path_or(name: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(default)
}

fn parse_images(value: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    value
        .split(',')
        .filter(|pair| !pair.trim().is_empty())
        .map(|pair| {
            pair.split_once('=')
                .map(|(name, path)| (name.trim().to_string(), PathBuf::from(path.trim())))
                .ok_or_else(|| format!("invalid image mapping {pair}"))
        })
        .collect()
}

fn discover_images(dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", dir.display())),
    };
    let mut images = BTreeMap::new();
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().is_some_and(|extension| extension == "raw")
            && let Some(name) = path.file_stem().and_then(|stem| stem.to_str())
        {
            images.insert(name.to_string(), path);
        } else if path.join("machine.json").is_file()
            && let Some(name) = path.file_name().and_then(|name| name.to_str())
        {
            images.insert(name.to_string(), path);
        }
    }
    Ok(images)
}

fn default_worker() -> PathBuf {
    beside_executable("kumoba-worker")
}

fn beside_executable(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn macos_image(extra: &[String]) -> Result<i32, String> {
    if !cfg!(target_os = "macos") {
        return Err("macOS images can only be built on an Apple silicon Mac".into());
    }
    let home = home()?;
    let worker = env_path_or("KUMOBAD_WORKER", default_worker);
    let agent = env_path_or("KUMOBAD_MACOS_AGENT", || {
        beside_executable("kumoba-guest-macos")
    });
    for (path, what) in [
        (&worker, "kumoba-worker"),
        (&agent, "the macOS kumoba-guest"),
    ] {
        if !path.is_file() {
            return Err(format!("{what} not found at {}", path.display()));
        }
    }
    let status = std::process::Command::new(&worker)
        .arg("macos-image")
        .arg("--out")
        .arg(home.join("images").join("macos"))
        .arg("--agent")
        .arg(&agent)
        .arg("--cache")
        .arg(home.join("cache"))
        .args(extra)
        .status()
        .map_err(|error| format!("cannot run {}: {error}", worker.display()))?;
    Ok(status.code().unwrap_or(1))
}

const HOST_USAGE: &str = "usage: kumobad host init [--address <name-or-ip>]... [--force]
       kumobad host pair-code";

struct HostInit {
    addresses: Vec<String>,
    force: bool,
}

fn host_init_args(args: &[String]) -> Result<HostInit, String> {
    let mut init = HostInit {
        addresses: Vec::new(),
        force: false,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--force" => init.force = true,
            "--address" => init.addresses.push(
                args.next()
                    .ok_or_else(|| format!("--address needs a value\n{HOST_USAGE}"))?
                    .clone(),
            ),
            other => match other.strip_prefix("--address=") {
                Some(address) => init.addresses.push(address.to_string()),
                None => return Err(format!("unknown argument {other}\n{HOST_USAGE}")),
            },
        }
    }
    Ok(init)
}

fn print_pair_code(
    home: &Path,
    files: &host_tls::HostFiles,
    state_dir: &Path,
) -> Result<(), String> {
    let config = files.config()?;
    let network = listen::network(&listen::KUMOBAD, |name| std::env::var_os(name), home)?;
    if !network.tls.as_ref().is_some_and(|tls| tls.pairing) {
        return Err(format!(
            "KUMOBAD_TLS_CERT, KUMOBAD_TLS_KEY or KUMOBAD_TLS_CLIENT_CA is set, so kumobad serves those files instead of {} and cannot pair; unset them",
            files.dir.display()
        ));
    }
    let listen = network
        .listen
        .unwrap_or_else(|| host_tls::DEFAULT_HOST_LISTEN.to_string());
    let (token, expires_at_ms) = pairing::issue(state_dir, pairing::now_ms())?;
    let code = pairing::Code {
        url: host_tls::https_url(&config.address, &listen),
        preview_url: network.preview_url,
        fingerprint: pairing::fingerprint(&files.server_cert())?,
        pairing_token: token,
    };
    eprintln!(
        "kumobad host: pairing code for {} (one use, expires in {} minutes; the token is kept hashed in {}):",
        code.url,
        expires_at_ms.saturating_sub(pairing::now_ms()) / 60_000,
        state_dir.display()
    );
    println!("{}", pairing::encode(&code));
    Ok(())
}

fn host_command(args: &[String]) -> Result<(), String> {
    let home = home()?;
    let files = host_tls::HostFiles::in_home(&home);
    let state_dir = env_path_or("KUMOBAD_STATE_DIR", || home.join("state"));
    match args.first().map(String::as_str) {
        Some("pair-code") if args.len() == 1 => {
            if !files.configured() {
                return Err(format!(
                    "{} has no host files: run kumobad host init first",
                    files.dir.display()
                ));
            }
            print_pair_code(&home, &files, &state_dir)
        }
        Some("init") => {
            let init = host_init_args(&args[1..])?;
            let done = host_tls::init(
                &files,
                &init.addresses,
                &host_tls::known_names(),
                init.force,
            )?;
            if done.created {
                pairing::revoke_all(&state_dir)?;
            }
            let what = if done.created { "wrote" } else { "kept" };
            eprintln!(
                "kumobad host: {what} the host certificate and client CA in {}",
                files.dir.display()
            );
            eprintln!(
                "kumobad host: the certificate covers {}",
                done.config.names.join(", ")
            );
            eprintln!(
                "kumobad host: restart kumobad to serve the API and previews over TLS on the network, or send it SIGHUP if it already does"
            );
            print_pair_code(&home, &files, &state_dir)
        }
        _ => Err(HOST_USAGE.to_string()),
    }
}

fn options() -> Result<Options, String> {
    let home = home()?;
    let images = match std::env::var("KUMOBAD_IMAGES") {
        Ok(value) => parse_images(&value)?,
        Err(_) => discover_images(&home.join("images"))?,
    };
    if images.is_empty() {
        return Err(format!(
            "no images: put a disk image at {}/<name>.raw (scripts/install.sh downloads one) or set KUMOBAD_IMAGES=name=/path.raw",
            home.join("images").display()
        ));
    }
    let token_file = std::env::var_os("KUMOBAD_TOKEN_FILE").map(PathBuf::from);
    let token_file_next = std::env::var_os("KUMOBAD_TOKEN_FILE_NEXT").map(PathBuf::from);
    if token_file.is_none() {
        std::fs::create_dir_all(&home)
            .map_err(|error| format!("cannot create {}: {error}", home.display()))?;
    }
    let token_file_or_default = token_file.clone().unwrap_or_else(|| home.join("token"));
    let tokens = tokens::Tokens::open(
        token_file_or_default.clone(),
        token_file.is_none(),
        token_file_next.clone(),
    )?;
    let worker = env_path_or("KUMOBAD_WORKER", default_worker);
    if !worker.is_file() {
        return Err(format!(
            "kumoba-worker not found at {}; install it next to kumobad or set KUMOBAD_WORKER",
            worker.display()
        ));
    }
    let network = listen::network(&listen::KUMOBAD, |name| std::env::var_os(name), &home)?;
    let mut egress = kumoba::EgressConfig::parse(
        &std::env::var("KUMOBAD_ALLOW_PRIVATE_HOSTS").unwrap_or_default(),
        std::env::var("KUMOBAD_UPSTREAM_PROXY").ok().as_deref(),
        &std::env::var("KUMOBAD_NO_PROXY").unwrap_or_default(),
    )
    .map_err(|error| format!("invalid egress configuration: {error}"))?;
    let connect_by = std::env::var("KUMOBAD_UPSTREAM_PROXY_CONNECT").unwrap_or_default();
    egress.upstream_proxy = match (egress.upstream_proxy, connect_by.as_str()) {
        (proxy, "" | "address") => proxy,
        (proxy, "host") => proxy.map(|proxy| proxy.connect_by_name(true)),
        _ => return Err("KUMOBAD_UPSTREAM_PROXY_CONNECT must be address or host".into()),
    };
    Ok(Options {
        home: home.clone(),
        egress,
        state_dir: env_path_or("KUMOBAD_STATE_DIR", || home.join("state")),
        worker,
        view: env_path_or("KUMOBAD_VIEW", || beside_executable("kumoba-view-host")),
        images,
        network,
        tokens,
        token_file: token_file_or_default,
        token_file_next,
        max_running: max_running::resolve(
            |name| std::env::var_os(name),
            max_running::host_memory,
            max_running::host_cpus,
        )?,
        memory_budget: max_running::memory_budget(
            |name| std::env::var_os(name),
            max_running::host_memory,
        )?,
        min_free_disk_bytes: max_running::min_free_disk_bytes(|name| std::env::var_os(name))?,
        prune_stopped_on_disk_pressure_ms: max_running::prune_stopped_on_disk_pressure_ms(
            |name| std::env::var_os(name),
        )?,
        labels: host::host_labels(std::env::var_os("KUMOBAD_HOST_LABELS"))?,
        drain: drain_on_start(std::env::var("KUMOBAD_DRAIN_ON_START").ok().as_deref())?,
        disk_mode: disk_mode(std::env::var("KUMOBAD_DISK_MODE").ok().as_deref())?,
    })
}

fn disk_mode(value: Option<&str>) -> Result<Option<kumoba::DiskMode>, String> {
    match value.map(str::trim) {
        None | Some("" | "auto") => Ok(None),
        Some("copy") => Ok(Some(kumoba::DiskMode::Copy)),
        Some(other) => Err(format!(
            "KUMOBAD_DISK_MODE must be auto or copy, not {other:?}"
        )),
    }
}

fn drain_on_start(value: Option<&str>) -> Result<service::Drain, String> {
    match value.map(str::trim) {
        None | Some("" | "0") => Ok(service::Drain::Off),
        Some("1") => Ok(service::Drain::On { strict: false }),
        Some("strict") => Ok(service::Drain::On { strict: true }),
        Some(other) => Err(format!(
            "KUMOBAD_DRAIN_ON_START must be 0, 1 or strict, not {other:?}"
        )),
    }
}

const USAGE: &str = "\
kumobad: serves microVM sandboxes over HTTP

With no configuration it uses ~/.kumoba (or $KUMOBA_HOME): boots every
images/<name>.raw (and, on a Mac, every macOS image directory images/<name>/),
keeps sandboxes in state/, creates a bearer token in token and listens on
kumobad.sock. The SDKs find that socket and token by themselves.

  kumobad macos-image   builds the macOS image in images/macos on an Apple silicon
                        Mac: downloads Apple's restore image, installs macOS and the
                        guest agent, and checks it boots (about 30 minutes). Over a
                        finished image it updates the guest agent and settings and
                        compacts the disk; run it after upgrading kumoba
  kumobad host init [--address <name-or-ip>]... [--force]
                        prepares this machine for a fleet: writes a server certificate for
                        the addresses given and the ones it knows, and a client CA, to
                        $KUMOBA_HOME/tls/, then prints a pairing code. kumobad then serves
                        the API and previews over TLS on 0.0.0.0, requires client
                        certificates, and lets a client without one call only POST /v1/pair.
                        --force replaces existing keys, so every fleet must pair again
  kumobad host pair-code  prints a new one-time pairing code (valid for an hour)
  kumobad fleet         serves one kumobad API in front of many kumobad hosts, and
                        adds, lists, checks, drains and removes them (kumobad fleet --help)

Environment, all optional:
  KUMOBA_HOME           base directory for the defaults below (default ~/.kumoba)
  KUMOBAD_IMAGES        name=/path/to/image.raw[,name2=...] (default: $KUMOBA_HOME/images/*.raw)
  KUMOBAD_STATE_DIR     sandbox disks, metadata and keys (default $KUMOBA_HOME/state)
  KUMOBAD_TOKEN_FILE    bearer token, 32 bytes or more (default $KUMOBA_HOME/token, created)
  KUMOBAD_TOKEN_FILE_NEXT  a second token accepted beside it while clients switch over; a
                        missing file means none. SIGHUP re-reads both token files and the
                        TLS files below, keeping the old values if one fails to load
  KUMOBAD_WORKER        kumoba-worker binary (default: next to kumobad)
  KUMOBAD_VIEW          live view engine for macOS sandboxes (default: kumoba-view-host next to kumobad)
  KUMOBAD_SOCKET        Unix socket to listen on, mode 0600
                        (default $KUMOBA_HOME/kumobad.sock unless KUMOBAD_LISTEN is set)
  KUMOBAD_LISTEN        host:port to listen on (default 127.0.0.1:7788 when neither it nor
                        KUMOBAD_SOCKET is set; skipped if that port is taken). An address
                        other than loopback needs KUMOBAD_TLS_CERT and KUMOBAD_TLS_KEY
  KUMOBAD_PREVIEW_LISTEN  host:port that serves previews to browsers, on an origin apart
                        from the API (default 127.0.0.1:7789 when nothing else is set). An
                        address other than loopback needs TLS, as KUMOBAD_LISTEN does
  KUMOBAD_PREVIEW_URL   base URL browsers reach that listener at, for expose and desktop
                        links (default http://<preview listen address>, https:// with TLS)
  KUMOBAD_TLS_CERT      PEM certificate chain; with KUMOBAD_TLS_KEY, both TCP listeners
                        speak TLS. The Unix socket stays plain
  KUMOBAD_TLS_KEY       PEM private key of that certificate
  KUMOBAD_TLS_CLIENT_CA  PEM CA certificates: the API listener then accepts only clients
                        with a certificate they signed (mutual TLS). The bearer token is
                        still required. Previews take no client certificate
  KUMOBAD_MAX_RUNNING   concurrently running sandboxes (default 4), or auto: the memory
                        left after KUMOBAD_RESERVED_MEMORY_MIB divided by
                        KUMOBAD_SANDBOX_MEMORY_MIB, or the CPUs divided by
                        KUMOBAD_SANDBOX_CPUS when that is fewer, at least 1. On Linux a
                        cgroup memory limit or CPU quota on kumobad (systemd MemoryMax,
                        CPUQuota) counts as the host's memory or CPUs
  KUMOBAD_RESERVED_MEMORY_MIB  memory auto and KUMOBAD_ADMIT_BY_MEMORY leave to the host,
                        in MiB (default 2048)
  KUMOBAD_SANDBOX_MEMORY_MIB   sandbox size auto divides by, in MiB (default 4096, the
                        size a create gets when it names none)
  KUMOBAD_SANDBOX_CPUS  vCPUs per sandbox auto divides the CPUs by, 1 to 8 (default 2, what
                        a create gets when it names none)
  KUMOBAD_MIN_FREE_DISK_MIB  free disk in MiB a create must leave in the state directory's
                        filesystem, or it answers 507 disk_full before copying (default 1024)
  KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS  a create short of that free disk first deletes
                        stopped sandboxes stopped at least this many milliseconds ago,
                        oldest first, until it fits (default off; 0 takes any stopped one)
  KUMOBAD_ADMIT_BY_MEMORY  1 also admits sandboxes by the memory they ask for: a start
                        waits or answers 429 while the running ones' memory plus its own
                        would pass the host's memory less KUMOBAD_RESERVED_MEMORY_MIB
                        (default 0)
  KUMOBAD_HOST_LABELS   key=value[,key2=value2] labels GET /v1/info reports for this host, for
                        clients that place sandboxes across hosts. A key follows the sandbox
                        label rules: not empty and no `:`
  KUMOBAD_DRAIN_ON_START  1 starts kumobad draining: it creates no sandboxes until
                        DELETE /v1/drain (kumoba undrain); strict also refuses to start
                        stopped ones
  KUMOBAD_ALLOW_PRIVATE_HOSTS  intranet destinations sandboxes may reach: host names (with
                        subdomains) and IPv4 or IPv6 CIDRs, comma separated, on ports 80
                        and 443 unless an entry adds :port or :*. IPv6 goes in brackets:
                        [v6/cidr] or [v6/cidr]:port.
                        IPv6 is reachable only through these. Loopback, link-local,
                        metadata and this host's own addresses stay blocked
  KUMOBAD_UPSTREAM_PROXY  http://[user:pass@]host[:port] corporate proxy to tunnel through
  KUMOBAD_NO_PROXY      host names, and IP addresses for connections to an address, reached
                        directly instead of through the upstream proxy
  KUMOBAD_UPSTREAM_PROXY_CONNECT  what the proxy CONNECT names: address (the checked IP,
                        default) or host (the name, for proxies with domain rules)
  KUMOBAD_DISK_MODE     auto (default) gives each sandbox a copy-on-write layer over one
                        shared copy of its image on macOS and on Linux filesystems that can't
                        clone files, and a clone of that copy on XFS and Btrfs; copy makes a
                        full copy for every sandbox, as kumobad 0.10 did
  KUMOBAD_LIBKRUN       libkrun to load (default: ../lib next to kumobad, then the system)
  KUMOBAD_LIBKRUNFW     libkrunfw to load (default: ../lib next to kumobad, then the system)
";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("fleet") {
        std::process::exit(fleet::main(&args[1..]).await);
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{USAGE}");
        return;
    }
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("kumobad {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.first().map(String::as_str) == Some("macos-image") {
        match macos_image(&args[1..]) {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("kumobad: {error}");
                std::process::exit(1);
            }
        }
    }
    if args.first().map(String::as_str) == Some("host") {
        match host_command(&args[1..]) {
            Ok(()) => std::process::exit(0),
            Err(error) => {
                eprintln!("kumobad host: {error}");
                std::process::exit(2);
            }
        }
    }
    if let Err(error) = run().await {
        fatal(&error);
        std::process::exit(1);
    }
}

fn fatal(error: &str) {
    stderr::event(Level::Error, "fatal", serde_json::json!({"error": error}));
}

fn log_reload(event: &str, result: Result<serde_json::Value, String>) {
    let (level, line) = match result {
        Ok(fields) => {
            let mut line = match fields {
                serde_json::Value::Object(fields) => fields,
                _ => serde_json::Map::new(),
            };
            line.insert("ok".into(), true.into());
            (Level::Info, serde_json::Value::Object(line))
        }
        Err(error) => (
            Level::Error,
            serde_json::json!({"ok": false, "error": error}),
        ),
    };
    stderr::event(level, event, line);
}

fn warn_readable_tokens(tokens: &tokens::Tokens) {
    for (path, mode) in tokens.readable_by_others() {
        stderr::event(
            Level::Warn,
            "token_file_readable",
            serde_json::json!({
                "path": path,
                "mode": format!("{mode:04o}"),
            }),
        );
    }
}

fn reload(tls: Option<&tls::Tls>, tokens: &tokens::Tokens) {
    if let Some(tls) = tls {
        log_reload("tls_reloaded", tls.reload().map(|()| serde_json::json!({})));
    }
    log_reload(
        "token_reloaded",
        tokens
            .reload()
            .map(|reloaded| serde_json::json!({"next": reloaded.next})),
    );
    warn_readable_tokens(tokens);
}

async fn reload_on_hangup(mut hangup: tokio::signal::unix::Signal, reload: impl Fn()) {
    while hangup.recv().await.is_some() {
        reload();
    }
}

async fn run() -> Result<(), String> {
    let hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .map_err(|error| error.to_string())?;
    let options = options()?;
    let open_files = listen::raise_open_file_limit();
    let pairs = options.network.tls.as_ref().is_some_and(|tls| tls.pairing);
    let prepared = listen::prepare(options.network)?;
    let tls = prepared.tls();
    std::fs::create_dir_all(&options.state_dir).map_err(|error| error.to_string())?;
    let image_names: Vec<String> = options.images.keys().cloned().collect();
    let mut runtime_config =
        RuntimeConfig::for_host(&options.worker, options.state_dir.join("runtime"))
            .map_err(|error| error.to_string())?;
    runtime_config.max_running = options.max_running.value;
    runtime_config.memory_budget_mib = options.memory_budget.map(|budget| budget.budget_mib);
    runtime_config.min_free_disk_bytes = options.min_free_disk_bytes;
    runtime_config.boot_timeout = Duration::from_secs(120);
    let store = kumoba::SecretStore::new();
    runtime_config.secret_store = Some(store.clone());
    runtime_config.egress = Arc::new(options.egress.clone());
    runtime_config.disk_mode = options.disk_mode;
    let (access_tx, access_rx) = tokio::sync::mpsc::channel(65_536);
    let dropped = service::DroppedRecords::default();
    let overflow = dropped.clone();
    runtime_config.access_sink = Some(AccessSink::new(move |id, record| {
        if access_tx.try_send((id, record)).is_err() {
            overflow.add(&id.to_string(), 1);
        }
    }));
    let (exit_tx, exit_rx) = tokio::sync::mpsc::unbounded_channel();
    runtime_config.exit_sink = Some(ExitSink::new(move |id| {
        let _ = exit_tx.send(id);
    }));
    let runtime = Runtime::open(runtime_config)
        .await
        .map_err(|error| error.to_string())?;
    let service = Service::open(
        runtime,
        store,
        ServiceConfig {
            state_dir: options.state_dir.clone(),
            images: options.images,
            view: options.view,
            max_running_source: options.max_running.source,
            labels: options.labels,
            drain: options.drain,
            warm_spare_bytes: warm::SPARE_BYTES,
            prune_stopped_on_disk_pressure_ms: options.prune_stopped_on_disk_pressure_ms,
        },
        access_rx,
        exit_rx,
        dropped,
    )
    .await
    .map_err(|error| error.to_string())?;
    if pairs && let Some(tls) = tls.clone() {
        service.set_pairing(pairing::Pairing::new(
            host_tls::HostFiles::in_home(&options.home),
            options.state_dir.clone(),
            tls,
        ));
    }
    let tokens = Arc::new(options.tokens);
    warn_readable_tokens(&tokens);
    let reloading = tokens.clone();
    tokio::spawn(reload_on_hangup(hangup, move || {
        reload(tls.as_deref(), &reloading);
    }));

    let listening = prepared.bind().await?;
    service.set_public_url(listening.preview_url.clone());
    let mut ready = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "socket": listening.socket,
        "listen": listening.listen,
        "previewListen": listening.preview_listen,
        "previewUrl": listening.preview_url,
        "tokenFile": options.token_file,
        "tokenFileNext": options.token_file_next,
        "images": image_names,
        "maxRunning": options.max_running.value,
        "maxRunningSource": options.max_running.source,
    });
    if let Some(budget) = options.memory_budget {
        ready["memoryBudget"] = serde_json::json!(budget);
    }
    if let Some(mode) = listening.tls {
        ready["tls"] = serde_json::json!(mode);
    }
    if listening.pairing {
        ready["pairing"] = true.into();
    }
    stderr::event(Level::Info, "ready", ready);
    if max_running::short_of_one_sandbox(&options.max_running.source) {
        stderr::event(
            Level::Warn,
            "max_running_short_of_memory",
            serde_json::json!({
                "maxRunning": options.max_running.value,
                "maxRunningSource": options.max_running.source,
            }),
        );
    }
    if max_running::short_of_cpus_for_one_sandbox(&options.max_running.source) {
        stderr::event(
            Level::Warn,
            "max_running_short_of_cpus",
            serde_json::json!({
                "maxRunning": options.max_running.value,
                "maxRunningSource": options.max_running.source,
            }),
        );
    }
    let socket = listening.socket.clone();

    let reaper = service.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            reaper.reap().await;
        }
    });

    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| error.to_string())?;
    let serving = listening.serve(
        Arc::new(http::Api {
            service: service.clone(),
            tokens,
        }),
        listen::Limits::for_open_files(open_files),
    );
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    serving.stop();
    service.stop_all().await;
    if let Some(path) = &socket {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{discover_images, disk_mode, drain_on_start, fatal, log_reload};

    #[test]
    fn every_kumobad_line_a_kumoba_hint_names_is_a_real_subcommand() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../sdk/typescript/test/fixtures/cli-errors-help.txt");
        let help = std::fs::read_to_string(&path).unwrap();
        let usage: Vec<&str> = [super::USAGE, super::HOST_USAGE, crate::fleet::USAGE]
            .iter()
            .flat_map(|text| text.lines())
            .map(|line| line.trim_start().trim_start_matches("usage: ").trim_start())
            .collect();
        let lines: Vec<&str> = help
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|quoted| *quoted == "kumobad" || quoted.starts_with("kumobad "))
            .collect();
        assert!(lines.len() >= 3, "{lines:?}");
        for line in lines {
            let served = line == "kumobad"
                || usage.iter().any(|usage| {
                    usage
                        .strip_prefix(line)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
                });
            assert!(served, "kumobad has no subcommand {line}");
        }
    }

    #[test]
    fn a_reload_is_routine_unless_it_failed_and_a_fatal_line_is_an_error() {
        log_reload(
            "levels_reloaded",
            Ok(serde_json::json!({"next": "levels-ok"})),
        );
        log_reload("levels_reloaded", Err("levels-bad".to_string()));
        log_reload("levels_reloaded_bare", Ok(serde_json::Value::Null));
        assert_eq!(
            crate::stderr::recorded::matching(|line| line["event"] == "levels_reloaded_bare"),
            [
                serde_json::json!({"type": "kumobad", "level": "info", "event": "levels_reloaded_bare", "ok": true})
            ]
        );
        fatal("levels-fatal");
        let lines = crate::stderr::recorded::matching(|line| {
            line["event"] == "levels_reloaded" || line["error"] == "levels-fatal"
        });
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines.contains(&serde_json::json!({"type": "kumobad", "level": "info", "event": "levels_reloaded", "ok": true, "next": "levels-ok"})));
        assert!(lines.contains(&serde_json::json!({"type": "kumobad", "level": "error", "event": "levels_reloaded", "ok": false, "error": "levels-bad"})));
        assert!(lines.contains(&serde_json::json!({"type": "kumobad", "level": "error", "event": "fatal", "error": "levels-fatal"})));
    }
    use crate::listen::{KUMOBAD, Network, network};
    use crate::tls::testing::*;
    use bytes::Bytes;
    use http_body_util::Empty;
    use hyper_util::rt::TokioIo;
    use rustls::{ClientConfig, pki_types::ServerName};
    use std::{
        collections::HashMap, ffi::OsString, net::SocketAddr, path::Path, path::PathBuf, sync::Arc,
        time::Duration,
    };

    fn configure(pairs: &[(&str, &str)]) -> Result<Network, String> {
        let env: HashMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        network(
            &KUMOBAD,
            |name| env.get(name).cloned(),
            Path::new("/home/k"),
        )
    }

    const TLS: [(&str, &str); 2] = [
        ("KUMOBAD_TLS_CERT", "/c.pem"),
        ("KUMOBAD_TLS_KEY", "/k.pem"),
    ];

    #[test]
    fn disk_mode_takes_auto_or_copy() {
        assert_eq!(disk_mode(None), Ok(None));
        assert_eq!(disk_mode(Some(" auto ")), Ok(None));
        assert_eq!(disk_mode(Some("copy")), Ok(Some(kumoba::DiskMode::Copy)));
        assert!(
            disk_mode(Some("layer"))
                .unwrap_err()
                .contains("auto or copy")
        );
    }

    #[test]
    fn drain_on_start_takes_zero_one_or_strict() {
        use crate::service::Drain;
        assert_eq!(drain_on_start(None), Ok(Drain::Off));
        assert_eq!(drain_on_start(Some("")), Ok(Drain::Off));
        assert_eq!(drain_on_start(Some("0")), Ok(Drain::Off));
        assert_eq!(drain_on_start(Some("1")), Ok(Drain::On { strict: false }));
        assert_eq!(
            drain_on_start(Some("strict")),
            Ok(Drain::On { strict: true })
        );
        for value in ["true", "yes", "2", "Strict"] {
            let error = drain_on_start(Some(value)).unwrap_err();
            assert!(error.contains("must be 0, 1 or strict"), "{value}: {error}");
        }
    }

    #[test]
    fn with_nothing_set_the_socket_and_loopback_listeners_are_the_defaults() {
        assert_eq!(
            configure(&[]),
            Ok(Network {
                socket: Some(PathBuf::from("/home/k/kumobad.sock")),
                listen: Some("127.0.0.1:7788".into()),
                listen_is_default: true,
                preview_listen: Some("127.0.0.1:7789".into()),
                preview_url: None,
                tls: None,
            })
        );
        assert_eq!(
            configure(&[("KUMOBAD_LISTEN", "127.0.0.1:9000")]),
            Ok(Network {
                socket: None,
                listen: Some("127.0.0.1:9000".into()),
                listen_is_default: false,
                preview_listen: None,
                preview_url: None,
                tls: None,
            })
        );
        assert_eq!(
            configure(&[
                ("KUMOBAD_SOCKET", "/run/k.sock"),
                ("KUMOBAD_PREVIEW_LISTEN", "[::1]:7790"),
            ]),
            Ok(Network {
                socket: Some(PathBuf::from("/run/k.sock")),
                listen: None,
                listen_is_default: false,
                preview_listen: Some("[::1]:7790".into()),
                preview_url: None,
                tls: None,
            })
        );
    }

    #[test]
    fn an_address_beyond_loopback_without_tls_names_the_variables_to_set() {
        for variable in ["KUMOBAD_LISTEN", "KUMOBAD_PREVIEW_LISTEN"] {
            for address in ["192.168.1.20:7788", "0.0.0.0:7788", "[::]:7788"] {
                let error = configure(&[(variable, address)]).unwrap_err();
                assert!(
                    error.starts_with(&format!("{variable} {address} is not a loopback address"))
                        && error.contains("KUMOBAD_TLS_CERT")
                        && error.contains("KUMOBAD_TLS_KEY"),
                    "{error}"
                );
            }
        }
        assert_eq!(
            configure(&[("KUMOBAD_LISTEN", "localhost:7788")]),
            Err("invalid KUMOBAD_LISTEN localhost:7788".into())
        );
    }

    fn host_network(home: &Path, pairs: &[(&str, &str)]) -> Result<Network, String> {
        let env: HashMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        network(&KUMOBAD, |name| env.get(name).cloned(), home)
    }

    #[test]
    fn after_host_init_kumobad_serves_mutual_tls_with_pairing_on_the_network() {
        let home = tempfile::tempdir().unwrap();
        let files = crate::host_tls::HostFiles::in_home(home.path());
        crate::host_tls::init(&files, &["sandboxes.example.com".into()], &[], false).unwrap();
        assert_eq!(
            host_network(home.path(), &[]),
            Ok(Network {
                socket: Some(home.path().join("kumobad.sock")),
                listen: Some("0.0.0.0:7788".into()),
                listen_is_default: false,
                preview_listen: Some("0.0.0.0:7789".into()),
                preview_url: Some("https://sandboxes.example.com:7789".into()),
                tls: Some(files.tls_files()),
            })
        );
        let chosen = host_network(
            home.path(),
            &[
                ("KUMOBAD_LISTEN", "10.0.0.5:9000"),
                ("KUMOBAD_PREVIEW_LISTEN", "10.0.0.5:9001"),
                ("KUMOBAD_SOCKET", "/run/k.sock"),
            ],
        )
        .unwrap();
        assert_eq!(chosen.listen.as_deref(), Some("10.0.0.5:9000"));
        assert_eq!(
            chosen.preview_url.as_deref(),
            Some("https://sandboxes.example.com:9001")
        );
        assert_eq!(chosen.socket, Some(PathBuf::from("/run/k.sock")));
        let explicit = host_network(home.path(), &TLS).unwrap();
        assert_eq!(explicit.listen.as_deref(), Some("127.0.0.1:7788"));
        assert!(!explicit.tls.unwrap().pairing);
        std::fs::write(files.dir.join("host.json"), "{").unwrap();
        let broken = host_network(home.path(), &[]).unwrap_err();
        assert!(broken.contains("host init --force"), "{broken}");
    }

    #[test]
    fn with_tls_any_address_is_served() {
        let mut pairs = TLS.to_vec();
        pairs.push(("KUMOBAD_LISTEN", "0.0.0.0:7788"));
        pairs.push(("KUMOBAD_PREVIEW_LISTEN", "192.168.1.20:7789"));
        let network = configure(&pairs).unwrap();
        assert_eq!(network.listen.as_deref(), Some("0.0.0.0:7788"));
        assert_eq!(network.preview_listen.as_deref(), Some("192.168.1.20:7789"));
        assert_eq!(
            network.tls.map(|files| files.cert),
            Some(PathBuf::from("/c.pem"))
        );
    }

    #[test]
    fn a_preview_listener_on_every_address_needs_its_public_url() {
        let mut pairs = TLS.to_vec();
        pairs.push(("KUMOBAD_PREVIEW_LISTEN", "0.0.0.0:7789"));
        let error = configure(&pairs).unwrap_err();
        assert!(error.contains("set KUMOBAD_PREVIEW_URL"), "{error}");
        pairs.push(("KUMOBAD_PREVIEW_URL", "https://kumoba.example.com:7789"));
        assert_eq!(
            configure(&pairs).unwrap().preview_url.as_deref(),
            Some("https://kumoba.example.com:7789")
        );
    }

    struct Running {
        _daemon: crate::testing::Daemon,
        dir: tempfile::TempDir,
        tls: Option<Arc<crate::tls::Tls>>,
        authority: Authority,
        api: SocketAddr,
        preview: SocketAddr,
        socket: PathBuf,
    }

    async fn running(tls: Option<bool>) -> Running {
        running_with(tls, crate::listen::Limits::default()).await
    }

    async fn running_with(tls: Option<bool>, limits: crate::listen::Limits) -> Running {
        running_with_tokens(
            tls,
            limits,
            Arc::new(crate::tokens::Tokens::fixed(b"token")),
        )
        .await
    }

    async fn running_with_tokens(
        tls: Option<bool>,
        limits: crate::listen::Limits,
        tokens: Arc<crate::tokens::Tokens>,
    ) -> Running {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_booting_for(Duration::from_secs(1)).await;
        let service = daemon.service(runtime).await;
        let dir = tempfile::tempdir().unwrap();
        let authority = Authority::new("kumoba test CA");
        let server = authority.server();
        let socket = dir.path().join("kumobad.sock");
        let mut pairs = vec![
            ("KUMOBAD_SOCKET", socket.clone()),
            ("KUMOBAD_LISTEN", "127.0.0.1:0".into()),
            ("KUMOBAD_PREVIEW_LISTEN", "127.0.0.1:0".into()),
        ];
        if let Some(mutual) = tls {
            pairs.push((
                "KUMOBAD_TLS_CERT",
                write(dir.path(), "cert.pem", &server.pem),
            ));
            pairs.push((
                "KUMOBAD_TLS_KEY",
                write(dir.path(), "key.pem", &server.key_pem),
            ));
            if mutual {
                pairs.push((
                    "KUMOBAD_TLS_CLIENT_CA",
                    write(dir.path(), "ca.pem", &authority.pem()),
                ));
            }
        }
        let pairs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(name, value)| (*name, value.to_str().unwrap()))
            .collect();
        let network = configure(&pairs).unwrap();
        let prepared = crate::listen::prepare(network).unwrap();
        let reloadable = prepared.tls();
        let listening = prepared.bind().await.unwrap();
        let [api, preview] = listening.addresses().map(Option::unwrap);
        let scheme = if tls.is_some() { "https" } else { "http" };
        assert_eq!(
            listening.preview_url,
            Some(format!("{scheme}://127.0.0.1:0")),
            "the default preview URL follows the listener's scheme"
        );
        assert_eq!(
            listening.tls,
            tls.map(|mutual| if mutual { "mutual" } else { "server" })
        );
        assert_eq!(listening.socket.as_deref(), Some(socket.as_path()));
        let _serving = listening.serve(Arc::new(crate::http::Api { service, tokens }), limits);
        Running {
            _daemon: daemon,
            dir,
            tls: reloadable,
            authority,
            api,
            preview,
            socket,
        }
    }

    async fn plain_get<S>(stream: S, path: &str, token: Option<&str>) -> Result<u16, String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
        tokio::spawn(connection);
        let mut request = hyper::Request::get(path).header("host", "localhost");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = sender
            .send_request(request.body(Empty::<Bytes>::new()).unwrap())
            .await
            .map_err(|error| chain(&error))?;
        Ok(response.status().as_u16())
    }

    fn chain(error: &(dyn std::error::Error + 'static)) -> String {
        let mut text = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            text.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        text
    }

    async fn get(
        address: SocketAddr,
        config: Arc<ClientConfig>,
        path: &str,
        token: Option<&str>,
    ) -> Result<u16, String> {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let stream = tokio_rustls::TlsConnector::from(config)
            .connect(ServerName::try_from("localhost").unwrap(), stream)
            .await
            .map_err(|error| error.to_string())?;
        plain_get(stream, path, token).await
    }

    async fn tcp(address: SocketAddr) -> tokio::net::TcpStream {
        tokio::net::TcpStream::connect(address).await.unwrap()
    }

    #[tokio::test]
    async fn an_explicit_preview_url_wins_over_the_listen_address() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("kumobad.sock");
        let network = configure(&[
            ("KUMOBAD_SOCKET", socket.to_str().unwrap()),
            ("KUMOBAD_PREVIEW_LISTEN", "127.0.0.1:0"),
            ("KUMOBAD_PREVIEW_URL", "https://previews.example.com"),
        ])
        .unwrap();
        let listening = crate::listen::prepare(network)
            .unwrap()
            .bind()
            .await
            .unwrap();
        assert_eq!(
            listening.preview_url.as_deref(),
            Some("https://previews.example.com")
        );
        assert_eq!(listening.listen, None);
        assert_eq!(listening.tls, None);
    }

    async fn closes_after_one_reply(stream: &mut tokio::net::TcpStream, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nhost: k\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut reply = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut reply));
        assert!(
            read.await.is_ok(),
            "GET {path} left the connection open: {}",
            String::from_utf8_lossy(&reply)
        );
        let reply = String::from_utf8_lossy(&reply).into_owned();
        reply.split("\r\n").next().unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn a_client_without_a_token_or_link_cannot_keep_a_connection() {
        let daemon = running(None).await;
        for (address, path, status) in [
            (daemon.api, "/v1/images", "HTTP/1.1 401 Unauthorized"),
            (daemon.api, "/healthz", "HTTP/1.1 200 OK"),
            (daemon.preview, "/healthz", "HTTP/1.1 200 OK"),
            (daemon.preview, "/v1/images", "HTTP/1.1 404 Not Found"),
            (
                daemon.preview,
                "/v1/preview/forged.link/",
                "HTTP/1.1 403 Forbidden",
            ),
        ] {
            let mut stream = tcp(address).await;
            assert_eq!(closes_after_one_reply(&mut stream, path).await, status);
        }
    }

    #[tokio::test]
    async fn an_authorized_client_keeps_its_connection() {
        let daemon = running(None).await;
        let stream = tcp(daemon.api).await;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        for _ in 0..3 {
            let request = hyper::Request::get("/v1/images")
                .header("authorization", "Bearer token")
                .body(Empty::<Bytes>::new())
                .unwrap();
            assert_eq!(sender.send_request(request).await.unwrap().status(), 200);
        }
    }

    #[tokio::test]
    async fn over_tls_the_api_answers_with_the_token_and_refuses_without_it() {
        let daemon = running(Some(false)).await;
        let trusting = daemon.authority.client_config(None);
        let api = |path, token| get(daemon.api, trusting.clone(), path, token);
        assert_eq!(api("/v1/images", Some("token")).await, Ok(200));
        assert_eq!(api("/v1/images", None).await, Ok(401));
        assert_eq!(api("/v1/images", Some("other")).await, Ok(401));
        let preview = |path, token| get(daemon.preview, trusting.clone(), path, token);
        assert_eq!(preview("/healthz", None).await, Ok(200));
        assert_eq!(preview("/v1/images", Some("token")).await, Ok(404));
        let stranger = Authority::new("another CA").client_config(None);
        for address in [daemon.api, daemon.preview] {
            let refused = get(address, stranger.clone(), "/healthz", None)
                .await
                .unwrap_err();
            assert!(refused.contains("UnknownIssuer"), "{refused}");
        }
    }

    #[tokio::test]
    async fn plain_http_to_either_tls_listener_gets_no_answer() {
        let daemon = running(Some(false)).await;
        for address in [daemon.api, daemon.preview] {
            assert!(
                plain_get(tcp(address).await, "/healthz", None)
                    .await
                    .is_err()
            );
        }
        let socket = tokio::net::UnixStream::connect(&daemon.socket)
            .await
            .unwrap();
        assert_eq!(
            plain_get(socket, "/v1/images", Some("token")).await,
            Ok(200)
        );
    }

    #[tokio::test]
    async fn without_tls_every_listener_speaks_plain_http_as_before() {
        let daemon = running(None).await;
        assert_eq!(
            plain_get(tcp(daemon.api).await, "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(
            plain_get(tcp(daemon.preview).await, "/healthz", None).await,
            Ok(200)
        );
        assert_eq!(
            plain_get(tcp(daemon.preview).await, "/v1/images", Some("token")).await,
            Ok(404)
        );
        let socket = tokio::net::UnixStream::connect(&daemon.socket)
            .await
            .unwrap();
        assert_eq!(
            plain_get(socket, "/v1/images", Some("token")).await,
            Ok(200)
        );
    }

    #[tokio::test]
    async fn with_mutual_tls_only_clients_the_ca_signed_get_in_and_they_still_need_the_token() {
        let daemon = running(Some(true)).await;
        let signed = daemon.authority.client();
        let with = |leaf| daemon.authority.client_config(leaf);
        let api = |config, token| get(daemon.api, config, "/v1/images", token);
        assert_eq!(api(with(Some(&signed)), Some("token")).await, Ok(200));
        assert_eq!(api(with(Some(&signed)), None).await, Ok(401));
        let foreign = Authority::new("another CA").client();
        let refused = api(with(Some(&foreign)), Some("token")).await.unwrap_err();
        assert!(refused.contains("UnknownCA"), "{refused}");
        let refused = api(with(None), Some("token")).await.unwrap_err();
        assert!(refused.contains("CertificateRequired"), "{refused}");
        assert_eq!(
            get(daemon.preview, with(None), "/healthz", None).await,
            Ok(200)
        );
    }

    async fn kept_open(
        address: SocketAddr,
        config: Arc<ClientConfig>,
    ) -> hyper::client::conn::http1::SendRequest<Empty<Bytes>> {
        let stream = tokio_rustls::TlsConnector::from(config)
            .connect(
                ServerName::try_from("localhost").unwrap(),
                tcp(address).await,
            )
            .await
            .unwrap();
        let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        sender
    }

    async fn images_on(sender: &mut hyper::client::conn::http1::SendRequest<Empty<Bytes>>) -> u16 {
        let request = hyper::Request::get("/v1/images")
            .header("host", "localhost")
            .header("authorization", "Bearer token")
            .body(Empty::<Bytes>::new())
            .unwrap();
        sender
            .send_request(request)
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn a_reload_serves_the_new_certificate_to_new_handshakes_while_open_ones_carry_on() {
        let daemon = running(Some(false)).await;
        let old = daemon.authority.client_config(None);
        let mut open = kept_open(daemon.api, old.clone()).await;
        assert_eq!(images_on(&mut open).await, 200);
        let renewed = Authority::new("renewed CA");
        let server = renewed.server();
        write(daemon.dir.path(), "cert.pem", &server.pem);
        write(daemon.dir.path(), "key.pem", &server.key_pem);
        super::reload(
            daemon.tls.as_deref(),
            &crate::tokens::Tokens::fixed(b"token"),
        );
        for address in [daemon.api, daemon.preview] {
            let refused = get(address, old.clone(), "/healthz", None)
                .await
                .unwrap_err();
            assert!(refused.contains("UnknownIssuer"), "{refused}");
        }
        let new = renewed.client_config(None);
        assert_eq!(
            get(daemon.api, new.clone(), "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(get(daemon.preview, new, "/healthz", None).await, Ok(200));
        assert_eq!(images_on(&mut open).await, 200);
    }

    #[tokio::test]
    async fn a_tls_file_that_fails_to_load_keeps_the_old_certificate() {
        let daemon = running(Some(false)).await;
        let tls = daemon.tls.as_ref().unwrap();
        let trusting = daemon.authority.client_config(None);
        let stranger = Authority::new("another CA").server();
        write(daemon.dir.path(), "key.pem", &stranger.key_pem);
        let error = tls.reload().unwrap_err();
        assert!(error.contains("do not form a usable pair"), "{error}");
        write(daemon.dir.path(), "cert.pem", "not a certificate");
        let error = tls.reload().unwrap_err();
        assert!(error.contains("KUMOBAD_TLS_CERT"), "{error}");
        std::fs::remove_file(daemon.dir.path().join("cert.pem")).unwrap();
        assert!(tls.reload().is_err());
        assert_eq!(
            get(daemon.api, trusting.clone(), "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(
            get(daemon.preview, trusting, "/healthz", None).await,
            Ok(200)
        );
    }

    #[tokio::test]
    async fn a_reloaded_client_ca_admits_only_the_clients_it_signed() {
        let daemon = running(Some(true)).await;
        let before = daemon.authority.client();
        let with = |leaf| daemon.authority.client_config(leaf);
        let api = |config| get(daemon.api, config, "/v1/images", Some("token"));
        assert_eq!(api(with(Some(&before))).await, Ok(200));
        let mut open = kept_open(daemon.api, with(Some(&before))).await;
        let tls = daemon.tls.as_ref().unwrap();
        write(daemon.dir.path(), "ca.pem", "");
        assert!(tls.reload().unwrap_err().contains("KUMOBAD_TLS_CLIENT_CA"));
        std::fs::remove_file(daemon.dir.path().join("ca.pem")).unwrap();
        assert!(tls.reload().unwrap_err().contains("KUMOBAD_TLS_CLIENT_CA"));
        let refused = api(with(None)).await.unwrap_err();
        assert!(refused.contains("CertificateRequired"), "{refused}");
        assert_eq!(api(with(Some(&before))).await, Ok(200));
        let clients = Authority::new("new client CA");
        write(daemon.dir.path(), "ca.pem", &clients.pem());
        tls.reload().unwrap();
        let refused = api(with(Some(&before))).await.unwrap_err();
        assert!(refused.contains("UnknownCA"), "{refused}");
        assert_eq!(api(with(Some(&clients.client()))).await, Ok(200));
        assert_eq!(images_on(&mut open).await, 200);
    }

    #[tokio::test]
    async fn the_api_takes_the_next_token_until_a_reload_withdraws_it() {
        let old = "0123456789abcdef0123456789abcdef";
        let new = "fedcba9876543210fedcba9876543210";
        let files = tempfile::tempdir().unwrap();
        let (current, next) = (files.path().join("token"), files.path().join("next"));
        std::fs::write(&current, old).unwrap();
        std::fs::write(&next, new).unwrap();
        let tokens = Arc::new(
            crate::tokens::Tokens::open(current.clone(), false, Some(next.clone())).unwrap(),
        );
        let daemon =
            running_with_tokens(None, crate::listen::Limits::default(), tokens.clone()).await;
        let status = |token| async move {
            plain_get(tcp(daemon.api).await, "/v1/images", Some(token))
                .await
                .unwrap()
        };
        assert_eq!(status(old).await, 200);
        assert_eq!(status(new).await, 200);
        assert_eq!(status("another").await, 401);
        let (mut open, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(tcp(daemon.api).await))
                .await
                .unwrap();
        tokio::spawn(connection);
        let mut images = async |token: &str| {
            let request = hyper::Request::get("/v1/images")
                .header("host", "localhost")
                .header("authorization", format!("Bearer {token}"))
                .body(Empty::<Bytes>::new())
                .unwrap();
            open.send_request(request).await.unwrap().status().as_u16()
        };
        assert_eq!(images(old).await, 200);
        std::fs::write(&current, new).unwrap();
        std::fs::remove_file(&next).unwrap();
        super::reload(None, &tokens);
        assert_eq!(status(new).await, 200);
        assert_eq!(status(old).await, 401);
        assert_eq!(images(old).await, 401);
    }

    #[tokio::test]
    async fn a_hangup_reloads_and_leaves_the_daemon_running() {
        let hangup =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).unwrap();
        let (reloaded, mut reloads) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(super::reload_on_hangup(hangup, move || {
            let _ = reloaded.send(());
        }));
        for _ in 0..2 {
            assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
            let reload = tokio::time::timeout(Duration::from_secs(5), reloads.recv()).await;
            assert_eq!(reload, Ok(Some(())));
        }
    }

    #[test]
    fn each_listener_takes_an_eighth_of_the_open_file_limit_within_bounds() {
        let connections = |files| crate::listen::Limits::for_open_files(files).connections;
        assert_eq!(connections(128), 16);
        assert_eq!(connections(1024), 128);
        assert_eq!(connections(32), 8);
        assert_eq!(connections(1 << 20), 1024);
        assert_eq!(connections(u64::MAX), 1024);
    }

    #[tokio::test]
    async fn connections_over_a_listeners_cap_wait_while_the_socket_and_other_listener_serve() {
        let limits = crate::listen::Limits {
            connections: 2,
            header_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(30),
        };
        let daemon = running_with(None, limits).await;
        let idle = [tcp(daemon.api).await, tcp(daemon.api).await];
        let waiting = tokio::spawn(plain_get(tcp(daemon.api).await, "/healthz", None));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "a third connection was served over the cap of 2"
        );
        let socket = tokio::net::UnixStream::connect(&daemon.socket)
            .await
            .unwrap();
        assert_eq!(
            plain_get(socket, "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(
            plain_get(tcp(daemon.preview).await, "/healthz", None).await,
            Ok(200)
        );
        drop(idle);
        let served = tokio::time::timeout(Duration::from_secs(5), waiting).await;
        assert_eq!(served.ok().map(Result::unwrap), Some(Ok(200)));
    }

    async fn closed_within(
        stream: &mut (impl tokio::io::AsyncRead + Unpin),
        limit: Duration,
    ) -> Duration {
        use tokio::io::AsyncReadExt;
        let start = tokio::time::Instant::now();
        let mut buffer = [0u8; 1024];
        loop {
            match tokio::time::timeout(limit, stream.read(&mut buffer)).await {
                Ok(Ok(0) | Err(_)) => return start.elapsed(),
                Ok(Ok(_)) => {}
                Err(_) => panic!("still open after {limit:?}"),
            }
        }
    }

    #[tokio::test]
    async fn partial_headers_idle_keep_alives_and_silent_handshakes_are_closed_in_time() {
        use tokio::io::AsyncWriteExt;
        let limits = crate::listen::Limits {
            connections: 8,
            header_timeout: Duration::from_millis(300),
            handshake_timeout: Duration::from_millis(300),
        };
        let plain = running_with(None, limits).await;
        let mut partial = tcp(plain.api).await;
        partial
            .write_all(b"GET /healthz HTTP/1.1\r\nhost: k")
            .await
            .unwrap();
        let waited = closed_within(&mut partial, Duration::from_secs(3)).await;
        assert!(
            waited >= Duration::from_millis(250),
            "closed after {waited:?}"
        );
        let mut socket = tokio::net::UnixStream::connect(&plain.socket)
            .await
            .unwrap();
        socket
            .write_all(b"GET /healthz HTTP/1.1\r\nhost: k")
            .await
            .unwrap();
        closed_within(&mut socket, Duration::from_secs(3)).await;
        let mut kept = tcp(plain.preview).await;
        kept.write_all(b"GET /healthz HTTP/1.1\r\nhost: k\r\n\r\n")
            .await
            .unwrap();
        let mut head = [0u8; 12];
        tokio::io::AsyncReadExt::read_exact(&mut kept, &mut head)
            .await
            .unwrap();
        assert_eq!(&head, b"HTTP/1.1 200");
        closed_within(&mut kept, Duration::from_secs(3)).await;
        let tls = running_with(Some(false), limits).await;
        let mut silent = tcp(tls.api).await;
        let waited = closed_within(&mut silent, Duration::from_secs(3)).await;
        assert!(
            waited >= Duration::from_millis(250),
            "closed after {waited:?}"
        );
    }

    #[tokio::test]
    async fn a_slow_request_body_and_a_slow_response_outlast_the_header_timeout() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let limits = crate::listen::Limits {
            connections: 8,
            header_timeout: Duration::from_millis(300),
            handshake_timeout: Duration::from_millis(300),
        };
        let daemon = running_with(None, limits).await;
        let mut slow_body = tcp(daemon.api).await;
        slow_body
            .write_all(
                b"POST /v1/sandboxes HTTP/1.1\r\nhost: k\r\nauthorization: Bearer token\r\ncontent-type: application/json\r\ncontent-length: 19\r\n\r\n{\"image\":",
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(900)).await;
        slow_body.write_all(b"\"default\"}").await.unwrap();
        let mut head = [0u8; 12];
        slow_body.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 200");

        let id = {
            let mut created = Vec::new();
            let mut buffer = [0u8; 4096];
            while !created.ends_with(b"}") {
                let read = slow_body.read(&mut buffer).await.unwrap();
                assert!(read > 0, "the create reply ended early");
                created.extend_from_slice(&buffer[..read]);
            }
            let text = String::from_utf8(created).unwrap();
            let body = &text[text.find("\r\n\r\n").unwrap() + 4..];
            serde_json::from_str::<serde_json::Value>(body).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let started = std::time::Instant::now();
        let mut slow_reply = tcp(daemon.api).await;
        slow_reply
            .write_all(
                format!("POST /v1/sandboxes/{id}/start HTTP/1.1\r\nhost: k\r\nauthorization: Bearer token\r\ncontent-length: 0\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut head = [0u8; 9];
        slow_reply.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 ");
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "the boot answered in {:?}, too soon to test the timeout",
            started.elapsed()
        );
    }

    #[test]
    fn discovers_raw_disks_and_macos_image_directories() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("default.raw"), b"disk").unwrap();
        std::fs::write(root.path().join("notes.txt"), b"ignored").unwrap();
        std::fs::create_dir(root.path().join("macos")).unwrap();
        std::fs::write(root.path().join("macos").join("machine.json"), b"{}").unwrap();
        std::fs::create_dir(root.path().join("half-built")).unwrap();
        std::fs::write(root.path().join("half-built").join("build.json"), b"{}").unwrap();
        let images = discover_images(root.path()).unwrap();
        assert_eq!(
            images.keys().map(String::as_str).collect::<Vec<_>>(),
            ["default", "macos"]
        );
        assert_eq!(images["macos"], root.path().join("macos"));
    }
}
