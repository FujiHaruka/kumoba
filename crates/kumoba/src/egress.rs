use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::CString,
    io,
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UnixListener, UnixStream},
    sync::{Semaphore, oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::{Instant, timeout},
};

const MAX_ENDPOINTS: usize = 128;
const MAX_HEADERS: usize = 8 * 1024;
const MAX_ADDRESSES: usize = 64;
const MAX_CONNECTIONS: usize = 16;
const MAX_WEB_CONNECTIONS: usize = 32;
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_STAGGER: Duration = Duration::from_millis(250);
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const TUNNEL_TIMEOUT: Duration = Duration::from_secs(3600);
const DNS_LOOKUPS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "EndpointData")]
pub struct EgressEndpoint {
    host: String,
    port: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointData {
    host: String,
    port: u16,
}

impl TryFrom<EndpointData> for EgressEndpoint {
    type Error = Error;
    fn try_from(value: EndpointData) -> Result<Self> {
        Self::new(value.host, value.port)
    }
}

impl EgressEndpoint {
    pub(crate) fn host(&self) -> &str {
        &self.host
    }
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self> {
        let host = host.into();
        let host = host.strip_suffix('.').unwrap_or(&host);
        if port == 0
            || host.is_empty()
            || host.len() > 253
            || !host.is_ascii()
            || host.parse::<std::net::IpAddr>().is_ok()
            || numeric_ipv4_name(host)
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || !label.as_bytes()[0].is_ascii_alphanumeric()
                    || !label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                    || !label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return Err(Error::InvalidInput(
                "egress requires an ASCII DNS hostname and a nonzero port".into(),
            ));
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }
}

fn numeric_ipv4_name(host: &str) -> bool {
    let mut labels = host.split('.');
    labels.clone().count() <= 4
        && labels.all(|label| {
            if let Some(hex) = label
                .strip_prefix("0x")
                .or_else(|| label.strip_prefix("0X"))
            {
                !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            } else {
                !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit())
            }
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PolicyData")]
pub struct HttpConnectPolicy {
    endpoints: Vec<EgressEndpoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    domains: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    public_web: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyData {
    endpoints: Vec<EgressEndpoint>,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    public_web: bool,
}

impl TryFrom<PolicyData> for HttpConnectPolicy {
    type Error = Error;
    fn try_from(value: PolicyData) -> Result<Self> {
        if value.public_web {
            if !value.endpoints.is_empty() || !value.domains.is_empty() {
                return Err(Error::InvalidInput(
                    "public-web policy cannot contain endpoint grants".into(),
                ));
            }
            Ok(Self::public_web())
        } else {
            Self::with_domains(value.endpoints, value.domains)
        }
    }
}

impl HttpConnectPolicy {
    pub fn new(endpoints: impl IntoIterator<Item = EgressEndpoint>) -> Result<Self> {
        Self::with_domains(endpoints, Vec::new())
    }

    pub fn with_domains(
        endpoints: impl IntoIterator<Item = EgressEndpoint>,
        domains: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let mut unique = BTreeSet::new();
        for (index, endpoint) in endpoints.into_iter().enumerate() {
            if index >= MAX_ENDPOINTS {
                return Err(Error::InvalidInput(
                    "egress allows at most 128 endpoint entries".into(),
                ));
            }
            unique.insert(endpoint);
        }
        let mut unique_domains = BTreeSet::new();
        for (index, domain) in domains.into_iter().enumerate() {
            if index >= MAX_ENDPOINTS {
                return Err(Error::InvalidInput(
                    "egress allows at most 128 domain entries".into(),
                ));
            }
            unique_domains.insert(EgressEndpoint::new(domain, 443)?.host);
        }
        if unique.is_empty() && unique_domains.is_empty() {
            return Err(Error::InvalidInput(
                "egress endpoint policy is empty".into(),
            ));
        }
        Ok(Self {
            endpoints: unique.into_iter().collect(),
            domains: unique_domains.into_iter().collect(),
            public_web: false,
        })
    }

    pub fn public_web() -> Self {
        Self {
            endpoints: Vec::new(),
            domains: Vec::new(),
            public_web: true,
        }
    }
    pub(crate) fn is_public_web(&self) -> bool {
        self.public_web
    }
    pub(crate) fn endpoints(&self) -> &[EgressEndpoint] {
        &self.endpoints
    }

    pub(crate) fn allows(&self, endpoint: &EgressEndpoint) -> bool {
        if self.public_web {
            return matches!(endpoint.port, 80 | 443);
        }
        self.endpoints.binary_search(endpoint).is_ok()
            || (matches!(endpoint.port, 80 | 443)
                && self.domains.iter().any(|domain| {
                    endpoint.host.len() > domain.len() + 1
                        && endpoint.host.ends_with(domain)
                        && endpoint.host.as_bytes()[endpoint.host.len() - domain.len() - 1] == b'.'
                }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateAllow {
    Host(String),
    Cidr(Ipv4Addr, u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamProxy {
    host: String,
    port: u16,
    authorization: Option<String>,
    by_name: bool,
}

impl UpstreamProxy {
    pub fn parse(url: &str) -> Result<Self> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| Error::InvalidInput("upstream proxy must be an http:// URL".into()))?;
        let rest = rest.trim_end_matches('/');
        let (credentials, authority) = match rest.rsplit_once('@') {
            Some((credentials, authority)) => (Some(credentials), authority),
            None => (None, rest),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (
                host,
                port.parse::<u16>()
                    .map_err(|_| Error::InvalidInput("invalid upstream proxy port".into()))?,
            ),
            None => (authority, 3128),
        };
        if host.is_empty() || host.contains(['/', '?', '#']) {
            return Err(Error::InvalidInput("invalid upstream proxy host".into()));
        }
        let authorization = credentials.map(|credentials| {
            use base64::Engine;
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(credentials)
            )
        });
        Ok(Self {
            host: host.to_string(),
            port,
            authorization,
            by_name: false,
        })
    }

    pub fn connect_by_name(mut self, by_name: bool) -> Self {
        self.by_name = by_name;
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EgressConfig {
    pub private_allow: Vec<PrivateAllow>,
    pub upstream_proxy: Option<UpstreamProxy>,
    pub no_proxy: Vec<String>,
}

fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim_start_matches('.').to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    !pattern.is_empty() && (host == pattern || host.ends_with(&format!(".{pattern}")))
}

fn cidr_contains(network: Ipv4Addr, prefix: u8, ip: Ipv4Addr) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    u32::from(ip) & mask == u32::from(network) & mask
}

impl EgressConfig {
    pub fn parse(
        private_allow: &str,
        upstream_proxy: Option<&str>,
        no_proxy: &str,
    ) -> Result<Self> {
        let mut allow = Vec::new();
        for item in private_allow
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            if let Some((network, prefix)) = item.split_once('/') {
                let network: Ipv4Addr = network
                    .parse()
                    .map_err(|_| Error::InvalidInput(format!("invalid CIDR {item}")))?;
                let prefix: u8 = prefix
                    .parse()
                    .ok()
                    .filter(|prefix| *prefix <= 32)
                    .ok_or_else(|| Error::InvalidInput(format!("invalid CIDR {item}")))?;
                allow.push(PrivateAllow::Cidr(network, prefix));
            } else if let Ok(ip) = item.parse::<Ipv4Addr>() {
                allow.push(PrivateAllow::Cidr(ip, 32));
            } else {
                EgressEndpoint::new(item, 443)?;
                allow.push(PrivateAllow::Host(item.to_ascii_lowercase()));
            }
        }
        Ok(Self {
            private_allow: allow,
            upstream_proxy: upstream_proxy
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(UpstreamProxy::parse)
                .transpose()?,
            no_proxy: no_proxy
                .split(',')
                .map(str::trim)
                .map(|item| item.trim_start_matches('.').to_ascii_lowercase())
                .filter(|item| !item.is_empty())
                .collect(),
        })
    }

    fn proxy_for(&self, host: &str) -> Option<&UpstreamProxy> {
        let proxy = self.upstream_proxy.as_ref()?;
        let bypass = self
            .no_proxy
            .iter()
            .any(|pattern| host_matches(pattern, host))
            || self.private_allow.iter().any(|allow| match allow {
                PrivateAllow::Host(pattern) => host_matches(pattern, host),
                PrivateAllow::Cidr(..) => false,
            });
        (!bypass).then_some(proxy)
    }

    pub(crate) fn private_allowed(&self, host: &str, ip: Ipv4Addr) -> bool {
        self.private_allow.iter().any(|allow| match allow {
            PrivateAllow::Host(pattern) => host_matches(pattern, host),
            PrivateAllow::Cidr(network, prefix) => cidr_contains(*network, *prefix, ip),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDecision {
    Allowed,
    Denied,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRecord {
    pub host: String,
    pub port: u16,
    pub decision: AccessDecision,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub started: SystemTime,
    pub completed: SystemTime,
}

pub(crate) type AccessSink = Arc<dyn Fn(AccessRecord) + Send + Sync>;

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) from_guest: AtomicU64,
    pub(crate) to_guest: AtomicU64,
}

pub(crate) struct Counted<S> {
    inner: S,
    counters: Arc<Counters>,
}

impl<S> Counted<S> {
    pub(crate) fn new(inner: S, counters: Arc<Counters>) -> Self {
        Self { inner, counters }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &result {
            let read = (buf.filled().len() - before) as u64;
            self.counters.from_guest.fetch_add(read, Ordering::Relaxed);
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(Ok(written)) = &result {
            self.counters
                .to_guest
                .fetch_add(*written as u64, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) struct AccessScope {
    sink: Option<AccessSink>,
    counters: Arc<Counters>,
    started: SystemTime,
}

impl AccessScope {
    pub(crate) fn new(sink: Option<AccessSink>) -> Self {
        Self {
            sink,
            counters: Arc::new(Counters::default()),
            started: SystemTime::now(),
        }
    }
    pub(crate) fn counters(&self) -> Arc<Counters> {
        self.counters.clone()
    }
    pub(crate) fn record(&self, host: &str, port: u16, decision: AccessDecision) {
        let Some(sink) = &self.sink else { return };
        sink(AccessRecord {
            host: host.chars().take(253).collect(),
            port,
            decision,
            bytes_in: self.counters.to_guest.load(Ordering::Relaxed),
            bytes_out: self.counters.from_guest.load(Ordering::Relaxed),
            started: self.started,
            completed: SystemTime::now(),
        });
    }
}

#[derive(Clone)]
pub(crate) struct Egress {
    config: Arc<EgressConfig>,
    lookups: Arc<Semaphore>,
}

impl Egress {
    pub(crate) fn new(config: Arc<EgressConfig>) -> Self {
        Self {
            config,
            lookups: Arc::new(Semaphore::new(DNS_LOOKUPS)),
        }
    }
}

impl Default for Egress {
    fn default() -> Self {
        Self::new(Arc::default())
    }
}

pub(crate) struct Broker {
    task: Option<JoinHandle<io::Result<()>>>,
    stop: Option<oneshot::Sender<()>>,
}

impl Broker {
    pub(crate) async fn bind(
        path: &Path,
        policy: HttpConnectPolicy,
        inspection: Option<crate::secret_https::Inspection>,
        sink: Option<AccessSink>,
        egress: Arc<EgressConfig>,
    ) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve(
            listener,
            Arc::new(policy),
            inspection,
            sink,
            Egress::new(egress),
            stopped,
        ));
        Ok(Self {
            task: Some(task),
            stop: Some(stop),
        })
    }

    pub(crate) async fn wait(&mut self) -> io::Result<()> {
        let Some(task) = self.task.as_mut() else {
            return Ok(());
        };
        let result = task.await.map_err(io::Error::other);
        self.task = None;
        result?
    }

    pub(crate) async fn shutdown(&mut self) -> io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.wait().await
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

async fn serve(
    listener: UnixListener,
    policy: Arc<HttpConnectPolicy>,
    inspection: Option<crate::secret_https::Inspection>,
    sink: Option<AccessSink>,
    egress: Egress,
    mut stopped: oneshot::Receiver<()>,
) -> io::Result<()> {
    let mut relays = JoinSet::new();
    let limit = if policy.is_public_web() {
        MAX_WEB_CONNECTIONS
    } else {
        MAX_CONNECTIONS
    };
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break Ok(()),
            completed = relays.join_next(), if !relays.is_empty() => {
                if let Some(Err(error)) = completed {
                    break Err(io::Error::other(error));
                }
            }
            accepted = listener.accept(), if relays.len() < limit => {
                let (stream, _) = match accepted {
                    Ok(value) => value,
                    Err(error) => break Err(error),
                };
                let policy = policy.clone();
                let inspection = inspection.clone();
                let scope = AccessScope::new(sink.clone());
                let egress = egress.clone();
                relays.spawn(async move { let _ = connection(stream, &policy, inspection, scope, &egress).await; });
            }
        }
    };
    drop(listener);
    relays.shutdown().await;
    result
}

pub(crate) fn raw_target(authority: &str) -> Option<(String, u16)> {
    let (host, port) = authority.rsplit_once(':')?;
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-.:".contains(&byte));
    valid.then(|| port.parse().ok().map(|port| (host, port)))?
}

fn raw_connect_target(head: &[u8]) -> Option<(String, u16)> {
    let line = head.split(|byte| *byte == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split_ascii_whitespace();
    (parts.next()? == "CONNECT").then(|| raw_target(parts.next()?))?
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn authority(value: &str) -> io::Result<EgressEndpoint> {
    let (host, port) = value
        .split_once(':')
        .ok_or_else(|| invalid("missing CONNECT port"))?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("invalid CONNECT port"));
    }
    let port = port.parse().map_err(|_| invalid("invalid CONNECT port"))?;
    EgressEndpoint::new(host, port).map_err(|_| invalid("invalid CONNECT authority"))
}

fn parse_headers(bytes: &[u8]) -> io::Result<EgressEndpoint> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("invalid CONNECT headers"))?;
    if !text.is_ascii() || !text.ends_with("\r\n\r\n") {
        return Err(invalid("invalid CONNECT headers"));
    }
    let mut lines = text[..text.len() - 4].split("\r\n");
    let mut request = lines.next().unwrap_or("").split(' ');
    if request.next() != Some("CONNECT") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only CONNECT is supported",
        ));
    }
    let endpoint = authority(request.next().unwrap_or(""))?;
    if !matches!(request.next(), Some("HTTP/1.1" | "HTTP/1.0")) || request.next().is_some() {
        return Err(invalid("invalid CONNECT request line"));
    }
    let mut host_seen = false;
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("invalid CONNECT header"))?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
            || value
                .bytes()
                .any(|byte| byte < 0x20 && byte != b'\t' || byte == 0x7f)
        {
            return Err(invalid("invalid CONNECT header"));
        }
        if name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
        {
            return Err(invalid("CONNECT request bodies are not supported"));
        }
        if name.eq_ignore_ascii_case("host") {
            if host_seen || authority(value.trim_matches([' ', '\t']))? != endpoint {
                return Err(invalid("conflicting CONNECT Host header"));
            }
            host_seen = true;
        }
    }
    Ok(endpoint)
}

async fn read_head(stream: &mut UnixStream) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut bytes = Vec::with_capacity(MAX_HEADERS);
    let mut buffer = [0u8; 1024];
    loop {
        let available = (MAX_HEADERS - bytes.len()).min(buffer.len());
        if available == 0 {
            return Err(invalid("CONNECT headers exceed 8 KiB"));
        }
        let count = stream.read(&mut buffer[..available]).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let end = end + 4;
            let pending = bytes.split_off(end);
            return Ok((bytes, pending));
        }
    }
}

#[cfg(test)]
async fn read_request(stream: &mut UnixStream) -> io::Result<(EgressEndpoint, Vec<u8>)> {
    let (head, pending) = read_head(stream).await?;
    Ok((parse_headers(&head)?, pending))
}

async fn response(stream: &mut UnixStream, status: &'static [u8]) -> io::Result<()> {
    timeout(SETUP_TIMEOUT, stream.write_all(status)).await?
}

async fn connection(
    mut client: UnixStream,
    policy: &HttpConnectPolicy,
    inspection: Option<crate::secret_https::Inspection>,
    scope: AccessScope,
    egress: &Egress,
) -> io::Result<()> {
    let (endpoint, pending) = match timeout(SETUP_TIMEOUT, read_head(&mut client)).await {
        Ok(Ok((head, pending))) => match parse_headers(&head) {
            Ok(endpoint) => (endpoint, pending),
            Err(error) if error.kind() == io::ErrorKind::Unsupported && policy.public_web => {
                return crate::public_http::serve(client, head, pending, scope, egress).await;
            }
            Err(error) => {
                if let Some((host, port)) = raw_connect_target(&head) {
                    scope.record(&host, port, AccessDecision::Denied);
                }
                let status: &[u8] = if error.kind() == io::ErrorKind::Unsupported {
                    b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                response(&mut client, status).await?;
                return Ok(());
            }
        },
        result => {
            let status: &[u8] = match result {
                Ok(Err(error)) if error.kind() == io::ErrorKind::Unsupported => b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                _ => b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            };
            response(&mut client, status).await?;
            return Ok(());
        }
    };
    if !policy.allows(&endpoint) || (policy.public_web && endpoint.port != 443) {
        scope.record(endpoint.host(), endpoint.port(), AccessDecision::Denied);
        response(
            &mut client,
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
        return Ok(());
    }
    let remote = match remote_for(&endpoint, &inspection, egress).await {
        Ok(remote) => remote,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            scope.record(endpoint.host(), endpoint.port(), AccessDecision::Denied);
            response(
                &mut client,
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            scope.record(endpoint.host(), endpoint.port(), AccessDecision::Failed);
            response(
                &mut client,
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
            return Ok(());
        }
    };
    response(&mut client, b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    scope
        .counters()
        .from_guest
        .fetch_add(pending.len() as u64, Ordering::Relaxed);
    let client = Counted::new(client, scope.counters());
    let result = tunnel(client, pending, remote, policy, inspection, &endpoint).await;
    scope.record(endpoint.host(), endpoint.port(), AccessDecision::Allowed);
    result
}

fn remote_for(
    endpoint: &EgressEndpoint,
    inspection: &Option<crate::secret_https::Inspection>,
    egress: &Egress,
) -> impl Future<Output = io::Result<TcpStream>> + use<> {
    let endpoint = endpoint.clone();
    let egress = egress.clone();
    #[cfg(test)]
    let test_route = inspection
        .as_ref()
        .and_then(|inspection| inspection.test_route(&endpoint));
    #[cfg(not(test))]
    let test_route: Option<std::net::SocketAddr> = {
        let _ = inspection;
        None
    };
    async move {
        if let Some(address) = test_route {
            return TcpStream::connect(address).await;
        }
        connect(&endpoint, &egress).await
    }
}

async fn tunnel<S>(
    client: S,
    pending: Vec<u8>,
    mut remote: TcpStream,
    policy: &HttpConnectPolicy,
    inspection: Option<crate::secret_https::Inspection>,
    endpoint: &EgressEndpoint,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if let Some(inspection) = inspection.filter(|inspection| inspection.covers(endpoint)) {
        return inspection
            .serve(client, pending, remote, endpoint.clone())
            .await;
    }
    timeout(SETUP_TIMEOUT, remote.write_all(&pending)).await??;
    relay(
        client,
        remote,
        if policy.is_public_web() {
            ClientLifetime::Web
        } else {
            ClientLifetime::HalfClose
        },
    )
    .await
}

async fn lookup(endpoint: &EgressEndpoint, egress: &Egress) -> io::Result<Vec<SocketAddrV4>> {
    timeout(SETUP_TIMEOUT, async {
        let permit = egress
            .lookups
            .clone()
            .acquire_owned()
            .await
            .map_err(io::Error::other)?;
        let target = endpoint.clone();
        let config = egress.config.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            resolve(&target, &config)
        })
        .await
        .map_err(io::Error::other)?
    })
    .await?
}

pub(crate) async fn connect(endpoint: &EgressEndpoint, egress: &Egress) -> io::Result<TcpStream> {
    let proxy = egress.config.proxy_for(&endpoint.host);
    if proxy.is_some() && looks_internal(&endpoint.host) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "internal host names are not tunnelled through the upstream proxy",
        ));
    }
    let addresses = lookup(endpoint, egress).await?;
    if let Some(proxy) = proxy {
        let checked = *addresses
            .first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no destination addresses"))?;
        return connect_via_proxy(proxy, endpoint, checked).await;
    }
    dial(addresses, TcpStream::connect::<SocketAddrV4>).await
}

