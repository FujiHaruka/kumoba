use crate::admission::{Admission, Need, Slot};
use crate::{DiskMode, Error, Result, RuntimeConfig, Sandbox, SandboxConfig, SandboxId};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub(crate) struct Inner {
    pub config: RuntimeConfig,
    pub admission: Arc<Admission>,
    pub disk: Arc<crate::disk_space::DiskGuard>,
    pub clones: std::sync::Mutex<Option<bool>>,
    pub _lock: File,
    pub authority: Option<Arc<crate::secret_https::Authority>>,
    pub disk_mode: DiskMode,
    pub bases: crate::bases::Bases,
}
impl Inner {
    fn uses_bases(&self) -> bool {
        matches!(self.disk_mode, DiskMode::Reflink | DiskMode::Layer)
    }

    fn pinned(&self, source: &Path) -> bool {
        source.starts_with(self.config.state_dir.join("snapshots"))
    }

    fn copy_claimed(
        &self,
        copy: crate::disk_copy::CopyHook,
        source: &Path,
        target: &Path,
        spare: u64,
    ) -> Result<u64> {
        let directory = target.parent().unwrap_or(Path::new("/"));
        let clones = self.clones();
        let claim = self.disk.claim_leaving(
            crate::disk_copy::bytes_needed(&[source.to_path_buf()], directory, clones)?,
            spare,
        )?;
        claim.writing_into(directory);
        self.copy_into(&claim, copy, source, target, clones)
    }

    fn link_or_copy(
        &self,
        link: impl Fn(&Path, &Path) -> std::io::Result<()>,
        base: &Path,
        target: &Path,
    ) -> Result<()> {
        match link(base, target) {
            Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
                self.copy_claimed(crate::disk_copy::copy_disk, base, target, 0)?;
                std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o400))?;
                File::open(target)?.sync_all()?;
                Ok(())
            }
            result => Ok(result?),
        }
    }

    fn place_disk(
        &self,
        source: &Path,
        directory: &Path,
        digest: Option<&str>,
        copy: crate::disk_copy::CopyHook,
    ) -> Result<Disk> {
        let raw = directory.join("root.raw");
        let verify = |path: &Path| match digest {
            Some(digest) if hash_file(path)? != digest => Err(Error::Integrity),
            _ => Ok(()),
        };
        let mut build = |from: &Path, to: &Path| self.copy_claimed(copy, from, to, 0);
        match self.disk_mode {
            DiskMode::Layer => {
                let place = |base: &Path| -> Result<Disk> {
                    let _claim = self.disk.claim(0)?;
                    let linked = directory.join(crate::layer::BASE_FILE);
                    self.link_or_copy(|from, to| std::fs::hard_link(from, to), base, &linked)?;
                    crate::layer::create(
                        &directory.join(crate::layer::LAYER_FILE),
                        std::fs::metadata(&linked)?.len(),
                    )?;
                    Ok(Disk::Layer)
                };
                if self.pinned(source) {
                    verify(source)?;
                    return place(source);
                }
                self.bases.with_base(source, &mut build, |base| {
                    if let Some(digest) = digest {
                        self.bases.verify(base, digest)?;
                    }
                    place(base)
                })
            }
            DiskMode::Reflink if !self.pinned(source) => {
                self.bases.with_base(source, &mut build, |base| {
                    if let Some(digest) = digest {
                        self.bases.verify(base, digest)?;
                    }
                    self.copy_claimed(crate::disk_copy::copy_disk, base, &raw, 0)?;
                    Ok(Disk::Raw)
                })
            }
            _ => {
                self.copy_claimed(copy, source, &raw, 0)?;
                verify(&raw)?;
                Ok(Disk::Raw)
            }
        }
    }

    pub(crate) fn validate_secrets(&self, config: &SandboxConfig) -> Result<()> {
        if config.secrets.is_empty() {
            return Ok(());
        }
        let store = self
            .config
            .secret_store
            .as_ref()
            .ok_or_else(|| Error::InvalidInput("runtime has no host secret store".into()))?;
        let crate::Network::HttpConnect(policy) = &config.network else {
            return Err(Error::InvalidInput(
                "a sandbox with secrets needs an open or allowlist network; remove its secrets or change its network".into(),
            ));
        };
        store.validate_bindings(&config.secrets, policy)
    }

    pub(crate) fn clones(&self) -> bool {
        let mut known = self
            .clones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if known.is_none() {
            *known = crate::disk_copy::clones_in(&self.config.state_dir.join("sandboxes"));
        }
        known.unwrap_or(false)
    }

    pub(crate) fn copy_into(
        &self,
        claim: &crate::DiskClaim,
        copy: crate::disk_copy::CopyHook,
        source: &Path,
        target: &Path,
        clones: bool,
    ) -> Result<u64> {
        let directory = target.parent().unwrap_or(Path::new("/"));
        let estimated = crate::disk_copy::bytes_needed(&[source.to_path_buf()], directory, clones)?;
        let full = crate::disk_copy::bytes_needed(&[source.to_path_buf()], directory, false)?;
        copy(source, target, &mut || {
            claim.grow(full.saturating_sub(estimated))
        })
    }

    pub(crate) fn slot(&self, need: Need, reservation: Option<Reservation>) -> Result<Slot> {
        let Some(Reservation { slot }) = reservation else {
            return self.admission.try_admit(need);
        };
        if !slot.belongs_to(&self.admission) {
            return Err(Error::InvalidInput(
                "the reservation belongs to another runtime".into(),
            ));
        }
        let held = slot.need();
        if held.macos != need.macos || held.memory_mib < need.memory_mib {
            return Err(Error::InvalidInput(
                "the reservation does not cover this sandbox's kind and memory".into(),
            ));
        }
        Ok(slot)
    }
}

