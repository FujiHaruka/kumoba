use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType, SerialNumber,
};
use serde::{Deserialize, Serialize};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

pub const DEFAULT_HOST_LISTEN: &str = "0.0.0.0:7788";
pub const DEFAULT_HOST_PREVIEW_LISTEN: &str = "0.0.0.0:7789";
const SERVER_LIFETIME: Duration = Duration::from_secs(825 * 24 * 60 * 60);
const CA_LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);
const CLOCK_SKEW: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFiles {
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostConfig {
    pub address: String,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Initialized {
    pub config: HostConfig,
    pub created: bool,
}

impl HostFiles {
    pub fn in_home(home: &Path) -> Self {
        Self {
            dir: home.join("tls"),
        }
    }

    pub fn server_cert(&self) -> PathBuf {
        self.dir.join("server.pem")
    }

    pub fn server_key(&self) -> PathBuf {
        self.dir.join("server.key")
    }

    pub fn client_ca(&self) -> PathBuf {
        self.dir.join("client-ca.pem")
    }

    pub fn client_ca_key(&self) -> PathBuf {
        self.dir.join("client-ca.key")
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("host.json")
    }

    fn all(&self) -> [PathBuf; 5] {
        [
            self.server_cert(),
            self.server_key(),
            self.client_ca(),
            self.client_ca_key(),
            self.config_path(),
        ]
    }

    pub fn configured(&self) -> bool {
        self.config_path().exists()
    }

    pub fn config(&self) -> Result<HostConfig, String> {
        let path = self.config_path();
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_json::from_str(&text).map_err(|error| {
            format!(
                "{} is not a kumobad host file ({error}); rerun kumobad host init --force",
                path.display()
            )
        })
    }

    pub fn tls_files(&self) -> crate::tls::TlsFiles {
        crate::tls::TlsFiles {
            prefix: "KUMOBAD",
            cert: self.server_cert(),
            key: self.server_key(),
            client_ca: Some(self.client_ca()),
            pairing: true,
        }
    }
}

fn valid_dns_name(name: &str) -> bool {
    (1..=253).contains(&name.len())
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

pub fn parse_address(address: &str) -> Result<String, String> {
    let address = address.trim();
    let unbracketed = address
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(address);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if valid_dns_name(address) {
        return Ok(address.to_ascii_lowercase());
    }
    Err(format!(
        "--address {address:?} is neither an IP address nor a host name"
    ))
}

pub fn hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0)?;
    let name = std::str::from_utf8(&buffer[..end]).ok()?;
    valid_dns_name(name).then(|| name.to_ascii_lowercase())
}

pub fn known_names() -> Vec<String> {
    let mut names: Vec<String> = hostname().into_iter().collect();
    names.extend(
        kumoba::local_ipv4_addresses()
            .unwrap_or_default()
            .into_iter()
            .filter(|ip| !ip.is_loopback() && !ip.is_link_local())
            .map(|ip| ip.to_string()),
    );
    names
}

fn names_for(requested: &[String], known: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for name in
        requested
            .iter()
            .chain(known)
            .map(String::as_str)
            .chain(["localhost", "127.0.0.1", "::1"])
    {
        if !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn san(name: &str) -> Result<SanType, String> {
    match name.parse::<IpAddr>() {
        Ok(ip) => Ok(SanType::IpAddress(ip)),
        Err(_) => name
            .to_string()
            .try_into()
            .map(SanType::DnsName)
            .map_err(|error| format!("cannot put {name} in a certificate: {error}")),
    }
}

pub fn validity(lifetime: Duration) -> (time::OffsetDateTime, time::OffsetDateTime) {
    let now = time::OffsetDateTime::now_utc();
    (now - CLOCK_SKEW, now + lifetime)
}

pub fn random_serial() -> Result<SerialNumber, String> {
    let mut serial = [0u8; 16];
    crate::preview::getrandom(&mut serial).map_err(|error| error.to_string())?;
    serial[0] &= 0x7f;
    Ok(SerialNumber::from_slice(&serial))
}

fn server_certificate(config: &HostConfig) -> Result<(String, String), String> {
    let key = KeyPair::generate().map_err(|error| error.to_string())?;
    let mut params = CertificateParams::default();
    params.subject_alt_names = config
        .names
        .iter()
        .map(|name| san(name))
        .collect::<Result<_, _>>()?;
    params
        .distinguished_name
        .push(DnType::CommonName, config.address.as_str());
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (params.not_before, params.not_after) = validity(SERVER_LIFETIME);
    params.serial_number = Some(random_serial()?);
    let cert = params
        .self_signed(&key)
        .map_err(|error| error.to_string())?;
    Ok((cert.pem(), key.serialize_pem()))
}

fn client_authority(config: &HostConfig) -> Result<(String, String), String> {
    let key = KeyPair::generate().map_err(|error| error.to_string())?;
    let mut params = CertificateParams::default();
    params.distinguished_name.push(
        DnType::CommonName,
        format!("kumobad client CA for {}", config.address),
    );
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    (params.not_before, params.not_after) = validity(CA_LIFETIME);
    params.serial_number = Some(random_serial()?);
    let cert = params
        .self_signed(&key)
        .map_err(|error| error.to_string())?;
    Ok((cert.pem(), key.serialize_pem()))
}

fn write(path: &Path, contents: &str) -> Result<(), String> {
    crate::host::write_durably(path, contents.as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))
}

fn beside(dir: &Path, suffix: &str) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    dir.with_file_name(name)
}

fn io(what: &str, path: &Path) -> impl FnOnce(std::io::Error) -> String {
    let path = path.display().to_string();
    let what = what.to_string();
    move |error| format!("cannot {what} {path}: {error}")
}

fn sync_parent(dir: &Path) -> Result<(), String> {
    let parent = dir.parent().unwrap_or(Path::new("."));
    std::fs::File::open(parent)
        .and_then(|parent| parent.sync_all())
        .map_err(io("sync", parent))
}

fn recover(files: &HostFiles) -> Result<(), String> {
    let (staged, previous) = (beside(&files.dir, ".new"), beside(&files.dir, ".old"));
    if !files.dir.exists() && previous.exists() {
        std::fs::rename(&previous, &files.dir).map_err(io("restore", &previous))?;
        sync_parent(&files.dir)?;
    }
    for leftover in [staged, previous] {
        if leftover.exists() {
            std::fs::remove_dir_all(&leftover).map_err(io("remove", &leftover))?;
        }
    }
    Ok(())
}

fn replace(files: &HostFiles, contents: [(PathBuf, String); 5]) -> Result<(), String> {
    let staged = HostFiles {
        dir: beside(&files.dir, ".new"),
    };
    let previous = beside(&files.dir, ".old");
    if let Some(parent) = files.dir.parent() {
        std::fs::create_dir_all(parent).map_err(io("create", parent))?;
    }
    private_dir(&staged.dir)?;
    for (path, text) in &contents {
        write(&staged.dir.join(path.file_name().unwrap_or_default()), text)?;
    }
    if files.dir.exists() {
        std::fs::rename(&files.dir, &previous).map_err(io("move aside", &files.dir))?;
    }
    std::fs::rename(&staged.dir, &files.dir).map_err(io("move into place", &staged.dir))?;
    sync_parent(&files.dir)?;
    if previous.exists() {
        std::fs::remove_dir_all(&previous).map_err(io("remove", &previous))?;
    }
    Ok(())
}

pub fn init(
    files: &HostFiles,
    requested: &[String],
    known: &[String],
    force: bool,
) -> Result<Initialized, String> {
    let requested = requested
        .iter()
        .map(|address| parse_address(address))
        .collect::<Result<Vec<_>, _>>()?;
    recover(files)?;
    let present: Vec<PathBuf> = files
        .all()
        .into_iter()
        .filter(|path| path.exists())
        .collect();
    if !force && present.len() == files.all().len() {
        let config = files.config()?;
        let missing: Vec<&String> = requested
            .iter()
            .filter(|address| !config.names.contains(address))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the host certificate in {} does not cover {}; rerun with --force to replace it (every paired fleet must then pair again)",
                files.dir.display(),
                missing
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Ok(Initialized {
            config,
            created: false,
        });
    }
    if !force && !present.is_empty() {
        return Err(format!(
            "{} already holds {}, but not every host file; rerun with --force to replace them",
            files.dir.display(),
            present
                .iter()
                .filter_map(|path| path.file_name()?.to_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let names = names_for(&requested, known);
    let config = HostConfig {
        address: names[0].clone(),
        names,
    };
    let (server_pem, server_key) = server_certificate(&config)?;
    let (ca_pem, ca_key) = client_authority(&config)?;
    let host_json = format!(
        "{}\n",
        serde_json::to_string_pretty(&config).map_err(|error| error.to_string())?
    );
    replace(
        files,
        [
            (files.server_key(), server_key),
            (files.server_cert(), server_pem),
            (files.client_ca_key(), ca_key),
            (files.client_ca(), ca_pem),
            (files.config_path(), host_json),
        ],
    )?;
    Ok(Initialized {
        config,
        created: true,
    })
}

pub fn url_host(address: &str) -> String {
    if address.contains(':') {
        format!("[{address}]")
    } else {
        address.to_string()
    }
}

pub fn https_url(address: &str, listen: &str) -> String {
    let port = listen
        .parse::<std::net::SocketAddr>()
        .map(|address| address.port())
        .unwrap_or(7788);
    format!("https://{}:{port}", url_host(address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn known() -> Vec<String> {
        vec!["box".into(), "192.0.2.10".into()]
    }

    fn sans(pem: &str) -> Vec<String> {
        use x509_parser::extensions::GeneralName;
        let (_, pem) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = pem.parse_x509().unwrap();
        cert.subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .iter()
            .map(|name| match name {
                GeneralName::DNSName(name) => name.to_string(),
                GeneralName::IPAddress(bytes) => match <[u8; 4]>::try_from(*bytes) {
                    Ok(v4) => IpAddr::from(v4).to_string(),
                    Err(_) => IpAddr::from(<[u8; 16]>::try_from(*bytes).unwrap()).to_string(),
                },
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn init_covers_every_known_name_and_keeps_keys_private() {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        assert!(!files.configured());
        let done = init(&files, &["Sandboxes.Example.com".into()], &known(), false).unwrap();
        assert!(done.created);
        assert_eq!(done.config.address, "sandboxes.example.com");
        assert_eq!(
            done.config.names,
            [
                "sandboxes.example.com",
                "box",
                "192.0.2.10",
                "localhost",
                "127.0.0.1",
                "::1"
            ]
        );
        assert!(files.configured());
        assert_eq!(files.config().unwrap(), done.config);
        let pem = std::fs::read_to_string(files.server_cert()).unwrap();
        assert_eq!(sans(&pem), done.config.names);
        for path in [files.server_key(), files.client_ca_key()] {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
        let mode = std::fs::metadata(&files.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        crate::tls::load(&files.tls_files()).unwrap();
    }

    #[test]
    fn a_second_init_keeps_the_keys_unless_forced() {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        init(&files, &[], &known(), false).unwrap();
        let key = std::fs::read(files.server_key()).unwrap();
        let ca = std::fs::read(files.client_ca_key()).unwrap();
        let again = init(&files, &["box".into()], &known(), false).unwrap();
        assert!(!again.created);
        assert_eq!(std::fs::read(files.server_key()).unwrap(), key);
        let uncovered = init(&files, &["other.example".into()], &known(), false).unwrap_err();
        assert!(uncovered.contains("other.example") && uncovered.contains("--force"));
        assert_eq!(std::fs::read(files.server_key()).unwrap(), key);
        let forced = init(&files, &["other.example".into()], &known(), true).unwrap();
        assert!(forced.created);
        assert_eq!(forced.config.address, "other.example");
        assert_ne!(std::fs::read(files.server_key()).unwrap(), key);
        assert_ne!(std::fs::read(files.client_ca_key()).unwrap(), ca);
    }

    fn snapshot(files: &HostFiles) -> Vec<Vec<u8>> {
        files
            .all()
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect()
    }

    #[test]
    fn force_swaps_the_whole_directory_and_leaves_nothing_behind() {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        init(&files, &[], &known(), false).unwrap();
        let before = snapshot(&files);
        init(&files, &[], &known(), true).unwrap();
        let after = snapshot(&files);
        assert!(
            before[..4]
                .iter()
                .zip(&after[..4])
                .all(|(old, new)| old != new)
        );
        assert_eq!(before[4], after[4], "host.json");
        crate::tls::load(&files.tls_files()).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["tls"]);
        let mode = std::fs::metadata(&files.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn an_interrupted_force_is_undone_by_the_next_init() {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        init(&files, &[], &known(), false).unwrap();
        let before = snapshot(&files);
        let previous = home.path().join("tls.old");
        let staged = home.path().join("tls.new");
        std::fs::rename(&files.dir, &previous).unwrap();
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("server.key"), "half written").unwrap();
        let resumed = init(&files, &[], &known(), false).unwrap();
        assert!(!resumed.created);
        assert_eq!(snapshot(&files), before);
        assert!(!previous.exists() && !staged.exists());
        crate::tls::load(&files.tls_files()).unwrap();

        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("server.key"), "half written").unwrap();
        let kept = init(&files, &[], &known(), false).unwrap();
        assert!(!kept.created);
        assert_eq!(snapshot(&files), before);
        assert!(!staged.exists());
    }

    #[test]
    fn a_partial_tls_directory_is_never_overwritten_without_force() {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        std::fs::create_dir_all(&files.dir).unwrap();
        std::fs::write(files.server_key(), "mine").unwrap();
        let error = init(&files, &[], &known(), false).unwrap_err();
        assert!(error.contains("server.key"), "{error}");
        assert_eq!(std::fs::read_to_string(files.server_key()).unwrap(), "mine");
    }

    #[test]
    fn addresses_are_ip_addresses_or_host_names() {
        assert_eq!(parse_address("10.0.0.5"), Ok("10.0.0.5".into()));
        assert_eq!(parse_address("[2001:db8::1]"), Ok("2001:db8::1".into()));
        assert_eq!(parse_address("Box-1.local"), Ok("box-1.local".into()));
        for bad in [
            "",
            "has space",
            "-x.example",
            "*.example.com",
            "a..b",
            "https://x",
        ] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
        assert_eq!(
            https_url("2001:db8::1", "0.0.0.0:7788"),
            "https://[2001:db8::1]:7788"
        );
        assert_eq!(https_url("box", "0.0.0.0:9000"), "https://box:9000");
    }
}
