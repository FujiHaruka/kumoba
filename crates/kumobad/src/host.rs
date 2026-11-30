use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

const HOST_ID_FILE: &str = "host-id";
const DIGEST_CACHE_FILE: &str = "image-digests.json";
const HOST_ID_LENGTH: usize = 16;

fn valid_host_id(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

pub fn load_or_create_host_id(state_dir: &Path) -> Result<String, String> {
    let path = state_dir.join(HOST_ID_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let id = text.trim();
            return if valid_host_id(id) {
                Ok(id.to_string())
            } else {
                Err(format!(
                    "{} holds {id:?}, which is not a host id: use 1 to 63 lowercase letters, digits and inner `-`, or delete the file to make a new one",
                    path.display()
                ))
            };
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    }
    let mut random = [0u8; HOST_ID_LENGTH / 2];
    crate::preview::getrandom(&mut random).map_err(|error| error.to_string())?;
    let id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let write = || -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(state_dir)?;
        std::io::Write::write_all(&mut file, format!("{id}\n").as_bytes())?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    };
    write().map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(id)
}

pub fn parse_labels(value: &str) -> Result<BTreeMap<String, String>, String> {
    let mut labels = BTreeMap::new();
    for pair in value
        .split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
    {
        let (key, value) = pair.split_once('=').ok_or_else(|| {
            format!("invalid KUMOBAD_HOST_LABELS entry {pair:?}: write key=value")
        })?;
        let key = key.trim().to_string();
        if labels.contains_key(&key) {
            return Err(format!("KUMOBAD_HOST_LABELS sets {key:?} twice"));
        }
        labels.insert(key, value.trim().to_string());
    }
    crate::model::check_label_keys(&labels)
        .map_err(|error| format!("invalid KUMOBAD_HOST_LABELS: {error}"))?;
    Ok(labels)
}

pub fn hostname() -> String {
    let mut buffer = [0u8; 256];
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return String::new();
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Platform {
    pub os: &'static str,
    pub arch: &'static str,
    pub hypervisor: &'static str,
    pub hypervisor_available: bool,
    pub cpus: usize,
    pub memory_mib: u64,
}

#[cfg(target_os = "macos")]
fn sysctl<T: Default>(name: &std::ffi::CStr) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>();
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && size == size_of::<T>()).then_some(value)
}

#[cfg(target_os = "macos")]
fn hypervisor() -> (&'static str, bool) {
    ("hvf", sysctl::<i32>(c"kern.hv_support") == Some(1))
}

#[cfg(not(target_os = "macos"))]
fn hypervisor() -> (&'static str, bool) {
    let usable = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok();
    ("kvm", usable)
}

#[cfg(target_os = "macos")]
fn memory_bytes() -> u64 {
    sysctl::<u64>(c"hw.memsize").unwrap_or(0)
}

#[cfg(not(target_os = "macos"))]
fn memory_bytes() -> u64 {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(pages)
        .unwrap_or(0)
        .saturating_mul(u64::try_from(size).unwrap_or(0))
}