#[must_use = "a reservation holds a running slot until it is dropped or a start takes it"]
pub struct Reservation {
    slot: Slot,
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let need = self.slot.need();
        f.debug_struct("Reservation")
            .field("macos", &need.macos)
            .field("memory_mib", &need.memory_mib)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Capacity {
    pub running: usize,
    pub max_running: usize,
    pub macos_running: usize,
    pub macos_max_running: usize,
    pub memory_mib_in_use: u64,
    pub memory_mib_budget: Option<u64>,
}

#[derive(Clone)]
pub struct Runtime {
    pub(crate) inner: Arc<Inner>,
}

pub struct Importing<R> {
    inner: Arc<Inner>,
    reading: crate::archive::Reading<R>,
}

impl<R: tokio::io::AsyncRead + Unpin> Importing<R> {
    pub fn info(&self) -> &crate::ArchiveInfo {
        &self.reading.info
    }

    pub async fn finish(self, mut config: SandboxConfig) -> Result<Sandbox> {
        let Self { inner, reading } = self;
        config.vcpus = reading.info.vcpus;
        config.memory_mib = reading.info.memory_mib;
        config.mounts.clear();
        config.validate()?;
        inner.validate_secrets(&config)?;
        inner.admission.check(config.memory_mib.into())?;
        let data_bytes = reading.info.data_bytes;
        let prepared = inner.clone();
        let (claim, staging, id, directory) = tokio::task::spawn_blocking(move || -> Result<_> {
            let claim = prepared.disk.claim(data_bytes)?;
            let id = SandboxId(uuid::Uuid::new_v4());
            let parent = prepared.config.state_dir.join("sandboxes");
            let staging = tempfile::Builder::new()
                .prefix(".creating-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in(&parent)?;
            claim.writing_into(staging.path());
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(staging.path().join("root.raw"))?;
            Ok((claim, staging, id, parent.join(id.to_string())))
        })
        .await??;
        config.image = directory.join("root.raw");
        reading.copy_into(&staging.path().join("root.raw")).await?;
        tokio::task::spawn_blocking(move || -> Result<Sandbox> {
            let manifest = Manifest {
                version: Disk::Raw.manifest_version(),
                id,
                config,
                clean: true,
                disk: Disk::Raw,
            };
            save_manifest(staging.path(), &manifest)?;
            std::fs::rename(staging.path(), &directory)?;
            let _ = staging.keep();
            drop(claim);
            File::open(directory.parent().unwrap_or(Path::new("/")))?.sync_all()?;
            let lock = locked(&directory.join("disk.lock"))?;
            Ok(Sandbox::new(inner, directory, manifest, lock))
        })
        .await?
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub(crate) directory: PathBuf,
}
impl Snapshot {
    pub fn path(&self) -> &Path {
        &self.directory
    }
}

pub const MAX_RUNNING_LIMIT: usize = 1024;
pub(crate) const MACOS_VM_LIMIT: usize = 2;
pub const MACHINE_FILES: [&str; 3] = ["root.raw", "aux.img", "machine.json"];

#[derive(Deserialize)]
struct MachineShape {
    cpus: u8,
    memory_mib: u32,
}

pub(crate) fn is_machine(directory: &Path) -> bool {
    directory.join("machine.json").is_file()
}

fn machine_shape(directory: &Path) -> Result<MachineShape> {
    Ok(serde_json::from_reader(File::open(
        directory.join("machine.json"),
    )?)?)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub version: u32,
    pub id: SandboxId,
    pub config: SandboxConfig,
    pub clean: bool,
    #[serde(default)]
    pub disk: Disk,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Disk {
    #[default]
    Raw,
    Layer,
}

impl Disk {
    fn manifest_version(self) -> u32 {
        match self {
            Disk::Raw => 2,
            Disk::Layer => 3,
        }
    }

    pub(crate) fn worker(self, directory: &Path) -> (PathBuf, kumoba_protocol::DiskFormat) {
        match self {
            Disk::Raw => (directory.join("root.raw"), kumoba_protocol::DiskFormat::Raw),
            Disk::Layer => (
                directory.join(crate::layer::LAYER_FILE),
                kumoba_protocol::DiskFormat::Qcow2 {
                    backing: directory.join(crate::layer::BASE_FILE),
                },
            ),
        }
    }
}

fn disk_mode(requested: Option<DiskMode>, bases: &Path) -> Result<DiskMode> {
    if requested == Some(DiskMode::Copy) {
        return Ok(DiskMode::Copy);
    }
    let reflinks = crate::disk_copy::clones_in(bases).unwrap_or(false);
    match requested {
        Some(DiskMode::Reflink) if !reflinks => Err(Error::InvalidInput(
            "the state directory's filesystem cannot clone files".into(),
        )),
        Some(mode) => Ok(mode),
        None if cfg!(target_os = "macos") => Ok(DiskMode::Layer),
        None if reflinks => Ok(DiskMode::Reflink),
        None if cfg!(target_os = "linux") => Ok(DiskMode::Layer),
        None => Ok(DiskMode::Copy),
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct SnapshotManifest {
    pub version: u32,
    pub config: SandboxConfig,
    pub sha256: String,
    #[serde(default)]
    pub architecture: Option<String>,
}

impl Runtime {
    pub async fn open(mut config: RuntimeConfig) -> Result<Self> {
        if !(1..=MAX_RUNNING_LIMIT).contains(&config.max_running)
            || config.boot_timeout.is_zero()
            || config.stop_timeout.is_zero()
        {
            return Err(Error::InvalidInput(
                "capacity and timeouts must be positive".into(),
            ));
        }
        if let Some(budget) = config.memory_budget_mib
            && budget < u64::from(*crate::SANDBOX_MEMORY_MIB.start())
        {
            return Err(Error::InvalidInput(format!(
                "a memory budget of {budget} MiB holds no sandbox; the smallest takes {} MiB",
                crate::SANDBOX_MEMORY_MIB.start()
            )));
        }
        config.worker = std::fs::canonicalize(&config.worker)?;
        config.library = std::fs::canonicalize(&config.library)?;
        config.firmware = std::fs::canonicalize(&config.firmware)?;
        private_dir(&config.state_dir)?;
        config.state_dir = std::fs::canonicalize(&config.state_dir)?;
        let lock = locked(&config.state_dir.join("owner.lock"))?;
        private_dir(&config.state_dir.join("sandboxes"))?;
        private_dir(&config.state_dir.join("snapshots"))?;
        for kind in ["sandboxes", "snapshots"] {
            sweep_staging(&config.state_dir.join(kind));
        }
        let clones = std::sync::Mutex::new(crate::disk_copy::clones_in(
            &config.state_dir.join("sandboxes"),
        ));
        let disk = crate::disk_space::DiskGuard::measured_by(
            config.state_dir.clone(),
            config.min_free_disk_bytes,
            config.disk_probe.clone(),
        );
        let bases = config.state_dir.join("bases");
        if let Err(Error::InvalidInput(message)) = private_dir(&bases) {
            return Err(Error::InvalidInput(message));
        }
        let disk_mode = disk_mode(config.disk_mode, &bases)?;
        let bases = crate::bases::Bases::new(bases);
        let _ = bases.collect();
        let trash = config.state_dir.join("trash");
        private_dir(&trash)?;
        for entry in std::fs::read_dir(&trash)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .and_then(|s| uuid::Uuid::parse_str(s).ok())
                    .is_some()
            {
                remove_trash(&entry.path())?;
            }
        }
        let admission =
            Admission::new(config.max_running, MACOS_VM_LIMIT, config.memory_budget_mib);
        let authority = config
            .secret_store
            .as_ref()
            .map(|_| crate::secret_https::Authority::new())
            .transpose()?
            .map(Arc::new);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                admission,
                disk,
                clones,
                _lock: lock,
                authority,
                disk_mode,
                bases,
            }),
        })
    }

