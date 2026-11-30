use super::hosts::Credentials;
use crate::{http::Body, service::ApiError};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, client::conn::http1::SendRequest};
use rustls::{
    DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_rustls::TlsConnector;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Failure {
    pub reached: bool,
    pub error: ApiError,
}

impl From<Failure> for ApiError {
    fn from(failure: Failure) -> Self {
        failure.error
    }
}

#[derive(Debug)]
struct Pinned {
    fingerprint: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        use sha2::Digest;
        if sha2::Sha256::digest(end_entity.as_ref()).as_slice() == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the host's certificate does not match the pinned fingerprint".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn parse_fingerprint(text: &str) -> Result<[u8; 32], String> {
    let hex = text
        .strip_prefix("sha256:")
        .unwrap_or(text)
        .replace(':', "");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|index| {
            hex.get(index..index + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        })
        .collect::<Option<_>>()
        .ok_or_else(|| format!("{text:?} is not a sha256 fingerprint"))?;
    bytes
        .try_into()
        .map_err(|_| format!("{text:?} is not a sha256 fingerprint"))
}

#[derive(Clone)]
enum Endpoint {
    Unix(PathBuf),
    Tcp(String),
    Tls {
        address: String,
        name: ServerName<'static>,
        connector: TlsConnector,
    },
}

#[derive(Clone)]
pub struct Target {
    endpoint: Endpoint,
    authority: String,
}

fn verifier(credentials: &Credentials) -> Result<Arc<dyn ServerCertVerifier>, String> {
    if let Some(fingerprint) = &credentials.fingerprint {
        return Ok(Arc::new(Pinned {
            fingerprint: parse_fingerprint(fingerprint)?,
            provider: crate::dial::provider(),
        }));
    }
    let roots = match &credentials.ca_pem {
        Some(pem) => {
            let mut roots = RootCertStore::empty();
            for certificate in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots
                    .add(certificate.map_err(|error| format!("invalid host CA: {error}"))?)
                    .map_err(|error| format!("invalid host CA: {error}"))?;
            }
            roots
        }
        None => RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    };
    crate::dial::roots_verifier(roots)
}

fn identity(credentials: &Credentials) -> Result<Option<crate::dial::ClientIdentity>, String> {
    match (&credentials.cert_pem, &credentials.key_pem) {
        (Some(cert), Some(key)) => {
            let chain = CertificateDer::pem_slice_iter(cert.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| format!("invalid client certificate: {error}"))?;
            let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
                .map_err(|error| format!("invalid client key: {error}"))?;
            Ok(Some((chain, key)))
        }
        (None, None) => Ok(None),
        _ => Err("a client certificate needs both its certificate and its key".into()),
    }
}

impl Target {
    pub fn new(url: &str, credentials: &Credentials, client_cert: bool) -> Result<Self, String> {
        if let Some(path) = url.strip_prefix("unix://") {
            return Ok(Self {
                endpoint: Endpoint::Unix(PathBuf::from(path)),
                authority: "kumobad".into(),
            });
        }
        let parsed = url::Url::parse(url).map_err(|_| format!("{url} is not a URL"))?;
        let host = parsed
            .host()
            .ok_or_else(|| format!("{url} names no host"))?;
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| format!("{url} names no port"))?;
        let address = format!("{host}:{port}");
        let endpoint = match parsed.scheme() {
            "http" => {
                let loopback = match &host {
                    url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
                    url::Host::Ipv4(ip) => ip.is_loopback(),
                    url::Host::Ipv6(ip) => ip.is_loopback(),
                };
                if !loopback {
                    return Err(format!(
                        "{url} would send the host token unencrypted to another machine: use https://"
                    ));
                }
                Endpoint::Tcp(address.clone())
            }
            "https" => Endpoint::Tls {
                name: crate::dial::server_name(&host)
                    .ok_or_else(|| format!("{url} names no valid TLS server name"))?,
                connector: crate::dial::connector(
                    verifier(credentials)?,
                    if client_cert {
                        identity(credentials)?
                    } else {
                        None
                    },
                )?,
                address: address.clone(),
            },
            other => return Err(format!("{url}: unsupported scheme {other}")),
        };
        Ok(Self {
            endpoint,
            authority: address,
        })
    }

    pub async fn connect<B>(&self) -> Result<SendRequest<B>, String>
    where
        B: hyper::body::Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let connect = async {
            match &self.endpoint {
                Endpoint::Unix(path) => {
                    let stream = tokio::net::UnixStream::connect(path)
                        .await
                        .map_err(|error| error.to_string())?;
                    crate::dial::handshake(stream)
                        .await
                        .map_err(|e| e.to_string())
                }
                Endpoint::Tcp(address) => {
                    let stream = tokio::net::TcpStream::connect(address)
                        .await
                        .map_err(|error| error.to_string())?;
                    let _ = crate::listen::keep_alive(&stream);
                    crate::dial::handshake(stream)
                        .await
                        .map_err(|e| e.to_string())
                }
                Endpoint::Tls {
                    address,
                    name,
                    connector,
                } => {
                    let stream = tokio::net::TcpStream::connect(address)
                        .await
                        .map_err(|error| error.to_string())?;
                    let _ = crate::listen::keep_alive(&stream);
                    let stream = connector
                        .connect(name.clone(), stream)
                        .await
                        .map_err(|error| format!("TLS: {error}"))?;
                    crate::dial::handshake(stream)
                        .await
                        .map_err(|e| e.to_string())
                }
            }
        };
        tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| "connecting timed out".to_string())?
    }

    pub fn authority(&self) -> &str {
        &self.authority
    }
}

pub struct Upstream {
    pub host_id: String,
    pub api: Target,
    pub preview: Option<Target>,
    token: String,
}