async fn dial<T, F, Fut>(addresses: Vec<SocketAddrV4>, connect: F) -> io::Result<T>
where
    T: Send + 'static,
    F: Fn(SocketAddrV4) -> Fut,
    Fut: Future<Output = io::Result<T>> + Send + 'static,
{
    timeout(SETUP_TIMEOUT, async {
        let mut remaining = addresses.into_iter();
        let mut attempts = JoinSet::new();
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no destination addresses");
        loop {
            if let Some(address) = remaining.next() {
                attempts.spawn(connect(address));
            }
            if attempts.is_empty() {
                return Err(last);
            }
            tokio::select! {
                Some(joined) = attempts.join_next() => {
                    match joined.map_err(io::Error::other).and_then(|result| result) {
                        Ok(stream) => return Ok(stream),
                        Err(error) => last = error,
                    }
                }
                () = tokio::time::sleep(CONNECT_STAGGER), if !remaining.as_slice().is_empty() => {}
            }
        }
    })
    .await?
}

const INTERNAL_NAME_SUFFIXES: &[&str] = &[
    ".localhost",
    ".local",
    ".internal",
    ".intranet",
    ".lan",
    ".home",
    ".corp",
    ".private",
];

fn looks_internal(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || !host.contains('.')
        || INTERNAL_NAME_SUFFIXES
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

async fn connect_via_proxy(
    proxy: &UpstreamProxy,
    endpoint: &EgressEndpoint,
    checked: SocketAddrV4,
) -> io::Result<TcpStream> {
    let mut stream = timeout(
        SETUP_TIMEOUT,
        TcpStream::connect((proxy.host.as_str(), proxy.port)),
    )
    .await??;
    let target = if proxy.by_name {
        format!("{}:{}", endpoint.host, endpoint.port)
    } else {
        checked.to_string()
    };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(authorization) = &proxy.authorization {
        request.push_str(&format!("Proxy-Authorization: {authorization}\r\n"));
    }
    request.push_str("\r\n");
    timeout(SETUP_TIMEOUT, stream.write_all(request.as_bytes())).await??;
    let mut head = Vec::new();
    timeout(SETUP_TIMEOUT, async {
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= 8192 || stream.read(&mut byte).await? == 0 {
                return Err(invalid("upstream proxy closed before answering CONNECT"));
            }
            head.push(byte[0]);
        }
        Ok(())
    })
    .await??;
    let status = std::str::from_utf8(&head)
        .ok()
        .and_then(|head| head.split_whitespace().nth(1))
        .and_then(|status| status.parse::<u16>().ok());
    match status {
        Some(200) => Ok(stream),
        Some(403 | 407) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "upstream proxy refused the destination",
        )),
        _ => Err(io::Error::other("upstream proxy rejected CONNECT")),
    }
}

