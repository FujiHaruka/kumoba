mod access_log;
mod catalog;
mod http;
mod model;
mod preview;
mod service;
mod terminal;
#[cfg(test)]
mod testing;
mod tls;

use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use kumoba::{AccessSink, Runtime, RuntimeConfig};
use service::{Service, ServiceConfig};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio_rustls::TlsAcceptor;

const DEFAULT_LISTEN: &str = "127.0.0.1:7788";
const DEFAULT_PREVIEW_LISTEN: &str = "127.0.0.1:7789";

struct Options {
    egress: kumoba::EgressConfig,
    state_dir: PathBuf,
    worker: PathBuf,
    view: PathBuf,
    images: BTreeMap<String, PathBuf>,
    network: Network,
    token: Vec<u8>,
    token_file: PathBuf,
    max_running: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct Network {
    socket: Option<PathBuf>,
    listen: Option<String>,
    listen_is_default: bool,
    preview_listen: Option<String>,
    preview_url: Option<String>,
    tls: Option<tls::TlsFiles>,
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

fn read_token(path: &Path, create: bool) -> Result<Vec<u8>, String> {
    if create && !path.exists() {
        let mut random = [0u8; 32];
        std::io::Read::read_exact(
            &mut std::fs::File::open("/dev/urandom").map_err(|error| error.to_string())?,
            &mut random,
        )
        .map_err(|error| error.to_string())?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        std::io::Write::write_all(&mut file, token.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    let token = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read token file {}: {error}", path.display()))?
        .trim()
        .as_bytes()
        .to_vec();
    if token.len() < 32 {
        return Err("kumobad token must be at least 32 bytes".into());
    }
    Ok(token)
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

fn listen_address(address: &str, variable: &str, tls: bool) -> Result<String, String> {
    let parsed: std::net::SocketAddr = address
        .parse()
        .map_err(|_| format!("invalid {variable} {address}"))?;
    if !tls && !parsed.ip().is_loopback() {
        return Err(format!(
            "{variable} {address} is not a loopback address, so kumobad serves it only over TLS: set KUMOBAD_TLS_CERT and KUMOBAD_TLS_KEY, or listen on 127.0.0.1"
        ));
    }
    Ok(address.to_string())
}

fn network(lookup: impl Fn(&str) -> Option<OsString>, home: &Path) -> Result<Network, String> {
    let text = |name: &str| lookup(name).and_then(|value| value.into_string().ok());
    let path = |name: &str| lookup(name).map(PathBuf::from);
    let tls = tls::files(
        path("KUMOBAD_TLS_CERT"),
        path("KUMOBAD_TLS_KEY"),
        path("KUMOBAD_TLS_CLIENT_CA"),
    )?;
    let listen = text("KUMOBAD_LISTEN")
        .map(|address| listen_address(&address, "KUMOBAD_LISTEN", tls.is_some()))
        .transpose()?;
    let explicit_socket = path("KUMOBAD_SOCKET");
    let listen_is_default = listen.is_none() && explicit_socket.is_none();
    let socket = explicit_socket.or_else(|| listen.is_none().then(|| home.join("kumobad.sock")));
    let listen = if listen_is_default {
        Some(DEFAULT_LISTEN.to_string())
    } else {
        listen
    };
    let preview_url = text("KUMOBAD_PREVIEW_URL");
    let preview_listen = match text("KUMOBAD_PREVIEW_LISTEN") {
        Some(address) => {
            let address = listen_address(&address, "KUMOBAD_PREVIEW_LISTEN", tls.is_some())?;
            if preview_url.is_none()
                && address
                    .parse::<std::net::SocketAddr>()
                    .is_ok_and(|parsed| parsed.ip().is_unspecified())
            {
                return Err(format!(
                    "KUMOBAD_PREVIEW_LISTEN {address} listens on every address, so kumobad can't tell browsers which one to open: set KUMOBAD_PREVIEW_URL to the URL they reach it at"
                ));
            }
            Some(address)
        }
        None => listen_is_default.then(|| DEFAULT_PREVIEW_LISTEN.to_string()),
    };
    Ok(Network {
        socket,
        listen,
        listen_is_default,
        preview_listen,
        preview_url,
        tls,
    })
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
    let token = match &token_file {
        Some(path) => read_token(path, false)?,
        None => {
            std::fs::create_dir_all(&home)
                .map_err(|error| format!("cannot create {}: {error}", home.display()))?;
            read_token(&home.join("token"), true)?
        }
    };
    let worker = env_path_or("KUMOBAD_WORKER", default_worker);
    if !worker.is_file() {
        return Err(format!(
            "kumoba-worker not found at {}; install it next to kumobad or set KUMOBAD_WORKER",
            worker.display()
        ));
    }
    let network = network(|name| std::env::var_os(name), &home)?;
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
        egress,
        state_dir: env_path_or("KUMOBAD_STATE_DIR", || home.join("state")),
        worker,
        view: env_path_or("KUMOBAD_VIEW", || beside_executable("kumoba-view-host")),
        images,
        network,
        token,
        token_file: token_file.unwrap_or_else(|| home.join("token")),
        max_running: std::env::var("KUMOBAD_MAX_RUNNING")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(4),
    })
}

fn serve<S>(stream: S, service: Arc<Service>, token: Arc<Vec<u8>>, listener: http::Listener)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let handler = service_fn(move |request| {
            http::handle(request, service.clone(), token.clone(), listener)
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), handler)
            .with_upgrades()
            .await;
    });
}

