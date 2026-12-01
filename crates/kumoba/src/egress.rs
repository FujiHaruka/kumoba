use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::CString,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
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
            || host.parse::<IpAddr>().is_ok()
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
            || numeric_host(host)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Name(EgressEndpoint),
    Address(SocketAddr),
}

impl Target {
    pub(crate) fn host(&self) -> String {
        match self {
            Self::Name(endpoint) => endpoint.host.clone(),
            Self::Address(address) => address.ip().to_string(),
        }
    }
    pub(crate) fn port(&self) -> u16 {
        match self {
            Self::Name(endpoint) => endpoint.port,
            Self::Address(address) => address.port(),
        }
    }
}

pub(crate) fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct IpNetwork {
    address: IpAddr,
    prefix: u8,
}

fn ip_bits(ip: IpAddr) -> (u128, u32) {
    match ip {
        IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
        IpAddr::V6(v6) => (u128::from(v6), 128),
    }
}

fn high_bits(bits: u128, width: u32, prefix: u8) -> u128 {
    let shift = width - u32::from(prefix);
    if shift >= 128 { 0 } else { bits >> shift }
}

impl IpNetwork {
    fn masked(address: IpAddr, prefix: u8) -> Result<(Self, IpAddr)> {
        let (address, prefix) = match address {
            IpAddr::V6(v6) if prefix >= 96 && v6.to_ipv4_mapped().is_some() => {
                (canonical_ip(address), prefix - 96)
            }
            _ => (address, prefix),
        };
        let (bits, width) = ip_bits(address);
        if u32::from(prefix) > width {
            return Err(Error::InvalidInput(format!(
                "an IPv{} prefix length is at most {width}",
                if width == 32 { 4 } else { 6 }
            )));
        }
        let shift = width - u32::from(prefix);
        let network = if shift >= 128 {
            0
        } else {
            (bits >> shift) << shift
        };
        let network = match address {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::from(
                u32::try_from(network).map_err(|_| Error::InvalidInput("invalid IPv4".into()))?,
            )),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::from(network)),
        };
        Ok((
            Self {
                address: network,
                prefix,
            },
            address,
        ))
    }

    pub(crate) fn new(address: IpAddr, prefix: u8) -> Result<Self> {
        let (network, address) = Self::masked(address, prefix)?;
        if network.address != address {
            return Err(Error::InvalidInput(format!(
                "{address}/{} has bits set past its prefix length",
                network.prefix
            )));
        }
        Ok(network)
    }

    pub(crate) fn contains(&self, ip: IpAddr) -> bool {
        let (network, width) = ip_bits(self.address);
        let (ip, ip_width) = ip_bits(canonical_ip(ip));
        width == ip_width
            && u32::from(self.prefix) <= width
            && high_bits(network, width, self.prefix) == high_bits(ip, width, self.prefix)
    }
}

impl std::fmt::Display for IpNetwork {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}", self.address, self.prefix)
    }
}

impl std::str::FromStr for IpNetwork {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let address: IpAddr = address.parse().map_err(|_| {
            Error::InvalidInput(format!("{address:?} is not an IPv4 or IPv6 address"))
        })?;
        let prefix = match prefix {
            None => match address {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            },
            Some(prefix)
                if !prefix.is_empty()
                    && prefix.len() <= 3
                    && prefix.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                prefix
                    .parse()
                    .map_err(|_| Error::InvalidInput("invalid prefix length".into()))?
            }
            Some(_) => return Err(Error::InvalidInput("invalid prefix length".into())),
        };
        Self::new(address, prefix)
    }
}

impl Serialize for IpNetwork {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for IpNetwork {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "AddressRuleData")]
pub(crate) struct AddressRule {
    network: IpNetwork,
    port: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddressRuleData {
    network: IpNetwork,
    port: u16,
}

impl TryFrom<AddressRuleData> for AddressRule {
    type Error = Error;
    fn try_from(value: AddressRuleData) -> Result<Self> {
        if value.port == 0 {
            return Err(Error::InvalidInput("egress requires a nonzero port".into()));
        }
        Ok(Self {
            network: value.network,
            port: value.port,
        })
    }
}

enum Entry {
    Name(String),
    Domain(String),
    Network(IpNetwork),
}

fn entry_port(text: &str) -> Result<u16> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse::<u16>().ok())
        .flatten()
        .filter(|port| *port != 0)
        .ok_or_else(|| Error::InvalidInput("a port is a number from 1 to 65535".into()))
}

fn parse_entry(entry: &str) -> Result<(Entry, Option<u16>)> {
    if let Some(rest) = entry.strip_prefix('[') {
        let (inside, after) = rest
            .split_once(']')
            .ok_or_else(|| Error::InvalidInput("a [ has no matching ]".into()))?;
        let port = match after {
            "" => None,
            after => Some(entry_port(after.strip_prefix(':').ok_or_else(|| {
                Error::InvalidInput("write a port after ] as :port".into())
            })?)?),
        };
        if !inside.contains(':') {
            return Err(Error::InvalidInput(
                "brackets hold IPv6 addresses only".into(),
            ));
        }
        return Ok((Entry::Network(inside.parse()?), port));
    }
    if entry.matches(':').count() > 1 {
        return Err(Error::InvalidInput(IPV6_BRACKETS.into()));
    }
    let (host, port) = match entry.split_once(':') {
        Some((host, port)) => (host, Some(entry_port(port)?)),
        None => (entry, None),
    };
    if host.contains('/') || host.parse::<IpAddr>().is_ok() {
        return Ok((Entry::Network(host.parse()?), port));
    }
    let name = |host: &str| {
        EgressEndpoint::new(host, 443)
            .map(|endpoint| endpoint.host)
            .map_err(|_| Error::InvalidInput("not a host name, address or range".into()))
    };
    Ok(match host.strip_prefix("*.") {
        Some(domain) => (Entry::Domain(name(domain)?), port),
        None => (Entry::Name(name(host)?), port),
    })
}

const IPV6_BRACKETS: &str = "write an IPv6 address or range in brackets, like [2600:1f18:abcd::10]:5432 or [2600:1f18:abcd::/56]";

fn numeric_host(host: &str) -> bool {
    let Ok(name) = CString::new(host) else {
        return true;
    };
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_flags = libc::AI_NUMERICHOST;
    hints.ai_family = libc::AF_UNSPEC;
    let mut addresses = std::ptr::null_mut();
    let code = unsafe {
        libc::getaddrinfo(
            name.as_ptr(),
            std::ptr::null(),
            &raw const hints,
            &raw mut addresses,
        )
    };
    if code == 0 {
        unsafe { libc::freeaddrinfo(addresses) };
    }
    code == 0
}

