use base64::{Engine, engine::general_purpose::STANDARD};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const KEY_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRecord {
    pub host_id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub added_at_ms: u64,
    sealed: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_pem: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HostsFile {
    hosts: Vec<HostRecord>,
}

pub struct Store {
    path: PathBuf,
    key: LessSafeKey,
}

pub struct NewHost {
    pub host_id: String,
    pub url: String,
    pub preview_url: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub credentials: Credentials,
}

fn read_or_create_key(path: &Path) -> Result<[u8; KEY_LEN], String> {
    let read = |path: &Path| -> Result<[u8; KEY_LEN], String> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read the fleet key {}: {error}", path.display()))?;
        bytes.try_into().map_err(|_| {
            format!(
                "the fleet key {} is not {KEY_LEN} bytes; without it the saved host credentials cannot be read",
                path.display()
            )
        })
    };
    if path.exists() {
        return read(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut key = [0u8; KEY_LEN];
    crate::preview::getrandom(&mut key).map_err(|error| error.to_string())?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(&key)
                .and_then(|()| file.sync_all())
                .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read(path),
        Err(error) => Err(format!("cannot create {}: {error}", path.display())),
    }
}

fn bound(record: &HostRecord) -> Vec<u8> {
    serde_json::json!([
        record.host_id,
        record.url,
        record.preview_url,
        record.labels,
        record.added_at_ms
    ])
    .to_string()
    .into_bytes()
}

impl Store {
    pub fn open(path: PathBuf, key_path: &Path) -> Result<Self, String> {
        if !key_path.exists() {
            let saved = Self::read_records(&path)?;
            if !saved.is_empty() {
                return Err(format!(
                    "the fleet key {} is missing, so the credentials of the {} hosts in {} cannot be read: restore the key, or move {} aside and add the hosts again",
                    key_path.display(),
                    saved.len(),
                    path.display(),
                    path.display()
                ));
            }
        }
        let key = read_or_create_key(key_path)?;
        if let Ok(meta) = std::fs::metadata(key_path) {
            let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777;
            if mode & 0o077 != 0 {
                crate::stderr::event(
                    crate::stderr::Level::Warn,
                    "fleet_key_readable",
                    serde_json::json!({
                        "path": key_path,
                        "mode": format!("{mode:04o}"),
                    }),
                );
            }
        }
        let key = LessSafeKey::new(
            UnboundKey::new(&CHACHA20_POLY1305, &key).map_err(|_| "invalid fleet key")?,
        );
        Ok(Self { path, key })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn seal(&self, record: &HostRecord, credentials: &Credentials) -> Result<String, String> {
        let mut nonce = [0u8; NONCE_LEN];
        crate::preview::getrandom(&mut nonce).map_err(|error| error.to_string())?;
        let mut data = serde_json::to_vec(credentials).map_err(|error| error.to_string())?;
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(bound(record)),
                &mut data,
            )
            .map_err(|_| "cannot encrypt the host credentials".to_string())?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&data);
        Ok(STANDARD.encode(sealed))
    }

    pub fn credentials(&self, record: &HostRecord) -> Result<Credentials, String> {
        let unreadable = || {
            format!(
                "the credentials of host {id} in {} cannot be decrypted: its url, previewUrl or labels were edited by hand, the entry comes from an older kumobad fleet, or the file was written with another fleet key. Pair it again with `kumobad fleet repair {id} <code>`",
                self.path.display(),
                id = record.host_id,
            )
        };
        let sealed = STANDARD.decode(&record.sealed).map_err(|_| unreadable())?;
        if sealed.len() < NONCE_LEN {
            return Err(unreadable());
        }
        let (nonce, data) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| unreadable())?;
        let mut data = data.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(bound(record)), &mut data)
            .map_err(|_| unreadable())?;
        serde_json::from_slice(plain).map_err(|_| unreadable())
    }

    fn read_records(path: &Path) -> Result<Vec<HostRecord>, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<HostsFile>(&bytes)
                .map(|file| file.hosts)
                .map_err(|error| format!("cannot read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        }
    }

    pub fn load(&self) -> Result<Vec<HostRecord>, String> {
        Self::read_records(&self.path)
    }

    fn edit<T>(
        &self,
        change: impl FnOnce(&mut Vec<HostRecord>) -> Result<T, String>,
    ) -> Result<T, String> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        let lock_path = self.path.with_extension("lock");
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|error| format!("cannot open {}: {error}", lock_path.display()))?;
        fs2::FileExt::lock_exclusive(&lock)
            .map_err(|error| format!("cannot lock {}: {error}", lock_path.display()))?;
        let mut hosts = self.load()?;
        let result = change(&mut hosts)?;
        let bytes = serde_json::to_vec_pretty(&HostsFile { hosts }).map_err(|e| e.to_string())?;
        crate::host::write_durably(&self.path, &bytes)
            .map_err(|error| format!("cannot write {}: {error}", self.path.display()))?;
        Ok(result)
    }

    pub fn add(&self, host: NewHost) -> Result<HostRecord, String> {
        if !crate::host::valid_host_id(&host.host_id) {
            return Err(format!("{:?} is not a valid host id", host.host_id));
        }
        crate::model::check_label_keys(&host.labels)?;
        let mut record = HostRecord {
            sealed: String::new(),
            host_id: host.host_id,
            url: host.url,
            preview_url: host.preview_url,
            labels: host.labels,
            added_at_ms: crate::service::now_ms(),
        };
        record.sealed = self.seal(&record, &host.credentials)?;
        self.edit(|hosts| {
            if let Some(existing) = hosts.iter().find(|each| each.host_id == record.host_id) {
                return Err(format!(
                    "host {} is already in this fleet at {}; if that is another machine, its state directory was copied from this one: delete host-id in its KUMOBAD_STATE_DIR and restart it",
                    record.host_id, existing.url
                ));
            }
            hosts.push(record.clone());
            Ok(record.clone())
        })
    }

    pub fn replace(
        &self,
        host_id: &str,
        url: &str,
        preview_url: Option<String>,
        credentials: &Credentials,
    ) -> Result<HostRecord, String> {
        self.edit(|hosts| {
            let record = hosts
                .iter_mut()
                .find(|each| each.host_id == host_id)
                .ok_or_else(|| format!("no host {host_id} in this fleet"))?;
            record.url = url.to_string();
            record.preview_url = preview_url;
            record.sealed = self.seal(record, credentials)?;
            Ok(record.clone())
        })
    }

    pub fn remove(&self, host_id: &str) -> Result<(), String> {
        self.edit(|hosts| {
            let before = hosts.len();
            hosts.retain(|each| each.host_id != host_id);
            if hosts.len() == before {
                return Err(format!("no host {host_id} in this fleet"));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &Path) -> Store {
        Store::open(dir.join("hosts.json"), &dir.join("key")).unwrap()
    }

    fn host(id: &str) -> NewHost {
        NewHost {
            host_id: id.into(),
            url: format!("https://{id}.example:7788"),
            preview_url: None,
            labels: BTreeMap::from([("zone".into(), "a".into())]),
            credentials: Credentials {
                token: format!("token-of-{id}"),
                key_pem: Some("-----BEGIN PRIVATE KEY-----".into()),
                ..Credentials::default()
            },
        }
    }

    #[test]
    fn credentials_are_encrypted_at_rest_and_bound_to_their_host() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = store(dir.path());
        hosts.add(host("alpha")).unwrap();
        hosts.add(host("beta")).unwrap();
        let text = std::fs::read_to_string(dir.path().join("hosts.json")).unwrap();
        assert!(
            !text.contains("token-of") && !text.contains("PRIVATE KEY"),
            "{text}"
        );
        let records = hosts.load().unwrap();
        assert_eq!(
            hosts.credentials(&records[0]).unwrap().token,
            "token-of-alpha"
        );
        let mut swapped = records[0].clone();
        swapped.sealed = records[1].sealed.clone();
        assert!(
            hosts.credentials(&swapped).is_err(),
            "a blob moved to another host opens"
        );
        std::fs::write(dir.path().join("other"), [7u8; KEY_LEN]).unwrap();
        let other_key =
            Store::open(dir.path().join("hosts.json"), &dir.path().join("other")).unwrap();
        let error = other_key.credentials(&records[0]).unwrap_err();
        assert!(
            error.contains("another fleet key")
                && error.contains("edited by hand")
                && error.contains("kumobad fleet repair alpha <code>"),
            "{error}"
        );
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(dir.path().join("key"))
                .unwrap()
                .permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_missing_key_is_refused_while_hosts_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path()).add(host("alpha")).unwrap();
        std::fs::remove_file(dir.path().join("key")).unwrap();
        let error = Store::open(dir.path().join("hosts.json"), &dir.path().join("key"))
            .err()
            .unwrap();
        assert!(
            error.contains("is missing") && error.contains("1 hosts"),
            "{error}"
        );
        assert!(
            !dir.path().join("key").exists(),
            "a new key replaced the lost one"
        );
    }

    #[test]
    fn a_host_id_is_added_once_and_removed_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = store(dir.path());
        hosts.add(host("alpha")).unwrap();
        let error = hosts.add(host("alpha")).unwrap_err();
        assert!(error.contains("already in this fleet"), "{error}");
        assert!(hosts.add(host("bad.id")).is_err());
        hosts.remove("alpha").unwrap();
        assert!(hosts.load().unwrap().is_empty());
        assert!(hosts.remove("alpha").unwrap_err().contains("no host alpha"));
    }
}
