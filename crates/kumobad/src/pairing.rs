use crate::host_tls::HostFiles;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{
    CertificateParams, CertificateSigningRequestParams, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::VecDeque,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

pub const CODE_PREFIX: &str = "kfp1.";
pub const TOKEN_LIFETIME_MS: u64 = 60 * 60 * 1000;
const CLIENT_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES: usize = 5;
const STORE_FILE: &str = "pairing-tokens.json";
const LOCK_FILE: &str = "pairing.lock";
const DEFAULT_NAME: &str = "kumobad-fleet";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Code {
    pub url: String,
    pub preview_url: Option<String>,
    pub fingerprint: String,
    pub pairing_token: String,
}

pub fn encode(code: &Code) -> String {
    let json = serde_json::to_vec(code).expect("a pairing code serializes");
    format!("{CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
}

#[cfg(test)]
pub fn decode(text: &str) -> Result<Code, String> {
    let encoded = text
        .trim()
        .strip_prefix(CODE_PREFIX)
        .ok_or("a pairing code starts with kfp1.")?;
    let json = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&json).map_err(|error| error.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn fingerprint(cert: &Path) -> Result<String, String> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let der = CertificateDer::from_pem_file(cert)
        .map_err(|error| format!("cannot read {}: {error}", cert.display()))?;
    Ok(hex(&sha2::Sha256::digest(der.as_ref())))
}

fn token_hash(token: &str) -> String {
    hex(&sha2::Sha256::digest(token.as_bytes()))
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Store {
    tokens: Vec<Stored>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    sha256: String,
    expires_at_ms: u64,
}

struct Locked {
    state_dir: PathBuf,
    _file: std::fs::File,
}

impl Locked {
    fn take(state_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(state_dir)
            .map_err(|error| format!("cannot create {}: {error}", state_dir.display()))?;
        let path = state_dir.join(LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!(
                "cannot lock {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            _file: file,
        })
    }

    fn load(&self, now_ms: u64) -> Result<Store, String> {
        let path = self.state_dir.join(STORE_FILE);
        let mut store: Store = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("{} is unreadable: {error}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        store.tokens.retain(|stored| stored.expires_at_ms > now_ms);
        Ok(store)
    }

    fn save(&self, store: &Store) -> Result<(), String> {
        let path = self.state_dir.join(STORE_FILE);
        let json = serde_json::to_vec_pretty(store).map_err(|error| error.to_string())?;
        crate::host::write_durably(&path, &json)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    }
}

pub fn now_ms() -> u64 {
    crate::service::now_ms()
}

pub fn issue(state_dir: &Path, now_ms: u64) -> Result<(String, u64), String> {
    let mut random = [0u8; 32];
    crate::preview::getrandom(&mut random).map_err(|error| error.to_string())?;
    let token = URL_SAFE_NO_PAD.encode(random);
    let expires_at_ms = now_ms + TOKEN_LIFETIME_MS;
    let locked = Locked::take(state_dir)?;
    let mut store = locked.load(now_ms)?;
    store.tokens.push(Stored {
        sha256: token_hash(&token),
        expires_at_ms,
    });
    locked.save(&store)?;
    Ok((token, expires_at_ms))
}

pub fn revoke_all(state_dir: &Path) -> Result<(), String> {
    let locked = Locked::take(state_dir)?;
    locked.save(&Store::default())
}

pub enum Redeemed<T> {
    Used(T),
    Unknown,
}

fn redeem<T>(
    state_dir: &Path,
    token: &str,
    now_ms: u64,
    spend: impl FnOnce() -> Result<T, Refusal>,
) -> Result<Redeemed<T>, Refusal> {
    let locked = Locked::take(state_dir).map_err(Refusal::Internal)?;
    let mut store = locked.load(now_ms).map_err(Refusal::Internal)?;
    let presented = token_hash(token);
    let found = store
        .tokens
        .iter()
        .position(|stored| bool::from(stored.sha256.as_bytes().ct_eq(presented.as_bytes())));
    let Some(index) = found else {
        return Ok(Redeemed::Unknown);
    };
    let value = spend()?;
    store.tokens.remove(index);
    locked.save(&store).map_err(Refusal::Internal)?;
    Ok(Redeemed::Used(value))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairRequest {
    pub pairing_token: String,
    pub csr: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paired {
    pub certificate: String,
    pub ca_certificate: String,
    pub token: String,
    pub host_id: String,
    pub name: String,
    pub not_after_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Locked(Duration),
    Token,
    Invalid(String),
    Internal(String),
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

struct Signed {
    certificate: String,
    ca_certificate: String,
    not_after_ms: u64,
}

fn sign(files: &HostFiles, csr: &str, name: &str) -> Result<Signed, Refusal> {
    let csr = CertificateSigningRequestParams::from_pem(csr).map_err(|_| {
        Refusal::Invalid(
            "csr is not a PEM certificate signing request with a valid signature".into(),
        )
    })?;
    let read = |path: PathBuf| {
        std::fs::read_to_string(&path)
            .map_err(|error| Refusal::Internal(format!("cannot read {}: {error}", path.display())))
    };
    let ca_certificate = read(files.client_ca())?;
    let ca_key = KeyPair::from_pem(&read(files.client_ca_key())?).map_err(|error| {
        Refusal::Internal(format!("{}: {error}", files.client_ca_key().display()))
    })?;
    let issuer = Issuer::from_ca_cert_pem(&ca_certificate, ca_key)
        .map_err(|error| Refusal::Internal(format!("{}: {error}", files.client_ca().display())))?;
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params.use_authority_key_identifier_extension = true;
    (params.not_before, params.not_after) = crate::host_tls::validity(CLIENT_LIFETIME);
    params.serial_number = Some(crate::host_tls::random_serial().map_err(Refusal::Internal)?);
    let not_after_ms = u64::try_from(params.not_after.unix_timestamp())
        .unwrap_or_default()
        .saturating_mul(1000);
    let certificate = params
        .signed_by(&csr.public_key, &issuer)
        .map_err(|error| Refusal::Invalid(format!("cannot sign that key: {error}")))?;
    Ok(Signed {
        certificate: certificate.pem(),
        ca_certificate,
        not_after_ms,
    })
}

pub struct Pairing {
    files: HostFiles,
    state_dir: PathBuf,
    failures: Mutex<VecDeque<Instant>>,
}

impl Pairing {
    pub fn new(files: HostFiles, state_dir: PathBuf) -> Self {
        Self {
            files,
            state_dir,
            failures: Mutex::new(VecDeque::new()),
        }
    }

    fn locked_out(&self, now: Instant) -> Option<Duration> {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        while failures
            .front()
            .is_some_and(|failed| now.saturating_duration_since(*failed) >= FAILURE_WINDOW)
        {
            failures.pop_front();
        }
        (failures.len() >= MAX_FAILURES)
            .then(|| FAILURE_WINDOW.saturating_sub(now.saturating_duration_since(failures[0])))
    }

    fn failed(&self, now: Instant) {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(now);
    }

    pub fn pair(
        &self,
        request: &PairRequest,
        token: &[u8],
        host_id: &str,
        now: Instant,
        now_ms: u64,
    ) -> Result<Paired, Refusal> {
        if let Some(wait) = self.locked_out(now) {
            return Err(Refusal::Locked(wait));
        }
        let name = request.name.as_deref().unwrap_or(DEFAULT_NAME);
        if !valid_name(name) {
            return Err(Refusal::Invalid(
                "name must be 1 to 64 letters, digits, `-`, `_` or `.`".into(),
            ));
        }
        let token = String::from_utf8(token.to_vec())
            .map_err(|_| Refusal::Internal("the bearer token is not text".into()))?;
        match redeem(&self.state_dir, &request.pairing_token, now_ms, || {
            sign(&self.files, &request.csr, name)
        })? {
            Redeemed::Unknown => {
                self.failed(now);
                Err(Refusal::Token)
            }
            Redeemed::Used(signed) => Ok(Paired {
                certificate: signed.certificate,
                ca_certificate: signed.ca_certificate,
                token,
                host_id: host_id.to_string(),
                name: name.to_string(),
                not_after_ms: signed.not_after_ms,
            }),
        }
    }
}

#[cfg(test)]
pub mod testing {
    use rcgen::{CertificateParams, KeyPair};

    pub fn csr(name: &str) -> (String, KeyPair) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        let csr = params.serialize_request(&key).unwrap();
        (csr.pem().unwrap(), key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (tempfile::TempDir, HostFiles, PathBuf, Pairing) {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        crate::host_tls::init(&files, &["box".into()], &[], false).unwrap();
        let state = home.path().join("state");
        let pairing = Pairing::new(files.clone(), state.clone());
        (home, files, state, pairing)
    }

    fn request(token: &str, csr: &str) -> PairRequest {
        PairRequest {
            pairing_token: token.into(),
            csr: csr.into(),
            name: Some("fleet-a".into()),
        }
    }

    const BEARER: &[u8] = b"0123456789abcdef0123456789abcdef";

    #[test]
    fn a_code_round_trips_and_names_the_certificate_it_pins() {
        let (_home, files, _, _) = host();
        let code = Code {
            url: "https://box:7788".into(),
            preview_url: Some("https://box:7789".into()),
            fingerprint: fingerprint(&files.server_cert()).unwrap(),
            pairing_token: "t".into(),
        };
        let text = encode(&code);
        assert!(text.starts_with("kfp1."));
        assert!(!text.contains(['+', '/', '=']));
        assert_eq!(decode(&text), Ok(code.clone()));
        assert_eq!(code.fingerprint.len(), 64);
        assert!(decode("kfp2.e30").is_err());
    }

    #[test]
    fn a_token_pairs_once_and_the_store_keeps_only_its_hash() {
        let (_home, _files, state, pairing) = host();
        let now = now_ms();
        let (token, expires) = issue(&state, now).unwrap();
        assert_eq!(expires, now + 3_600_000);
        let stored = std::fs::read_to_string(state.join(STORE_FILE)).unwrap();
        assert!(!stored.contains(&token), "{stored}");
        assert!(stored.contains(&token_hash(&token)));
        let (csr, _) = testing::csr("ignored");
        let paired = pairing
            .pair(&request(&token, &csr), BEARER, "h1", Instant::now(), now)
            .unwrap();
        assert_eq!(paired.token.as_bytes(), BEARER);
        assert_eq!(
            (paired.host_id.as_str(), paired.name.as_str()),
            ("h1", "fleet-a")
        );
        assert!(paired.certificate.contains("BEGIN CERTIFICATE"));
        let replay = pairing.pair(&request(&token, &csr), BEARER, "h1", Instant::now(), now);
        assert_eq!(replay, Err(Refusal::Token));
    }

    #[test]
    fn an_expired_token_is_refused() {
        let (_home, _files, state, pairing) = host();
        let issued = now_ms();
        let (token, expires) = issue(&state, issued).unwrap();
        let (csr, _) = testing::csr("x");
        let late = pairing.pair(&request(&token, &csr), BEARER, "h", Instant::now(), expires);
        assert_eq!(late, Err(Refusal::Token));
    }

    #[test]
    fn a_bad_csr_leaves_the_token_for_a_retry() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let (csr, _) = testing::csr("x");
        let tampered = {
            use rustls::pki_types::{CertificateSigningRequestDer, pem::PemObject};
            let mut der = CertificateSigningRequestDer::from_pem_slice(csr.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec();
            let last = der.len() - 1;
            der[last] ^= 0x55;
            let body = base64::engine::general_purpose::STANDARD.encode(der);
            let lines: Vec<&str> = body
                .as_bytes()
                .chunks(64)
                .map(|line| std::str::from_utf8(line).unwrap())
                .collect();
            format!(
                "-----BEGIN CERTIFICATE REQUEST-----\n{}\n-----END CERTIFICATE REQUEST-----\n",
                lines.join("\n")
            )
        };
        for bad in ["not pem", tampered.as_str()] {
            let refused =
                pairing.pair(&request(&token, bad), BEARER, "h", Instant::now(), now_ms());
            assert!(matches!(refused, Err(Refusal::Invalid(_))), "{refused:?}");
        }
        let named = PairRequest {
            name: Some("has space".into()),
            ..request(&token, &csr)
        };
        assert!(matches!(
            pairing.pair(&named, BEARER, "h", Instant::now(), now_ms()),
            Err(Refusal::Invalid(_))
        ));
        assert!(
            pairing
                .pair(
                    &request(&token, &csr),
                    BEARER,
                    "h",
                    Instant::now(),
                    now_ms()
                )
                .is_ok()
        );
    }

    #[test]
    fn repeated_wrong_tokens_lock_pairing_for_a_minute() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let (csr, _) = testing::csr("x");
        let start = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert_eq!(
                pairing.pair(&request("guess", &csr), BEARER, "h", start, now_ms()),
                Err(Refusal::Token)
            );
        }
        let locked = pairing.pair(&request(&token, &csr), BEARER, "h", start, now_ms());
        assert_eq!(locked, Err(Refusal::Locked(FAILURE_WINDOW)));
        let later = start + FAILURE_WINDOW;
        assert!(
            pairing
                .pair(&request(&token, &csr), BEARER, "h", later, now_ms())
                .is_ok()
        );
    }

    #[test]
    fn concurrent_redemptions_of_one_token_pair_once() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let pairing = std::sync::Arc::new(pairing);
        let results: Vec<_> = (0..8)
            .map(|_| {
                let (pairing, token) = (pairing.clone(), token.clone());
                std::thread::spawn(move || {
                    let (csr, _) = testing::csr("x");
                    pairing
                        .pair(
                            &request(&token, &csr),
                            BEARER,
                            "h",
                            Instant::now(),
                            now_ms(),
                        )
                        .is_ok()
                })
            })
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|paired| **paired).count(), 1);
    }

    #[test]
    fn revoking_drops_every_outstanding_token() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        revoke_all(&state).unwrap();
        let (csr, _) = testing::csr("x");
        assert_eq!(
            pairing.pair(
                &request(&token, &csr),
                BEARER,
                "h",
                Instant::now(),
                now_ms()
            ),
            Err(Refusal::Token)
        );
    }
}

#[cfg(test)]
mod listener_tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper_util::rt::TokioIo;
    use rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
    };
    use std::{collections::HashMap, ffi::OsString, net::SocketAddr, sync::Arc};

    struct Host {
        _daemon: crate::testing::Daemon,
        home: tempfile::TempDir,
        files: HostFiles,
        api: SocketAddr,
        preview: SocketAddr,
        socket: PathBuf,
        service: Arc<crate::service::Service>,
    }

    async fn running_host() -> Host {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        crate::host_tls::init(&files, &["localhost".into()], &[], false).unwrap();
        let socket = home.path().join("kumobad.sock");
        let env: HashMap<&str, OsString> = HashMap::from([
            ("KUMOBAD_LISTEN", "127.0.0.1:0".into()),
            ("KUMOBAD_PREVIEW_LISTEN", "127.0.0.1:0".into()),
            ("KUMOBAD_SOCKET", socket.clone().into()),
        ]);
        let network = crate::listen::network(
            &crate::listen::KUMOBAD,
            |name| env.get(name).cloned(),
            home.path(),
        )
        .unwrap();
        let listening = crate::listen::prepare(network)
            .unwrap()
            .bind()
            .await
            .unwrap();
        assert!(listening.pairing);
        assert_eq!(listening.tls, Some("mutual"));
        let [api, preview] = listening.addresses().map(Option::unwrap);
        service.set_pairing(Pairing::new(files.clone(), home.path().join("state")));
        let _serving = listening.serve(
            Arc::new(crate::http::Api {
                service: service.clone(),
                tokens: Arc::new(crate::tokens::Tokens::fixed(b"token")),
            }),
            crate::listen::Limits::default(),
        );
        Host {
            _daemon: daemon,
            home,
            files,
            api,
            preview,
            socket,
            service,
        }
    }

    impl Host {
        fn client(&self, identity: Option<(&str, &str)>) -> Arc<ClientConfig> {
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from_pem_file(self.files.server_cert()).unwrap())
                .unwrap();
            let builder = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots);
            let mut config = match identity {
                Some((chain, key)) => builder
                    .with_client_auth_cert(
                        CertificateDer::pem_slice_iter(chain.as_bytes())
                            .collect::<Result<_, _>>()
                            .unwrap(),
                        PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
                    )
                    .unwrap(),
                None => builder.with_no_client_auth(),
            };
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(config)
        }

        fn code(&self) -> Code {
            self.code_issued_at(now_ms())
        }

        fn code_issued_at(&self, issued_ms: u64) -> Code {
            let state = self.home.path().join("state");
            let (token, _) = issue(&state, issued_ms).unwrap();
            let text = encode(&Code {
                url: format!("https://localhost:{}", self.api.port()),
                preview_url: None,
                fingerprint: fingerprint(&self.files.server_cert()).unwrap(),
                pairing_token: token,
            });
            decode(&text).unwrap()
        }
    }

    struct Reply {
        status: u16,
        retry_after: Option<String>,
        body: serde_json::Value,
        closes: bool,
    }

    async fn send<S>(
        stream: S,
        method: &str,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
        tokio::spawn(connection);
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = sender
            .send_request(
                request
                    .body(Full::new(Bytes::from(body.to_string())))
                    .unwrap(),
            )
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let retry_after = header(hyper::header::RETRY_AFTER);
        let closes = header(hyper::header::CONNECTION).as_deref() == Some("close");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Ok(Reply {
            status,
            retry_after,
            body: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            closes,
        })
    }

    async fn tls(
        address: SocketAddr,
        config: Arc<ClientConfig>,
    ) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String> {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        tokio_rustls::TlsConnector::from(config)
            .connect(ServerName::try_from("localhost").unwrap(), stream)
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(
        address: SocketAddr,
        config: Arc<ClientConfig>,
        method: &str,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, String> {
        let stream = tls(address, config).await?;
        send(stream, method, path, body, headers).await
    }

    const BEARER: (&str, &str) = ("authorization", "Bearer token");

    fn pair_body(token: &str, csr: &str) -> String {
        serde_json::json!({"pairingToken": token, "csr": csr, "name": "fleet-a"}).to_string()
    }

    #[tokio::test]
    async fn without_a_client_certificate_a_connection_may_only_pair() {
        let host = running_host().await;
        let anonymous = host.client(None);
        let link = host
            .service
            .preview_key
            .sign(&crate::preview::PreviewClaims {
                sandbox_id: "missing".into(),
                port: 8080,
                exp_ms: now_ms() + 60_000,
                host_view: false,
                view: false,
                access: crate::preview::Access::default(),
            });
        let preview_path = format!("/v1/preview/{link}/");
        let upgrade = [
            ("connection", "upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            BEARER,
        ];
        for (method, path, headers) in [
            ("GET", "/healthz", &[][..]),
            ("GET", "/v1/images", &[BEARER][..]),
            ("GET", "/v1/info", &[BEARER][..]),
            ("POST", "/v1/sandboxes", &[BEARER][..]),
            ("GET", preview_path.as_str(), &[][..]),
            ("GET", "/v1/sandboxes/missing/shell", &upgrade[..]),
            ("GET", "/v1/pair", &[][..]),
            ("PUT", "/v1/pair", &[][..]),
            ("POST", "/v1/pair/", &[][..]),
        ] {
            let reply = call(host.api, anonymous.clone(), method, path, "{}", headers)
                .await
                .unwrap();
            assert_eq!(reply.status, 403, "{method} {path}: {}", reply.body);
            assert!(
                reply.body["message"]
                    .as_str()
                    .unwrap()
                    .contains("only call POST /v1/pair"),
                "{method} {path}: {}",
                reply.body
            );
            assert!(reply.closes, "{method} {path} kept the connection");
        }
        let (csr, _) = testing::csr("x");
        let guess = call(
            host.api,
            anonymous.clone(),
            "POST",
            "/v1/pair",
            &pair_body("guess", &csr),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            (guess.status, guess.body["error"].as_str()),
            (403, Some("forbidden"))
        );
        assert!(guess.closes);
        let preview = call(host.preview, anonymous, "GET", "/healthz", "", &[])
            .await
            .unwrap();
        assert_eq!(preview.status, 200);
    }

    #[tokio::test]
    async fn a_pairing_code_pins_the_served_certificate_and_its_token_opens_the_api_once() {
        let host = running_host().await;
        let code = host.code();
        let anonymous = host.client(None);
        let stream = tls(host.api, anonymous.clone()).await.unwrap();
        let served = stream.get_ref().1.peer_certificates().unwrap()[0].clone();
        assert_eq!(
            hex(&sha2::Sha256::digest(served.as_ref())),
            code.fingerprint
        );
        let (csr, key) = testing::csr("fleet");
        let paired = send(
            stream,
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &csr),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(paired.status, 200, "{}", paired.body);
        assert!(paired.closes);
        assert_eq!(paired.body["token"], "token");
        assert_eq!(paired.body["hostId"], host.service.host_id());
        assert_eq!(
            paired.body["caCertificate"],
            std::fs::read_to_string(host.files.client_ca()).unwrap()
        );
        let certificate = paired.body["certificate"].as_str().unwrap().to_string();
        let key = key.serialize_pem();
        let identified = host.client(Some((&certificate, &key)));
        for (headers, status) in [(&[BEARER][..], 200), (&[][..], 401)] {
            let reply = call(
                host.api,
                identified.clone(),
                "GET",
                "/v1/images",
                "",
                headers,
            )
            .await
            .unwrap();
            assert_eq!(reply.status, status, "{}", reply.body);
        }
        let stale = host.code_issued_at(now_ms() - TOKEN_LIFETIME_MS);
        let (fresh, _) = testing::csr("fleet");
        let expired = call(
            host.api,
            anonymous.clone(),
            "POST",
            "/v1/pair",
            &pair_body(&stale.pairing_token, &fresh),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(expired.status, 403, "{}", expired.body);
        let (again, _) = testing::csr("fleet");
        let replay = call(
            host.api,
            anonymous,
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &again),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(replay.status, 403, "{}", replay.body);
    }

    #[tokio::test]
    async fn certificates_the_host_ca_did_not_issue_fail_the_handshake() {
        let host = running_host().await;
        let code = host.code();
        let (csr, leaf_key) = testing::csr("fleet");
        let paired = call(
            host.api,
            host.client(None),
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &csr),
            &[],
        )
        .await
        .unwrap();
        let leaf = paired.body["certificate"].as_str().unwrap().to_string();
        let leaf_key_pem = leaf_key.serialize_pem();
        let issued = host.client(Some((&leaf, &leaf_key_pem)));
        let control = call(host.api, issued, "GET", "/v1/images", "", &[BEARER])
            .await
            .unwrap();
        assert_eq!(
            control.status, 200,
            "the issued certificate itself must work"
        );

        let stranger = crate::tls::testing::Authority::new("another CA").client();
        let foreign = host.client(Some((&stranger.pem, &stranger.key_pem)));
        let refused = call(host.api, foreign, "GET", "/v1/images", "", &[BEARER]).await;
        assert!(
            refused.is_err(),
            "a certificate from another CA was let in, as an anonymous pairing connection or otherwise"
        );

        let issuer = Issuer::from_ca_cert_pem(&leaf, leaf_key).unwrap();
        let child_key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "child");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let child = params.signed_by(&child_key, &issuer).unwrap();
        let chain = format!("{}{leaf}", child.pem());
        let child_key = child_key.serialize_pem();
        let chained = host.client(Some((&chain, &child_key)));
        let refused = call(host.api, chained, "GET", "/v1/images", "", &[BEARER]).await;
        assert!(
            refused.is_err(),
            "a certificate signed by a paired fleet got in"
        );
    }

    #[tokio::test]
    async fn failed_pairing_attempts_are_limited_and_the_socket_is_not_gated() {
        let host = running_host().await;
        let code = host.code();
        let (csr, _) = testing::csr("x");
        for _ in 0..MAX_FAILURES {
            let reply = call(
                host.api,
                host.client(None),
                "POST",
                "/v1/pair",
                &pair_body("guess", &csr),
                &[],
            )
            .await
            .unwrap();
            assert_eq!(reply.status, 403);
        }
        let locked = call(
            host.api,
            host.client(None),
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &csr),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            (locked.status, locked.body["error"].as_str()),
            (429, Some("rate_limited"))
        );
        let wait: u64 = locked.retry_after.unwrap().parse().unwrap();
        assert!((1..=60).contains(&wait), "{wait}");
        let socket = tokio::net::UnixStream::connect(&host.socket).await.unwrap();
        let images = send(socket, "GET", "/v1/images", "", &[BEARER])
            .await
            .unwrap();
        assert_eq!(images.status, 200);
    }
}