    pub async fn create(&self, config: SandboxConfig) -> Result<Sandbox> {
        self.create_verified(config, None).await
    }

    pub async fn reserve(&self, config: &SandboxConfig, wait: Duration) -> Result<Reservation> {
        config.validate()?;
        self.inner.validate_secrets(config)?;
        let deadline = tokio::time::Instant::now() + wait;
        let need = if is_machine(&config.image) {
            Need {
                memory_mib: machine_shape(&config.image)?.memory_mib.into(),
                macos: true,
            }
        } else {
            Need {
                memory_mib: config.memory_mib.into(),
                macos: false,
            }
        };
        let slot = self.inner.admission.admit(need, deadline).await?;
        Ok(Reservation { slot })
    }

    pub fn disk_space(&self) -> std::io::Result<crate::DiskSpace> {
        self.inner.disk.space()
    }

    pub fn min_free_disk_bytes(&self) -> u64 {
        self.inner.disk.min_free_bytes()
    }

    pub fn claim_disk(&self, bytes: u64) -> Result<crate::DiskClaim> {
        self.inner.disk.claim(bytes)
    }

    pub fn disk_mode(&self) -> DiskMode {
        self.inner.disk_mode
    }

    pub async fn read_archive<R: tokio::io::AsyncRead + Unpin>(
        &self,
        reader: R,
    ) -> Result<Importing<R>> {
        Ok(Importing {
            inner: self.inner.clone(),
            reading: crate::archive::Reading::start(reader).await?,
        })
    }

