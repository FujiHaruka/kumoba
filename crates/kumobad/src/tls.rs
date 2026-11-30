use rustls::{
    RootCertStore, ServerConfig,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};
use std::{
    path::PathBuf,
    sync::{Arc, PoisonError, RwLock},
};
use tokio_rustls::TlsAcceptor;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    pub prefix: &'static str,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub client_ca: Option<PathBuf>,
    pub pairing: bool,
}

pub fn files(
    prefix: &'static str,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    client_ca: Option<PathBuf>,
) -> Result<Option<TlsFiles>, String> {
    match (cert, key) {
        (Some(cert), Some(key)) => Ok(Some(TlsFiles {
            prefix,
            cert,
            key,
            client_ca,
            pairing: false,
        })),
        (Some(_), None) => Err(format!(
            "{prefix}_TLS_CERT is set without {prefix}_TLS_KEY: set both to serve TLS"
        )),
        (None, Some(_)) => Err(format!(
            "{prefix}_TLS_KEY is set without {prefix}_TLS_CERT: set both to serve TLS"
        )),
        (None, None) if client_ca.is_some() => Err(format!(
            "{prefix}_TLS_CLIENT_CA needs TLS: set {prefix}_TLS_CERT and {prefix}_TLS_KEY too"
        )),
        (None, None) => Ok(None),
    }
}

#[derive(Clone)]
pub struct Acceptors {
    pub api: TlsAcceptor,
    pub preview: TlsAcceptor,
    pub mutual: bool,
    pub pairing: bool,
    pub client_ca: Arc<Vec<CertificateDer<'static>>>,
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn certificates(path: &PathBuf, variable: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certificates = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| format!("cannot read {variable} {}: {error}", path.display()))?;
    if certificates.is_empty() {
        return Err(format!(
            "{variable} {} holds no PEM certificate",
            path.display()
        ));
    }
    Ok(certificates)
}

fn config(
    files: &TlsFiles,
    client_ca: Option<&RootCertStore>,
    pairing: bool,
) -> Result<Arc<ServerConfig>, String> {
    let prefix = files.prefix;
    let chain = certificates(&files.cert, &format!("{prefix}_TLS_CERT"))?;
    let key = PrivateKeyDer::from_pem_file(&files.key).map_err(|error| {
        format!(
            "cannot read a PEM private key from {prefix}_TLS_KEY {}: {error}",
            files.key.display()
        )
    })?;
    let builder = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?;
    let builder = match client_ca {
        Some(roots) => {
            let verifier =
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider());
            let verifier = if pairing {
                verifier.allow_unauthenticated()
            } else {
                verifier
            };
            builder.with_client_cert_verifier(
                verifier
                    .build()
                    .map_err(|error| format!("invalid {prefix}_TLS_CLIENT_CA: {error}"))?,
            )
        }
        None => builder.with_no_client_auth(),
    };
    let mut config = builder.with_single_cert(chain, key).map_err(|error| {
        format!("{prefix}_TLS_CERT and {prefix}_TLS_KEY do not form a usable pair: {error}")
    })?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub fn load(files: &TlsFiles) -> Result<Acceptors, String> {
    let prefix = files.prefix;
    let (client_ca, loaded) = match &files.client_ca {
        Some(path) => {
            let loaded = certificates(path, &format!("{prefix}_TLS_CLIENT_CA"))?;
            let mut roots = RootCertStore::empty();
            for certificate in &loaded {
                roots.add(certificate.clone()).map_err(|error| {
                    format!("invalid {prefix}_TLS_CLIENT_CA {}: {error}", path.display())
                })?;
            }
            (Some(roots), loaded)
        }
        None => (None, Vec::new()),
    };
    Ok(Acceptors {
        api: TlsAcceptor::from(config(files, client_ca.as_ref(), files.pairing)?),
        preview: TlsAcceptor::from(config(files, None, false)?),
        mutual: client_ca.is_some(),
        pairing: files.pairing && client_ca.is_some(),
        client_ca: Arc::new(loaded),
    })
}

pub struct Tls {
    files: TlsFiles,
    acceptors: RwLock<Acceptors>,
}

impl Tls {
    pub fn open(files: TlsFiles) -> Result<Self, String> {
        let acceptors = load(&files)?;
        Ok(Self {
            files,
            acceptors: RwLock::new(acceptors),
        })
    }

    pub fn acceptors(&self) -> Acceptors {
        self.acceptors
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn reload(&self) -> Result<(), String> {
        let acceptors = load(&self.files)?;
        *self
            .acceptors
            .write()
            .unwrap_or_else(PoisonError::into_inner) = acceptors;
        Ok(())
    }
}

#[cfg(test)]
pub mod testing {
    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, KeyUsagePurpose, SanType,
    };
    use rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    use std::{path::Path, sync::Arc};

