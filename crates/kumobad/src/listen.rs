use crate::{http, stderr::Level, tls::Tls};
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream, UnixListener},
    sync::{OwnedSemaphorePermit, Semaphore},
};

pub struct Settings {
    pub prefix: &'static str,
    pub name: &'static str,
    pub socket: &'static str,
    pub listen: &'static str,
    pub preview_listen: &'static str,
    pub host_files: bool,
}

pub const KUMOBAD: Settings = Settings {
    prefix: "KUMOBAD",
    name: "kumobad",
    socket: "kumobad.sock",
    listen: "127.0.0.1:7788",
    preview_listen: "127.0.0.1:7789",
    host_files: true,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Network {
    pub socket: Option<PathBuf>,
    pub listen: Option<String>,
    pub listen_is_default: bool,
    pub preview_listen: Option<String>,
    pub preview_url: Option<String>,
    pub tls: Option<crate::tls::TlsFiles>,
}

fn listen_address(
    settings: &Settings,
    address: &str,
    variable: &str,
    tls: bool,
) -> Result<String, String> {
    let Settings { prefix, name, .. } = settings;
    let parsed: std::net::SocketAddr = address
        .parse()
        .map_err(|_| format!("invalid {variable} {address}"))?;
    if !tls && !parsed.ip().is_loopback() {
        return Err(format!(
            "{variable} {address} is not a loopback address, so {name} serves it only over TLS: set {prefix}_TLS_CERT and {prefix}_TLS_KEY, or listen on 127.0.0.1"
        ));
    }
    Ok(address.to_string())
}

pub fn network(
    settings: &Settings,
    lookup: impl Fn(&str) -> Option<OsString>,
    home: &Path,
) -> Result<Network, String> {
    let Settings { prefix, name, .. } = settings;
    let variable = |suffix: &str| format!("{prefix}_{suffix}");
    let text = |suffix: &str| lookup(&variable(suffix)).and_then(|value| value.into_string().ok());
    let path = |suffix: &str| lookup(&variable(suffix)).map(PathBuf::from);
    let tls = crate::tls::files(
        prefix,
        path("TLS_CERT"),
        path("TLS_KEY"),
        path("TLS_CLIENT_CA"),
    )?;
    let host_files = crate::host_tls::HostFiles::in_home(home);
    let host = match tls {
        None if settings.host_files && host_files.configured() => Some(host_files.config()?),
        _ => None,
    };
    let tls = tls.or_else(|| host.as_ref().map(|_| host_files.tls_files()));
    let listen = text("LISTEN")
        .or_else(|| {
            host.as_ref()
                .map(|_| crate::host_tls::DEFAULT_HOST_LISTEN.to_string())
        })
        .map(|address| listen_address(settings, &address, &variable("LISTEN"), tls.is_some()))
        .transpose()?;
    let explicit_socket = path("SOCKET");
    let listen_is_default = listen.is_none() && explicit_socket.is_none();
    let socket = explicit_socket
        .or_else(|| (listen.is_none() || host.is_some()).then(|| home.join(settings.socket)));
    let listen = if listen_is_default {
        Some(settings.listen.to_string())
    } else {
        listen
    };
    let preview_listen = text("PREVIEW_LISTEN")
        .or_else(|| {
            host.as_ref()
                .map(|_| crate::host_tls::DEFAULT_HOST_PREVIEW_LISTEN.to_string())
        })
        .map(|address| {
            listen_address(
                settings,
                &address,
                &variable("PREVIEW_LISTEN"),
                tls.is_some(),
            )
        })
        .transpose()?;
    let preview_url = text("PREVIEW_URL").or_else(|| {
        host.as_ref()
            .zip(preview_listen.as_ref())
            .map(|(host, listen)| crate::host_tls::https_url(&host.address, listen))
    });
    if let Some(address) = &preview_listen
        && preview_url.is_none()
        && address
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|parsed| parsed.ip().is_unspecified())
    {
        return Err(format!(
            "{prefix}_PREVIEW_LISTEN {address} listens on every address, so {name} can't tell browsers which one to open: set {prefix}_PREVIEW_URL to the URL they reach it at"
        ));
    }
    let preview_listen =
        preview_listen.or_else(|| listen_is_default.then(|| settings.preview_listen.to_string()));
    Ok(Network {
        socket,
        listen,
        listen_is_default,
        preview_listen,
        preview_url,
        tls,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub connections: usize,
    pub header_timeout: Duration,
    pub handshake_timeout: Duration,
}

impl Limits {
    pub fn for_open_files(open_files: u64) -> Self {
        Self {
            connections: usize::try_from(open_files / 8)
                .unwrap_or(usize::MAX)
                .clamp(8, 1024),
            header_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(10),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::for_open_files(1024)
    }
}

fn open_files() -> Option<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } == 0).then_some(limit)
}