    pub fn collect_bases(&self) -> Result<()> {
        self.inner.bases.collect()
    }

    pub fn base_ready(&self, image: &Path) -> Option<bool> {
        let source = std::fs::canonicalize(image).ok()?;
        (self.inner.uses_bases() && !is_machine(&source) && source.is_file())
            .then(|| self.inner.pinned(&source) || self.inner.bases.ready(&source))
    }

    pub async fn prepare_base(&self, image: &Path, spare_bytes: u64) -> Result<()> {
        let inner = self.inner.clone();
        let image = image.to_path_buf();
        let (done, result) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("kumoba-base".into())
            .spawn(move || {
                let prepared =
                    std::fs::canonicalize(&image)
                        .map_err(Error::from)
                        .and_then(|source| {
                            if !inner.uses_bases() || is_machine(&source) || inner.pinned(&source) {
                                return Ok(());
                            }
                            inner.bases.with_base(
                                &source,
                                &mut |from, to| {
                                    inner.copy_claimed(
                                        crate::disk_copy::copy_disk,
                                        from,
                                        to,
                                        spare_bytes,
                                    )
                                },
                                |_| Ok(()),
                            )
                        });
                let _ = done.send(prepared);
            })?;
        result.await.map_err(|_| {
            Error::Io(std::io::Error::other(
                "preparing the shared disk stopped unexpectedly",
            ))
        })?
    }