pub fn platform() -> Platform {
    let (hypervisor, hypervisor_available) = hypervisor();
    Platform {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        hypervisor,
        hypervisor_available,
        cpus: std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        memory_mib: memory_bytes() / (1024 * 1024),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

type Stamp = Vec<FileStamp>;

fn content_files(image: &Path) -> Vec<PathBuf> {
    if image.is_dir() {
        kumoba::MACHINE_FILES
            .iter()
            .map(|name| image.join(name))
            .collect()
    } else {
        vec![image.to_path_buf()]
    }
}

fn stamp(image: &Path) -> std::io::Result<Stamp> {
    content_files(image)
        .iter()
        .map(|path| {
            let meta = std::fs::metadata(path)?;
            Ok(FileStamp {
                dev: meta.dev(),
                ino: meta.ino(),
                len: meta.len(),
                mtime: (meta.mtime(), meta.mtime_nsec()),
                ctime: (meta.ctime(), meta.ctime_nsec()),
            })
        })
        .collect()
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hash = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn image_digest(image: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    if !image.is_dir() {
        return Ok(format!("sha256:{}", sha256_file(image)?));
    }
    let mut manifest = String::new();
    for name in kumoba::MACHINE_FILES {
        manifest.push_str(&format!("{name} {}\n", sha256_file(&image.join(name))?));
    }
    let hash = sha2::Sha256::digest(manifest.as_bytes());
    Ok(format!(
        "sha256:{}",
        hash.iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

#[derive(Clone, Serialize, Deserialize)]
struct Cached {
    stamp: Stamp,
    digest: Option<String>,
}

pub struct ImageDigests {
    cache_path: PathBuf,
    cached: Mutex<HashMap<PathBuf, Cached>>,
    queue: mpsc::UnboundedSender<(PathBuf, Stamp)>,
}

impl ImageDigests {
    pub fn open(state_dir: &Path) -> Arc<Self> {
        let cache_path = state_dir.join(DIGEST_CACHE_FILE);
        let cached: HashMap<PathBuf, Cached> = std::fs::read(&cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let (queue, mut pending) = mpsc::unbounded_channel::<(PathBuf, Stamp)>();
        let digests = Arc::new(Self {
            cache_path,
            cached: Mutex::new(cached),
            queue,
        });
        let worker = Arc::downgrade(&digests);
        tokio::spawn(async move {
            while let Some((path, before)) = pending.recv().await {
                let hashing = path.clone();
                let hashed = tokio::task::spawn_blocking(move || {
                    let digest = image_digest(&hashing);
                    (digest, stamp(&hashing))
                })
                .await;
                let Some(digests) = worker.upgrade() else {
                    return;
                };
                if let Ok((Ok(digest), Ok(after))) = hashed {
                    digests.finish(&path, &before, after, digest);
                } else {
                    digests.forget(&path, &before);
                }
            }
        });
        digests
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Cached>> {
        self.cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn digest(&self, image: &Path) -> Option<String> {
        let current = stamp(image).ok()?;
        let mut cached = self.lock();
        if let Some(entry) = cached.get(image)
            && entry.stamp == current
        {
            return entry.digest.clone();
        }
        cached.insert(
            image.to_path_buf(),
            Cached {
                stamp: current.clone(),
                digest: None,
            },
        );
        let _ = self.queue.send((image.to_path_buf(), current));
        None
    }

    fn finish(&self, image: &Path, before: &Stamp, after: Stamp, digest: String) {
        let mut cached = self.lock();
        if after != *before || cached.get(image).is_none_or(|entry| entry.stamp != *before) {
            cached.remove(image);
            return;
        }
        cached.insert(
            image.to_path_buf(),
            Cached {
                stamp: after,
                digest: Some(digest),
            },
        );
        let known: HashMap<&PathBuf, &Cached> = cached
            .iter()
            .filter(|(_, entry)| entry.digest.is_some())
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&known) {
            let _ = write_atomically(&self.cache_path, &bytes);
        }
    }

    fn forget(&self, image: &Path, before: &Stamp) {
        let mut cached = self.lock();
        if cached
            .get(image)
            .is_some_and(|entry| entry.stamp == *before)
        {
            cached.remove(image);
        }
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    std::io::Write::write_all(&mut file, bytes)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    pub name: String,
    pub digest: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shape {
    pub cpu: u8,
    pub memory_mib: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_running: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macos_max_running: Option<usize>,
    pub defaults: Shape,
    pub max: Shape,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub host_id: String,
    pub hostname: String,
    pub version: &'static str,
    pub guest_protocol_version: u32,
    pub images: Vec<ImageInfo>,
    pub platform: Platform,
    pub limits: Limits,
    pub labels: BTreeMap<String, String>,
    pub draining: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_labels_follow_the_sandbox_label_rules() {
        assert_eq!(
            parse_labels(" zone=a , proxy=corp,,note=x=y,empty=").unwrap(),
            BTreeMap::from([
                ("empty".into(), String::new()),
                ("note".into(), "x=y".into()),
                ("proxy".into(), "corp".into()),
                ("zone".into(), "a".into()),
            ])
        );
        assert_eq!(parse_labels("").unwrap(), BTreeMap::new());
        for (value, expected) in [
            ("zone", "write key=value"),
            ("=a", "must not be empty"),
            ("zone:x=a", "must not be empty or contain `:`"),
            ("zone=a,zone=b", "sets \"zone\" twice"),
        ] {
            let error = parse_labels(value).unwrap_err();
            assert!(error.contains(expected), "{value}: {error}");
        }
    }

    #[test]
    fn the_host_id_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let id = load_or_create_host_id(dir.path()).unwrap();
        assert_eq!(id.len(), HOST_ID_LENGTH);
        assert!(valid_host_id(&id) && !id.contains('.'), "{id}");
        assert_eq!(load_or_create_host_id(dir.path()).unwrap(), id);
        std::fs::write(dir.path().join(HOST_ID_FILE), "rack-7\n").unwrap();
        assert_eq!(load_or_create_host_id(dir.path()).unwrap(), "rack-7");
        for bad in ["", "host.example", "Upper", "-edge", &"a".repeat(64)] {
            std::fs::write(dir.path().join(HOST_ID_FILE), bad).unwrap();
            let error = load_or_create_host_id(dir.path()).unwrap_err();
            assert!(error.contains("is not a host id"), "{bad}: {error}");
        }
    }

    #[test]
    fn a_macos_image_digest_covers_each_file_it_boots_from() {
        let dir = tempfile::tempdir().unwrap();
        for name in kumoba::MACHINE_FILES {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        std::fs::write(dir.path().join("build.json"), "progress").unwrap();
        let first = image_digest(dir.path()).unwrap();
        std::fs::write(dir.path().join("build.json"), "other").unwrap();
        assert_eq!(image_digest(dir.path()).unwrap(), first);
        std::fs::write(dir.path().join("aux.img"), "changed").unwrap();
        assert_ne!(image_digest(dir.path()).unwrap(), first);
        assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    }

    #[tokio::test]
    async fn digests_are_hashed_once_in_the_background_and_follow_changes() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("default.raw");
        std::fs::write(&image, b"disk").unwrap();
        let expected =
            "sha256:1044dec7206e8d7c9fbb4ae8f766668406d2567fc7fc1a160a9d4700fcf8f8e9".to_string();
        let digests = ImageDigests::open(dir.path());
        let settled = |digests: Arc<ImageDigests>, image: PathBuf| async move {
            for _ in 0..200 {
                if let Some(digest) = digests.digest(&image) {
                    return digest;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("no digest for {}", image.display());
        };
        assert_eq!(settled(digests.clone(), image.clone()).await, expected);
        drop(digests);
        let reopened = ImageDigests::open(dir.path());
        assert_eq!(
            reopened.digest(&image).as_deref(),
            Some(expected.as_str()),
            "a restart reads the digest from the cache instead of hashing again"
        );
        std::fs::write(&image, b"another disk").unwrap();
        assert_eq!(reopened.digest(&image), None);
        assert_eq!(
            settled(reopened, image.clone()).await,
            image_digest(&image).unwrap()
        );
    }
}