fn numeric_ipv4_name(host: &str) -> bool {
    let mut labels = host.split('.');
    labels.clone().count() <= 4
        && labels.all(|label| {
            if let Some(hex) = label
                .strip_prefix("0x")
                .or_else(|| label.strip_prefix("0X"))
            {
                hex.bytes().all(|byte| byte.is_ascii_hexdigit())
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    domain_endpoints: Vec<EgressEndpoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    addresses: Vec<AddressRule>,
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
    domain_endpoints: Vec<EgressEndpoint>,
    #[serde(default)]
    addresses: Vec<AddressRule>,
    #[serde(default)]
    public_web: bool,
}

impl TryFrom<PolicyData> for HttpConnectPolicy {
    type Error = Error;
    fn try_from(value: PolicyData) -> Result<Self> {
        if value.public_web {
            if !value.endpoints.is_empty()
                || !value.domains.is_empty()
                || !value.domain_endpoints.is_empty()
                || !value.addresses.is_empty()
            {
                return Err(Error::InvalidInput(
                    "public-web policy cannot contain endpoint grants".into(),
                ));
            }
            Ok(Self::public_web())
        } else {
            Self::build(
                value.endpoints,
                value.domains,
                value.domain_endpoints,
                value.addresses,
            )
        }
    }
}

fn capped<T: Ord>(items: impl IntoIterator<Item = T>, what: &str) -> Result<Vec<T>> {
    let mut unique = BTreeSet::new();
    for (index, item) in items.into_iter().enumerate() {
        if index >= MAX_ENDPOINTS {
            return Err(Error::InvalidInput(format!(
                "egress allows at most 128 {what} entries"
            )));
        }
        unique.insert(item);
    }
    Ok(unique.into_iter().collect())
}

fn domain_matches(domain: &str, host: &str) -> bool {
    host.len() > domain.len() + 1
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

impl HttpConnectPolicy {
    pub fn new(endpoints: impl IntoIterator<Item = EgressEndpoint>) -> Result<Self> {
        Self::with_domains(endpoints, Vec::new())
    }

    pub fn with_domains(
        endpoints: impl IntoIterator<Item = EgressEndpoint>,
        domains: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        Self::build(endpoints, domains, Vec::new(), Vec::new())
    }

    pub fn allowlist<S: AsRef<str>>(entries: impl IntoIterator<Item = S>) -> Result<Self> {
        let mut endpoints = Vec::new();
        let mut domains = Vec::new();
        let mut domain_endpoints = Vec::new();
        let mut addresses = Vec::new();
        for entry in entries {
            let entry = entry.as_ref();
            let (rule, port) = parse_entry(entry).map_err(|error| {
                let shown: String = entry.chars().take(100).collect();
                Error::InvalidInput(format!("allowlist entry {shown:?}: {}", reason(error)))
            })?;
            let ports = port.map_or(vec![80, 443], |port| vec![port]);
            match rule {
                Entry::Domain(domain) if port.is_none() => domains.push(domain),
                Entry::Domain(domain) => {
                    domain_endpoints.extend(ports.into_iter().map(|port| EgressEndpoint {
                        host: domain.clone(),
                        port,
                    }));
                }
                Entry::Name(host) => {
                    endpoints.extend(ports.into_iter().map(|port| EgressEndpoint {
                        host: host.clone(),
                        port,
                    }));
                }
                Entry::Network(network) => {
                    addresses.extend(ports.into_iter().map(|port| AddressRule { network, port }));
                }
            }
        }
        Self::build(endpoints, domains, domain_endpoints, addresses)
    }

    fn build(
        endpoints: impl IntoIterator<Item = EgressEndpoint>,
        domains: impl IntoIterator<Item = String>,
        domain_endpoints: impl IntoIterator<Item = EgressEndpoint>,
        addresses: impl IntoIterator<Item = AddressRule>,
    ) -> Result<Self> {
        let endpoints = capped(endpoints, "endpoint")?;
        let domains = capped(domains, "domain")?
            .into_iter()
            .map(|domain| EgressEndpoint::new(domain, 443).map(|endpoint| endpoint.host))
            .collect::<Result<BTreeSet<_>>>()?
            .into_iter()
            .collect::<Vec<_>>();
        let domain_endpoints = capped(domain_endpoints, "domain")?;
        let addresses = capped(addresses, "address")?;
        if endpoints.is_empty()
            && domains.is_empty()
            && domain_endpoints.is_empty()
            && addresses.is_empty()
        {
            return Err(Error::InvalidInput(
                "egress endpoint policy is empty".into(),
            ));
        }
        Ok(Self {
            endpoints,
            domains,
            domain_endpoints,
            addresses,
            public_web: false,
        })
    }

    pub fn public_web() -> Self {
        Self {
            endpoints: Vec::new(),
            domains: Vec::new(),
            domain_endpoints: Vec::new(),
            addresses: Vec::new(),
            public_web: true,
        }
    }
    pub(crate) fn is_public_web(&self) -> bool {
        self.public_web
    }
    pub(crate) fn endpoints(&self) -> &[EgressEndpoint] {
        &self.endpoints
    }

    pub fn allows_any_of(&self, scope: &HttpConnectPolicy) -> bool {
        scope
            .endpoints()
            .iter()
            .any(|endpoint| self.allows(endpoint))
    }

    pub(crate) fn allows(&self, endpoint: &EgressEndpoint) -> bool {
        if self.public_web {
            return matches!(endpoint.port, 80 | 443);
        }
        self.endpoints.binary_search(endpoint).is_ok()
            || (matches!(endpoint.port, 80 | 443)
                && self
                    .domains
                    .iter()
                    .any(|domain| domain_matches(domain, &endpoint.host)))
            || self.domain_endpoints.iter().any(|domain| {
                domain.port == endpoint.port && domain_matches(&domain.host, &endpoint.host)
            })
    }

    pub(crate) fn allows_address(&self, address: SocketAddr) -> bool {
        !self.public_web
            && self
                .addresses
                .iter()
                .any(|rule| rule.port == address.port() && rule.network.contains(address.ip()))
    }

    pub(crate) fn allows_target(&self, target: &Target) -> bool {
        match target {
            Target::Name(endpoint) => {
                self.allows(endpoint) && !(self.public_web && endpoint.port != 443)
            }
            Target::Address(address) => self.allows_address(*address),
        }
    }
}

fn reason(error: Error) -> String {
    match error {
        Error::InvalidInput(reason) => reason,
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivatePorts {
    Web,
    One(u16),
    Any,
}

impl PrivatePorts {
    fn allows(self, port: u16) -> bool {
        match self {
            Self::Web => matches!(port, 80 | 443),
            Self::One(allowed) => allowed == port,
            Self::Any => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateAllow {
    Host {
        pattern: String,
        ports: PrivatePorts,
    },
    Cidr {
        network: IpAddr,
        prefix: u8,
        ports: PrivatePorts,
    },
}

fn private_ports(text: &str) -> Result<PrivatePorts> {
    if text == "*" {
        Ok(PrivatePorts::Any)
    } else {
        entry_port(text).map(PrivatePorts::One)
    }
}

fn parse_private_allow(item: &str) -> Result<PrivateAllow> {
    let invalid =
        || Error::InvalidInput(format!("invalid KUMOBAD_ALLOW_PRIVATE_HOSTS entry {item}"));
    let (target, ports) = if let Some(rest) = item.strip_prefix('[') {
        let (inside, after) = rest.split_once(']').ok_or_else(invalid)?;
        if !inside.contains(':') {
            return Err(invalid());
        }
        let ports = match after {
            "" => PrivatePorts::Web,
            after => private_ports(after.strip_prefix(':').ok_or_else(invalid)?)
                .map_err(|_| invalid())?,
        };
        (inside, ports)
    } else if item.matches(':').count() > 1 {
        return Err(Error::InvalidInput(format!(
            "invalid KUMOBAD_ALLOW_PRIVATE_HOSTS entry {item}: {IPV6_BRACKETS}"
        )));
    } else {
        match item.split_once(':') {
            Some((target, port)) => (target, private_ports(port).map_err(|_| invalid())?),
            None => (item, PrivatePorts::Web),
        }
    };
    if target.contains('/') || target.parse::<IpAddr>().is_ok() {
        let (address, prefix) = match target.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (target, None),
        };
        let address: IpAddr = address.parse().map_err(|_| invalid())?;
        let prefix = match prefix {
            None => match address {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            },
            Some(prefix)
                if !prefix.is_empty()
                    && prefix.len() <= 3
                    && prefix.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                prefix.parse().map_err(|_| invalid())?
            }
            Some(_) => return Err(invalid()),
        };
        let (network, _) = IpNetwork::masked(address, prefix).map_err(|_| invalid())?;
        return Ok(PrivateAllow::Cidr {
            network: network.address,
            prefix: network.prefix,
            ports,
        });
    }
    EgressEndpoint::new(target, 443).map_err(|_| invalid())?;
    Ok(PrivateAllow::Host {
        pattern: target.to_ascii_lowercase(),
        ports,
    })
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

impl EgressConfig {
    pub fn parse(
        private_allow: &str,
        upstream_proxy: Option<&str>,
        no_proxy: &str,
    ) -> Result<Self> {
        Ok(Self {
            private_allow: private_allow
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(parse_private_allow)
                .collect::<Result<_>>()?,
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
                PrivateAllow::Host { pattern, .. } => host_matches(pattern, host),
                PrivateAllow::Cidr { .. } => false,
            });
        (!bypass).then_some(proxy)
    }

    fn proxy_for_address(&self, ip: IpAddr) -> Option<&UpstreamProxy> {
        let proxy = self.upstream_proxy.as_ref()?;
        let bypass = self.no_proxy.iter().any(|item| {
            item.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|listed| canonical_ip(listed) == ip)
        });
        (!bypass).then_some(proxy)
    }

    pub(crate) fn private_allowed(&self, host: Option<&str>, ip: IpAddr, port: u16) -> bool {
        self.private_allow.iter().any(|allow| match allow {
            PrivateAllow::Host { pattern, ports } => {
                ports.allows(port) && host.is_some_and(|host| host_matches(pattern, host))
            }
            PrivateAllow::Cidr {
                network,
                prefix,
                ports,
            } => {
                ports.allows(port)
                    && IpNetwork {
                        address: *network,
                        prefix: *prefix,
                    }
                    .contains(ip)
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDecision {
    Allowed,
    Denied,
    Failed,
    Revoked,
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

const PENDING: u8 = 0;
const ESTABLISHED: u8 = 1;
const REVOKED: u8 = 2;
const RECORDED: u8 = 3;

pub(crate) struct AccessScope {
    sink: Option<AccessSink>,
    counters: Arc<Counters>,
    started: SystemTime,
    revoked: Arc<std::sync::atomic::AtomicBool>,
    stage: Arc<std::sync::atomic::AtomicU8>,
}

impl AccessScope {
    pub(crate) fn new(sink: Option<AccessSink>) -> Self {
        Self {
            sink,
            counters: Arc::new(Counters::default()),
            started: SystemTime::now(),
            revoked: Arc::default(),
            stage: Arc::default(),
        }
    }
    pub(crate) fn established(&self) {
        let _ =
            self.stage
                .compare_exchange(PENDING, ESTABLISHED, Ordering::SeqCst, Ordering::SeqCst);
    }
    pub(crate) fn counters(&self) -> Arc<Counters> {
        self.counters.clone()
    }
    fn revocation(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.revoked.clone()
    }
    pub(crate) fn record(&self, host: &str, port: u16, decision: AccessDecision) {
        let Some(sink) = &self.sink else { return };
        let decision = match decision {
            AccessDecision::Allowed
                if self.stage.swap(RECORDED, Ordering::SeqCst) == REVOKED
                    || self.revoked.load(Ordering::SeqCst) =>
            {
                AccessDecision::Revoked
            }
            decision => decision,
        };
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

type Policies = watch::Receiver<Option<Arc<HttpConnectPolicy>>>;

type Keep = Box<dyn Fn(Option<&HttpConnectPolicy>) -> bool + Send + Sync>;

struct Open {
    keep: Keep,
    doom: watch::Sender<Option<u64>>,
    stage: Arc<std::sync::atomic::AtomicU8>,
}

#[derive(Default)]
struct Registry {
    open: std::collections::BTreeMap<u64, Open>,
    switches: u64,
}

#[derive(Default)]
struct Tunnels {
    registry: std::sync::Mutex<Registry>,
    next: AtomicU64,
    closed: tokio::sync::Notify,
}

impl Tunnels {
    fn open(self: &Arc<Self>, keep: Keep, scope: &AccessScope) -> Tunnel {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (doom, doomed) = watch::channel(None);
        let stage = scope.stage.clone();
        self.registry().open.insert(id, Open { keep, doom, stage });
        Tunnel {
            tunnels: self.clone(),
            id,
            doomed,
        }
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn doomed_by(&self, switch: u64) -> bool {
        self.registry()
            .open
            .values()
            .any(|open| open.doom.borrow().is_some_and(|doomed| doomed <= switch))
    }
}

struct Tunnel {
    tunnels: Arc<Tunnels>,
    id: u64,
    doomed: watch::Receiver<Option<u64>>,
}

impl Tunnel {
    async fn revoked(&mut self, revocation: Arc<std::sync::atomic::AtomicBool>) {
        let _ = self.doomed.wait_for(Option::is_some).await;
        revocation.store(true, Ordering::SeqCst);
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.tunnels.registry().open.remove(&self.id);
        self.tunnels.closed.notify_waiters();
    }
}

#[derive(Clone)]
pub(crate) struct PolicySwitch {
    policies: Arc<watch::Sender<Option<Arc<HttpConnectPolicy>>>>,
    tunnels: Arc<Tunnels>,
}

impl PolicySwitch {
    pub(crate) fn set(&self, policy: Option<HttpConnectPolicy>) -> usize {
        let policy = policy.map(Arc::new);
        let mut registry = self.tunnels.registry();
        registry.switches += 1;
        let switch = registry.switches;
        let mut revoked = 0;
        for open in registry.open.values() {
            if open.doom.borrow().is_none() && !(open.keep)(policy.as_deref()) {
                open.doom.send_replace(Some(switch));
                if open
                    .stage
                    .compare_exchange(ESTABLISHED, REVOKED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    revoked += 1;
                }
            }
        }
        self.policies.send_replace(policy);
        revoked
    }

    pub(crate) fn settled(&self) -> impl Future<Output = ()> + Send + 'static {
        let tunnels = self.tunnels.clone();
        let switch = tunnels.registry().switches;
        async move {
            loop {
                let closed = tunnels.closed.notified();
                tokio::pin!(closed);
                closed.as_mut().enable();
                if !tunnels.doomed_by(switch) {
                    return;
                }
                closed.await;
            }
        }
    }
}

#[cfg(test)]
impl PolicySwitch {
    pub(crate) fn detached() -> Self {
        Self {
            policies: Arc::new(watch::channel(None).0),
            tunnels: Arc::default(),
        }
    }
}

pub(crate) struct Broker {
    task: Option<JoinHandle<io::Result<()>>>,
    stop: Option<oneshot::Sender<()>>,
    policy: PolicySwitch,
}

impl Broker {
    pub(crate) async fn bind(
        path: &Path,
        policy: impl Into<Option<HttpConnectPolicy>>,
        inspection: Option<crate::secret_https::Inspection>,
        sink: Option<AccessSink>,
        egress: Arc<EgressConfig>,
    ) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        let (stop, stopped) = oneshot::channel();
        let (policy, policies) = watch::channel(policy.into().map(Arc::new));
        let tunnels = Arc::new(Tunnels::default());
        let task = tokio::spawn(serve(
            listener,
            policies,
            tunnels.clone(),
            inspection,
            sink,
            Egress::new(egress),
            stopped,
        ));
        Ok(Self {
            task: Some(task),
            stop: Some(stop),
            policy: PolicySwitch {
                policies: Arc::new(policy),
                tunnels,
            },
        })
    }

    pub(crate) fn policy(&self) -> PolicySwitch {
        self.policy.clone()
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
    mut policies: Policies,
    tunnels: Arc<Tunnels>,
    inspection: Option<crate::secret_https::Inspection>,
    sink: Option<AccessSink>,
    egress: Egress,
    mut stopped: oneshot::Receiver<()>,
) -> io::Result<()> {
    let mut relays = JoinSet::new();
    let mut watching = true;
    let result = loop {
        let limit = if policies
            .borrow()
            .as_ref()
            .is_some_and(|policy| policy.is_public_web())
        {
            MAX_WEB_CONNECTIONS
        } else {
            MAX_CONNECTIONS
        };
        tokio::select! {
            biased;
            _ = &mut stopped => break Ok(()),
            changed = policies.changed(), if watching => watching = changed.is_ok(),
            completed = relays.join_next(), if !relays.is_empty() => {
                if let Some(Err(error)) = completed {
                    break Err(io::Error::other(error));
                }
            }
            accepted = listener.accept(), if relays.len() < limit => {
                let (stream, _) = match accepted {
                    Ok(value) => value,
                    Err(error) => match accept_pause(&error) {
                        Some(pause) => {
                            tokio::time::sleep(pause).await;
                            continue;
                        }
                        None => break Err(error),
                    },
                };
                let policies = policies.clone();
                let tunnels = tunnels.clone();
                let inspection = inspection.clone();
                let scope = AccessScope::new(sink.clone());
                let egress = egress.clone();
                relays.spawn(async move { let _ = connection(stream, policies, &tunnels, inspection, scope, &egress).await; });
            }
        }
    };
    drop(listener);
    relays.shutdown().await;
    result
}

fn accept_pause(error: &io::Error) -> Option<Duration> {
    match error.raw_os_error() {
        Some(libc::EMFILE | libc::ENFILE) => Some(Duration::from_millis(100)),
        Some(libc::ECONNABORTED) => Some(Duration::ZERO),
        _ => None,
    }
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

fn authority(value: &str) -> io::Result<Target> {
    let (host, port) = match value.strip_prefix('[') {
        Some(rest) => rest
            .split_once("]:")
            .ok_or_else(|| invalid("invalid CONNECT authority"))?,
        None => value
            .split_once(':')
            .ok_or_else(|| invalid("missing CONNECT port"))?,
    };
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("invalid CONNECT port"));
    }
    let port: u16 = port.parse().map_err(|_| invalid("invalid CONNECT port"))?;
    if port == 0 {
        return Err(invalid("invalid CONNECT port"));
    }
    let address = if value.starts_with('[') {
        host.parse::<Ipv6Addr>().map(IpAddr::V6).ok()
    } else {
        host.parse::<Ipv4Addr>().map(IpAddr::V4).ok()
    };
    match address {
        Some(ip) => Ok(Target::Address(SocketAddr::new(canonical_ip(ip), port))),
        None if value.starts_with('[') => Err(invalid("invalid CONNECT authority")),
        None => EgressEndpoint::new(host, port)
            .map(Target::Name)
            .map_err(|_| invalid("invalid CONNECT authority")),
    }
}

fn parse_headers(bytes: &[u8]) -> io::Result<Target> {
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
async fn read_request(stream: &mut UnixStream) -> io::Result<(Target, Vec<u8>)> {
    let (head, pending) = read_head(stream).await?;
    Ok((parse_headers(&head)?, pending))
}

async fn response(stream: &mut UnixStream, status: &'static [u8]) -> io::Result<()> {
    timeout(SETUP_TIMEOUT, stream.write_all(status)).await?
}

fn web(policy: Option<&HttpConnectPolicy>) -> bool {
    policy.is_some_and(HttpConnectPolicy::is_public_web)
}

async fn connection(
    mut client: UnixStream,
    mut policies: Policies,
    tunnels: &Arc<Tunnels>,
    inspection: Option<crate::secret_https::Inspection>,
    scope: AccessScope,
    egress: &Egress,
) -> io::Result<()> {
    let head = timeout(SETUP_TIMEOUT, read_head(&mut client)).await;
    let policy = policies.borrow_and_update().clone();
    let (target, pending) = match head {
        Ok(Ok((head, pending))) => match parse_headers(&head) {
            Ok(target) => (target, pending),
            Err(error) if error.kind() == io::ErrorKind::Unsupported && web(policy.as_deref()) => {
                let revocation = scope.revocation();
                let mut opened = tunnels.open(Box::new(web), &scope);
                if !web(policies.borrow().as_deref()) {
                    revocation.store(true, Ordering::SeqCst);
                    return Ok(());
                }
                return tokio::select! {
                    biased;
                    () = opened.revoked(revocation) => Ok(()),
                    result = crate::public_http::serve(client, head, pending, scope, egress) => result,
                };
            }
            Err(error) => {
                if let Some((host, port)) = raw_connect_target(&head)
                    && policy.is_some()
                {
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
    let (host, port) = (target.host(), target.port());
    let allows = |policy: Option<&HttpConnectPolicy>| {
        policy.is_some_and(|policy| policy.allows_target(&target))
    };
    if !allows(policy.as_deref()) {
        if policy.is_some() {
            scope.record(&host, port, AccessDecision::Denied);
        }
        response(
            &mut client,
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
        return Ok(());
    }
    let (remote, inspection) = match &target {
        Target::Name(endpoint) => (
            remote_for(endpoint, &inspection, egress).await,
            inspection
                .filter(|inspection| inspection.covers(endpoint))
                .map(|inspection| (inspection, endpoint.clone())),
        ),
        Target::Address(address) => (connect_address(*address, egress).await, None),
    };
    let remote = match remote {
        Ok(remote) => remote,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            scope.record(&host, port, AccessDecision::Denied);
            response(
                &mut client,
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            scope.record(&host, port, AccessDecision::Failed);
            response(
                &mut client,
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
            return Ok(());
        }
    };
    let open = target.clone();
    let mut opened = tunnels.open(
        Box::new(move |policy| policy.is_some_and(|policy| policy.allows_target(&open))),
        &scope,
    );
    let policy = if policies.has_changed().unwrap_or(false) {
        policies.borrow_and_update().clone()
    } else {
        policy
    };
    if !allows(policy.as_deref()) {
        if policy.is_some() {
            scope.record(&host, port, AccessDecision::Denied);
        }
        response(
            &mut client,
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
        return Ok(());
    }
    response(&mut client, b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    scope.established();
    scope
        .counters()
        .from_guest
        .fetch_add(pending.len() as u64, Ordering::Relaxed);
    let client = Counted::new(client, scope.counters());
    let result = tokio::select! {
        biased;
        () = opened.revoked(scope.revocation()) => Ok(()),
        result = tunnel(client, pending, remote, web(policy.as_deref()), inspection) => result,
    };
    scope.record(&host, port, AccessDecision::Allowed);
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
    let test_route: Option<SocketAddr> = {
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
    public_web: bool,
    inspection: Option<(crate::secret_https::Inspection, EgressEndpoint)>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if let Some((inspection, endpoint)) = inspection {
        return inspection.serve(client, pending, remote, endpoint).await;
    }
    timeout(SETUP_TIMEOUT, remote.write_all(&pending)).await??;
    relay(
        client,
        remote,
        if public_web {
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
        let target = if proxy.by_name {
            format!("{}:{}", endpoint.host, endpoint.port)
        } else {
            checked.to_string()
        };
        return connect_via_proxy(proxy, &target).await;
    }
    dial(addresses, |address| tcp_connect(address.into())).await
}

async fn connect_address(address: SocketAddr, egress: &Egress) -> io::Result<TcpStream> {
    let address = SocketAddr::new(canonical_ip(address.ip()), address.port());
    if !address_permitted(
        address.ip(),
        None,
        address.port(),
        &local_addresses()?,
        &egress.config,
    ) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "destination address is not public",
        ));
    }
    if let Some(proxy) = egress.config.proxy_for_address(address.ip()) {
        return connect_via_proxy(proxy, &address.to_string()).await;
    }
    dial(vec![address], tcp_connect).await
}

#[cfg(test)]
pub(crate) static TEST_DIAL: std::sync::Mutex<std::collections::BTreeMap<SocketAddr, SocketAddr>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn tcp_connect(
    address: SocketAddr,
) -> impl Future<Output = io::Result<TcpStream>> + Send + 'static {
    #[cfg(test)]
    let address = TEST_DIAL
        .lock()
        .unwrap()
        .get(&address)
        .copied()
        .unwrap_or(address);
    TcpStream::connect(address)
}

async fn dial<A, T, F, Fut>(addresses: Vec<A>, connect: F) -> io::Result<T>
where
    T: Send + 'static,
    F: Fn(A) -> Fut,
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

async fn connect_via_proxy(proxy: &UpstreamProxy, target: &str) -> io::Result<TcpStream> {
    let mut stream = timeout(
        SETUP_TIMEOUT,
        TcpStream::connect((proxy.host.as_str(), proxy.port)),
    )
    .await??;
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
            &local_addresses()?,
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
        &local_addresses()?,
        endpoint.port,
        &endpoint.host,
        egress,
    )
}

pub fn local_ipv4_addresses() -> io::Result<BTreeSet<Ipv4Addr>> {
    Ok(local_addresses()?
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .collect())
}

pub(crate) fn local_addresses() -> io::Result<BTreeSet<IpAddr>> {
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
        if !interface.ifa_addr.is_null() {
            match unsafe { (*interface.ifa_addr).sa_family as i32 } {
                libc::AF_INET => {
                    let address = unsafe { &*(interface.ifa_addr.cast::<libc::sockaddr_in>()) };
                    result.insert(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                        address.sin_addr.s_addr,
                    ))));
                }
                libc::AF_INET6 => {
                    let address = unsafe { &*(interface.ifa_addr.cast::<libc::sockaddr_in6>()) };
                    result.insert(canonical_ip(IpAddr::V6(Ipv6Addr::from(
                        address.sin6_addr.s6_addr,
                    ))));
                }
                _ => {}
            }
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
        (0xa83f8110, 32),
        (0x646464c8, 32),
    ];
    let ip = u32::from(ip);
    DENIED
        .iter()
        .any(|(network, prefix)| ip & (u32::MAX << (32 - prefix)) == *network)
}

fn never_allowed_ipv6(ip: Ipv6Addr) -> bool {
    const DENIED: &[(u128, u8)] = &[
        (0, 96),
        (0xffff << 32, 96),
        (0xffff << 48, 96),
        (0x0064_ff9b << 96, 96),
        (0x0064_ff9b_0001 << 80, 48),
        (0x2001_0000 << 96, 32),
        (0x2002 << 112, 16),
        (0xfe80 << 112, 10),
        (0xfec0 << 112, 10),
        (0xff00 << 112, 8),
        (0xfd00_0ec2 << 96, 32),
        (0xfd20_00ce_0000_0000_0000_0000_0000_0254, 128),
    ];
    let bits = u128::from(ip);
    DENIED
        .iter()
        .any(|(network, prefix)| high_bits(bits, 128, *prefix) == high_bits(*network, 128, *prefix))
}

fn address_permitted(
    ip: IpAddr,
    host: Option<&str>,
    port: u16,
    local: &BTreeSet<IpAddr>,
    egress: &EgressConfig,
) -> bool {
    let ip = canonical_ip(ip);
    !local.contains(&ip)
        && match ip {
            IpAddr::V4(v4) => {
                !never_allowed_ipv4(v4)
                    && (public_ipv4(v4) || egress.private_allowed(host, ip, port))
            }
            IpAddr::V6(v6) => !never_allowed_ipv6(v6) && egress.private_allowed(None, ip, port),
        }
}

fn checked_addresses(
    candidates: Vec<Ipv4Addr>,
    local: &BTreeSet<IpAddr>,
    port: u16,
    host: &str,
    egress: &EgressConfig,
) -> io::Result<Vec<SocketAddrV4>> {
    if candidates.is_empty()
        || candidates.len() > MAX_ADDRESSES
        || candidates
            .iter()
            .any(|ip| !address_permitted(IpAddr::V4(*ip), Some(host), port, local, egress))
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
            SocketAddr::V4(address) => address,
            SocketAddr::V6(_) => unreachable!(),
        };
        let closed = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            match probe.local_addr().unwrap() {
                SocketAddr::V4(address) => address,
                SocketAddr::V6(_) => unreachable!(),
            }
        };
        let stream = dial(vec![closed, live], TcpStream::connect::<SocketAddrV4>)
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), SocketAddr::V4(live));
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
            "0x5d.0x.0x.0x1",
            "0x.0x.0x.0x",
            "0X5d.0x.0.1",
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
                Target::Name(EgressEndpoint::new("example.org", 443).unwrap()),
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
            "CONNECT example.org:443@other.org HTTP/1.1\r\n\r\n",
            "CONNECT 2130706433:443 HTTP/1.1\r\n\r\n",
            "CONNECT 0x7f.1:443 HTTP/1.1\r\n\r\n",
            "CONNECT 0x5d.0x.0x.0x1:443 HTTP/1.1\r\n\r\n",
            "CONNECT 0177.0.0.1:443 HTTP/1.1\r\n\r\n",
            "CONNECT 127.1:443 HTTP/1.1\r\n\r\n",
            "CONNECT 127.0.0.1.:443 HTTP/1.1\r\n\r\n",
            "CONNECT [127.0.0.1]:443 HTTP/1.1\r\n\r\n",
            "CONNECT ::1:443 HTTP/1.1\r\n\r\n",
            "CONNECT [::1]443 HTTP/1.1\r\n\r\n",
            "CONNECT [::1] HTTP/1.1\r\n\r\n",
            "CONNECT [fe80::1%25eth0]:443 HTTP/1.1\r\n\r\n",
            "CONNECT [fe80::1%eth0]:443 HTTP/1.1\r\n\r\n",
            "CONNECT 10.0.0.1:0 HTTP/1.1\r\n\r\n",
            "CONNECT 10.0.0.1:+443 HTTP/1.1\r\n\r\n",
            "CONNECT 10.0.0.1:443 HTTP/1.1\r\nHost: 10.0.0.2:443\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.1\nX: y\r\n\r\n",
        ] {
            assert!(parse_headers(request.as_bytes()).is_err(), "{request}");
        }
        for (request, expected) in [
            ("CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n", "127.0.0.1:443"),
            (
                "CONNECT 10.20.1.5:7999 HTTP/1.1\r\nHost: 10.20.1.5:7999\r\n\r\n",
                "10.20.1.5:7999",
            ),
            (
                "CONNECT [2001:db8::1]:443 HTTP/1.1\r\n\r\n",
                "[2001:db8::1]:443",
            ),
            (
                "CONNECT [::ffff:a9fe:a9fe]:80 HTTP/1.1\r\n\r\n",
                "169.254.169.254:80",
            ),
            (
                "CONNECT [::FFFF:93.184.216.34]:443 HTTP/1.1\r\nHost: 93.184.216.34:443\r\n\r\n",
                "93.184.216.34:443",
            ),
        ] {
            assert_eq!(
                parse_headers(request.as_bytes()).unwrap(),
                Target::Address(expected.parse().unwrap()),
                "{request}"
            );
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
        let check = |candidates: Vec<Ipv4Addr>, local: BTreeSet<IpAddr>| {
            checked_addresses(candidates, &local, 443, "example.com", &direct)
        };
        assert!(check(vec![public], BTreeSet::from([IpAddr::V4(public)])).is_err());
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
        let web = PrivatePorts::Web;
        assert_eq!(
            config.private_allow,
            [
                PrivateAllow::Host {
                    pattern: "gitlab.corp.example".into(),
                    ports: web
                },
                PrivateAllow::Cidr {
                    network: "10.20.0.0".parse().unwrap(),
                    prefix: 16,
                    ports: web
                },
                PrivateAllow::Cidr {
                    network: "192.168.7.9".parse().unwrap(),
                    prefix: 32,
                    ports: web
                },
            ]
        );
        let ported = EgressConfig::parse(
            "10.20.0.1/16:5432, git.corp.example:7999, 10.30.0.0/16:*, [fd00:1::/32], [fd00:2::/32]:8443, [fd00:3::1]:*, [::ffff:10.0.0.0/104]",
            None,
            "",
        )
        .unwrap();
        assert_eq!(
            ported.private_allow,
            [
                PrivateAllow::Cidr {
                    network: "10.20.0.0".parse().unwrap(),
                    prefix: 16,
                    ports: PrivatePorts::One(5432)
                },
                PrivateAllow::Host {
                    pattern: "git.corp.example".into(),
                    ports: PrivatePorts::One(7999)
                },
                PrivateAllow::Cidr {
                    network: "10.30.0.0".parse().unwrap(),
                    prefix: 16,
                    ports: PrivatePorts::Any
                },
                PrivateAllow::Cidr {
                    network: "fd00:1::".parse().unwrap(),
                    prefix: 32,
                    ports: web
                },
                PrivateAllow::Cidr {
                    network: "fd00:2::".parse().unwrap(),
                    prefix: 32,
                    ports: PrivatePorts::One(8443)
                },
                PrivateAllow::Cidr {
                    network: "fd00:3::1".parse().unwrap(),
                    prefix: 128,
                    ports: PrivatePorts::Any
                },
                PrivateAllow::Cidr {
                    network: "10.0.0.0".parse().unwrap(),
                    prefix: 8,
                    ports: web
                },
            ]
        );
        for bad in [
            "10.0.0.0/33",
            "fd00::/129",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "[10.0.0.1]:80",
            "[fd00::1]80",
            "host.example:0",
            "host.example:+80",
            "host.example:",
            "host.example:**",
            "fe80::1%eth0",
            ":*",
            "*.corp.example",
            "0x5d.0x.0x.0x1",
        ] {
            assert!(EgressConfig::parse(bad, None, "").is_err(), "{bad}");
        }
        for unbracketed in [
            "2600:1f18:abcd::10:5432",
            "2600:1f18:abcd::/56",
            "fd00::/8",
            "::/0",
            "::1",
            "::ffff:10.0.0.0/104",
        ] {
            let Err(Error::InvalidInput(message)) = EgressConfig::parse(unbracketed, None, "")
            else {
                panic!("{unbracketed} must need brackets");
            };
            assert!(
                message.contains("[2600:1f18:abcd::10]:5432")
                    && message.contains("[2600:1f18:abcd::/56]"),
                "{message}"
            );
        }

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

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn name(host: &str, port: u16) -> EgressEndpoint {
        EgressEndpoint::new(host, port).unwrap()
    }

    #[test]
    fn allowlist_entries_name_hosts_wildcards_addresses_and_ranges_with_ports() {
        let policy = HttpConnectPolicy::allowlist([
            "10.20.0.0/16",
            "git.example.com:7999",
            "203.0.113.7",
            "*.example.com:8443",
            "[2001:db8::/32]:443",
            "[2001:db8:1::1]",
            "API.example.net.",
            "*.example.org",
            "198.51.100.0/24:8080",
        ])
        .unwrap();
        for (host, port, allowed) in [
            ("git.example.com", 7999, true),
            ("git.example.com", 443, false),
            ("git.example.com", 80, false),
            ("api.example.net", 80, true),
            ("api.example.net", 443, true),
            ("api.example.net", 8080, false),
            ("a.example.com", 8443, true),
            ("a.b.example.com", 8443, true),
            ("a.example.com", 443, false),
            ("example.com", 8443, false),
            ("evilexample.com", 8443, false),
            ("x.example.org", 443, true),
            ("x.example.org", 8443, false),
            ("ten-twenty.example", 443, false),
        ] {
            assert_eq!(policy.allows(&name(host, port)), allowed, "{host}:{port}");
        }
        for (target, allowed) in [
            ("10.20.0.0:80", true),
            ("10.20.255.255:443", true),
            ("10.20.1.5:7999", false),
            ("10.21.0.1:443", false),
            ("203.0.113.7:443", true),
            ("203.0.113.8:443", false),
            ("198.51.100.9:8080", true),
            ("198.51.100.9:443", false),
            ("[2001:db8::5]:443", true),
            ("[2001:db8::5]:80", false),
            ("[2001:db8:1::1]:80", true),
            ("[2001:db8:1::2]:80", false),
            ("[::ffff:10.20.0.5]:443", true),
            ("[::a14:5]:443", false),
        ] {
            assert_eq!(policy.allows_address(address(target)), allowed, "{target}");
        }
        assert!(!HttpConnectPolicy::public_web().allows_address(address("93.184.216.34:443")));
        assert!(
            !HttpConnectPolicy::public_web()
                .allows_target(&Target::Address(address("93.184.216.34:443")))
        );
        assert!(
            HttpConnectPolicy::allowlist(["0.0.0.0/0"])
                .unwrap()
                .allows_address(address("8.8.8.8:443"))
        );
        assert!(
            !HttpConnectPolicy::allowlist(["0.0.0.0/0"])
                .unwrap()
                .allows_address(address("[2001:db8::1]:443"))
        );
        let ipv6_only = HttpConnectPolicy::allowlist(["[::/0]", "[::ffff:0:0/96]:8443"]).unwrap();
        assert!(!ipv6_only.allows_address(address("[::ffff:8.8.8.8]:443")));
        assert!(!ipv6_only.allows_address(address("8.8.8.8:443")));
        assert!(ipv6_only.allows_address(address("8.8.8.8:8443")));
        assert!(ipv6_only.allows_address(address("[2606:4700::1111]:80")));
        assert_eq!(
            HttpConnectPolicy::allowlist(["[::ffff:10.0.0.0/104]", "[::ffff:203.0.113.7]:443"])
                .unwrap(),
            HttpConnectPolicy::allowlist(["10.0.0.0/8", "203.0.113.7:443"]).unwrap()
        );
        assert_eq!(
            HttpConnectPolicy::allowlist(["pypi.org", "*.github.com"]).unwrap(),
            HttpConnectPolicy::with_domains(
                [name("pypi.org", 80), name("pypi.org", 443)],
                ["github.com".to_string()]
            )
            .unwrap()
        );
    }

    #[test]
    fn allowlist_entries_are_rejected_with_the_entry_named() {
        for entry in [
            "",
            " example.com",
            "example.com ",
            "*",
            "*.",
            "*.10.0.0.1",
            "127.1",
            "0x7f.1",
            "2130706433",
            "0177.0.0.1",
            "10.20.0.1/16",
            "10.0.0.0/33",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/-1",
            "/8",
            "2001:db8::1/64",
            "::/129",
            "fe80::1%eth0",
            "[fe80::1%eth0]:443",
            "example.com:0",
            "example.com:65536",
            "example.com:+80",
            "example.com:",
            "example.com:80:90",
            "[10.0.0.1]:443",
            "[2001:db8::1]:",
            "[2001:db8::1]443",
            "[2001:db8::1",
            "10.0.0.1:0",
            "*.example.com:0",
            "user@example.com",
            "example.com/path",
            "2600:1f18:abcd::10:5432",
            "2600:1f18:abcd::/56",
            "::/0",
            "::1",
            "2001:db8:1::1",
            "::ffff:10.0.0.0/104",
            "[2001:db8::/129]",
        ] {
            let error = HttpConnectPolicy::allowlist([entry]).unwrap_err();
            let Error::InvalidInput(message) = error else {
                panic!("{entry}: {error}");
            };
            assert!(
                message.starts_with(&format!("allowlist entry {entry:?}: ")),
                "{entry}: {message}"
            );
        }
        assert!(HttpConnectPolicy::allowlist(Vec::<String>::new()).is_err());
        let many: Vec<String> = (0..65).map(|index| format!("h{index}.example")).collect();
        assert!(HttpConnectPolicy::allowlist(&many).is_err());
        assert!(HttpConnectPolicy::allowlist(&many[..64]).is_ok());
        let ranges: Vec<String> = (0..129)
            .map(|index| format!("10.0.{index}.0/24:443"))
            .collect();
        assert!(HttpConnectPolicy::allowlist(&ranges).is_err());
        assert!(HttpConnectPolicy::allowlist(&ranges[..128]).is_ok());
    }

    #[test]
    fn ipv6_entries_need_brackets_with_or_without_a_port() {
        for entry in [
            "2600:1f18:abcd::10:5432",
            "2600:1f18:abcd::10",
            "2600:1f18:abcd::/56",
            "::/0",
        ] {
            let Err(Error::InvalidInput(message)) = HttpConnectPolicy::allowlist([entry]) else {
                panic!("{entry} must need brackets");
            };
            assert!(
                message.contains("[2600:1f18:abcd::10]:5432")
                    && message.contains("[2600:1f18:abcd::/56]"),
                "{message}"
            );
        }
        let policy = HttpConnectPolicy::allowlist([
            "[2600:1f18:abcd::10]:5432",
            "[2600:1f18:beef::/48]",
            "[::/0]:8443",
        ])
        .unwrap();
        for (target, allowed) in [
            ("[2600:1f18:abcd::10]:5432", true),
            ("[2600:1f18:abcd::10]:443", false),
            ("[2600:1f18:beef::7]:443", true),
            ("[2600:1f18:beef::7]:5432", false),
            ("[2a00:1450::1]:8443", true),
            ("93.184.216.34:8443", false),
        ] {
            assert_eq!(policy.allows_address(address(target)), allowed, "{target}");
        }
    }

    #[test]
    fn policies_round_trip_and_older_manifests_load_unchanged() {
        let policy = HttpConnectPolicy::allowlist([
            "10.20.0.0/16",
            "[2001:db8::/32]:443",
            "*.example.com:8443",
            "pypi.org",
        ])
        .unwrap();
        let text = serde_json::to_string(&policy).unwrap();
        assert!(
            text.contains(r#"{"network":"10.20.0.0/16","port":80}"#),
            "{text}"
        );
        assert!(
            text.contains(r#"{"network":"2001:db8::/32","port":443}"#),
            "{text}"
        );
        assert!(
            text.contains(r#""domain_endpoints":[{"host":"example.com","port":8443}]"#),
            "{text}"
        );
        assert_eq!(
            serde_json::from_str::<HttpConnectPolicy>(&text).unwrap(),
            policy
        );

        let older = r#"{"endpoints":[{"host":"pypi.org","port":443}],"domains":["github.com"]}"#;
        let loaded: HttpConnectPolicy = serde_json::from_str(older).unwrap();
        assert_eq!(serde_json::to_string(&loaded).unwrap(), older);
        assert!(loaded.allows(&name("api.github.com", 443)));
        assert!(!loaded.allows(&name("api.github.com", 8443)));
        assert!(!loaded.allows_address(address("140.82.112.3:443")));
        assert_eq!(
            serde_json::to_string(&HttpConnectPolicy::public_web()).unwrap(),
            r#"{"endpoints":[],"public_web":true}"#
        );

        for bad in [
            r#"{"endpoints":[],"addresses":[{"network":"10.20.0.1/16","port":443}]}"#,
            r#"{"endpoints":[],"addresses":[{"network":"10.20.0.0/16","port":0}]}"#,
            r#"{"endpoints":[],"addresses":[{"network":"10.20.0.0/33","port":443}]}"#,
            r#"{"endpoints":[],"addresses":[{"network":"10.20.0.0/16","port":443,"x":1}]}"#,
            r#"{"endpoints":[],"domain_endpoints":[{"host":"10.0.0.1","port":443}]}"#,
            r#"{"endpoints":[],"public_web":true,"addresses":[{"network":"0.0.0.0/0","port":443}]}"#,
        ] {
            assert!(
                serde_json::from_str::<HttpConnectPolicy>(bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn address_targets_keep_every_host_rule() {
        let local = BTreeSet::from([
            "93.184.216.40".parse().unwrap(),
            "2606:4700::6810:84e5".parse().unwrap(),
        ]);
        let open = EgressConfig::default();
        let permitted = |ip: &str, host: Option<&str>, port: u16, config: &EgressConfig| {
            address_permitted(ip.parse().unwrap(), host, port, &local, config)
        };
        let never = [
            "0.0.0.0",
            "127.0.0.1",
            "169.254.169.254",
            "93.184.216.40",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:a9fe:a9fe",
            "::a9fe:a9fe",
            "fd00:ec2::254",
            "fd00:ec2::23",
            "fd20:ce::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::a9fe:a9fe",
            "2002:a9fe:a9fe::1",
            "2001::a9fe:a9fe",
            "2606:4700::6810:84e5",
            "::ffff:93.184.216.40",
            "168.63.129.16",
            "100.100.100.200",
            "::ffff:168.63.129.16",
            "::ffff:0:a9fe:a9fe",
            "::ffff:0:5db8:d822",
            "::ffff:0:0",
        ];
        for blocked in never.iter().chain(&[
            "10.20.1.5",
            "192.168.1.1",
            "100.64.0.1",
            "fc00::1",
            "fd00::1",
            "2001:db8::1",
            "3fff::1",
            "2606:4700::1111",
            "2600:1f18:abcd::10",
            "2a00:1450::1",
            "2001:db8::200:5efe:a9fe:a9fe",
            "2001:db8:64::a9fe:a9fe",
        ]) {
            for port in [22, 80, 443, 5432] {
                assert!(!permitted(blocked, None, port, &open), "{blocked}:{port}");
            }
        }
        for public in ["93.184.216.34", "::ffff:93.184.216.34"] {
            for port in [22, 443, 5432] {
                assert!(permitted(public, None, port, &open), "{public}:{port}");
            }
        }

        let everything = EgressConfig::parse("0.0.0.0/0:*,[::/0]:*", None, "").unwrap();
        for blocked in never {
            assert!(!permitted(blocked, None, 443, &everything), "{blocked}");
        }
        assert!(permitted("2600:1f18:abcd::10", None, 22, &everything));
        assert!(permitted("10.20.1.5", None, 5432, &everything));

        let intranet = EgressConfig::parse(
            "10.20.0.0/16,10.30.0.0/16:5432,10.40.0.0/16:*,gitlab.corp.example,git.corp.example:7999,[2600:1f18:abcd::/56],[2600:1f18:beef::/48]:*",
            None,
            "",
        )
        .unwrap();
        for (ip, host, port, allowed) in [
            ("10.20.1.5", None, 443, true),
            ("10.20.1.5", None, 80, true),
            ("::ffff:10.20.1.5", None, 443, true),
            ("10.20.1.5", None, 22, false),
            ("10.20.1.5", None, 5432, false),
            ("10.30.1.5", None, 5432, true),
            ("10.30.1.5", None, 443, false),
            ("10.40.1.5", None, 22, true),
            ("10.21.0.1", None, 443, false),
            ("192.168.5.5", None, 443, false),
            ("192.168.5.5", Some("gitlab.corp.example"), 443, true),
            ("192.168.5.5", Some("gitlab.corp.example"), 7999, false),
            ("192.168.5.6", Some("git.corp.example"), 7999, true),
            ("192.168.5.6", Some("git.corp.example"), 443, false),
            ("169.254.169.254", Some("gitlab.corp.example"), 443, false),
            ("127.0.0.1", None, 443, false),
            ("fd00::1", Some("gitlab.corp.example"), 443, false),
            ("2600:1f18:abcd::10", None, 443, true),
            ("2600:1f18:abcd::10", None, 22, false),
            ("2600:1f18:abcd:100::10", None, 443, false),
            ("2600:1f18:beef::10", None, 22, true),
            ("2600:1f18:dead::10", None, 443, false),
        ] {
            assert_eq!(
                permitted(ip, host, port, &intranet),
                allowed,
                "{ip} {host:?} {port}"
            );
        }
    }

    struct TestDial(Vec<SocketAddr>);

    impl TestDial {
        fn new(routes: &[&str], to: SocketAddr) -> Self {
            let routes: Vec<SocketAddr> = routes.iter().map(|route| address(route)).collect();
            let mut table = TEST_DIAL.lock().unwrap();
            for route in &routes {
                table.insert(*route, to);
            }
            Self(routes)
        }
    }

    impl Drop for TestDial {
        fn drop(&mut self) {
            let mut table = TEST_DIAL
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for route in &self.0 {
                table.remove(route);
            }
        }
    }

    async fn world_server() -> (SocketAddr, Arc<AtomicU64>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicU64::new(0));
        let counter = accepted.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut hello = [0u8; 5];
                    if socket.read_exact(&mut hello).await.is_ok() && &hello == b"hello" {
                        let _ = socket.write_all(b"world").await;
                    }
                });
            }
        });
        (address, accepted)
    }

    async fn ask(path: &Path, target: &str) -> u16 {
        let mut client = UnixStream::connect(path).await.unwrap();
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut status = [0u8; 12];
        timeout(Duration::from_secs(2), client.read_exact(&mut status))
            .await
            .unwrap()
            .unwrap();
        let status: u16 = std::str::from_utf8(&status[9..]).unwrap().parse().unwrap();
        if status == 200 {
            let mut rest = [0u8; 27];
            client.read_exact(&mut rest).await.unwrap();
            client.write_all(b"hello").await.unwrap();
            let mut reply = [0u8; 5];
            timeout(Duration::from_secs(2), client.read_exact(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&reply, b"world");
        }
        status
    }

    async fn broker_with(
        policy: impl Into<Option<HttpConnectPolicy>>,
        config: EgressConfig,
    ) -> (
        Broker,
        tempfile::TempDir,
        Arc<std::sync::Mutex<Vec<AccessRecord>>>,
    ) {
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink: AccessSink = {
            let records = records.clone();
            Arc::new(move |record| records.lock().unwrap().push(record))
        };
        let directory = tempfile::tempdir().unwrap();
        let broker = Broker::bind(
            &directory.path().join("egress.sock"),
            policy,
            None,
            Some(sink),
            Arc::new(config),
        )
        .await
        .unwrap();
        (broker, directory, records)
    }

    async fn settled(
        records: &std::sync::Mutex<Vec<AccessRecord>>,
        count: usize,
    ) -> Vec<(String, u16, AccessDecision)> {
        timeout(Duration::from_secs(5), async {
            while records.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut seen: Vec<_> = records
            .lock()
            .unwrap()
            .iter()
            .map(|record| (record.host.clone(), record.port, record.decision))
            .collect();
        seen.sort_by_key(|(host, port, decision)| (host.clone(), *port, format!("{decision:?}")));
        seen
    }

    #[tokio::test]
    async fn broker_reaches_a_listed_range_and_a_host_port_and_nothing_else() {
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(
            &[
                "10.20.1.5:443",
                "10.20.1.5:22",
                "10.30.0.1:443",
                "93.184.216.50:7999",
                "93.184.216.50:443",
                "93.184.216.51:443",
            ],
            upstream,
        );
        let _git = TestDns::new(
            "git.ranges.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 50)]),
        );
        let _other = TestDns::new(
            "other.ranges.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 51)]),
        );
        let policy =
            HttpConnectPolicy::allowlist(["10.20.0.0/16", "git.ranges.example:7999"]).unwrap();
        let (mut broker, directory, records) = broker_with(
            policy,
            EgressConfig::parse("10.20.0.0/16", None, "").unwrap(),
        )
        .await;
        let path = directory.path().join("egress.sock");
        for (target, expected) in [
            ("10.20.1.5:443", 200),
            ("git.ranges.example:7999", 200),
            ("[::ffff:10.20.1.5]:443", 200),
            ("10.20.1.5:22", 403),
            ("10.30.0.1:443", 403),
            ("git.ranges.example:443", 403),
            ("other.ranges.example:443", 403),
            ("93.184.216.50:7999", 403),
        ] {
            assert_eq!(ask(&path, target).await, expected, "{target}");
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 3);
        let seen = settled(&records, 8).await;
        broker.shutdown().await.unwrap();
        use AccessDecision::{Allowed, Denied};
        assert_eq!(
            seen,
            [
                ("10.20.1.5".to_string(), 22, Denied),
                ("10.20.1.5".to_string(), 443, Allowed),
                ("10.20.1.5".to_string(), 443, Allowed),
                ("10.30.0.1".to_string(), 443, Denied),
                ("93.184.216.50".to_string(), 7999, Denied),
                ("git.ranges.example".to_string(), 443, Denied),
                ("git.ranges.example".to_string(), 7999, Allowed),
                ("other.ranges.example".to_string(), 443, Denied),
            ]
        );
    }

    #[tokio::test]
    async fn sandbox_ranges_never_widen_the_host_rules_or_admit_names() {
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(
            &[
                "169.254.169.254:80",
                "10.20.9.9:443",
                "93.184.216.60:443",
                "93.184.216.60:8000",
                "[2606:4700::1111]:443",
                "[fd00:ec2::254]:80",
                "[64:ff9b::a9fe:a9fe]:80",
                "93.184.216.61:443",
            ],
            upstream,
        );
        let _stalled = TestDns::new("unlisted.ranges.example", None);
        let _private = TestDns::new(
            "private.ranges.example",
            Some(vec![Ipv4Addr::new(10, 20, 9, 9)]),
        );
        let _public = TestDns::new(
            "public.ranges.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 61)]),
        );
        let policy = HttpConnectPolicy::allowlist([
            "0.0.0.0/0",
            "[::/0]",
            "private.ranges.example",
            "public.ranges.example",
        ])
        .unwrap();
        let (mut broker, directory, records) = broker_with(policy, EgressConfig::default()).await;
        let path = directory.path().join("egress.sock");
        let started = Instant::now();
        for (target, expected) in [
            ("93.184.216.60:443", 200),
            ("[2606:4700::1111]:443", 403),
            ("public.ranges.example:443", 200),
            ("93.184.216.60:8000", 403),
            ("169.254.169.254:80", 403),
            ("[::ffff:a9fe:a9fe]:80", 403),
            ("[fd00:ec2::254]:80", 403),
            ("[64:ff9b::a9fe:a9fe]:80", 403),
            ("10.20.9.9:443", 403),
            ("private.ranges.example:443", 403),
            ("unlisted.ranges.example:443", 403),
        ] {
            assert_eq!(ask(&path, target).await, expected, "{target}");
        }
        assert!(started.elapsed() < SETUP_TIMEOUT, "{:?}", started.elapsed());
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        let seen = settled(&records, 11).await;
        broker.shutdown().await.unwrap();
        assert!(seen.contains(&("169.254.169.254".to_string(), 80, AccessDecision::Denied)));
        assert!(seen.contains(&("fd00:ec2::254".to_string(), 80, AccessDecision::Denied)));
        assert!(seen.contains(&("2606:4700::1111".to_string(), 443, AccessDecision::Denied)));
        assert!(seen.contains(&(
            "unlisted.ranges.example".to_string(),
            443,
            AccessDecision::Denied
        )));
        assert_eq!(
            seen.iter()
                .filter(|(_, _, decision)| *decision == AccessDecision::Allowed)
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn operator_ranges_bound_ports_and_open_ipv6_for_every_path() {
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(
            &[
                "10.20.2.5:5432",
                "10.20.2.5:443",
                "10.30.2.5:5432",
                "10.40.2.5:22",
                "[2600:1f18:abcd::10]:443",
                "[2600:1f18:abcd::10]:22",
                "[2600:1f18:beef::10]:22",
            ],
            upstream,
        );
        let _db = TestDns::new(
            "db.operator.example",
            Some(vec![Ipv4Addr::new(10, 20, 2, 5)]),
        );
        let _wide = TestDns::new(
            "wide.operator.example",
            Some(vec![Ipv4Addr::new(10, 40, 2, 5)]),
        );
        let policy = HttpConnectPolicy::allowlist([
            "10.0.0.0/8:5432",
            "10.0.0.0/8",
            "10.40.0.0/16:22",
            "[::/0]:22",
            "[::/0]",
            "db.operator.example:5432",
            "wide.operator.example:22",
        ])
        .unwrap();
        let config = EgressConfig::parse(
            "10.20.0.0/16,10.30.0.0/16:5432,10.40.0.0/16:*,[2600:1f18:abcd::/56],[2600:1f18:beef::/48]:*",
            None,
            "",
        )
        .unwrap();
        let (mut broker, directory, _records) = broker_with(policy, config).await;
        let path = directory.path().join("egress.sock");
        for (target, expected) in [
            ("10.20.2.5:443", 200),
            ("10.20.2.5:5432", 403),
            ("db.operator.example:5432", 403),
            ("10.30.2.5:5432", 200),
            ("10.40.2.5:22", 200),
            ("wide.operator.example:22", 200),
            ("[2600:1f18:abcd::10]:443", 200),
            ("[2600:1f18:abcd::10]:22", 403),
            ("[2600:1f18:beef::10]:22", 200),
        ] {
            assert_eq!(ask(&path, target).await, expected, "{target}");
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 6);
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cloud_metadata_addresses_stay_blocked_by_name_and_in_open_mode() {
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(
            &[
                "168.63.129.16:443",
                "168.63.129.16:80",
                "100.100.100.200:443",
                "100.100.100.200:80",
            ],
            upstream,
        );
        let _wire = TestDns::new(
            "wire.meta.example",
            Some(vec![Ipv4Addr::new(168, 63, 129, 16)]),
        );
        let _ali = TestDns::new(
            "ali.meta.example",
            Some(vec![Ipv4Addr::new(100, 100, 100, 200)]),
        );
        let operator = || EgressConfig::parse("100.64.0.0/10:*,168.63.0.0/16:*", None, "").unwrap();
        let (mut open, open_directory, _) =
            broker_with(HttpConnectPolicy::public_web(), operator()).await;
        let open_path = open_directory.path().join("egress.sock");
        for target in ["wire.meta.example:443", "ali.meta.example:443"] {
            assert_eq!(ask(&open_path, target).await, 403, "{target}");
        }
        for name in ["wire.meta.example", "ali.meta.example"] {
            let mut client = UnixStream::connect(&open_path).await.unwrap();
            client
                .write_all(
                    format!("GET http://{name}/ HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut status = [0u8; 12];
            timeout(Duration::from_secs(2), client.read_exact(&mut status))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&status, b"HTTP/1.1 403", "{name}");
        }
        open.shutdown().await.unwrap();
        let (mut listed, listed_directory, _) = broker_with(
            HttpConnectPolicy::allowlist(["0.0.0.0/0", "wire.meta.example", "ali.meta.example"])
                .unwrap(),
            operator(),
        )
        .await;
        let listed_path = listed_directory.path().join("egress.sock");
        for target in [
            "168.63.129.16:443",
            "100.100.100.200:443",
            "[::ffff:168.63.129.16]:443",
            "wire.meta.example:443",
            "ali.meta.example:443",
        ] {
            assert_eq!(ask(&listed_path, target).await, 403, "{target}");
        }
        listed.shutdown().await.unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn open_mode_still_refuses_address_targets() {
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(&["93.184.216.70:443"], upstream);
        let (mut broker, directory, records) =
            broker_with(HttpConnectPolicy::public_web(), EgressConfig::default()).await;
        assert_eq!(
            ask(&directory.path().join("egress.sock"), "93.184.216.70:443").await,
            403
        );
        assert_eq!(accepted.load(Ordering::SeqCst), 0);
        let seen = settled(&records, 1).await;
        broker.shutdown().await.unwrap();
        assert_eq!(
            seen,
            [("93.184.216.70".to_string(), 443, AccessDecision::Denied)]
        );
    }

    #[tokio::test]
    async fn address_targets_tunnel_through_the_upstream_proxy_by_address() {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let heads = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let proxy_task = {
            let heads = heads.clone();
            tokio::spawn(async move {
                loop {
                    let (mut client, _) = proxy.accept().await.unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        client.read_exact(&mut byte).await.unwrap();
                        head.push(byte[0]);
                    }
                    heads.lock().unwrap().push(String::from_utf8(head).unwrap());
                    client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .unwrap();
                }
            })
        };
        let (upstream, accepted) = world_server().await;
        let _dial = TestDial::new(&["93.184.216.80:443"], upstream);
        let config = EgressConfig::parse(
            "[2606:4700::/32]",
            Some(&format!("http://127.0.0.1:{}", proxy_address.port())),
            "93.184.216.80",
        )
        .unwrap();
        let by_name = EgressConfig {
            upstream_proxy: config
                .upstream_proxy
                .clone()
                .map(|proxy| proxy.connect_by_name(true)),
            ..config.clone()
        };
        let egress = Egress::new(Arc::new(by_name));
        connect_address(address("[2606:4700::2222]:443"), &egress)
            .await
            .unwrap();
        connect_address(address("[::ffff:93.184.216.81]:8443"), &egress)
            .await
            .unwrap();
        let denied = connect_address(address("169.254.169.254:80"), &egress)
            .await
            .unwrap_err();
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        let mut direct = connect_address(address("93.184.216.80:443"), &egress)
            .await
            .unwrap();
        direct.write_all(b"hello").await.unwrap();
        let mut reply = [0u8; 5];
        direct.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"world");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        proxy_task.abort();
        let heads = heads.lock().unwrap().clone();
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert!(
            heads[0].starts_with("CONNECT [2606:4700::2222]:443 HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(
            heads[1].starts_with("CONNECT 93.184.216.81:8443 HTTP/1.1\r\n"),
            "{}",
            heads[1]
        );
    }

    async fn echo_server() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let (mut read, mut write) = socket.into_split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        address
    }

    async fn open_tunnel(path: &Path, target: &str) -> Option<UnixStream> {
        let mut client = UnixStream::connect(path).await.unwrap();
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut status = [0u8; 12];
        timeout(Duration::from_secs(2), client.read_exact(&mut status))
            .await
            .unwrap()
            .unwrap();
        if &status != b"HTTP/1.1 200" {
            assert_eq!(&status, b"HTTP/1.1 403", "{target}");
            return None;
        }
        let mut rest = [0u8; 27];
        client.read_exact(&mut rest).await.unwrap();
        Some(client)
    }

    async fn status(path: &Path, target: &str) -> u16 {
        match open_tunnel(path, target).await {
            Some(mut client) => {
                assert!(echoes(&mut client).await, "{target}");
                200
            }
            None => 403,
        }
    }

    async fn echoes(client: &mut UnixStream) -> bool {
        if client.write_all(b"ping").await.is_err() {
            return false;
        }
        let mut reply = [0u8; 4];
        matches!(
            timeout(Duration::from_secs(2), client.read_exact(&mut reply)).await,
            Ok(Ok(_)) if &reply == b"ping"
        )
    }

    async fn closed(client: &mut UnixStream) -> bool {
        let mut byte = [0u8; 1];
        matches!(
            timeout(Duration::from_secs(2), client.read(&mut byte)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    #[tokio::test]
    async fn swapped_policy_rules_the_next_connection_and_closes_what_it_no_longer_allows() {
        let echo = echo_server().await;
        let _dial = TestDial::new(
            &[
                "93.184.216.90:443",
                "93.184.216.91:443",
                "93.184.216.92:443",
            ],
            echo,
        );
        let _dns = TestDns::new(
            "web.swap.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 92)]),
        );
        let (mut broker, directory, records) = broker_with(
            HttpConnectPolicy::allowlist(["93.184.216.90", "93.184.216.91"]).unwrap(),
            EgressConfig::default(),
        )
        .await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");

        let mut first = open_tunnel(&path, "93.184.216.90:443").await.unwrap();
        let mut second = open_tunnel(&path, "93.184.216.91:443").await.unwrap();
        assert!(echoes(&mut first).await && echoes(&mut second).await);

        assert_eq!(
            switch.set(Some(
                HttpConnectPolicy::allowlist(["93.184.216.91"]).unwrap(),
            )),
            1
        );
        assert!(closed(&mut first).await);
        assert!(echoes(&mut second).await);
        assert_eq!(status(&path, "93.184.216.90:443").await, 403);
        let mut third = open_tunnel(&path, "93.184.216.91:443").await.unwrap();
        assert!(echoes(&mut third).await);

        assert_eq!(switch.set(Some(HttpConnectPolicy::public_web())), 2);
        assert!(closed(&mut second).await && closed(&mut third).await);
        assert_eq!(status(&path, "93.184.216.91:443").await, 403);
        let mut named = open_tunnel(&path, "web.swap.example:443").await.unwrap();
        assert!(echoes(&mut named).await);

        assert_eq!(switch.set(None), 1);
        assert!(closed(&mut named).await);
        assert_eq!(status(&path, "web.swap.example:443").await, 403);
        assert_eq!(status(&path, "93.184.216.90:443").await, 403);

        assert_eq!(
            switch.set(Some(
                HttpConnectPolicy::allowlist(["93.184.216.90"]).unwrap(),
            )),
            0
        );
        let mut back = open_tunnel(&path, "93.184.216.90:443").await.unwrap();
        assert!(echoes(&mut back).await);
        drop(back);

        let seen = settled(&records, 7).await;
        broker.shutdown().await.unwrap();
        use AccessDecision::{Allowed, Denied, Revoked};
        assert_eq!(
            seen,
            [
                ("93.184.216.90".to_string(), 443, Allowed),
                ("93.184.216.90".to_string(), 443, Denied),
                ("93.184.216.90".to_string(), 443, Revoked),
                ("93.184.216.91".to_string(), 443, Denied),
                ("93.184.216.91".to_string(), 443, Revoked),
                ("93.184.216.91".to_string(), 443, Revoked),
                ("web.swap.example".to_string(), 443, Revoked),
            ]
        );
    }

    #[tokio::test]
    async fn a_blocked_broker_refuses_everything_before_any_lookup_until_its_policy_opens() {
        let echo = echo_server().await;
        let _dial = TestDial::new(&["93.184.216.95:443"], echo);
        let _stalled = TestDns::new("stalled.blocked.example", None);
        let (mut broker, directory, records) = broker_with(None, EgressConfig::default()).await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");
        for target in [
            "stalled.blocked.example:443",
            "93.184.216.95:443",
            "169.254.169.254:80",
            "metadata.google.internal:80",
        ] {
            assert_eq!(status(&path, target).await, 403, "{target}");
        }
        let mut plain = UnixStream::connect(&path).await.unwrap();
        plain
            .write_all(b"GET http://93.184.216.95/ HTTP/1.1\r\nHost: 93.184.216.95\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        timeout(Duration::from_secs(2), plain.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert!(reply.starts_with("HTTP/1.1 405"), "{reply}");
        let mut garbled = UnixStream::connect(&path).await.unwrap();
        garbled
            .write_all(b"CONNECT 93.184.216.95:443 HTTP/9\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        timeout(Duration::from_secs(2), garbled.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
        assert!(records.lock().unwrap().is_empty());

        switch.set(Some(
            HttpConnectPolicy::allowlist(["93.184.216.95"]).unwrap(),
        ));
        let mut tunnel = open_tunnel(&path, "93.184.216.95:443").await.unwrap();
        assert!(echoes(&mut tunnel).await);
        switch.set(None);
        assert!(closed(&mut tunnel).await);
        assert_eq!(status(&path, "93.184.216.95:443").await, 403);

        assert_eq!(
            settled(&records, 1).await,
            [("93.184.216.95".to_string(), 443, AccessDecision::Revoked)]
        );
        assert_eq!(status(&path, "stalled.blocked.example:443").await, 403);
        broker.shutdown().await.unwrap();
        assert_eq!(records.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_broker_keeps_accepting_through_fd_pressure_and_aborted_clients() {
        for (code, pause) in [
            (libc::EMFILE, Some(Duration::from_millis(100))),
            (libc::ENFILE, Some(Duration::from_millis(100))),
            (libc::ECONNABORTED, Some(Duration::ZERO)),
            (libc::EBADF, None),
            (libc::EINVAL, None),
        ] {
            assert_eq!(
                accept_pause(&io::Error::from_raw_os_error(code)),
                pause,
                "{code}"
            );
        }
        assert_eq!(accept_pause(&io::Error::other("closed")), None);
    }

    #[tokio::test]
    async fn every_swap_takes_effect_for_the_next_connection() {
        let echo = echo_server().await;
        let _dial = TestDial::new(&["93.184.216.93:443", "93.184.216.94:443"], echo);
        let first = HttpConnectPolicy::allowlist(["93.184.216.93"]).unwrap();
        let second = HttpConnectPolicy::allowlist(["93.184.216.94"]).unwrap();
        let (mut broker, directory, _records) =
            broker_with(first.clone(), EgressConfig::default()).await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");
        for _ in 0..25 {
            switch.set(Some(first.clone()));
            assert_eq!(status(&path, "93.184.216.93:443").await, 200);
            assert_eq!(status(&path, "93.184.216.94:443").await, 403);
            switch.set(Some(second.clone()));
            assert_eq!(status(&path, "93.184.216.93:443").await, 403);
            assert_eq!(status(&path, "93.184.216.94:443").await, 200);
        }
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn no_tunnel_outlives_a_swap_storm_that_ends_denying_it() {
        let echo = echo_server().await;
        let _dial = TestDial::new(&["93.184.216.95:443", "93.184.216.96:443"], echo);
        let kept = HttpConnectPolicy::allowlist(["93.184.216.95"]).unwrap();
        let other = HttpConnectPolicy::allowlist(["93.184.216.96"]).unwrap();
        let both = HttpConnectPolicy::allowlist(["93.184.216.95", "93.184.216.96"]).unwrap();
        let (mut broker, directory, _records) =
            broker_with(both.clone(), EgressConfig::default()).await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");
        let storm = {
            let switch = switch.clone();
            let (kept, other, both) = (kept.clone(), other.clone(), both.clone());
            tokio::spawn(async move {
                for round in 0..400 {
                    switch.set(Some(match round % 3 {
                        0 => kept.clone(),
                        1 => other.clone(),
                        _ => both.clone(),
                    }));
                    tokio::task::yield_now().await;
                }
            })
        };
        let mut clients = JoinSet::new();
        for index in 0..MAX_CONNECTIONS {
            let path = path.clone();
            clients.spawn(async move {
                let target = if index % 2 == 0 {
                    "93.184.216.95:443"
                } else {
                    "93.184.216.96:443"
                };
                (target, open_tunnel(&path, target).await)
            });
        }
        let mut open = Vec::new();
        while let Some(joined) = clients.join_next().await {
            let (target, client) = joined.unwrap();
            if let Some(client) = client {
                open.push((target, client));
            }
        }
        storm.await.unwrap();
        switch.set(Some(kept));
        for (target, client) in &mut open {
            if *target == "93.184.216.96:443" {
                assert!(closed(client).await, "{target}");
            } else {
                let live = echoes(client).await;
                assert!(live || closed(client).await, "{target}");
            }
        }
        assert_eq!(status(&path, "93.184.216.96:443").await, 403);
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn settled_answers_once_every_tunnel_the_new_policy_refuses_has_closed() {
        let echo = echo_server().await;
        let _dial = TestDial::new(&["93.184.216.100:443", "93.184.216.101:443"], echo);
        let kept = HttpConnectPolicy::allowlist(["93.184.216.100"]).unwrap();
        let both = HttpConnectPolicy::allowlist(["93.184.216.100", "93.184.216.101"]).unwrap();
        let revoked = |records: &std::sync::Mutex<Vec<AccessRecord>>, host: &str| {
            records
                .lock()
                .unwrap()
                .iter()
                .filter(|record| record.host == host && record.decision == AccessDecision::Revoked)
                .count()
        };
        for _ in 0..20 {
            let (mut broker, directory, records) =
                broker_with(both.clone(), EgressConfig::default()).await;
            let switch = broker.policy();
            let path = directory.path().join("egress.sock");
            let mut refused = Vec::new();
            let mut allowed = Vec::new();
            for _ in 0..MAX_CONNECTIONS / 2 {
                refused.push(open_tunnel(&path, "93.184.216.101:443").await.unwrap());
                allowed.push(open_tunnel(&path, "93.184.216.100:443").await.unwrap());
            }
            timeout(Duration::from_secs(5), switch.settled())
                .await
                .unwrap();
            assert_eq!(switch.set(Some(kept.clone())), refused.len());
            timeout(Duration::from_secs(5), switch.settled())
                .await
                .unwrap();
            assert_eq!(revoked(&records, "93.184.216.101"), refused.len());
            assert_eq!(revoked(&records, "93.184.216.100"), 0);
            for client in &mut allowed {
                assert!(echoes(client).await);
            }
            assert_eq!(switch.set(None), allowed.len());
            timeout(Duration::from_secs(5), switch.settled())
                .await
                .unwrap();
            assert_eq!(revoked(&records, "93.184.216.100"), allowed.len());
            broker.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn settled_waits_only_for_tunnels_its_own_or_an_earlier_switch_closed() {
        let switch = PolicySwitch::detached();
        let target = |host: &str| Target::Name(EgressEndpoint::new(host, 443).unwrap());
        let open = |host: &str| {
            let target = target(host);
            let scope = AccessScope::new(None);
            scope.established();
            switch.tunnels.open(
                Box::new(move |policy| policy.is_some_and(|policy| policy.allows_target(&target))),
                &scope,
            )
        };
        let first = open("first.example");
        let second = open("second.example");
        let third = open("third.example");
        let pending = |settled: &mut Pin<Box<dyn Future<Output = ()> + Send>>| {
            let mut context = Context::from_waker(std::task::Waker::noop());
            settled.as_mut().poll(&mut context).is_pending()
        };
        assert_eq!(
            switch.set(Some(
                HttpConnectPolicy::allowlist(["second.example", "third.example"]).unwrap(),
            )),
            1
        );
        let mut by_first: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(switch.settled());
        assert_eq!(
            switch.set(Some(
                HttpConnectPolicy::allowlist(["third.example"]).unwrap(),
            )),
            1
        );
        let mut by_second: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(switch.settled());
        assert_eq!(switch.set(None), 1);
        let mut by_third: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(switch.settled());
        assert!(pending(&mut by_first));
        drop(first);
        timeout(Duration::from_secs(1), by_first).await.unwrap();
        assert!(pending(&mut by_second));
        drop(second);
        timeout(Duration::from_secs(1), by_second).await.unwrap();
        assert!(pending(&mut by_third));
        drop(third);
        timeout(Duration::from_secs(1), by_third).await.unwrap();
        assert_eq!(switch.set(None), 0);
        timeout(Duration::from_secs(1), switch.settled())
            .await
            .unwrap();
    }

    #[test]
    fn a_switch_counts_only_connections_it_closes_that_the_access_log_records_as_revoked() {
        let switch = PolicySwitch::detached();
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let scope = || {
            let records = records.clone();
            AccessScope::new(Some(Arc::new(move |record: AccessRecord| {
                records.lock().unwrap().push((record.host, record.decision));
            })))
        };
        let open = |scope: &AccessScope| switch.tunnels.open(Box::new(|_| false), scope);
        let pending = scope();
        let established = scope();
        established.established();
        let finished = scope();
        finished.established();
        let _tunnels = [open(&pending), open(&established), open(&finished)];
        finished.record("finished", 443, AccessDecision::Allowed);
        assert_eq!(switch.set(None), 1);
        assert_eq!(switch.set(None), 0);
        pending.record("pending", 443, AccessDecision::Denied);
        established.record("established", 443, AccessDecision::Allowed);
        assert_eq!(
            *records.lock().unwrap(),
            [
                ("finished".to_string(), AccessDecision::Allowed),
                ("pending".to_string(), AccessDecision::Denied),
                ("established".to_string(), AccessDecision::Revoked),
            ]
        );
    }

    #[tokio::test]
    async fn switching_to_open_mode_admits_its_larger_connection_limit_at_once() {
        let echo = echo_server().await;
        let _dial = TestDial::new(&["93.184.216.98:443"], echo);
        let _dns = TestDns::new(
            "limit.swap.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 98)]),
        );
        let (mut broker, directory, _records) = broker_with(
            HttpConnectPolicy::allowlist(["limit.swap.example"]).unwrap(),
            EgressConfig::default(),
        )
        .await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");
        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            held.push(open_tunnel(&path, "limit.swap.example:443").await.unwrap());
        }
        let mut waiting = UnixStream::connect(&path).await.unwrap();
        waiting
            .write_all(b"CONNECT limit.swap.example:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut status = [0u8; 12];
        assert!(
            timeout(Duration::from_millis(200), waiting.read_exact(&mut status))
                .await
                .is_err()
        );
        switch.set(Some(HttpConnectPolicy::public_web()));
        timeout(Duration::from_secs(1), waiting.read_exact(&mut status))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&status, b"HTTP/1.1 200");
        for client in &mut held {
            assert!(echoes(client).await);
        }
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn leaving_open_mode_closes_plain_http_proxy_connections() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !seen.ends_with(b"\r\n\r\n") {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(count) => seen.extend_from_slice(&buffer[..count]),
                        }
                    }
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nok")
                        .await;
                    let _ = socket.read(&mut buffer).await;
                });
            }
        });
        let _dial = TestDial::new(&["93.184.216.97:80"], upstream);
        let _dns = TestDns::new(
            "plain.swap.example",
            Some(vec![Ipv4Addr::new(93, 184, 216, 97)]),
        );
        let (mut broker, directory, records) =
            broker_with(HttpConnectPolicy::public_web(), EgressConfig::default()).await;
        let switch = broker.policy();
        let path = directory.path().join("egress.sock");
        let mut streaming = Vec::new();
        for _ in 0..2 {
            let mut client = UnixStream::connect(&path).await.unwrap();
            client
                .write_all(
                    b"GET http://plain.swap.example/ HTTP/1.1\r\nHost: plain.swap.example\r\n\r\n",
                )
                .await
                .unwrap();
            let mut response = Vec::new();
            let mut buffer = [0u8; 1024];
            while !response.ends_with(b"ok") {
                let count = timeout(Duration::from_secs(2), client.read(&mut buffer))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(count > 0);
                response.extend_from_slice(&buffer[..count]);
            }
            assert!(response.starts_with(b"HTTP/1.1 200"));
            streaming.push(client);
        }
        let mut kept = streaming.pop().unwrap();
        let mut cut = streaming.pop().unwrap();
        assert!(!closed(&mut kept).await);
        switch.set(Some(HttpConnectPolicy::public_web()));
        assert!(!closed(&mut kept).await);
        switch.set(Some(
            HttpConnectPolicy::allowlist(["plain.swap.example"]).unwrap(),
        ));
        assert!(closed(&mut cut).await);
        assert!(closed(&mut kept).await);
        let seen = settled(&records, 2).await;
        broker.shutdown().await.unwrap();
        assert_eq!(
            seen,
            [
                (
                    "plain.swap.example".to_string(),
                    80,
                    AccessDecision::Revoked
                ),
                (
                    "plain.swap.example".to_string(),
                    80,
                    AccessDecision::Revoked
                ),
            ]
        );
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
