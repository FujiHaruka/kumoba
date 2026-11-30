use crate::{Network, http, service::Service, tls::Acceptors};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::{sync::Arc, time::Duration};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio_rustls::TlsAcceptor;

pub fn serve<S>(stream: S, service: Arc<Service>, token: Arc<Vec<u8>>, listener: http::Listener)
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

    pub fn serve(self, service: Arc<Service>, token: Arc<Vec<u8>>) {
        if let Some(listener) = self.unix {
            let (service, token) = (service.clone(), token.clone());
            tokio::spawn(async move {
                loop {
                    if let Ok((stream, _)) = listener.accept().await {
                        serve(stream, service.clone(), token.clone(), http::Listener::Api);
                    }
                }
            });
        }
        for tcp in [self.api, self.preview].into_iter().flatten() {
            let (service, token) = (service.clone(), token.clone());
            tokio::spawn(async move {
                loop {
                    if let Ok((stream, _)) = tcp.listener.accept().await {
                        accept(
                            stream,
                            tcp.tls.clone(),
                            service.clone(),
                            token.clone(),
                            tcp.kind,
                        );
                    }
                }
            });
        }
    }
}
