use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const HOST_ID_FILE: &str = "host-id";
const DIGEST_CACHE_FILE: &str = "image-digests.json";
const HOST_ID_LENGTH: usize = 16;

pub fn valid_host_id(id: &str) -> bool {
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
    write_durably(&path, format!("{id}\n").as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(id)
}

pub fn host_labels(value: Option<std::ffi::OsString>) -> Result<BTreeMap<String, String>, String> {
    match value.map(std::ffi::OsString::into_string) {
        None => Ok(BTreeMap::new()),
        Some(Ok(value)) => parse_labels(&value),
        Some(Err(_)) => Err("KUMOBAD_HOST_LABELS is not valid UTF-8".into()),
    }
}

fn parse_labels(value: &str) -> Result<BTreeMap<String, String>, String> {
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

pub fn platform() -> Platform {
    let (hypervisor, hypervisor_available) = hypervisor();
    Platform {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        hypervisor,
        hypervisor_available,
        cpus: std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        memory_mib: crate::max_running::host_memory().map_or(0, |memory| memory.mib),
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
    digest: String,
}

#[derive(Default)]
struct Known {
    cached: HashMap<PathBuf, Cached>,
    pending: HashSet<PathBuf>,
}

type Hasher = Arc<dyn Fn(&Path) -> std::io::Result<String> + Send + Sync>;

struct Shared {
    cache_path: PathBuf,
    known: Mutex<Known>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hash(&self, image: &Path, hasher: &Hasher) {
        let before = stamp(image);
        let digest = before.as_ref().ok().map(|_| hasher(image));
        let after = stamp(image);
        let mut known = self.lock();
        known.pending.remove(image);
        let (Ok(before), Some(Ok(digest)), Ok(after)) = (before, digest, after) else {
            return;
        };
        if before != after {
            return;
        }
        known.cached.insert(
            image.to_path_buf(),
            Cached {
                stamp: after,
                digest,
            },
        );
        let snapshot = serde_json::to_vec(&known.cached);
        drop(known);
        if let Ok(bytes) = snapshot {
            let _ = write_durably(&self.cache_path, &bytes);
        }
    }
}

pub struct ImageDigests {
    shared: Arc<Shared>,
    queue: std::sync::mpsc::Sender<PathBuf>,
}

impl ImageDigests {
    pub fn open(state_dir: &Path) -> Self {
        Self::open_with(state_dir, Arc::new(image_digest))
    }

    fn open_with(state_dir: &Path, hasher: Hasher) -> Self {
        let cache_path = state_dir.join(DIGEST_CACHE_FILE);
        let cached: HashMap<PathBuf, Cached> = std::fs::read(&cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let shared = Arc::new(Shared {
            cache_path,
            known: Mutex::new(Known {
                cached,
                pending: HashSet::new(),
            }),
        });
        let (queue, pending) = std::sync::mpsc::channel::<PathBuf>();
        let worker = shared.clone();
        let _ = std::thread::Builder::new()
            .name("image-digests".into())
            .spawn(move || {
                while let Ok(image) = pending.recv() {
                    worker.hash(&image, &hasher);
                }
            });
        Self { shared, queue }
    }

    pub fn digest(&self, image: &Path) -> Option<String> {
        let current = stamp(image).ok()?;
        let mut known = self.shared.lock();
        if let Some(entry) = known.cached.get(image)
            && entry.stamp == current
        {
            return Some(entry.digest.clone());
        }
        if known.pending.insert(image.to_path_buf())
            && self.queue.send(image.to_path_buf()).is_err()
        {
            known.pending.remove(image);
        }
        None
    }
}

pub(crate) fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut file, bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    std::fs::File::open(directory)?.sync_all()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    pub name: String,
    pub kind: ImageKind,
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_ready: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageKind {
    Linux,
    Macos,
}

impl ImageKind {
    pub fn of(image: &Path) -> Self {
        if image.is_dir() {
            ImageKind::Macos
        } else {
            ImageKind::Linux
        }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub stopped_sandbox_bytes: u64,
    pub min_free_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub host_id: String,
    pub hostname: String,
    pub version: &'static str,
    pub guest_protocol_version: u32,
    pub disk_mode: kumoba::DiskMode,
    pub images: Vec<ImageInfo>,
    pub platform: Platform,
    pub limits: Limits,
    pub labels: BTreeMap<String, String>,
    pub draining: bool,
    pub drain_strict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<Disk>,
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
        assert_eq!(host_labels(None).unwrap(), BTreeMap::new());
        assert_eq!(
            host_labels(Some("zone=a".into())).unwrap(),
            BTreeMap::from([("zone".into(), "a".into())])
        );
        let invalid = std::os::unix::ffi::OsStringExt::from_vec(b"zone=\xff".to_vec());
        assert_eq!(
            host_labels(Some(invalid)).unwrap_err(),
            "KUMOBAD_HOST_LABELS is not valid UTF-8"
        );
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
    fn an_image_directory_is_a_macos_image() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("default.raw");
        std::fs::write(&raw, b"disk").unwrap();
        assert_eq!(ImageKind::of(&raw), ImageKind::Linux);
        assert_eq!(ImageKind::of(dir.path()), ImageKind::Macos);
        assert_eq!(serde_json::to_value(ImageKind::Macos).unwrap(), "macos");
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

    fn settled(digests: &ImageDigests, image: &Path) -> String {
        for _ in 0..500 {
            if let Some(digest) = digests.digest(image) {
                return digest;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no digest for {}", image.display());
    }

    fn counting(delay: std::time::Duration) -> (Hasher, Arc<std::sync::atomic::AtomicUsize>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = count.clone();
        let hasher: Hasher = Arc::new(move |image: &Path| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(delay);
            image_digest(image)
        });
        (hasher, count)
    }

    #[test]
    fn digests_are_hashed_once_in_the_background_and_follow_changes() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("default.raw");
        std::fs::write(&image, b"disk").unwrap();
        let expected = "sha256:1044dec7206e8d7c9fbb4ae8f766668406d2567fc7fc1a160a9d4700fcf8f8e9";
        let (hasher, hashes) = counting(std::time::Duration::ZERO);
        let digests = ImageDigests::open_with(dir.path(), hasher);
        assert_eq!(settled(&digests, &image), expected);
        assert_eq!(settled(&digests, &image), expected);
        assert_eq!(hashes.load(std::sync::atomic::Ordering::SeqCst), 1);
        drop(digests);
        let cache = dir.path().join(DIGEST_CACHE_FILE);
        for _ in 0..500 {
            if std::fs::read_to_string(&cache).is_ok_and(|text| text.contains(expected)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reopened = ImageDigests::open(dir.path());
        assert_eq!(
            reopened.digest(&image).as_deref(),
            Some(expected),
            "a restart reads the digest from the cache instead of hashing again"
        );
        std::fs::write(&image, b"another disk").unwrap();
        assert_eq!(reopened.digest(&image), None);
        assert_eq!(settled(&reopened, &image), image_digest(&image).unwrap());
    }

    #[test]
    fn an_image_changing_under_polls_is_hashed_once_per_settled_change() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("default.raw");
        std::fs::write(&image, [0u8; 4096]).unwrap();
        let (hasher, hashes) = counting(std::time::Duration::from_millis(100));
        let digests = ImageDigests::open_with(dir.path(), hasher);
        let changing = std::time::Instant::now();
        for change in 1..=20u8 {
            std::fs::write(&image, vec![change; 4096 + usize::from(change)]).unwrap();
            for _ in 0..3 {
                assert_eq!(digests.digest(&image), None);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let window = changing.elapsed();
        assert_eq!(settled(&digests, &image), image_digest(&image).unwrap());
        let before_idle = hashes.load(Ordering::SeqCst);
        let bound = usize::try_from(window.as_millis() / 100).unwrap() + 2;
        assert!(
            before_idle <= bound,
            "{before_idle} hashes for 60 polls over {window:?}; at most one per hash time plus the last"
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(hashes.load(Ordering::SeqCst), before_idle);
    }

    #[test]
    fn a_long_hash_does_not_hold_up_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("default.raw");
        std::fs::write(&image, b"disk").unwrap();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let hasher: Hasher = Arc::new(move |image: &Path| {
            let _ = gate.lock().unwrap().recv();
            image_digest(image)
        });
        let state = dir.path().to_path_buf();
        let (done, stopped) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let digests = ImageDigests::open_with(&state, hasher);
                assert_eq!(digests.digest(&image), None);
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            });
            drop(runtime);
            done.send(()).unwrap();
        });
        let stopped = stopped.recv_timeout(std::time::Duration::from_secs(2));
        let _ = release.send(());
        assert!(stopped.is_ok(), "the runtime waited for the hash to finish");
    }
}