pub fn raise_open_file_limit() -> u64 {
    let Some(limit) = open_files() else {
        return 1024;
    };
    let ceiling = if limit.rlim_max == libc::RLIM_INFINITY {
        1 << 20
    } else {
        limit.rlim_max.min(1 << 20)
    };
    for target in [ceiling, 1 << 16, 10_240] {
        if target <= limit.rlim_cur || target > ceiling {
            continue;
        }
        let raised = libc::rlimit {
            rlim_cur: target,
            rlim_max: limit.rlim_max,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } == 0 {
            return target;
        }
    }
    if limit.rlim_cur == libc::RLIM_INFINITY {
        u64::MAX
    } else {
        limit.rlim_cur
    }
}

const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(10);

pub struct RefusalLog {
    interval: Duration,
    state: Mutex<(Option<Instant>, u64)>,
}

impl RefusalLog {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Mutex::new((None, 0)),
        }
    }

    pub fn admit(&self, now: Instant) -> Option<u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.0 {
            Some(last) if now.saturating_duration_since(last) < self.interval => {
                state.1 += 1;
                None
            }
            _ => {
                let suppressed = state.1;
                *state = (Some(now), 0);
                Some(suppressed)
            }
        }
    }
}

const ACCEPT_RETRY: Duration = Duration::from_millis(50);

pub struct Permitted<S> {
    stream: S,
    _permit: OwnedSemaphorePermit,
}

impl<S> Permitted<S> {
    pub fn new(stream: S, permit: OwnedSemaphorePermit) -> Self {
        Self {
            stream,
            _permit: permit,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Permitted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Permitted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, buffer)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(context, buffers)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

pub trait Handler: Send + Sync + 'static {
    fn handle(
        self: Arc<Self>,
        request: Request<Incoming>,
        listener: http::Listener,
    ) -> impl Future<Output = Response<http::Body>> + Send;
}

pub fn serve<S, H: Handler>(stream: S, handler: Arc<H>, listener: http::Listener, limits: Limits)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let handler = service_fn(move |request| {
            let handler = handler.clone();
            async move { Ok::<_, std::convert::Infallible>(handler.handle(request, listener).await) }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.header_timeout)
            .serve_connection(TokioIo::new(stream), handler)
            .with_upgrades()
            .await;
    });
}

const KEEPALIVE: socket2::TcpKeepalive = socket2::TcpKeepalive::new()
    .with_time(Duration::from_secs(60))
    .with_interval(Duration::from_secs(15))
    .with_retries(4);

pub fn keep_alive(stream: &TcpStream) -> std::io::Result<()> {
    socket2::SockRef::from(stream).set_tcp_keepalive(&KEEPALIVE)
}