    pub fn capacity(&self) -> Capacity {
        let usage = self.inner.admission.usage();
        Capacity {
            running: usage.running,
            max_running: self.inner.config.max_running,
            macos_running: usage.macos,
            macos_max_running: MACOS_VM_LIMIT,
            memory_mib_in_use: usage.memory_mib,
            memory_mib_budget: self.inner.admission.budget_mib(),
        }
    }

    pub(crate) async fn create_verified(
        &self,
        config: SandboxConfig,
        digest: Option<String>,
    ) -> Result<Sandbox> {
        self.create_verified_with_copy(config, digest, crate::disk_copy::copy_disk)
            .await
    }

    pub(crate) async fn create_verified_with_copy(
        &self,
        mut config: SandboxConfig,
        digest: Option<String>,
        copy: crate::disk_copy::CopyHook,
    ) -> Result<Sandbox> {
        config.validate()?;
        self.inner.validate_secrets(&config)?;
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let source = std::fs::canonicalize(&config.image)?;
            let machine = is_machine(&source);
            if !machine && !std::fs::metadata(&source)?.is_file() {
                return Err(Error::InvalidInput(
                    "image must be a regular raw disk file or a macOS image directory".into(),
                ));
            }
            if machine {
                if !config.mounts.is_empty() {
                    return Err(Error::InvalidInput(
                        "host mounts are not supported in macOS sandboxes yet".into(),
                    ));
                }
                let shape = machine_shape(&source)?;
                config.vcpus = shape.cpus;
                config.memory_mib = shape.memory_mib;
                config.validate()?;
            }
            inner.admission.check(config.memory_mib.into())?;
            let id = SandboxId(uuid::Uuid::new_v4());
            let parent = inner.config.state_dir.join("sandboxes");
            let staging = tempfile::Builder::new()
                .prefix(".creating-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in(&parent)?;
            let disk = if machine {
                let sources: Vec<PathBuf> =
                    MACHINE_FILES.iter().map(|name| source.join(name)).collect();
                let clones = inner.clones();
                let claim = inner
                    .disk
                    .claim(crate::disk_copy::bytes_needed(&sources, &parent, clones)?)?;
                claim.writing_into(staging.path());
                for name in MACHINE_FILES {
                    inner.copy_into(
                        &claim,
                        copy,
                        &source.join(name),
                        &staging.path().join(name),
                        clones,
                    )?;
                }
                Disk::Raw
            } else {
                inner.place_disk(&source, staging.path(), digest.as_deref(), copy)?
            };
            let (written, _) = disk.worker(staging.path());
            if machine
                && let Some(digest) = digest
                && hash_file(&written)? != digest
            {
                return Err(Error::Integrity);
            }
            std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o600))?;
            File::open(&written)?.sync_all()?;
            let manifest = Manifest {
                version: disk.manifest_version(),
                id,
                config,
                clean: true,
                disk,
            };
            save_manifest(staging.path(), &manifest)?;
            let directory = parent.join(id.to_string());
            std::fs::rename(staging.path(), &directory)?;
            File::open(&parent)?.sync_all()?;
            let lock = locked(&directory.join("disk.lock"))?;
            Ok(Sandbox::new(inner, directory, manifest, lock))
        })
        .await?
    }

    pub async fn get(&self, id: SandboxId) -> Result<Sandbox> {
        let directory = self
            .inner
            .config
            .state_dir
            .join("sandboxes")
            .join(id.to_string());
        let lock = locked(&directory.join("disk.lock"))?;
        let manifest: Manifest =
            serde_json::from_reader(File::open(directory.join("manifest.json"))?)?;
        if manifest.id != id || !matches!(manifest.version, 2 | 3) {
            return Err(Error::InvalidInput(
                "incompatible sandbox manifest; protocol v2 requires a rebuilt image".into(),
            ));
        }
        if manifest.version != manifest.disk.manifest_version() {
            return Err(Error::InvalidInput(
                "the sandbox manifest does not match its disk".into(),
            ));
        }
        manifest.config.validate()?;
        Ok(Sandbox::new(self.inner.clone(), directory, manifest, lock))
    }

    pub async fn list(&self) -> Result<Vec<SandboxId>> {
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(self.inner.config.state_dir.join("sandboxes"))? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(name) = entry.file_name().to_str()
                && let Ok(id) = name.parse()
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub async fn restore(&self, snapshot: &Snapshot) -> Result<Sandbox> {
        let directory = snapshot.directory.clone();
        let (config, digest) = tokio::task::spawn_blocking(move || {
            let manifest: SnapshotManifest =
                serde_json::from_reader(File::open(directory.join("snapshot.json"))?)?;
            if manifest.version != 2 {
                return Err(Error::Integrity);
            }
            if manifest
                .architecture
                .as_deref()
                .is_some_and(|arch| arch != std::env::consts::ARCH)
            {
                return Err(Error::InvalidInput(
                    "snapshot architecture does not match this host".into(),
                ));
            }
            let mut config = manifest.config;
            config.image = directory.join("root.raw");
            config.secrets.clear();
            config.mounts.clear();
            Ok((config, manifest.sha256))
        })
        .await??;
        self.create_verified(config, Some(digest)).await
    }

    pub fn open_snapshot(&self, path: impl AsRef<Path>) -> Result<Snapshot> {
        let directory = std::fs::canonicalize(path)?;
        if directory.parent() != Some(self.inner.config.state_dir.join("snapshots").as_path())
            || directory
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .is_none()
        {
            return Err(Error::InvalidInput(
                "snapshot must belong to this runtime store".into(),
            ));
        }
        Ok(Snapshot { directory })
    }

    pub async fn delete_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        let name = snapshot
            .directory
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            .ok_or_else(|| Error::InvalidInput("invalid snapshot path".into()))?;
        if snapshot.directory.parent()
            != Some(self.inner.config.state_dir.join("snapshots").as_path())
        {
            return Err(Error::InvalidInput(
                "snapshot must belong to this runtime store".into(),
            ));
        }
        let trash = self.inner.config.state_dir.join("trash").join(name);
        match self.open_snapshot(&snapshot.directory) {
            Ok(snapshot) => {
                std::fs::rename(&snapshot.directory, &trash)?;
                File::open(snapshot.directory.parent().unwrap())?.sync_all()?;
                File::open(trash.parent().unwrap())?.sync_all()?;
                remove_trash(&trash)
            }
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => remove_trash(&trash),
            Err(e) => Err(e),
        }
    }
}

