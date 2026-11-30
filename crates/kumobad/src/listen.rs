use crate::{Network, http, service::Service, tls::Acceptors};
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream, UnixListener},
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tokio_rustls::TlsAcceptor;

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

pub fn open_file_limit() -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return 1024;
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

pub fn serve<S>(
    stream: S,
    service: Arc<Service>,
    token: Arc<Vec<u8>>,
    listener: http::Listener,
    limits: Limits,
    permit: Option<OwnedSemaphorePermit>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let _permit = permit;
        let handler = service_fn(move |request| {
            http::handle(request, service.clone(), token.clone(), listener)
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.header_timeout)
            .serve_connection(TokioIo::new(stream), handler)
            .with_upgrades()
            .await;
    });
}

fn accept(
    stream: TcpStream,
    tcp: &Tcp,
    service: Arc<Service>,
    token: Arc<Vec<u8>>,
    limits: Limits,
    permit: OwnedSemaphorePermit,
    refusals: Arc<RefusalLog>,
) {
    let listener = tcp.kind;
    let Some(acceptor) = tcp.tls.clone() else {
        serve(stream, service, token, listener, limits, Some(permit));
        return;
    };
    tokio::spawn(async move {
        let peer = stream.peer_addr().ok();
        let error = match tokio::time::timeout(limits.handshake_timeout, acceptor.accept(stream))
            .await
        {
            Ok(Ok(stream)) => return serve(stream, service, token, listener, limits, Some(permit)),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the TLS handshake timed out".to_string(),
        };
        if let Some(suppressed) = refusals.admit(Instant::now()) {
            eprintln!(
                "{}",
                serde_json::json!({"type": "kumobad", "event": "tls_refused", "peer": peer, "error": error, "suppressed": suppressed})
            );
        }
    });
}

async fn admit(permits: &Arc<Semaphore>) -> OwnedSemaphorePermit {
    permits
        .clone()
        .acquire_owned()
        .await
        .expect("the connection semaphore is never closed")
}

struct Tcp {
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    kind: http::Listener,
}

pub struct Listening {
    unix: Option<UnixListener>,
    api: Option<Tcp>,
    preview: Option<Tcp>,
    pub listen: Option<String>,
    pub preview_listen: Option<String>,
}

async fn bind_tcp(
    address: &str,
    skippable: bool,
    skipped_event: &str,
) -> Result<Option<TcpListener>, String> {
    match TcpListener::bind(address).await {
        Ok(listener) => Ok(Some(listener)),
        Err(error) if skippable => {
            eprintln!(
                "{}",
                serde_json::json!({"type": "kumobad", "event": skipped_event, "listen": address, "error": error.to_string()})
            );
            Ok(None)
        }
        Err(error) => Err(format!("cannot listen on {address}: {error}")),
    }
}

pub async fn bind(network: &Network, acceptors: Option<&Acceptors>) -> Result<Listening, String> {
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
                tls: acceptors.map(|acceptors| acceptors.api.clone()),
                kind: http::Listener::Api,
            }),
        None => None,
    };
    let preview = match &network.preview_listen {
        Some(address) => bind_tcp(address, network.listen_is_default, "preview_listen_skipped")
            .await?
            .map(|listener| Tcp {
                listener,
                tls: acceptors.map(|acceptors| acceptors.preview.clone()),
                kind: http::Listener::Browser,
            }),
        None => None,
    };
    Ok(Listening {
        listen: api.as_ref().and_then(|_| network.listen.clone()),
        preview_listen: preview
            .as_ref()
            .and_then(|_| network.preview_listen.clone()),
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

    pub fn serve(self, service: Arc<Service>, token: Arc<Vec<u8>>, limits: Limits) {
        if let Some(listener) = self.unix {
            let (service, token) = (service.clone(), token.clone());
            let permits = Arc::new(Semaphore::new(limits.connections));
            tokio::spawn(async move {
                loop {
                    let permit = admit(&permits).await;
                    match listener.accept().await {
                        Ok((stream, _)) => serve(
                            stream,
                            service.clone(),
                            token.clone(),
                            http::Listener::Api,
                            limits,
                            Some(permit),
                        ),
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                    }
                }
            });
        }
        let refusals = Arc::new(RefusalLog::new(REFUSAL_LOG_INTERVAL));
        for tcp in [self.api, self.preview].into_iter().flatten() {
            let (service, token, refusals) = (service.clone(), token.clone(), refusals.clone());
            let permits = Arc::new(Semaphore::new(limits.connections));
            tokio::spawn(async move {
                loop {
                    let permit = admit(&permits).await;
                    match tcp.listener.accept().await {
                        Ok((stream, _)) => {
                            accept(
                                stream,
                                &tcp,
                                service.clone(),
                                token.clone(),
                                limits,
                                permit,
                                refusals.clone(),
                            );
                        }
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RefusalLog;
    use std::time::{Duration, Instant};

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