fn accept<H: Handler>(
    stream: TcpStream,
    tcp: &Tcp,
    handler: Arc<H>,
    limits: Limits,
    permit: OwnedSemaphorePermit,
    refusals: Arc<RefusalLog>,
) {
    let listener = tcp.kind;
    let peer = stream.peer_addr().ok();
    let _ = keep_alive(&stream);
    let stream = Permitted::new(stream, permit);
    let Some(tls) = &tcp.tls else {
        serve(stream, handler, listener, limits);
        return;
    };
    let acceptors = tls.acceptors();
    let pairing = acceptors.pairing && listener == http::Listener::Api;
    let acceptor = match listener {
        http::Listener::Api | http::Listener::Pairing(_) => acceptors.api,
        http::Listener::Browser => acceptors.preview,
    };
    tokio::spawn(async move {
        let error =
            match tokio::time::timeout(limits.handshake_timeout, acceptor.accept(stream)).await {
                Ok(Ok(stream)) => {
                    let listener = if pairing && !presented_certificate(&stream) {
                        http::Listener::Pairing(peer.map(|peer| peer.ip()))
                    } else {
                        listener
                    };
                    return serve(stream, handler, listener, limits);
                }
                Ok(Err(error)) => error.to_string(),
                Err(_) => "the TLS handshake timed out".to_string(),
            };
        if let Some(suppressed) = refusals.admit(Instant::now()) {
            crate::stderr::event(
                Level::Error,
                "tls_refused",
                serde_json::json!({"peer": peer, "error": error, "suppressed": suppressed}),
            );
        }
    });
}

fn presented_certificate<S>(stream: &tokio_rustls::server::TlsStream<S>) -> bool {
    stream
        .get_ref()
        .1
        .peer_certificates()
        .is_some_and(|certificates| !certificates.is_empty())
}

async fn admit(
    permits: &Arc<Semaphore>,
    full: &RefusalLog,
    on_full: impl FnOnce(u64),
) -> OwnedSemaphorePermit {
    if let Ok(permit) = permits.clone().try_acquire_owned() {
        return permit;
    }
    if let Some(suppressed) = full.admit(Instant::now()) {
        on_full(suppressed);
    }
    permits
        .clone()
        .acquire_owned()
        .await
        .expect("the connection semaphore is never closed")
}

fn log_full(listener: &'static str, limit: usize) -> impl FnOnce(u64) {
    move |suppressed| {
        crate::stderr::event(
            Level::Warn,
            "connections_full",
            serde_json::json!({"listener": listener, "limit": limit, "suppressed": suppressed}),
        );
    }
}

struct Tcp {
    listener: TcpListener,
    tls: Option<Arc<Tls>>,
    kind: http::Listener,
}

pub struct Listening {
    unix: Option<UnixListener>,
    api: Option<Tcp>,
    preview: Option<Tcp>,
    pub socket: Option<PathBuf>,
    pub listen: Option<String>,
    pub preview_listen: Option<String>,
    pub preview_url: Option<String>,
    pub tls: Option<&'static str>,
    pub pairing: bool,
}

pub struct Serving(Vec<tokio::task::JoinHandle<()>>);

impl Serving {
    pub fn stop(self) {
        for task in self.0 {
            task.abort();
        }
    }
}

async fn bind_tcp(
    address: &str,
    skippable: bool,
    skipped_event: &str,
) -> Result<Option<TcpListener>, String> {
    match TcpListener::bind(address).await {
        Ok(listener) => Ok(Some(listener)),
        Err(error) if skippable => {
            crate::stderr::event(
                Level::Error,
                skipped_event,
                serde_json::json!({"listen": address, "error": error.to_string()}),
            );
            Ok(None)
        }
        Err(error) => Err(format!("cannot listen on {address}: {error}")),
    }
}

pub struct Prepared {
    network: Network,
    tls: Option<Arc<Tls>>,
}

pub fn prepare(network: Network) -> Result<Prepared, String> {
    let tls = network
        .tls
        .clone()
        .map(Tls::open)
        .transpose()?
        .map(Arc::new);
    Ok(Prepared { network, tls })
}

impl Prepared {
    pub fn tls(&self) -> Option<Arc<Tls>> {
        self.tls.clone()
    }

    pub async fn bind(self) -> Result<Listening, String> {
        bind(self.network, self.tls).await
    }
}