pub(crate) fn snapshot(
    inner: Arc<Inner>,
    directory: &Path,
    disk: Disk,
    config: SandboxConfig,
) -> Result<Snapshot> {
    let parent = inner.config.state_dir.join("snapshots");
    let temp = tempfile::Builder::new()
        .prefix(".creating-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&parent)?;
    let target = temp.path().join("root.raw");
    match disk {
        Disk::Raw => {
            inner.copy_claimed(
                crate::disk_copy::copy_disk,
                &directory.join("root.raw"),
                &target,
                0,
            )?;
        }
        Disk::Layer => {
            let layer = directory.join(crate::layer::LAYER_FILE);
            let base = directory.join(crate::layer::BASE_FILE);
            let clones = inner.clones();
            let layer_bytes = std::os::unix::fs::MetadataExt::blocks(&std::fs::metadata(&layer)?)
                .saturating_mul(512);
            let claim = inner.disk.claim(
                crate::disk_copy::bytes_needed(std::slice::from_ref(&base), &parent, clones)?
                    .saturating_add(layer_bytes),
            )?;
            claim.writing_into(temp.path());
            crate::layer::flatten(&layer, &base, &target, |from, to| {
                inner.copy_into(&claim, crate::disk_copy::copy_disk, from, to, clones)
            })?;
        }
    }
    File::open(&target)?.sync_all()?;
    let manifest = SnapshotManifest {
        version: 2,
        config,
        sha256: hash_file(&target)?,
        architecture: Some(std::env::consts::ARCH.into()),
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(temp.path().join("snapshot.json"))?;
    serde_json::to_writer(&mut file, &manifest)?;
    file.sync_all()?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o400))?;
    let directory = parent.join(uuid::Uuid::new_v4().to_string());
    File::open(&target)?.sync_all()?;
    File::open(temp.path())?.sync_all()?;
    std::fs::rename(temp.path(), &directory)?;
    File::open(parent)?.sync_all()?;
    Ok(Snapshot { directory })
}