const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

fn accept(
    stream: TcpStream,
    tls: Option<TlsAcceptor>,
    service: Arc<Service>,
    token: Arc<Vec<u8>>,
    listener: http::Listener,
) {
    let Some(acceptor) = tls else {
        serve(stream, service, token, listener);
        return;
    };
    tokio::spawn(async move {
        let peer = stream.peer_addr().ok();
        let error = match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await
        {
            Ok(Ok(stream)) => return serve(stream, service, token, listener),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the TLS handshake timed out".to_string(),
        };
        eprintln!(
            "{}",
            serde_json::json!({"type": "kumobad", "event": "tls_refused", "peer": peer, "error": error})
        );
    });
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

Environment, all optional:
  KUMOBA_HOME           base directory for the defaults below (default ~/.kumoba)
  KUMOBAD_IMAGES        name=/path/to/image.raw[,name2=...] (default: $KUMOBA_HOME/images/*.raw)
  KUMOBAD_STATE_DIR     sandbox disks, metadata and keys (default $KUMOBA_HOME/state)
  KUMOBAD_TOKEN_FILE    bearer token, 32 bytes or more (default $KUMOBA_HOME/token, created)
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
  KUMOBAD_MAX_RUNNING   concurrently running sandboxes (default 4)
  KUMOBAD_ALLOW_PRIVATE_HOSTS  intranet destinations sandboxes may reach: host names (with
                        subdomains) and IPv4 CIDRs, comma separated. Loopback, link-local
                        and this host's own addresses stay blocked
  KUMOBAD_UPSTREAM_PROXY  http://[user:pass@]host[:port] corporate proxy to tunnel through
  KUMOBAD_NO_PROXY      host names reached directly instead of through the upstream proxy
  KUMOBAD_UPSTREAM_PROXY_CONNECT  what the proxy CONNECT names: address (the checked IP,
                        default) or host (the name, for proxies with domain rules)
  KUMOBAD_LIBKRUN       libkrun to load (default: ../lib next to kumobad, then the system)
  KUMOBAD_LIBKRUNFW     libkrunfw to load (default: ../lib next to kumobad, then the system)
";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
    if let Err(error) = run().await {
        eprintln!(
            "{}",
            serde_json::json!({"type": "kumobad", "event": "fatal", "error": error})
        );
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let options = options()?;
    let acceptors = options.network.tls.as_ref().map(tls::load).transpose()?;
    std::fs::create_dir_all(&options.state_dir).map_err(|error| error.to_string())?;
    let image_names: Vec<String> = options.images.keys().cloned().collect();
    let mut runtime_config =
        RuntimeConfig::for_host(&options.worker, options.state_dir.join("runtime"))
            .map_err(|error| error.to_string())?;
    runtime_config.max_running = options.max_running;
    runtime_config.boot_timeout = Duration::from_secs(120);
    let store = kumoba::SecretStore::new();
    runtime_config.secret_store = Some(store.clone());
    runtime_config.egress = Arc::new(options.egress.clone());
    let (access_tx, access_rx) = tokio::sync::mpsc::channel(65_536);
    let dropped = service::DroppedRecords::default();
    let overflow = dropped.clone();
    runtime_config.access_sink = Some(AccessSink::new(move |id, record| {
        if access_tx.try_send((id, record)).is_err() {
            overflow.add(&id.to_string(), 1);
        }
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
        },
        access_rx,
        dropped,
    )
    .await
    .map_err(|error| error.to_string())?;
    let token = Arc::new(options.token);

    let network = &options.network;
    let unix = match &network.socket {
        Some(path) => {
            let _ = std::fs::remove_file(path);
            let listener = UnixListener::bind(path)
                .map_err(|error| format!("cannot listen on {}: {error}", path.display()))?;
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .map_err(|error| error.to_string())?;
            Some(listener)
        }
        None => None,
    };
    let tcp = match &network.listen {
        Some(address) => match TcpListener::bind(address).await {
            Ok(listener) => Some(listener),
            Err(error) if network.listen_is_default => {
                eprintln!(
                    "{}",
                    serde_json::json!({"type": "kumobad", "event": "listen_skipped", "listen": address, "error": error.to_string()})
                );
                None
            }
            Err(error) => return Err(format!("cannot listen on {address}: {error}")),
        },
        None => None,
    };
    let listening = tcp.as_ref().and_then(|_| network.listen.clone());
    let browser = match &network.preview_listen {
        Some(address) => match TcpListener::bind(address).await {
            Ok(listener) => Some(listener),
            Err(error) if network.listen_is_default => {
                eprintln!(
                    "{}",
                    serde_json::json!({"type": "kumobad", "event": "preview_listen_skipped", "listen": address, "error": error.to_string()})
                );
                None
            }
            Err(error) => return Err(format!("cannot listen on {address}: {error}")),
        },
        None => None,
    };
    let previewing = browser
        .as_ref()
        .and_then(|_| network.preview_listen.clone());
    let scheme = if acceptors.is_some() { "https" } else { "http" };
    let preview_url = network.preview_url.clone().or_else(|| {
        previewing
            .as_ref()
            .map(|address| format!("{scheme}://{address}"))
    });
    service.set_public_url(preview_url.clone());
    let mut ready = serde_json::json!({
        "type": "kumobad",
        "event": "ready",
        "version": env!("CARGO_PKG_VERSION"),
        "socket": network.socket,
        "listen": listening,
        "previewListen": previewing,
        "previewUrl": preview_url,
        "tokenFile": options.token_file,
        "images": image_names,
    });
    if let Some(acceptors) = &acceptors {
        ready["tls"] = serde_json::json!(if acceptors.mutual { "mutual" } else { "server" });
    }
    eprintln!("{ready}");
    let api_tls = acceptors.as_ref().map(|acceptors| acceptors.api.clone());
    let preview_tls = acceptors.map(|acceptors| acceptors.preview);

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
    loop {
        tokio::select! {
            accepted = async { unix.as_ref().unwrap().accept().await }, if unix.is_some() => {
                if let Ok((stream, _)) = accepted { serve(stream, service.clone(), token.clone(), http::Listener::Api); }
            }
            accepted = async { tcp.as_ref().unwrap().accept().await }, if tcp.is_some() => {
                if let Ok((stream, _)) = accepted { accept(stream, api_tls.clone(), service.clone(), token.clone(), http::Listener::Api); }
            }
            accepted = async { browser.as_ref().unwrap().accept().await }, if browser.is_some() => {
                if let Ok((stream, _)) = accepted { accept(stream, preview_tls.clone(), service.clone(), token.clone(), http::Listener::Browser); }
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
        }
    }
    service.stop_all().await;
    if let Some(path) = &options.network.socket {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Network, discover_images, network};
    use crate::tls::{self, testing::*};
    use bytes::Bytes;
    use http_body_util::Empty;
    use hyper_util::rt::TokioIo;
    use rustls::{ClientConfig, pki_types::ServerName};
    use std::{
        collections::HashMap, ffi::OsString, net::SocketAddr, path::Path, path::PathBuf, sync::Arc,
    };

    fn configure(pairs: &[(&str, &str)]) -> Result<Network, String> {
        let env: HashMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        network(|name| env.get(name).cloned(), Path::new("/home/k"))
    }

    const TLS: [(&str, &str); 2] = [
        ("KUMOBAD_TLS_CERT", "/c.pem"),
        ("KUMOBAD_TLS_KEY", "/k.pem"),
    ];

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

    struct TlsDaemon {
        _daemon: crate::testing::Daemon,
        _certs: tempfile::TempDir,
        authority: Authority,
        api: SocketAddr,
        preview: SocketAddr,
    }

    async fn listen(
        acceptor: tokio_rustls::TlsAcceptor,
        service: Arc<crate::Service>,
        listener: crate::http::Listener,
    ) -> SocketAddr {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = tcp.accept().await {
                crate::accept(
                    stream,
                    Some(acceptor.clone()),
                    service.clone(),
                    Arc::new(b"token".to_vec()),
                    listener,
                );
            }
        });
        address
    }

    async fn tls_daemon(mutual: bool) -> TlsDaemon {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let certs = tempfile::tempdir().unwrap();
        let authority = Authority::new("kumoba test CA");
        let server = authority.server();
        let files = tls::TlsFiles {
            cert: write(certs.path(), "cert.pem", &server.pem),
            key: write(certs.path(), "key.pem", &server.key_pem),
            client_ca: mutual.then(|| write(certs.path(), "ca.pem", &authority.pem())),
        };
        let acceptors = tls::load(&files).unwrap();
        let api = listen(acceptors.api, service.clone(), crate::http::Listener::Api).await;
        let preview = listen(acceptors.preview, service, crate::http::Listener::Browser).await;
        TlsDaemon {
            _daemon: daemon,
            _certs: certs,
            authority,
            api,
            preview,
        }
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
            .map_err(|error| error.to_string())?;
        Ok(response.status().as_u16())
    }

    #[tokio::test]
    async fn over_tls_the_api_answers_with_the_token_and_refuses_without_it() {
        let daemon = tls_daemon(false).await;
        let trusting = daemon.authority.client_config(None);
        assert_eq!(
            get(daemon.api, trusting.clone(), "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(
            get(daemon.api, trusting.clone(), "/v1/images", None).await,
            Ok(401)
        );
        assert_eq!(
            get(daemon.api, trusting.clone(), "/v1/images", Some("other")).await,
            Ok(401)
        );
        assert_eq!(
            get(daemon.preview, trusting, "/healthz", None).await,
            Ok(200)
        );
        let stranger = Authority::new("another CA").client_config(None);
        let refused = get(daemon.api, stranger, "/v1/images", Some("token"))
            .await
            .unwrap_err();
        assert!(refused.contains("UnknownIssuer"), "{refused}");
    }

    #[tokio::test]
    async fn without_tls_the_tcp_listener_speaks_plain_http_as_before() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = tcp.accept().await.unwrap();
            crate::accept(
                stream,
                None,
                service,
                Arc::new(b"token".to_vec()),
                crate::http::Listener::Api,
            );
        });
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        let request = hyper::Request::get("/v1/images")
            .header("authorization", "Bearer token")
            .body(Empty::<Bytes>::new())
            .unwrap();
        assert_eq!(sender.send_request(request).await.unwrap().status(), 200);
    }

    #[tokio::test]
    async fn plain_http_to_a_tls_listener_gets_no_answer() {
        let daemon = tls_daemon(false).await;
        let stream = tokio::net::TcpStream::connect(daemon.api).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        let request = hyper::Request::get("/v1/images")
            .header("authorization", "Bearer token")
            .body(Empty::<Bytes>::new())
            .unwrap();
        assert!(sender.send_request(request).await.is_err());
    }

    #[tokio::test]
    async fn with_mutual_tls_only_clients_the_ca_signed_get_in_and_they_still_need_the_token() {
        let daemon = tls_daemon(true).await;
        let signed = daemon.authority.client();
        let with = |leaf| daemon.authority.client_config(leaf);
        assert_eq!(
            get(daemon.api, with(Some(&signed)), "/v1/images", Some("token")).await,
            Ok(200)
        );
        assert_eq!(
            get(daemon.api, with(Some(&signed)), "/v1/images", None).await,
            Ok(401)
        );
        let foreign = Authority::new("another CA").client();
        assert!(
            get(
                daemon.api,
                with(Some(&foreign)),
                "/v1/images",
                Some("token")
            )
            .await
            .is_err()
        );
        assert!(
            get(daemon.api, with(None), "/v1/images", Some("token"))
                .await
                .is_err()
        );
        assert_eq!(
            get(daemon.preview, with(None), "/healthz", None).await,
            Ok(200)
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