async fn bind(network: Network, tls: Option<Arc<Tls>>) -> Result<Listening, String> {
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
    let api = match &network.listen {
        Some(address) => bind_tcp(address, network.listen_is_default, "listen_skipped")
            .await?
            .map(|listener| Tcp {
                listener,
                tls: tls.clone(),
                kind: http::Listener::Api,
            }),
        None => None,
    };
    let preview = match &network.preview_listen {
        Some(address) => bind_tcp(address, network.listen_is_default, "preview_listen_skipped")
            .await?
            .map(|listener| Tcp {
                listener,
                tls: tls.clone(),
                kind: http::Listener::Browser,
            }),
        None => None,
    };
    let preview_listen = preview
        .as_ref()
        .and_then(|_| network.preview_listen.clone());
    let scheme = if tls.is_some() { "https" } else { "http" };
    Ok(Listening {
        listen: api.as_ref().and_then(|_| network.listen.clone()),
        preview_url: network.preview_url.clone().or_else(|| {
            preview_listen
                .as_ref()
                .map(|address| format!("{scheme}://{address}"))
        }),
        preview_listen,
        pairing: tls.as_ref().is_some_and(|tls| tls.acceptors().pairing),
        tls: tls.map(|tls| {
            if tls.acceptors().mutual {
                "mutual"
            } else {
                "server"
            }
        }),
        socket: network.socket,
        unix,
        api,
        preview,
    })
}

impl Listening {
    #[cfg(test)]
    pub fn addresses(&self) -> [Option<std::net::SocketAddr>; 2] {
        [&self.api, &self.preview]
            .map(|tcp| tcp.as_ref().and_then(|tcp| tcp.listener.local_addr().ok()))
    }

    pub fn serve<H: Handler>(self, handler: Arc<H>, limits: Limits) -> Serving {
        let mut tasks = Vec::new();
        if let Some(listener) = self.unix {
            let handler = handler.clone();
            let permits = Arc::new(Semaphore::new(limits.connections));
            let full = RefusalLog::new(REFUSAL_LOG_INTERVAL);
            tasks.push(tokio::spawn(async move {
                loop {
                    let permit =
                        admit(&permits, &full, log_full("socket", limits.connections)).await;
                    match listener.accept().await {
                        Ok((stream, _)) => serve(
                            Permitted::new(stream, permit),
                            handler.clone(),
                            http::Listener::Api,
                            limits,
                        ),
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                    }
                }
            }));
        }
        let refusals = Arc::new(RefusalLog::new(REFUSAL_LOG_INTERVAL));
        for tcp in [self.api, self.preview].into_iter().flatten() {
            let (handler, refusals) = (handler.clone(), refusals.clone());
            let permits = Arc::new(Semaphore::new(limits.connections));
            let full = RefusalLog::new(REFUSAL_LOG_INTERVAL);
            let name = match tcp.kind {
                http::Listener::Api | http::Listener::Pairing(_) => "api",
                http::Listener::Browser => "preview",
            };
            tasks.push(tokio::spawn(async move {
                loop {
                    let permit = admit(&permits, &full, log_full(name, limits.connections)).await;
                    match tcp.listener.accept().await {
                        Ok((stream, _)) => {
                            accept(
                                stream,
                                &tcp,
                                handler.clone(),
                                limits,
                                permit,
                                refusals.clone(),
                            );
                        }
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                    }
                }
            }));
        }
        Serving(tasks)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Permitted, RefusalLog, admit, bind_tcp, keep_alive, log_full, open_files,
        raise_open_file_limit,
    };

    #[tokio::test]
    async fn a_skipped_listener_is_an_error_and_a_full_one_a_warning() {
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = taken.local_addr().unwrap().to_string();
        assert!(
            bind_tcp(&address, true, "levels_skipped")
                .await
                .unwrap()
                .is_none()
        );
        let skipped = crate::stderr::recorded::matching(|line| line["listen"] == address.as_str());
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["event"], "levels_skipped");
        assert_eq!(skipped[0]["level"], "error");
        assert!(skipped[0]["error"].is_string());