    pub struct Authority(CertifiedIssuer<'static, KeyPair>);

    pub struct Leaf {
        pub pem: String,
        pub key_pem: String,
        der: CertificateDer<'static>,
        key_der: Vec<u8>,
    }

    impl Authority {
        pub fn new(name: &str) -> Self {
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params.distinguished_name.push(DnType::CommonName, name);
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            Self(CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap())
        }

        pub fn pem(&self) -> String {
            self.0.pem()
        }

        pub fn leaf(&self, usage: ExtendedKeyUsagePurpose) -> Leaf {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
            params
                .subject_alt_names
                .push(SanType::IpAddress([127, 0, 0, 1].into()));
            params.distinguished_name.push(DnType::CommonName, "kumoba");
            params.extended_key_usages = vec![usage];
            params.use_authority_key_identifier_extension = true;
            let cert = params.signed_by(&key, &self.0).unwrap();
            Leaf {
                pem: cert.pem(),
                key_pem: key.serialize_pem(),
                der: cert.der().clone(),
                key_der: key.serialize_der(),
            }
        }

        pub fn server(&self) -> Leaf {
            self.leaf(ExtendedKeyUsagePurpose::ServerAuth)
        }

        pub fn client(&self) -> Leaf {
            self.leaf(ExtendedKeyUsagePurpose::ClientAuth)
        }

        pub fn client_config(&self, identity: Option<&Leaf>) -> Arc<ClientConfig> {
            let mut roots = RootCertStore::empty();
            roots.add(self.0.der().clone()).unwrap();
            let builder = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots);
            let mut config = match identity {
                Some(leaf) => builder
                    .with_client_auth_cert(
                        vec![leaf.der.clone()],
                        PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf.key_der.clone())),
                    )
                    .unwrap(),
                None => builder.with_no_client_auth(),
            };
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(config)
        }
    }

    pub fn write(dir: &Path, name: &str, contents: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::{TlsFiles, files, load, testing::*};
    use std::path::PathBuf;

    #[test]
    fn cert_and_key_come_as_a_pair() {
        let some = |name: &str| Some(PathBuf::from(name));
        let files = |cert, key, ca| files("KUMOBAD", cert, key, ca);
        assert_eq!(files(None, None, None), Ok(None));
        assert_eq!(
            files(some("c.pem"), some("k.pem"), some("ca.pem")),
            Ok(Some(TlsFiles {
                prefix: "KUMOBAD",
                cert: "c.pem".into(),
                key: "k.pem".into(),
                client_ca: Some("ca.pem".into()),
                pairing: false,
            }))
        );
        let missing_key = files(some("c.pem"), None, None).unwrap_err();
        assert!(missing_key.contains("KUMOBAD_TLS_KEY"), "{missing_key}");
        let missing_cert = files(None, some("k.pem"), None).unwrap_err();
        assert!(missing_cert.contains("KUMOBAD_TLS_CERT"), "{missing_cert}");
        let ca_alone = files(None, None, some("ca.pem")).unwrap_err();
        assert!(
            ca_alone.contains("KUMOBAD_TLS_CERT") && ca_alone.contains("KUMOBAD_TLS_KEY"),
            "{ca_alone}"
        );
    }

    #[test]
    fn unreadable_or_mismatched_files_name_their_variable() {
        let dir = tempfile::tempdir().unwrap();
        let authority = Authority::new("test CA");
        let server = authority.server();
        let other = authority.server();
        let cert = write(dir.path(), "cert.pem", &server.pem);
        let key = write(dir.path(), "key.pem", &server.key_pem);
        let empty = write(dir.path(), "empty.pem", "");
        let error = |files: TlsFiles| load(&files).err().unwrap();
        let plain = |cert: &PathBuf, key: &PathBuf| TlsFiles {
            prefix: "KUMOBAD",
            cert: cert.clone(),
            key: key.clone(),
            client_ca: None,
            pairing: false,
        };
        assert!(error(plain(&dir.path().join("nope.pem"), &key)).contains("KUMOBAD_TLS_CERT"));
        assert!(error(plain(&empty, &key)).contains("KUMOBAD_TLS_CERT"));
        assert!(error(plain(&cert, &empty)).contains("KUMOBAD_TLS_KEY"));
        let other_key = write(dir.path(), "other.pem", &other.key_pem);
        assert!(error(plain(&cert, &other_key)).contains("do not form a usable pair"));
        let mut bad_ca = plain(&cert, &key);
        bad_ca.client_ca = Some(empty);
        assert!(error(bad_ca).contains("KUMOBAD_TLS_CLIENT_CA"));
        let mut good = plain(&cert, &key);
        assert!(!load(&good).unwrap().mutual);
        good.client_ca = Some(write(dir.path(), "ca.pem", &authority.pem()));
        assert!(load(&good).unwrap().mutual);
    }
}