pub(crate) fn save_manifest(directory: &Path, manifest: &Manifest) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut temp, manifest)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(directory.join("manifest.json"))
        .map_err(|e| e.error)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}
fn private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err(Error::InvalidInput(
            "state directories must be private to their owner (mode 0700)".into(),
        ));
    }
    Ok(())
}
fn sweep_staging(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".creating-")
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn locked(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock_exclusive().map_err(|_| Error::InUse)?;
    Ok(file)
}
pub(crate) fn hash_file(path: &Path) -> Result<String> {
    let mut source = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(crate) fn remove_trash(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => File::open(path.parent().unwrap())?.sync_all()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn auto_gives_macos_layers_and_linux_clones_where_it_can() {
        let root = tempfile::tempdir().unwrap();
        let reflinks = crate::disk_copy::clones_in(root.path()) == Some(true);
        let picked = disk_mode(None, root.path()).unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(picked, DiskMode::Layer);
        } else if reflinks {
            assert_eq!(picked, DiskMode::Reflink);
        } else {
            assert_eq!(picked, DiskMode::Layer);
        }
        assert_eq!(
            disk_mode(Some(DiskMode::Copy), root.path()).unwrap(),
            DiskMode::Copy
        );
        assert_eq!(
            disk_mode(Some(DiskMode::Reflink), root.path()).is_ok(),
            reflinks
        );
    }

    #[tokio::test]
    async fn a_base_on_another_filesystem_is_copied_instead_of_linked() {
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let mut config = RuntimeConfig::new(
            "/usr/bin/false",
            "/usr/bin/false",
            "/usr/bin/false",
            root.path().join("state"),
        );
        config.disk_mode = Some(DiskMode::Layer);
        let runtime = Runtime::open(config).await.unwrap();
        let base = root.path().join("base.raw");
        std::fs::write(&base, b"shared disk").unwrap();
        let target = root.path().join("linked.raw");
        let cross_device = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(libc::EXDEV));
        runtime
            .inner
            .link_or_copy(cross_device, &base, &target)
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"shared disk");
        let copied = std::fs::metadata(&target).unwrap();
        assert_ne!(copied.ino(), std::fs::metadata(&base).unwrap().ino());
        assert_eq!(copied.permissions().mode() & 0o777, 0o400);
        let denied = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(libc::EACCES));
        assert!(
            runtime
                .inner
                .link_or_copy(denied, &base, &root.path().join("other.raw"))
                .is_err()
        );
    }
}