        log_full("levels-listener", 7)(3);
        let full = crate::stderr::recorded::matching(|line| line["listener"] == "levels-listener");
        assert_eq!(full.len(), 1);
        assert_eq!(
            full[0],
            serde_json::json!({"type": "kumobad", "level": "warn", "event": "connections_full", "listener": "levels-listener", "limit": 7, "suppressed": 3})
        );
    }
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::Semaphore,
    };

    #[tokio::test]
    async fn a_full_listener_says_so_once_per_interval_and_takes_the_next_free_slot() {
        let permits = Arc::new(Semaphore::new(1));
        let full = RefusalLog::new(Duration::from_secs(10));
        let noted = std::sync::Mutex::new(Vec::new());
        let note = |suppressed| noted.lock().unwrap().push(suppressed);
        let held = admit(&permits, &full, note).await;
        assert!(noted.lock().unwrap().is_empty(), "a free slot is not full");
        let waiting =
            tokio::time::timeout(Duration::from_millis(100), admit(&permits, &full, note));
        assert!(waiting.await.is_err(), "admitted past the cap");
        let waiting =
            tokio::time::timeout(Duration::from_millis(100), admit(&permits, &full, note));
        assert!(waiting.await.is_err(), "admitted past the cap");
        assert_eq!(*noted.lock().unwrap(), vec![0]);
        drop(held);
        let next = tokio::time::timeout(Duration::from_secs(1), admit(&permits, &full, note));
        assert!(next.await.is_ok());
    }

    #[tokio::test]
    async fn accepted_tcp_connections_probe_a_silent_peer_after_a_minute() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let socket = socket2::SockRef::from(&accepted);
        assert!(!socket.keepalive().unwrap());
        keep_alive(&accepted).unwrap();
        assert!(socket.keepalive().unwrap());
        assert_eq!(
            socket.tcp_keepalive_time().unwrap(),
            Duration::from_secs(60)
        );
        assert_eq!(
            socket.tcp_keepalive_interval().unwrap(),
            Duration::from_secs(15)
        );
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), 4);
    }

    #[tokio::test]
    async fn an_upgraded_connection_keeps_its_slot_until_it_closes() {
        use hyper_util::rt::TokioIo;
        let permits = Arc::new(Semaphore::new(1));
        let (server, mut client) = tokio::net::UnixStream::pair().unwrap();
        let stream = Permitted::new(server, permits.clone().acquire_owned().await.unwrap());
        let (upgraded_tx, upgraded_rx) = tokio::sync::oneshot::channel();
        let upgraded_tx = Arc::new(std::sync::Mutex::new(Some(upgraded_tx)));
        let service = hyper::service::service_fn(move |request: hyper::Request<_>| {
            let upgraded_tx = upgraded_tx.clone();
            async move {
                tokio::spawn(async move {
                    let upgraded = hyper::upgrade::on(request).await.unwrap();
                    let sender = upgraded_tx.lock().unwrap().take().unwrap();
                    let _ = sender.send(upgraded);
                });
                hyper::Response::builder()
                    .status(101)
                    .header("connection", "upgrade")
                    .header("upgrade", "test")
                    .body(http_body_util::Empty::<bytes::Bytes>::new())
            }
        });
        let connection = tokio::spawn(
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades(),
        );
        client
            .write_all(b"GET / HTTP/1.1\r\nhost: k\r\nconnection: upgrade\r\nupgrade: test\r\n\r\n")
            .await
            .unwrap();
        let mut head = [0u8; 12];
        client.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 101");
        let upgraded = upgraded_rx.await.unwrap();
        connection.await.unwrap().unwrap();
        assert_eq!(
            permits.available_permits(),
            0,
            "the slot was freed while the upgraded stream was still open"
        );
        drop(upgraded);
        assert_eq!(permits.available_permits(), 1);
    }

    #[test]
    fn raising_the_open_file_limit_never_lowers_it() {
        let before = open_files().unwrap().rlim_cur;
        let raised = raise_open_file_limit();
        assert!(raised >= before, "{before} became {raised}");
        let now = open_files().unwrap().rlim_cur;
        assert!(
            now == raised || now == libc::RLIM_INFINITY,
            "{now} is not {raised}"
        );
    }

    #[test]
    fn refused_handshakes_are_logged_at_most_once_per_interval_with_a_count() {
        let log = RefusalLog::new(Duration::from_secs(10));
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(log.admit(at(0)), Some(0));
        assert_eq!((1..=114).filter_map(|_| log.admit(at(1))).count(), 0);
        assert_eq!(log.admit(at(9)), None);
        assert_eq!(log.admit(at(10)), Some(115));
        assert_eq!(log.admit(at(30)), Some(0));
    }
}