#[cfg(test)]
pub(crate) static TEST_DNS: std::sync::Mutex<
    std::collections::BTreeMap<String, Option<Vec<Ipv4Addr>>>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());
#[cfg(test)]
pub(crate) static TEST_DNS_CHANGED: std::sync::Condvar = std::sync::Condvar::new();

#[cfg(test)]
fn test_answer(host: &str) -> Option<io::Result<Vec<Ipv4Addr>>> {
    let table = TEST_DNS.lock().unwrap();
    if !table.contains_key(host) {
        return None;
    }
    let table = TEST_DNS_CHANGED
        .wait_while(table, |table| matches!(table.get(host), Some(None)))
        .unwrap();
    Some(
        table
            .get(host)
            .cloned()
            .flatten()
            .ok_or_else(|| io::Error::other("test DNS gave up")),
    )
}

fn resolve(endpoint: &EgressEndpoint, egress: &EgressConfig) -> io::Result<Vec<SocketAddrV4>> {
    #[cfg(test)]
    if let Some(candidates) = test_answer(&endpoint.host) {
        return checked_addresses(
            candidates?,
            &local_ipv4_addresses()?,
            endpoint.port,
            &endpoint.host,
            egress,
        );
    }
    let host = CString::new(endpoint.host.as_str()).map_err(|_| invalid("invalid DNS hostname"))?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_INET;
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_protocol = libc::IPPROTO_TCP;
    let mut addresses = std::ptr::null_mut();
    let code = unsafe {
        libc::getaddrinfo(
            host.as_ptr(),
            std::ptr::null(),
            &raw const hints,
            &raw mut addresses,
        )
    };
    if code != 0 {
        return Err(io::Error::other(format!("host DNS failed ({code})")));
    }
    struct Addresses(*mut libc::addrinfo);
    impl Drop for Addresses {
        fn drop(&mut self) {
            unsafe { libc::freeaddrinfo(self.0) };
        }
    }
    let _addresses = Addresses(addresses);
    let mut candidates = Vec::new();
    let mut current = addresses;
    while !current.is_null() {
        if candidates.len() >= MAX_ADDRESSES {
            return Err(invalid("too many DNS addresses"));
        }
        let entry = unsafe { &*current };
        if entry.ai_family != libc::AF_INET
            || entry.ai_addr.is_null()
            || (entry.ai_addrlen as usize) < size_of::<libc::sockaddr_in>()
        {
            return Err(invalid("unexpected DNS address family"));
        }
        let address = unsafe { &*(entry.ai_addr.cast::<libc::sockaddr_in>()) };
        candidates.push(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)));
        current = entry.ai_next;
    }
    checked_addresses(
        candidates,
        &local_ipv4_addresses()?,
        endpoint.port,
        &endpoint.host,
        egress,
    )
}