pub fn unavailable(host_id: &str, why: &str) -> ApiError {
    ApiError::Coded {
        status: 503,
        code: "host_unavailable",
        message: format!("host {host_id} is unavailable: {why}"),
    }
}

pub fn respond(response: Response<Incoming>) -> Response<Body> {
    response.map(|body| body.map_err(std::io::Error::other).boxed())
}

pub fn splice(
    mut response: Response<Incoming>,
    client: hyper::upgrade::OnUpgrade,
) -> Response<Body> {
    if response.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
        return respond(response);
    }
    let host = hyper::upgrade::on(&mut response);
    tokio::spawn(async move {
        let Ok(client) = client.await else {
            return;
        };
        let Ok(host) = host.await else {
            return;
        };
        let mut client = hyper_util::rt::TokioIo::new(client);
        let mut host = hyper_util::rt::TokioIo::new(host);
        let _ = tokio::io::copy_bidirectional(&mut client, &mut host).await;
    });
    let (parts, _) = response.into_parts();
    Response::from_parts(
        parts,
        http_body_util::Empty::new()
            .map_err(|never| match never {})
            .boxed(),
    )
}

fn refused_by_tls(error: &(dyn std::error::Error + 'static)) -> bool {
    use rustls::AlertDescription as Alert;
    let mut next = Some(error);
    while let Some(current) = next {
        let rustls = current.downcast_ref::<rustls::Error>().or_else(|| {
            current
                .downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        });
        if let Some(rustls::Error::AlertReceived(alert)) = rustls {
            return matches!(
                alert,
                Alert::BadCertificate
                    | Alert::UnsupportedCertificate
                    | Alert::CertificateRevoked
                    | Alert::CertificateExpired
                    | Alert::CertificateUnknown
                    | Alert::UnknownCA
                    | Alert::AccessDenied
                    | Alert::CertificateRequired
                    | Alert::HandshakeFailure
            );
        }
        next = current.source();
    }
    false
}

impl Upstream {
    pub fn new(
        host_id: &str,
        url: &str,
        preview_url: Option<&str>,
        credentials: &Credentials,
    ) -> Result<Self, String> {
        Ok(Self {
            host_id: host_id.to_string(),
            api: Target::new(url, credentials, true)?,
            preview: preview_url
                .map(|url| Target::new(url, credentials, false))
                .transpose()?,
            token: credentials.token.clone(),
        })
    }

    pub async fn send<B>(&self, request: Request<B>) -> Result<Response<Incoming>, ApiError>
    where
        B: hyper::body::Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        self.send_tracked(request).await.map_err(ApiError::from)
    }

    pub async fn send_tracked<B>(
        &self,
        mut request: Request<B>,
    ) -> Result<Response<Incoming>, Failure>
    where
        B: hyper::body::Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let unreached = |error: ApiError| Failure {
            reached: false,
            error,
        };
        let header = |value: &str| {
            hyper::header::HeaderValue::from_str(value)
                .map_err(|error| unreached(ApiError::Status(500, error.to_string())))
        };
        let host = header(self.api.authority())?;
        let authorization = header(&format!("Bearer {}", self.token))?;
        let headers = request.headers_mut();
        headers.insert(hyper::header::HOST, host);
        headers.insert(hyper::header::AUTHORIZATION, authorization);
        let mut sender = self
            .api
            .connect()
            .await
            .map_err(|why| unreached(unavailable(&self.host_id, &why)))?;
        sender
            .try_send_request(request)
            .await
            .map_err(|mut failed| {
                let unsent = failed.take_message().is_some();
                let error = failed.into_error();
                if unsent || refused_by_tls(&error) {
                    return unreached(unavailable(
                        &self.host_id,
                        &format!("the request did not reach the host: {error}"),
                    ));
                }
                Failure {
                    reached: true,
                    error: unavailable(
                        &self.host_id,
                        &format!("the request was sent but no answer came: {error}"),
                    ),
                }
            })
    }

    pub async fn json(
        &self,
        method: hyper::Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), ApiError> {
        tokio::time::timeout(timeout, self.json_now(method, path, body))
            .await
            .map_err(|_| {
                unavailable(
                    &self.host_id,
                    &format!("{path} did not answer within {} s", timeout.as_secs_f32()),
                )
            })?
    }

    async fn json_now(
        &self,
        method: hyper::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ApiError> {
        let payload = body.map(Value::to_string).unwrap_or_default();
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(payload)))
            .map_err(|error| ApiError::Status(500, error.to_string()))?;
        let response = self.send(request).await?;
        let status = response.status().as_u16();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|error| unavailable(&self.host_id, &error.to_string()))?
            .to_bytes();
        let value = serde_json::from_slice(&bytes).map_err(|_| {
            unavailable(
                &self.host_id,
                &format!("sent an unreadable reply (HTTP {status})"),
            )
        })?;
        Ok((status, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_take_hex_with_or_without_colons() {
        let bytes = [0xabu8; 32];
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(parse_fingerprint(&hex).unwrap(), bytes);
        assert_eq!(parse_fingerprint(&format!("sha256:{hex}")).unwrap(), bytes);
        let colons: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(parse_fingerprint(&colons.join(":")).unwrap(), bytes);
        assert!(parse_fingerprint("abc").is_err());
        assert!(parse_fingerprint(&hex[..62]).is_err());
    }

    #[test]
    fn plain_http_is_only_for_this_machine() {
        let credentials = Credentials::default();
        assert!(Target::new("http://127.0.0.1:7788", &credentials, true).is_ok());
        assert!(Target::new("unix:///run/kumobad.sock", &credentials, true).is_ok());
        let error = Target::new("http://10.0.0.5:7788", &credentials, true)
            .err()
            .unwrap();
        assert!(error.contains("unencrypted"), "{error}");
    }
}