pub fn local_ipv4_addresses() -> io::Result<BTreeSet<Ipv4Addr>> {
    let mut interfaces = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&raw mut interfaces) } != 0 {
        return Err(io::Error::last_os_error());
    }
    struct Interfaces(*mut libc::ifaddrs);
    impl Drop for Interfaces {
        fn drop(&mut self) {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
    let _interfaces = Interfaces(interfaces);
    let mut result = BTreeSet::new();
    let mut current = interfaces;
    while !current.is_null() {
        let interface = unsafe { &*current };
        if !interface.ifa_addr.is_null()
            && unsafe { (*interface.ifa_addr).sa_family as i32 } == libc::AF_INET
        {
            let address = unsafe { &*(interface.ifa_addr.cast::<libc::sockaddr_in>()) };
            result.insert(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)));
        }
        current = interface.ifa_next;
    }
    Ok(result)
}

fn never_allowed_ipv4(ip: Ipv4Addr) -> bool {
    const DENIED: &[(u32, u32)] = &[
        (0x00000000, 8),
        (0x7f000000, 8),
        (0xa9fe0000, 16),
        (0xc0000000, 24),
        (0xe0000000, 4),
        (0xf0000000, 4),
    ];
    let ip = u32::from(ip);
    DENIED
        .iter()
        .any(|(network, prefix)| ip & (u32::MAX << (32 - prefix)) == *network)
}

fn checked_addresses(
    candidates: Vec<Ipv4Addr>,
    local: &BTreeSet<Ipv4Addr>,
    port: u16,
    host: &str,
    egress: &EgressConfig,
) -> io::Result<Vec<SocketAddrV4>> {
    let permitted = |ip: Ipv4Addr| {
        !local.contains(&ip)
            && !never_allowed_ipv4(ip)
            && (public_ipv4(ip) || egress.private_allowed(host, ip))
    };
    if candidates.is_empty()
        || candidates.len() > MAX_ADDRESSES
        || candidates.iter().any(|ip| !permitted(*ip))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "DNS destination is not public IPv4",
        ));
    }
    let mut seen = BTreeSet::new();
    Ok(candidates
        .into_iter()
        .filter(|ip| seen.insert(*ip))
        .map(|ip| SocketAddrV4::new(ip, port))
        .collect())
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    const DENIED: &[(u32, u32)] = &[
        (0x00000000, 8),
        (0x0a000000, 8),
        (0x64400000, 10),
        (0x7f000000, 8),
        (0xa9fe0000, 16),
        (0xac100000, 12),
        (0xc0000000, 24),
        (0xc0000200, 24),
        (0xc01fc400, 24),
        (0xc034c100, 24),
        (0xc0586300, 24),
        (0xc0a80000, 16),
        (0xc0af3000, 24),
        (0xc6120000, 15),
        (0xc6336400, 24),
        (0xcb007100, 24),
        (0xe0000000, 4),
        (0xf0000000, 4),
    ];
    let ip = u32::from(ip);
    !DENIED
        .iter()
        .any(|(network, prefix)| ip & (u32::MAX << (32 - prefix)) == *network)
}

async fn copy_active<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    mut reader: R,
    mut writer: W,
    activity: watch::Sender<Instant>,
) -> io::Result<()> {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let length = reader.read(&mut buffer).await?;
        if length == 0 {
            return writer.shutdown().await;
        }
        activity.send_replace(Instant::now());
        let mut offset = 0;
        while offset < length {
            let written = writer.write(&buffer[offset..length]).await?;
            if written == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero));
            }
            offset += written;
            activity.send_replace(Instant::now());
        }
    }
}

#[derive(Clone, Copy)]
enum ClientLifetime {
    HalfClose,
    Web,
}
async fn relay<S>(client: S, remote: TcpStream, lifetime: ClientLifetime) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (client_read, client_write) = tokio::io::split(client);
    let (remote_read, remote_write) = remote.into_split();
    let (activity, changes) = watch::channel(Instant::now());
    timeout(TUNNEL_TIMEOUT, async {
        let copying = async {
            let upload = copy_active(client_read, remote_write, activity.clone());
            let download = copy_active(remote_read, client_write, activity);
            match lifetime {
                ClientLifetime::HalfClose => {
                    tokio::try_join!(upload, download)?;
                    Ok(())
                }
                ClientLifetime::Web => tokio::select! {
                    result = upload => result,
                    result = download => result,
                },
            }
        };
        tokio::select! { result = copying => result, result = idle(changes, IDLE_TIMEOUT) => result }
    }).await?
}

pub(crate) async fn idle(mut changes: watch::Receiver<Instant>, limit: Duration) -> io::Result<()> {
    loop {
        let expires = *changes.borrow_and_update() + limit;
        tokio::select! {
            _ = tokio::time::sleep_until(expires) => return Err(io::Error::new(io::ErrorKind::TimedOut, "egress tunnel idle")),
            changed = changes.changed() => { if changed.is_err() { return Ok(()); } }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDns(&'static str);

    impl TestDns {
        fn new(host: &'static str, answer: Option<Vec<Ipv4Addr>>) -> Self {
            TEST_DNS.lock().unwrap().insert(host.to_string(), answer);
            TEST_DNS_CHANGED.notify_all();
            Self(host)
        }
    }

    impl Drop for TestDns {
        fn drop(&mut self) {
            TEST_DNS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(self.0);
            TEST_DNS_CHANGED.notify_all();
        }
    }

    #[tokio::test]
    async fn stalled_lookups_hold_only_their_own_sandbox_slots() {
        let public: Ipv4Addr = "93.184.216.34".parse().unwrap();
        let stalled_dns = TestDns::new("stalled.slots.example", None);
        let _answer_dns = TestDns::new("answer.slots.example", Some(vec![public]));
        let stalled = EgressEndpoint::new("stalled.slots.example", 443).unwrap();
        let answer = EgressEndpoint::new("answer.slots.example", 443).unwrap();
        let busy = Egress::default();
        let mut stuck = Vec::new();
        for _ in 0..DNS_LOOKUPS {
            let (busy, stalled) = (busy.clone(), stalled.clone());
            stuck.push(tokio::spawn(async move { lookup(&stalled, &busy).await }));
        }
        timeout(Duration::from_secs(2), async {
            while busy.lookups.available_permits() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        let other = timeout(Duration::from_secs(1), lookup(&answer, &Egress::default()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other, vec![SocketAddrV4::new(public, 443)]);

        let queued = {
            let (busy, answer) = (busy.clone(), answer.clone());
            tokio::spawn(async move { lookup(&answer, &busy).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!queued.is_finished());

        drop(stalled_dns);
        for task in stuck {
            assert!(task.await.unwrap().is_err());
        }
        let queued = timeout(Duration::from_secs(1), queued)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(queued, vec![SocketAddrV4::new(public, 443)]);
    }

    async fn sockets() -> (UnixStream, UnixStream, TcpStream, TcpStream) {
        let (client, proxy) = UnixStream::pair().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        (client, proxy, remote, server)
    }

    fn dial_target(index: u8) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, index), 443)
    }

    type DialAttempt = Pin<Box<dyn Future<Output = io::Result<(u8, Duration)>> + Send>>;

    fn dial_script(
        script: &'static [(u8, Option<u64>, bool)],
    ) -> impl Fn(SocketAddrV4) -> DialAttempt {
        let started = Instant::now();
        move |address| {
            let index = address.ip().octets()[3];
            let (_, delay, connects) = *script
                .iter()
                .find(|(candidate, _, _)| *candidate == index)
                .unwrap();
            Box::pin(async move {
                let Some(delay) = delay else {
                    return std::future::pending().await;
                };
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if connects {
                    Ok((index, started.elapsed()))
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        format!("refused {index}"),
                    ))
                }
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dial_falls_back_when_the_first_address_never_answers() {
        let script = &[(1, None, false), (2, Some(10), true)];
        let (index, elapsed) = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap();
        assert_eq!(index, 2);
        assert_eq!(elapsed, CONNECT_STAGGER + Duration::from_millis(10));

        let script = &[(1, None, false), (2, None, false), (3, Some(0), true)];
        let (index, elapsed) = dial(
            vec![dial_target(1), dial_target(2), dial_target(3)],
            dial_script(script),
        )
        .await
        .unwrap();
        assert_eq!(index, 3);
        assert_eq!(elapsed, CONNECT_STAGGER * 2);
    }

    #[tokio::test(start_paused = true)]
    async fn dial_takes_the_first_address_to_connect_and_staggers_the_rest() {
        let script = &[(1, Some(200), true), (2, Some(0), true)];
        let (index, elapsed) = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap();
        assert_eq!(index, 1);
        assert_eq!(elapsed, Duration::from_millis(200));

        let script = &[(1, Some(400), true), (2, Some(300), true)];
        let (index, elapsed) = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap();
        assert_eq!(index, 1);
        assert_eq!(elapsed, Duration::from_millis(400));

        let script = &[(1, Some(400), true), (2, Some(100), true)];
        let (index, elapsed) = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap();
        assert_eq!(index, 2);
        assert_eq!(elapsed, CONNECT_STAGGER + Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn dial_moves_on_at_once_when_an_address_refuses() {
        let script = &[
            (1, Some(20), false),
            (2, Some(30), false),
            (3, Some(5), true),
        ];
        let (index, elapsed) = dial(
            vec![dial_target(1), dial_target(2), dial_target(3)],
            dial_script(script),
        )
        .await
        .unwrap();
        assert_eq!(index, 3);
        assert_eq!(elapsed, Duration::from_millis(55));

        let script = &[(1, Some(400), false), (2, None, false), (3, Some(0), true)];
        let (index, elapsed) = dial(
            vec![dial_target(1), dial_target(2), dial_target(3)],
            dial_script(script),
        )
        .await
        .unwrap();
        assert_eq!(index, 3);
        assert_eq!(elapsed, Duration::from_millis(400));
    }

    #[tokio::test(start_paused = true)]
    async fn dial_reports_the_last_failure_or_the_setup_timeout() {
        let script = &[(1, Some(0), false), (2, Some(0), false)];
        let error = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(error.to_string(), "refused 2");

        let script = &[(1, None, false), (2, Some(100), false)];
        let started = Instant::now();
        let error = dial(vec![dial_target(1), dial_target(2)], dial_script(script))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), SETUP_TIMEOUT);

        let error = dial(Vec::new(), dial_script(script)).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn dial_connects_real_sockets_past_a_refusing_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = match listener.local_addr().unwrap() {
            std::net::SocketAddr::V4(address) => address,
            std::net::SocketAddr::V6(_) => unreachable!(),
        };
        let closed = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            match probe.local_addr().unwrap() {
                std::net::SocketAddr::V4(address) => address,
                std::net::SocketAddr::V6(_) => unreachable!(),
            }
        };
        let stream = dial(vec![closed, live], TcpStream::connect::<SocketAddrV4>)
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), std::net::SocketAddr::V4(live));
    }

    #[tokio::test]
    async fn aborted_web_client_releases_tunnel_without_waiting_for_remote_fin() {
        let (mut client, proxy, remote, mut server) = sockets().await;
        let task = tokio::spawn(relay(proxy, remote, ClientLifetime::Web));
        client.write_all(b"request").await.unwrap();
        let mut request = [0; 7];
        server.read_exact(&mut request).await.unwrap();
        client.shutdown().await.unwrap();
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(server.read(&mut [0]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn allowlist_tunnels_preserve_half_close_responses() {
        let (mut client, proxy, remote, mut server) = sockets().await;
        let task = tokio::spawn(relay(proxy, remote, ClientLifetime::HalfClose));
        client.write_all(b"request").await.unwrap();
        client.shutdown().await.unwrap();
        let mut request = Vec::new();
        server.read_to_end(&mut request).await.unwrap();
        assert_eq!(request, b"request");
        server
            .write_all(b"response after half-close")
            .await
            .unwrap();
        server.shutdown().await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert_eq!(response, b"response after half-close");
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn web_remote_eof_drains_all_response_bytes() {
        let (mut client, proxy, remote, mut server) = sockets().await;
        let task = tokio::spawn(relay(proxy, remote, ClientLifetime::Web));
        let payload = vec![42; 256 * 1024];
        let expected = payload.clone();
        let writer = tokio::spawn(async move {
            server.write_all(&payload).await.unwrap();
            server.shutdown().await.unwrap();
        });
        let mut response = Vec::new();
        timeout(Duration::from_secs(2), client.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response, expected);
        writer.await.unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn busy_broker_queues_instead_of_dropping_new_connections() {
        use crate::secret_https::{Authority, Inspection};
        use crate::secrets::{LiveBindings, SecretSession};
        let endpoint = EgressEndpoint::new("test.example", 443).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut authority = Authority::new().unwrap();
        authority.route_test_endpoint(endpoint.clone(), listener.local_addr().unwrap());
        let servers = tokio::spawn(async move {
            let mut clients = Vec::new();
            loop {
                clients.push(listener.accept().await.unwrap().0);
            }
        });
        let store = crate::SecretStore::new();
        let secret = store
            .create(
                "broker-secret",
                crate::SecretValue::new("broker-secret-value").unwrap(),
                HttpConnectPolicy::new([endpoint.clone()]).unwrap(),
            )
            .unwrap();
        let inspection = Inspection::new(
            Arc::new(authority),
            SecretSession::new(
                store,
                LiveBindings::new([("BROKER_TOKEN".to_string(), secret.id)].into()),
            ),
        );
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("broker.sock");
        let mut broker = Broker::bind(
            &path,
            HttpConnectPolicy::new([endpoint]).unwrap(),
            Some(inspection),
            None,
            Arc::default(),
        )
        .await
        .unwrap();
        let mut admitted = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut client = UnixStream::connect(&path).await.unwrap();
            client
                .write_all(b"CONNECT test.example:443 HTTP/1.1\r\n\r\n")
                .await
                .unwrap();
            let mut response = [0; 39];
            timeout(Duration::from_secs(1), client.read_exact(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&response, b"HTTP/1.1 200 Connection Established\r\n\r\n");
            admitted.push(client);
        }
        let mut queued = UnixStream::connect(&path).await.unwrap();
        queued
            .write_all(b"CONNECT denied.example:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(50), queued.read(&mut [0]))
                .await
                .is_err()
        );
        drop(admitted.pop());
        let mut reply = String::new();
        timeout(Duration::from_secs(1), queued.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert!(reply.starts_with("HTTP/1.1 403"));
        broker.shutdown().await.unwrap();
        servers.abort();
    }

    #[test]
    fn policy_is_canonical_and_validated_on_load() {
        let endpoint = EgressEndpoint::new("Registry.NPMJS.org.", 443).unwrap();
        assert_eq!(endpoint.host, "registry.npmjs.org");
        let policy = HttpConnectPolicy::new([endpoint.clone(), endpoint]).unwrap();
        assert_eq!(policy.endpoints.len(), 1);
        assert!(policy.allows(&EgressEndpoint::new("registry.npmjs.org", 443).unwrap()));
        assert!(!policy.allows(&EgressEndpoint::new("evil.registry.npmjs.org", 443).unwrap()));
        assert!(!policy.allows(&EgressEndpoint::new("registry.npmjs.org", 80).unwrap()));
        for host in [
            "",
            "*",
            "*.example.org",
            "127.0.0.1",
            "2130706433",
            "0x08080808",
            "0177.1",
            "0x7f.0.0.1",
            "[::1]",
            "a..b",
            "-a.com",
            "a-.com",
            "a_b.com",
            "é.com",
            "a.com..",
            "a.com/path",
        ] {
            assert!(EgressEndpoint::new(host, 443).is_err(), "{host}");
        }
        assert!(EgressEndpoint::new("example.org", 0).is_err());
        assert!(
            serde_json::from_str::<HttpConnectPolicy>(
                r#"{"endpoints":[{"host":"127.0.0.1","port":443}]}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<HttpConnectPolicy>(r#"{"endpoints":[]}"#).is_err());
        let restored: HttpConnectPolicy =
            serde_json::from_str(r#"{"endpoints":[{"host":"Registry.NPMJS.org.","port":443}]}"#)
                .unwrap();
        assert_eq!(restored, policy);

        let wildcard = HttpConnectPolicy::with_domains(
            [EgressEndpoint::new("pypi.org", 443).unwrap()],
            ["GitHub.com.".to_string()],
        )
        .unwrap();
        assert!(wildcard.allows(&EgressEndpoint::new("api.github.com", 443).unwrap()));
        assert!(
            wildcard.allows(&EgressEndpoint::new("raw.githubusercontent.github.com", 80).unwrap())
        );
        assert!(!wildcard.allows(&EgressEndpoint::new("github.com", 443).unwrap()));
        assert!(!wildcard.allows(&EgressEndpoint::new("evilgithub.com", 443).unwrap()));
        assert!(!wildcard.allows(&EgressEndpoint::new("api.github.com", 8443).unwrap()));
        assert!(wildcard.allows(&EgressEndpoint::new("pypi.org", 443).unwrap()));
        let serialized = serde_json::to_string(&wildcard).unwrap();
        assert!(serialized.contains(r#""domains":["github.com"]"#));
        assert_eq!(
            serde_json::from_str::<HttpConnectPolicy>(&serialized).unwrap(),
            wildcard
        );
        assert!(HttpConnectPolicy::with_domains([], ["*.github.com".to_string()]).is_err());
    }

    #[test]
    fn connect_parser_rejects_ambiguous_and_body_requests() {
        for request in [
            "CONNECT Example.org:443 HTTP/1.1\r\nHost: example.org:443\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.0\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.0\r\nHost: example.org:443\r\n\r\n",
        ] {
            assert_eq!(
                parse_headers(request.as_bytes()).unwrap(),
                EgressEndpoint::new("example.org", 443).unwrap(),
                "{request}"
            );
        }
        for request in [
            "GET https://example.org HTTP/1.1\r\n\r\n",
            "CONNECT example.org:443 HTTP/2.0\r\n\r\n",
            "CONNECT example.org:443\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\nHost: other.org:443\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\nHost: example.org:443\r\nHost: example.org:443\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\n Fold: value\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\r\nBad : value\r\n\r\n",
            "CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n",
            "CONNECT example.org:443@other.org HTTP/1.1\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\nX: y\r\n\r\n",
        ] {
            assert!(parse_headers(request.as_bytes()).is_err(), "{request}");
        }
    }

    #[test]
    fn special_and_local_addresses_fail_before_any_dial() {
        for address in [
            "0.0.0.0",
            "10.255.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.0",
            "172.31.255.255",
            "192.0.0.9",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.88.99.1",
            "192.168.1.1",
            "192.175.48.1",
            "198.18.0.0",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!public_ipv4(address.parse().unwrap()), "{address}");
        }
        let public: Ipv4Addr = "93.184.216.34".parse().unwrap();
        assert!(public_ipv4(public));
        assert!(
            checked_addresses(
                vec![public, Ipv4Addr::LOCALHOST],
                &BTreeSet::new(),
                443,
                "example.com",
                &EgressConfig::default()
            )
            .is_err()
        );
        let direct = EgressConfig::default();
        let check = |candidates: Vec<Ipv4Addr>, local: BTreeSet<Ipv4Addr>| {
            checked_addresses(candidates, &local, 443, "example.com", &direct)
        };
        assert!(check(vec![public], BTreeSet::from([public])).is_err());
        assert_eq!(
            check(vec![public, public], BTreeSet::new()).unwrap(),
            vec![SocketAddrV4::new(public, 443)]
        );
        assert!(check(vec![public; 65], BTreeSet::new()).is_err());
        assert!(check(vec![], BTreeSet::new()).is_err());
    }

    #[test]
    fn checked_addresses_keep_resolver_order_without_duplicates() {
        let ips: Vec<Ipv4Addr> = [
            "93.184.216.34",
            "8.8.8.8",
            "93.184.216.34",
            "1.1.1.1",
            "8.8.8.8",
        ]
        .iter()
        .map(|ip| ip.parse().unwrap())
        .collect();
        let checked = checked_addresses(
            ips,
            &BTreeSet::new(),
            443,
            "example.com",
            &EgressConfig::default(),
        )
        .unwrap();
        assert_eq!(
            checked,
            ["93.184.216.34", "8.8.8.8", "1.1.1.1"]
                .iter()
                .map(|ip| SocketAddrV4::new(ip.parse().unwrap(), 443))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn broker_denies_unlisted_and_private_destinations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("egress.sock");
        let policy =
            HttpConnectPolicy::new([EgressEndpoint::new("localhost", 443).unwrap()]).unwrap();
        let mut broker = Broker::bind(&path, policy, None, None, Arc::default())
            .await
            .unwrap();
        for (request, expected) in [
            (
                "CONNECT denied.invalid:443 HTTP/1.1\r\n\r\n",
                "HTTP/1.1 403",
            ),
            ("CONNECT localhost:443 HTTP/1.1\r\n\r\n", "HTTP/1.1 403"),
            ("GET / HTTP/1.1\r\n\r\n", "HTTP/1.1 405"),
        ] {
            let mut client = UnixStream::connect(&path).await.unwrap();
            client.write_all(request.as_bytes()).await.unwrap();
            let mut reply = String::new();
            timeout(Duration::from_secs(6), client.read_to_string(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert!(reply.starts_with(expected), "{reply}");
        }
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn unanswered_lookups_fail_within_one_setup_timeout_and_log_as_failed() {
        let silent_dns = TestDns::new("silent.slots.example", None);
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink: AccessSink = {
            let records = records.clone();
            Arc::new(move |record| records.lock().unwrap().push(record))
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("egress.sock");
        let policy =
            HttpConnectPolicy::new([EgressEndpoint::new("silent.slots.example", 443).unwrap()])
                .unwrap();
        let mut broker = Broker::bind(&path, policy, None, Some(sink), Arc::default())
            .await
            .unwrap();
        let started = Instant::now();
        let mut clients = JoinSet::new();
        for _ in 0..=DNS_LOOKUPS {
            let path = path.clone();
            clients.spawn(async move {
                let mut client = UnixStream::connect(&path).await.unwrap();
                client
                    .write_all(b"CONNECT silent.slots.example:443 HTTP/1.1\r\n\r\n")
                    .await
                    .unwrap();
                let mut reply = String::new();
                client.read_to_string(&mut reply).await.unwrap();
                (reply, started.elapsed())
            });
        }
        while let Some(result) = clients.join_next().await {
            let (reply, elapsed) = result.unwrap();
            assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
            assert!(
                elapsed >= SETUP_TIMEOUT && elapsed < SETUP_TIMEOUT + Duration::from_secs(2),
                "{elapsed:?}"
            );
        }
        broker.shutdown().await.unwrap();
        drop(silent_dns);
        let records = records.lock().unwrap();
        assert_eq!(records.len(), DNS_LOOKUPS + 1);
        assert!(
            records
                .iter()
                .all(|record| record.decision == AccessDecision::Failed
                    && record.host == "silent.slots.example")
        );
    }

    #[tokio::test]
    async fn broker_records_denied_and_tunnelled_connections_with_byte_counts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 5];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"hello");
            socket.write_all(b"world!!").await.unwrap();
        });
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink: AccessSink = {
            let records = records.clone();
            Arc::new(move |record| records.lock().unwrap().push(record))
        };
        let endpoint = EgressEndpoint::new("tunnel.example", address.port()).unwrap();
        let other = EgressEndpoint::new("other.example", 443).unwrap();
        let mut authority = crate::secret_https::Authority::new().unwrap();
        authority.route_test_endpoint(endpoint.clone(), address);
        let store = crate::SecretStore::new();
        let secret = store
            .create(
                "other-secret",
                crate::SecretValue::new("other-secret-value").unwrap(),
                HttpConnectPolicy::new([other.clone()]).unwrap(),
            )
            .unwrap();
        let inspection = crate::secret_https::Inspection::new(
            Arc::new(authority),
            crate::secrets::SecretSession::new(
                store,
                crate::secrets::LiveBindings::new([("OTHER".to_string(), secret.id)].into()),
            ),
        );
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("egress.sock");
        let policy = HttpConnectPolicy::new([endpoint, other]).unwrap();
        let mut broker = Broker::bind(&path, policy, Some(inspection), Some(sink), Arc::default())
            .await
            .unwrap();

        let mut denied = UnixStream::connect(&path).await.unwrap();
        denied
            .write_all(b"CONNECT denied.invalid:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        denied.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 403"));

        let mut client = UnixStream::connect(&path).await.unwrap();
        client
            .write_all(
                format!(
                    "CONNECT tunnel.example:{} HTTP/1.1\r\n\r\nhello",
                    address.port()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut established = [0u8; 39];
        client.read_exact(&mut established).await.unwrap();
        assert!(established.starts_with(b"HTTP/1.1 200"));
        let mut body = Vec::new();
        client.read_to_end(&mut body).await.unwrap();
        assert_eq!(body, b"world!!");
        drop(client);
        upstream.await.unwrap();
        timeout(Duration::from_secs(5), async {
            while records.lock().unwrap().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        broker.shutdown().await.unwrap();

        let records = records.lock().unwrap();
        assert_eq!(records[0].host, "denied.invalid");
        assert_eq!(records[0].decision, AccessDecision::Denied);
        assert_eq!((records[0].bytes_in, records[0].bytes_out), (0, 0));
        assert_eq!(records[1].host, "tunnel.example");
        assert_eq!(records[1].decision, AccessDecision::Allowed);
        assert_eq!(records[1].bytes_out, 5);
        assert_eq!(records[1].bytes_in, 7);
        assert!(records[1].completed >= records[1].started);
    }

    #[test]
    fn egress_config_parses_allowlists_and_proxy_urls() {
        let config = EgressConfig::parse(
            "gitlab.corp.example, 10.20.0.0/16,192.168.7.9",
            Some("http://user:p%40ss@proxy.corp.example:8080"),
            ".corp.example, intranet.local",
        )
        .unwrap();
        assert_eq!(
            config.private_allow,
            [
                PrivateAllow::Host("gitlab.corp.example".into()),
                PrivateAllow::Cidr("10.20.0.0".parse().unwrap(), 16),
                PrivateAllow::Cidr("192.168.7.9".parse().unwrap(), 32),
            ]
        );
        let proxy = config.upstream_proxy.as_ref().unwrap();
        assert_eq!(
            (proxy.host.as_str(), proxy.port),
            ("proxy.corp.example", 8080)
        );
        assert_eq!(
            proxy.authorization.as_deref(),
            Some("Basic dXNlcjpwJTQwc3M=")
        );
        assert_eq!(config.no_proxy, ["corp.example", "intranet.local"]);
        assert!(EgressConfig::parse("10.0.0.0/33", None, "").is_err());
        assert!(EgressConfig::parse("", Some("https://proxy"), "").is_err());
        assert_eq!(UpstreamProxy::parse("http://proxy").unwrap().port, 3128);

        assert!(config.proxy_for("pypi.org").is_some());
        assert!(config.proxy_for("jira.corp.example").is_none());
        assert!(config.proxy_for("GITLAB.corp.example").is_none());
        assert!(config.proxy_for("intranet.local").is_none());
        assert!(config.proxy_for("notintranet.local").is_some());
        assert!(EgressConfig::default().proxy_for("pypi.org").is_none());
    }

    #[test]
    fn private_allowlist_opens_intranet_ranges_but_never_the_host_itself() {
        let config = EgressConfig::parse("gitlab.corp.example,10.20.0.0/16", None, "").unwrap();
        let check = |host: &str, ip: &str| {
            checked_addresses(
                vec![ip.parse().unwrap()],
                &BTreeSet::from(["10.20.0.1".parse().unwrap()]),
                443,
                host,
                &config,
            )
            .is_ok()
        };
        assert!(check("gitlab.corp.example", "192.168.5.5"));
        assert!(check("anything.example", "10.20.9.9"));
        assert!(!check("anything.example", "10.21.0.1"));
        assert!(!check("anything.example", "192.168.5.5"));
        assert!(!check("gitlab.corp.example", "127.0.0.1"));
        assert!(!check("gitlab.corp.example", "169.254.169.254"));
        assert!(!check("anything.example", "10.20.0.1"));
        assert!(check("anything.example", "93.184.216.34"));
        assert!(!check("anything.example", "0.0.0.0"));
    }

    #[tokio::test]
    async fn upstream_proxy_receives_connect_with_credentials_and_relays() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = target.accept().await.unwrap();
                let mut hello = [0u8; 5];
                socket.read_exact(&mut hello).await.unwrap();
                assert_eq!(&hello, b"hello");
                socket.write_all(b"world").await.unwrap();
            }
        });
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let proxy_task = {
            let seen = seen.clone();
            tokio::spawn(async move {
                loop {
                    let (mut client, _) = proxy.accept().await.unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        client.read_exact(&mut byte).await.unwrap();
                        head.push(byte[0]);
                    }
                    seen.lock().unwrap().push(String::from_utf8(head).unwrap());
                    let remote = TcpStream::connect(target_address).await.unwrap();
                    client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .unwrap();
                    tokio::spawn(async move {
                        let (mut client_read, mut client_write) = client.into_split();
                        let (mut remote_read, mut remote_write) = remote.into_split();
                        let _ = tokio::join!(
                            tokio::io::copy(&mut client_read, &mut remote_write),
                            tokio::io::copy(&mut remote_read, &mut client_write)
                        );
                    });
                }
            })
        };
        let config = EgressConfig::parse(
            "",
            Some(&format!(
                "http://agent:secret@127.0.0.1:{}",
                proxy_address.port()
            )),
            "direct.example",
        )
        .unwrap();
        let egress = Egress::new(Arc::new(config.clone()));
        let public: Ipv4Addr = "93.184.216.34".parse().unwrap();
        let _intranet_dns = TestDns::new("intranet.example", Some(vec![public]));
        let _rebound_dns = TestDns::new("rebound.example", Some(vec![Ipv4Addr::new(10, 9, 8, 7)]));
        let rebound = connect(
            &EgressEndpoint::new("rebound.example", 443).unwrap(),
            &egress,
        )
        .await
        .unwrap_err();
        assert_eq!(rebound.kind(), io::ErrorKind::PermissionDenied);
        let unresolvable = connect(
            &EgressEndpoint::new("does-not-resolve.invalid", 443).unwrap(),
            &egress,
        )
        .await
        .unwrap_err();
        assert_ne!(unresolvable.kind(), io::ErrorKind::PermissionDenied);
        for internal in ["localhost", "git", "db.internal", "printer.local"] {
            let error = connect(&EgressEndpoint::new(internal, 443).unwrap(), &egress)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{internal}");
        }
        let endpoint = EgressEndpoint::new("intranet.example", 8443).unwrap();
        let mut stream = connect(&endpoint, &egress).await.unwrap();
        stream.write_all(b"hello").await.unwrap();
        let mut reply = [0u8; 5];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"world");
        drop(stream);
        let mut by_name = config.clone();
        by_name.upstream_proxy = by_name
            .upstream_proxy
            .map(|proxy| proxy.connect_by_name(true));
        let mut named = connect(&endpoint, &Egress::new(Arc::new(by_name)))
            .await
            .unwrap();
        named.write_all(b"hello").await.unwrap();
        named.read_exact(&mut reply).await.unwrap();
        drop(named);
        upstream.await.unwrap();
        proxy_task.abort();
        let heads = seen.lock().unwrap().clone();
        assert!(
            heads[0].starts_with("CONNECT 93.184.216.34:8443 HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(heads[0].contains("Host: 93.184.216.34:8443\r\n"));
        assert!(heads[0].contains("Proxy-Authorization: Basic YWdlbnQ6c2VjcmV0\r\n"));
        assert!(
            heads[1].starts_with("CONNECT intranet.example:8443 HTTP/1.1\r\n"),
            "{}",
            heads[1]
        );

        let refused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused_address = refused.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut client, _) = refused.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = client.read(&mut buffer).await;
            let _ = client
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await;
        });
        let refusing = EgressConfig::parse(
            "",
            Some(&format!("http://127.0.0.1:{}", refused_address.port())),
            "",
        )
        .unwrap();
        let error = connect(&endpoint, &Egress::new(Arc::new(refusing)))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn parser_preserves_tunnel_prefix_and_broker_joins_pending_clients() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client
            .write_all(b"CONNECT example.org:443 HTTP/1.1\r\n\r\nprefix")
            .await
            .unwrap();
        let (_, pending) = read_request(&mut server).await.unwrap();
        assert_eq!(pending, b"prefix");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("egress.sock");
        let policy =
            HttpConnectPolicy::new([EgressEndpoint::new("example.org", 443).unwrap()]).unwrap();
        let mut broker = Broker::bind(&path, policy, None, None, Arc::default())
            .await
            .unwrap();
        let mut client = UnixStream::connect(&path).await.unwrap();
        client.write_all(b"CONNECT ").await.unwrap();
        timeout(Duration::from_secs(1), broker.shutdown())
            .await
            .unwrap()
            .unwrap();
        broker.shutdown().await.unwrap();
        let mut byte = [0];
        assert!(matches!(client.read(&mut byte).await, Ok(0) | Err(_)));
    }
}
