use crate::model::{
    CreateRequest, MAX_WAIT_MS, Meta, NetworkMode, SecretSpec, Summary, UpdateRequest,
    check_label_keys, labels_match,
};
use kumoba::{
    EgressEndpoint, HttpConnectPolicy, Network, Reservation, Runtime, Sandbox, SandboxConfig,
    SecretId, SecretStore, SecretValue, State,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::sync::{Mutex, RwLock, Semaphore, SemaphorePermit};

pub const UPLOAD_SLOTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{1}")]
    Status(u16, String),
    #[error("{message}")]
    Coded {
        status: u16,
        code: &'static str,
        message: String,
    },
    #[error(transparent)]
    Sandbox(#[from] kumoba::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl ApiError {
    pub fn status(&self) -> u16 {
        match self {
            ApiError::Status(status, _) | ApiError::Coded { status, .. } => *status,
            ApiError::Sandbox(kumoba::Error::InvalidInput(_)) => 400,
            ApiError::Sandbox(kumoba::Error::NotRunning) => 409,
            ApiError::Sandbox(kumoba::Error::Deleted) => 404,
            ApiError::Sandbox(kumoba::Error::Capacity) => 429,
            ApiError::Sandbox(kumoba::Error::Busy | kumoba::Error::InUse) => 409,
            ApiError::Sandbox(kumoba::Error::Guest(_)) => 422,
            _ => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        if let ApiError::Coded { code, .. } = self {
            return code;
        }
        match self.status() {
            400 => "invalid_request",
            403 => "forbidden",
            404 => "not_found",
            408 => "request_timeout",
            409 => "conflict",
            413 => "request_too_large",
            422 => "guest_error",
            426 => "upgrade_required",
            429 => "capacity",
            502 => "bad_gateway",
            504 => "gateway_timeout",
            _ => "internal",
        }
    }

    pub fn not_found() -> Self {
        ApiError::Status(404, "sandbox not found".into())
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        ApiError::Status(400, message.into())
    }

    pub fn draining(message: &str) -> Self {
        ApiError::Coded {
            status: 409,
            code: "draining",
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Drain {
    #[default]
    Off,
    On {
        strict: bool,
    },
}

impl Drain {
    pub fn is_on(self) -> bool {
        matches!(self, Drain::On { .. })
    }

    pub fn is_strict(self) -> bool {
        self == Drain::On { strict: true }
    }

    fn log(self, source: &str) {
        let line = serde_json::json!({
            "type": "kumobad",
            "event": "drain",
            "draining": self.is_on(),
            "strict": self.is_strict(),
            "source": source,
        });
        eprintln!("{line}");
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

const DRAINING: &str = "kumobad is draining and creates no sandboxes";

const RESTART_DELETE_GRACE_MS: u64 = 60 * 60 * 1000;

async fn screen_answers(screen: &std::path::Path) -> Result<(), String> {
    use kumoba_protocol::screen::{HELLO, Parser, REFUSED};
    use tokio::io::AsyncReadExt;
    let silent = || "the sandbox's screen did not answer".to_string();
    let greeting = async {
        let mut stream = tokio::net::UnixStream::connect(screen).await.ok()?;
        let mut parser = Parser::default();
        let mut chunk = [0u8; 512];
        loop {
            if let Some(message) = parser.take().ok()? {
                return Some(message);
            }
            match stream.read(&mut chunk).await {
                Ok(count) if count > 0 => parser.push(&chunk[..count]),
                _ => return None,
            }
        }
    };
    match tokio::time::timeout(LIVE_START, greeting).await {
        Ok(Some((HELLO, _))) => Ok(()),
        Ok(Some((REFUSED, reason))) => Err(String::from_utf8_lossy(&reason).into_owned()),
        _ => Err(silent()),
    }
}

pub fn now_ms() -> u64 {
    crate::access_log::epoch_ms(SystemTime::now())
}

pub struct Entry {
    pub meta: std::sync::Mutex<Meta>,
    pub sandbox: Mutex<Sandbox>,
    activity_ms: AtomicU64,
    stopped_at_ms: AtomicU64,
    started: AtomicBool,
    operations: AtomicUsize,
    last_state: std::sync::Mutex<State>,
    secrets: std::sync::Mutex<BTreeMap<String, (SecretId, Vec<String>)>>,
    uploads: Semaphore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntrySnapshot {
    pub activity_ms: u64,
    pub stopped_at_ms: u64,
    pub started: bool,
    pub operations: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapAction {
    Stop,
    Delete,
}

pub fn reap_action(
    state: State,
    meta: &Meta,
    snapshot: EntrySnapshot,
    now_ms: u64,
) -> Option<ReapAction> {
    let minutes = |value: u32| u64::from(value) * 60_000;
    if snapshot.operations > 0 {
        return None;
    }
    match state {
        State::Running => (meta.auto_stop_minutes > 0
            && now_ms.saturating_sub(snapshot.activity_ms) >= minutes(meta.auto_stop_minutes))
        .then_some(ReapAction::Stop),
        State::Stopped => meta
            .auto_delete_minutes
            .filter(|delete_after| {
                snapshot.stopped_at_ms > 0
                    && now_ms.saturating_sub(snapshot.stopped_at_ms) >= minutes(*delete_after)
            })
            .map(|_| ReapAction::Delete),
        State::Deleted => None,
    }
}

pub fn exit_stamp(state: State, snapshot: EntrySnapshot, now_ms: u64) -> Option<u64> {
    (state == State::Stopped && snapshot.started && snapshot.stopped_at_ms == 0).then_some(now_ms)
}

pub struct OperationGuard(Arc<Entry>);

impl Drop for OperationGuard {
    fn drop(&mut self) {
        self.0.operations.fetch_sub(1, Ordering::SeqCst);
        self.0.touch();
    }
}

impl Entry {
    fn new(meta: Meta, sandbox: Sandbox, stopped_at_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            meta: std::sync::Mutex::new(meta),
            sandbox: Mutex::new(sandbox),
            activity_ms: AtomicU64::new(now_ms()),
            stopped_at_ms: AtomicU64::new(stopped_at_ms),
            started: AtomicBool::new(false),
            operations: AtomicUsize::new(0),
            last_state: std::sync::Mutex::new(State::Stopped),
            secrets: std::sync::Mutex::new(BTreeMap::new()),
            uploads: Semaphore::new(UPLOAD_SLOTS),
        })
    }

    pub async fn upload_slot(&self) -> SemaphorePermit<'_> {
        self.uploads
            .acquire()
            .await
            .expect("upload slots are never closed")
    }

    pub fn snapshot(&self) -> EntrySnapshot {
        EntrySnapshot {
            activity_ms: self.activity_ms.load(Ordering::SeqCst),
            stopped_at_ms: self.stopped_at_ms.load(Ordering::SeqCst),
            started: self.started.load(Ordering::SeqCst),
            operations: self.operations.load(Ordering::SeqCst),
        }
    }

    fn observe(&self, sandbox: &mut Sandbox) -> kumoba::Result<State> {
        let state = sandbox.state()?;
        if let Some(stamp) = exit_stamp(state, self.snapshot(), now_ms()) {
            let _ =
                self.stopped_at_ms
                    .compare_exchange(0, stamp, Ordering::SeqCst, Ordering::SeqCst);
        }
        *self.last_state.lock().expect("state lock") = state;
        Ok(state)
    }

    fn try_observe(&self) -> kumoba::Result<Option<State>> {
        let Ok(mut sandbox) = self.sandbox.try_lock() else {
            return Ok(None);
        };
        self.observe(&mut sandbox).map(Some)
    }

    fn last_state(&self) -> State {
        *self.last_state.lock().expect("state lock")
    }

    pub fn touch(&self) {
        self.activity_ms.store(now_ms(), Ordering::SeqCst);
    }

    pub fn begin(self: &Arc<Self>) -> OperationGuard {
        self.operations.fetch_add(1, Ordering::SeqCst);
        self.touch();
        OperationGuard(self.clone())
    }

    fn admit(&self, state: State) -> ApiResult<()> {
        if state != State::Running {
            return Err(ApiError::Status(409, "sandbox is not started".into()));
        }
        self.touch();
        Ok(())
    }

    pub fn meta(&self) -> Meta {
        self.meta.lock().expect("meta lock").clone()
    }
}

pub struct ServiceConfig {
    pub state_dir: PathBuf,
    pub images: BTreeMap<String, PathBuf>,
    pub view: PathBuf,
    pub max_running_source: crate::max_running::Source,
    pub labels: BTreeMap<String, String>,
    pub drain: Drain,
}

const LIVE_SOCKET: &str = "live.sock";
const LIVE_START: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct DroppedRecords(Arc<std::sync::Mutex<HashMap<String, u64>>>);

impl DroppedRecords {
    pub fn add(&self, id: &str, count: u64) {
        let mut dropped = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *dropped.entry(id.to_string()).or_insert(0) += count;
    }

    fn take_if(&self, id: &str, ready: impl Fn(u64) -> bool) -> Option<u64> {
        let mut dropped = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = *dropped.get(id)?;
        ready(count).then(|| dropped.remove(id)).flatten()
    }

    fn take_all(&self) -> Vec<(String, u64)> {
        let mut dropped = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        dropped.drain().collect()
    }
}

pub struct Service {
    pub runtime: Runtime,
    pub preview_key: crate::preview::PreviewKey,
    pub access_log: Arc<crate::access_log::AccessLog>,
    dropped: DroppedRecords,
    store: SecretStore,
    config: ServiceConfig,
    public_url: std::sync::RwLock<Option<String>>,
    entries: RwLock<HashMap<String, Arc<Entry>>>,
    host_id: String,
    digests: crate::host::ImageDigests,
    drain: tokio::sync::watch::Sender<Drain>,
    #[cfg(test)]
    pub copy_gate: RwLock<()>,
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Running => "started",
        State::Stopped => "stopped",
        State::Deleted => "destroyed",
    }
}

pub fn network_policy(spec: &crate::model::NetworkSpec) -> ApiResult<Network> {
    Ok(match spec.mode {
        NetworkMode::Blocked => Network::Disabled,
        NetworkMode::Open => Network::HttpConnect(HttpConnectPolicy::public_web()),
        NetworkMode::Allowlist => {
            let mut endpoints = Vec::new();
            let mut domains = Vec::new();
            for host in &spec.hosts {
                if let Some(domain) = host.strip_prefix("*.") {
                    domains.push(domain.to_string());
                    continue;
                }
                for port in [80, 443] {
                    endpoints.push(EgressEndpoint::new(host.clone(), port)?);
                }
            }
            Network::HttpConnect(HttpConnectPolicy::with_domains(endpoints, domains)?)
        }
    })
}

impl Service {
    pub async fn open(
        runtime: Runtime,
        store: SecretStore,
        config: ServiceConfig,
        mut access: tokio::sync::mpsc::Receiver<(kumoba::SandboxId, kumoba::AccessRecord)>,
        dropped: DroppedRecords,
    ) -> ApiResult<Arc<Self>> {
        std::fs::create_dir_all(config.state_dir.join("meta"))?;
        let preview_key =
            crate::preview::PreviewKey::load_or_create(&config.state_dir.join("preview.key"))?;
        let access_log = Arc::new(crate::access_log::AccessLog::open(
            config.state_dir.join("access"),
        )?);
        let host_id = crate::host::load_or_create_host_id(&config.state_dir)
            .map_err(|error| ApiError::Status(500, error))?;
        let digests = crate::host::ImageDigests::open(&config.state_dir);
        for path in config.images.values() {
            digests.digest(path);
        }
        if config.drain.is_on() {
            config.drain.log("startup");
        }
        let drain = tokio::sync::watch::Sender::new(config.drain);
        let service = Arc::new(Self {
            runtime,
            preview_key,
            access_log,
            dropped,
            store,
            config,
            public_url: std::sync::RwLock::new(None),
            entries: RwLock::new(HashMap::new()),
            host_id,
            digests,
            drain,
            #[cfg(test)]
            copy_gate: RwLock::new(()),
        });
        service.reconcile().await?;
        let recorder = service.clone();
        tokio::spawn(async move {
            while let Some((id, record)) = access.recv().await {
                let id = id.to_string();
                let labels = recorder.labels_of(&id).await;
                let entry = crate::access_log::AccessEntry::new(id.clone(), labels.clone(), record);
                match recorder.access_log.append(&entry) {
                    Ok(crate::access_log::Appended::Written) => {}
                    Ok(crate::access_log::Appended::OverCap) => recorder.dropped.add(&id, 1),
                    Err(error) => log("access_log_failed", &id, Some(ApiError::Io(error))),
                }
                if let Some(count) = recorder.dropped.take_if(&id, |count| {
                    count >= crate::access_log::DROPPED_MARKER_INTERVAL
                }) {
                    recorder.write_dropped_marker(&id, labels, count);
                }
            }
        });
        Ok(service)
    }

    async fn labels_of(&self, id: &str) -> BTreeMap<String, String> {
        self.entries
            .read()
            .await
            .get(id)
            .map(|entry| entry.meta().labels)
            .unwrap_or_default()
    }

    fn write_dropped_marker(&self, id: &str, labels: BTreeMap<String, String>, count: u64) {
        let marker =
            crate::access_log::AccessEntry::dropped_marker(id.to_string(), labels, now_ms(), count);
        if let Err(error) = self.access_log.append(&marker) {
            log("access_log_failed", id, Some(ApiError::Io(error)));
        }
    }

    async fn flush_dropped_markers(&self) {
        for (id, count) in self.dropped.take_all() {
            let labels = self.labels_of(&id).await;
            self.write_dropped_marker(&id, labels, count);
        }
    }

    pub async fn access_entries(
        &self,
        since_ms: u64,
        until_ms: u64,
        limit: usize,
        cursor: Option<crate::access_log::Cursor>,
    ) -> ApiResult<crate::access_log::Page> {
        let access_log = self.access_log.clone();
        tokio::task::spawn_blocking(move || access_log.query(since_ms, until_ms, limit, cursor))
            .await
            .map_err(std::io::Error::other)?
            .map_err(ApiError::from)
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.config
            .state_dir
            .join("meta")
            .join(format!("{id}.json"))
    }

    fn persist(&self, meta: &Meta) -> ApiResult<()> {
        let path = self.meta_path(&meta.id);
        let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("meta dir"))?;
        serde_json::to_writer(&mut file, meta).map_err(std::io::Error::other)?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    }

    async fn reconcile(&self) -> ApiResult<()> {
        let mut entries = self.entries.write().await;
        for id in self.runtime.list().await? {
            let key = id.to_string();
            let meta = match std::fs::read(self.meta_path(&key)) {
                Ok(bytes) => {
                    serde_json::from_slice::<Meta>(&bytes).map_err(std::io::Error::other)?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let mut orphan = self.runtime.get(id).await?;
                    orphan.delete().await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let mut sandbox = self.runtime.get(id).await?;
            if meta.ephemeral {
                sandbox.delete().await?;
                match std::fs::remove_file(self.meta_path(&key)) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
                log("run_deleted_after_restart", &key, None);
                continue;
            }
            if !sandbox.config().secrets.is_empty() {
                sandbox.update_secret_bindings(BTreeMap::new()).await?;
            }
            entries.insert(
                key,
                Entry::new(meta, sandbox, now_ms() + RESTART_DELETE_GRACE_MS),
            );
        }
        Ok(())
    }

    pub fn set_public_url(&self, url: Option<String>) {
        *self.public_url.write().expect("public url lock") =
            url.map(|url| url.trim_end_matches('/').to_string());
    }

    pub fn public_link(&self, path: &str) -> Option<String> {
        self.public_url
            .read()
            .expect("public url lock")
            .as_ref()
            .map(|base| format!("{base}{path}"))
    }

    pub fn max_running_source(&self) -> crate::max_running::Source {
        self.config.max_running_source
    }

    pub fn image_names(&self) -> Vec<String> {
        self.config.images.keys().cloned().collect()
    }

    pub fn info(&self) -> crate::host::Info {
        use crate::host::{ImageInfo, Limits, Shape};
        let capacity = self.runtime.capacity();
        crate::host::Info {
            host_id: self.host_id.clone(),
            hostname: crate::host::hostname(),
            version: env!("CARGO_PKG_VERSION"),
            guest_protocol_version: kumoba_protocol::VERSION,
            images: self
                .config
                .images
                .iter()
                .map(|(name, path)| ImageInfo {
                    name: name.clone(),
                    digest: self.digests.digest(path),
                })
                .collect(),
            platform: crate::host::platform(),
            limits: Limits {
                max_running: capacity.max_running,
                macos_max_running: cfg!(target_os = "macos").then_some(capacity.macos_max_running),
                defaults: Shape {
                    cpu: crate::model::DEFAULT_CPU,
                    memory_mib: crate::model::DEFAULT_MEMORY_MIB,
                },
                max: Shape {
                    cpu: *kumoba::SANDBOX_VCPUS.end(),
                    memory_mib: *kumoba::SANDBOX_MEMORY_MIB.end(),
                },
            },
            labels: self.config.labels.clone(),
            draining: self.drain().is_on(),
            drain_strict: self.drain().is_strict(),
        }
    }

    pub fn image_path(&self, name: &str) -> ApiResult<PathBuf> {
        self.config
            .images
            .get(name)
            .cloned()
            .ok_or_else(|| ApiError::bad_request(format!("unknown image {name}")))
    }

    pub async fn entry(&self, id: &str) -> ApiResult<Arc<Entry>> {
        self.entries
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(ApiError::not_found)
    }

    pub fn summary(&self, entry: &Arc<Entry>) -> ApiResult<Summary> {
        let state = match entry.try_observe()? {
            Some(state) => state,
            None => entry.last_state(),
        };
        Ok(Summary {
            meta: entry.meta(),
            state: state_name(state),
            last_activity_at_ms: entry.activity_ms.load(Ordering::SeqCst),
        })
    }

    fn sandbox_config(&self, request: &CreateRequest) -> ApiResult<SandboxConfig> {
        check_label_keys(&request.labels).map_err(ApiError::bad_request)?;
        let mut config = SandboxConfig::new(self.image_path(&request.image)?);
        config.vcpus = request.cpu;
        config.memory_mib = request.memory_mib;
        config.network = network_policy(&request.network)?;
        Ok(config)
    }

    pub fn drain(&self) -> Drain {
        *self.drain.borrow()
    }

    pub fn set_drain(&self, drain: Drain) {
        self.drain.send_replace(drain);
        drain.log("api");
    }

    fn admit_new(&self) -> ApiResult<()> {
        if self.drain().is_on() {
            return Err(ApiError::draining(DRAINING));
        }
        Ok(())
    }

    pub async fn reserve(&self, request: &CreateRequest) -> ApiResult<Reservation> {
        if request.wait_ms > MAX_WAIT_MS {
            return Err(ApiError::bad_request(format!(
                "waitMs is at most {MAX_WAIT_MS}"
            )));
        }
        self.admit_new()?;
        let config = self.sandbox_config(request)?;
        let mut drain = self.drain.subscribe();
        tokio::select! {
            reserved = self
                .runtime
                .reserve(&config, Duration::from_millis(request.wait_ms)) => Ok(reserved?),
            _ = drain.wait_for(|drain| drain.is_on()) => Err(ApiError::draining(DRAINING)),
        }
    }

    pub async fn create(&self, request: CreateRequest, ephemeral: bool) -> ApiResult<Summary> {
        self.admit_new()?;
        let config = self.sandbox_config(&request)?;
        #[cfg(test)]
        let _gate = self.copy_gate.read().await;
        let sandbox = self.runtime.create(config).await?;
        let meta = Meta {
            id: sandbox.id().to_string(),
            image: request.image,
            labels: request.labels,
            cpu: sandbox.config().vcpus,
            memory_mib: sandbox.config().memory_mib,
            auto_stop_minutes: request.auto_stop_minutes,
            auto_delete_minutes: request.auto_delete_minutes,
            network: request.network,
            created_at_ms: now_ms(),
            ephemeral,
        };
        self.persist(&meta)?;
        let entry = Entry::new(meta.clone(), sandbox, 0);
        self.entries
            .write()
            .await
            .insert(meta.id.clone(), entry.clone());
        self.summary(&entry)
    }

    pub async fn keep(&self, id: &str) -> ApiResult<()> {
        let entry = self.entry(id).await?;
        let mut meta = entry.meta.lock().expect("meta lock");
        meta.ephemeral = false;
        self.persist(&meta)
    }

    pub async fn list(
        &self,
        filter: &[(String, String)],
        limit: usize,
    ) -> ApiResult<(Vec<Summary>, bool)> {
        let entries: Vec<Arc<Entry>> = self.entries.read().await.values().cloned().collect();
        let mut matched = Vec::new();
        for entry in entries {
            if labels_match(&entry.meta().labels, filter) {
                matched.push(self.summary(&entry)?);
            }
        }
        Ok(newest_first(matched, limit))
    }

    pub async fn update(&self, id: &str, request: UpdateRequest) -> ApiResult<Summary> {
        if let Some(labels) = &request.labels {
            check_label_keys(labels).map_err(ApiError::bad_request)?;
        }
        let entry = self.entry(id).await?;
        if let Some(network) = &request.network {
            let policy = network_policy(network)?;
            let mut sandbox = entry.sandbox.lock().await;
            if sandbox.state()? != State::Stopped {
                return Err(ApiError::Status(
                    409,
                    "stop the sandbox before changing its network".into(),
                ));
            }
            sandbox.set_network(policy)?;
            entry.meta.lock().expect("meta lock").network = network.clone();
        }
        {
            let mut meta = entry.meta.lock().expect("meta lock");
            if let Some(labels) = request.labels {
                meta.labels = labels;
            }
            if let Some(minutes) = request.auto_stop_minutes {
                meta.auto_stop_minutes = minutes;
            }
            if let Some(minutes) = request.auto_delete_minutes {
                meta.auto_delete_minutes = minutes;
            }
            self.persist(&meta)?;
        }
        self.summary(&entry)
    }

    pub async fn start(&self, id: &str) -> ApiResult<Summary> {
        self.boot(id, None).await
    }

    pub async fn start_reserved(&self, id: &str, reservation: Reservation) -> ApiResult<Summary> {
        self.boot(id, Some(reservation)).await
    }

    async fn boot(&self, id: &str, reservation: Option<Reservation>) -> ApiResult<Summary> {
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            if sandbox.state()? != State::Running {
                match reservation {
                    Some(reservation) => sandbox.start_reserved(reservation).await?,
                    None if self.drain().is_strict() => {
                        return Err(ApiError::draining(
                            "kumobad is draining strictly and starts no stopped sandboxes",
                        ));
                    }
                    None => sandbox.start().await?,
                }
            }
            entry.started.store(true, Ordering::SeqCst);
            entry.stopped_at_ms.store(0, Ordering::SeqCst);
            entry.touch();
            entry.observe(&mut sandbox)?;
        }
        self.summary(&entry)
    }

    pub async fn stop(&self, id: &str) -> ApiResult<Summary> {
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            sandbox.stop().await?;
            entry.stopped_at_ms.store(now_ms(), Ordering::SeqCst);
            entry.observe(&mut sandbox)?;
        }
        self.summary(&entry)
    }

    async fn forget(&self, id: &str, entry: &Entry) {
        let secrets = std::mem::take(&mut *entry.secrets.lock().expect("secrets lock"));
        for (secret, _) in secrets.into_values() {
            let _ = self.store.delete(secret);
        }
        self.entries.write().await.remove(id);
        let _ = std::fs::remove_file(self.meta_path(id));
    }

    pub async fn delete(&self, id: &str) -> ApiResult<()> {
        let entry = self.entry(id).await?;
        entry.sandbox.lock().await.delete().await?;
        let secrets = std::mem::take(&mut *entry.secrets.lock().expect("secrets lock"));
        for (secret, _) in secrets.into_values() {
            self.store.delete(secret)?;
        }
        self.entries.write().await.remove(id);
        match std::fs::remove_file(self.meta_path(id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    pub async fn put_secrets(&self, id: &str, specs: Vec<SecretSpec>) -> ApiResult<Vec<String>> {
        let entry = self.entry(id).await?;
        let mut sandbox = entry.sandbox.lock().await;
        let mut current = entry.secrets.lock().expect("secrets lock").clone();
        let mut next = BTreeMap::new();
        for spec in specs {
            if spec.hosts.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "secret {} has no hosts",
                    spec.name
                )));
            }
            let scope = HttpConnectPolicy::new(
                spec.hosts
                    .iter()
                    .map(|host| EgressEndpoint::new(host.clone(), 443))
                    .collect::<Result<Vec<_>, _>>()?,
            )?;
            let value = SecretValue::new(spec.value)?;
            let secret = match current.remove(&spec.name) {
                Some((secret, _)) => {
                    self.store.rotate(secret, value)?;
                    self.store.update_scope(secret, scope)?;
                    secret
                }
                None => {
                    let store_name = format!("g_{}", unique_suffix());
                    self.store.create(store_name, value, scope)?.id
                }
            };
            next.insert(spec.name, (secret, spec.env_vars));
        }
        let bindings: BTreeMap<String, SecretId> = next
            .values()
            .flat_map(|(secret, env_vars)| env_vars.iter().map(move |name| (name.clone(), *secret)))
            .collect();
        sandbox.update_secret_bindings(bindings.clone()).await?;
        for (secret, _) in current.into_values() {
            self.store.delete(secret)?;
        }
        *entry.secrets.lock().expect("secrets lock") = next;
        Ok(bindings.into_keys().collect())
    }

    pub async fn delete_secrets(&self, names: &[String]) -> ApiResult<Vec<String>> {
        let entries: Vec<(String, Arc<Entry>)> = self
            .entries
            .read()
            .await
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let mut deleted = std::collections::BTreeSet::new();
        for (id, entry) in entries {
            let remaining: Vec<SecretSpecRef> = {
                let secrets = entry.secrets.lock().expect("secrets lock");
                if !names.iter().any(|name| secrets.contains_key(name)) {
                    continue;
                }
                secrets
                    .iter()
                    .filter(|(name, _)| !names.contains(name))
                    .map(|(_, (secret, env_vars))| SecretSpecRef {
                        secret: *secret,
                        env_vars: env_vars.clone(),
                    })
                    .collect()
            };
            let bindings: BTreeMap<String, SecretId> = remaining
                .iter()
                .flat_map(|spec| spec.env_vars.iter().map(|name| (name.clone(), spec.secret)))
                .collect();
            entry
                .sandbox
                .lock()
                .await
                .update_secret_bindings(bindings)
                .await?;
            let mut secrets = entry.secrets.lock().expect("secrets lock");
            for name in names {
                if let Some((secret, _)) = secrets.remove(name) {
                    self.store.delete(secret)?;
                    deleted.insert(name.clone());
                }
            }
            log("secrets_deleted", &id, None);
        }
        Ok(deleted.into_iter().collect())
    }

    pub async fn supports_shell(&self, entry: &Entry) -> bool {
        entry.sandbox.lock().await.supports_shell()
    }

    pub async fn live_view(
        &self,
        id: &str,
        start: bool,
    ) -> ApiResult<Option<(Arc<Entry>, PathBuf)>> {
        let entry = self.entry(id).await?;
        let sandbox = entry.sandbox.lock().await;
        let Some(screen) = sandbox.screen_socket() else {
            return Ok(None);
        };
        let live = screen.with_file_name(LIVE_SOCKET);
        let unavailable = |detail: String| {
            ApiError::Status(422, format!("the live view did not start ({detail})"))
        };
        if start {
            screen_answers(&screen).await.map_err(unavailable)?;
        }
        if start && tokio::net::UnixStream::connect(&live).await.is_err() {
            if !self.config.view.is_file() {
                return Err(unavailable(format!(
                    "{} is missing; install it next to kumobad or set KUMOBAD_VIEW",
                    self.config.view.display()
                )));
            }
            let tokens = self.preview_key.view_tokens(id);
            let mut child = tokio::process::Command::new(&self.config.view)
                .env("KUMOBA_VIEW_TOKEN", tokens.control)
                .env("KUMOBA_VIEW_WATCH_TOKEN", tokens.watch)
                .arg("--screen")
                .arg(&screen)
                .arg("--listen")
                .arg(format!("unix:{}", live.display()))
                .arg("--owned")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|error| unavailable(error.to_string()))?;
            let owner = child.stdin.take();
            tokio::spawn(async move {
                let _ = child.wait().await;
                drop(owner);
            });
            let deadline = tokio::time::Instant::now() + LIVE_START;
            while tokio::net::UnixStream::connect(&live).await.is_err() {
                if tokio::time::Instant::now() >= deadline {
                    return Err(unavailable("it did not start listening".into()));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        drop(sandbox);
        Ok(Some((entry, live)))
    }

    pub async fn running_agent(
        &self,
        id: &str,
        command: Option<kumoba::Command>,
    ) -> ApiResult<(Arc<Entry>, kumoba::Agent, Option<kumoba::Command>)> {
        let entry = self.entry(id).await?;
        let mut sandbox = entry.sandbox.lock().await;
        entry.admit(sandbox.state()?)?;
        let prepared = command
            .map(|command| sandbox.prepare_command(command))
            .transpose()?;
        let agent = sandbox.agent()?;
        drop(sandbox);
        Ok((entry, agent, prepared))
    }

    pub async fn reap(&self) {
        self.flush_dropped_markers().await;
        if let Err(error) = self
            .access_log
            .prune(now_ms(), crate::access_log::RETENTION)
        {
            log("access_log_prune_failed", "", Some(ApiError::Io(error)));
        }
        let entries: Vec<(String, Arc<Entry>)> = self
            .entries
            .read()
            .await
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let now = now_ms();
        for (id, entry) in entries {
            let meta = entry.meta();
            let Ok(Some(state)) = entry.try_observe() else {
                continue;
            };
            match reap_action(state, &meta, entry.snapshot(), now) {
                Some(ReapAction::Stop) => {
                    let Ok(mut sandbox) = entry.sandbox.try_lock() else {
                        continue;
                    };
                    if matches!(sandbox.state(), Ok(State::Running))
                        && reap_action(State::Running, &meta, entry.snapshot(), now_ms())
                            == Some(ReapAction::Stop)
                    {
                        let result = sandbox.stop().await;
                        if result.is_ok() {
                            entry.stopped_at_ms.store(now_ms(), Ordering::SeqCst);
                            let _ = entry.observe(&mut sandbox);
                        }
                        log("auto_stop", &id, result.err().map(ApiError::from));
                    }
                    continue;
                }
                Some(ReapAction::Delete) => {}
                None => continue,
            }
            let stopped_at = entry.stopped_at_ms.load(Ordering::SeqCst);
            {
                let Ok(mut sandbox) = entry.sandbox.try_lock() else {
                    continue;
                };
                if !matches!(sandbox.state(), Ok(State::Stopped))
                    || entry.stopped_at_ms.load(Ordering::SeqCst) != stopped_at
                    || entry.operations.load(Ordering::SeqCst) > 0
                {
                    continue;
                }
                let result = sandbox.delete().await;
                drop(sandbox);
                if result.is_ok() {
                    self.forget(&id, &entry).await;
                }
                log("auto_delete", &id, result.err().map(ApiError::from));
            }
        }
    }

    pub async fn stop_all(&self) {
        let entries: Vec<Arc<Entry>> = self.entries.read().await.values().cloned().collect();
        for entry in entries {
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                entry.sandbox.lock().await.stop().await
            })
            .await;
        }
    }
}

struct SecretSpecRef {
    secret: SecretId,
    env_vars: Vec<String>,
}

fn unique_suffix() -> String {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{:x}{:x}", now_ms(), COUNTER.fetch_add(1, Ordering::SeqCst))
}

pub(crate) fn log(event: &str, id: &str, error: Option<ApiError>) {
    let line = serde_json::json!({
        "type": "kumobad",
        "event": event,
        "sandboxId": id,
        "error": error.map(|error| error.to_string()),
    });
    crate::stderr::line(line);
}

fn newest_first(mut matched: Vec<Summary>, limit: usize) -> (Vec<Summary>, bool) {
    matched.sort_by(|left, right| {
        right
            .meta
            .created_at_ms
            .cmp(&left.meta.created_at_ms)
            .then_with(|| left.meta.id.cmp(&right.meta.id))
    });
    let truncated = matched.len() > limit;
    matched.truncate(limit);
    (matched, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn screen_that_says(message: Option<Vec<u8>>) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("view.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            if let Some(message) = message {
                for byte in message {
                    stream.write_all(&[byte]).await.unwrap();
                }
            }
        });
        screen_answers(&path).await
    }

    #[tokio::test]
    async fn a_desktop_link_waits_for_the_screen_and_passes_on_a_refusal() {
        use kumoba_protocol::screen::{HELLO, REFUSED, frame, size};
        let hello = frame(HELLO, &size(1280, 800));
        assert_eq!(screen_that_says(Some(hello)).await, Ok(()));
        let refusal = frame(REFUSED, b"no desktop session");
        assert_eq!(
            screen_that_says(Some(refusal)).await,
            Err("no desktop session".into())
        );
        assert!(screen_that_says(None).await.is_err());
        let missing = std::path::Path::new("/nonexistent/view.sock");
        assert!(screen_answers(missing).await.is_err());
    }

    #[tokio::test]
    async fn a_restart_deletes_run_sandboxes_and_adopts_the_rest() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let run = runtime
            .create(SandboxConfig::new(daemon.image()))
            .await
            .unwrap()
            .id();
        let kept = runtime
            .create(SandboxConfig::new(daemon.image()))
            .await
            .unwrap()
            .id();
        let meta_dir = daemon.meta_dir();
        std::fs::create_dir_all(&meta_dir).unwrap();
        let write = |id: kumoba::SandboxId, extra: &str| {
            std::fs::write(
                meta_dir.join(format!("{id}.json")),
                format!(
                    r#"{{"id":"{id}","image":"default","labels":{{}},"cpu":1,"memoryMib":512,"autoStopMinutes":0,"autoDeleteMinutes":null,"network":{{"mode":"open","hosts":[]}},"createdAtMs":0{extra}}}"#
                ),
            )
            .unwrap();
        };
        write(run, r#","ephemeral":true"#);
        write(kept, "");
        let service = daemon.service(runtime.clone()).await;
        assert_eq!(runtime.list().await.unwrap(), vec![kept]);
        assert!(!meta_dir.join(format!("{run}.json")).exists());
        assert!(service.entry(&run.to_string()).await.is_err());
        let adopted = service.entry(&kept.to_string()).await.unwrap();
        assert!(!adopted.meta().ephemeral);
        let summary = serde_json::to_value(service.summary(&adopted).unwrap()).unwrap();
        assert!(summary.get("ephemeral").is_none());
    }

    #[tokio::test]
    async fn only_run_sandboxes_are_recorded_as_ephemeral() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        for ephemeral in [false, true] {
            let request = serde_json::from_str(r#"{"image":"default"}"#).unwrap();
            let id = service.create(request, ephemeral).await.unwrap().meta.id;
            let persisted: Meta = serde_json::from_slice(
                &std::fs::read(daemon.meta_dir().join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(persisted.ephemeral, ephemeral);
        }
    }

    fn meta(auto_stop_minutes: u32, auto_delete_minutes: Option<u32>) -> Meta {
        Meta {
            id: "sbx".into(),
            image: "test".into(),
            labels: BTreeMap::new(),
            cpu: 1,
            memory_mib: 512,
            auto_stop_minutes,
            auto_delete_minutes,
            network: crate::model::NetworkSpec::default(),
            created_at_ms: 0,
            ephemeral: false,
        }
    }

    fn snapshot(activity_ms: u64, stopped_at_ms: u64, operations: usize) -> EntrySnapshot {
        EntrySnapshot {
            activity_ms,
            stopped_at_ms,
            started: false,
            operations,
        }
    }

    fn tick(
        state: State,
        meta: &Meta,
        snapshot: &mut EntrySnapshot,
        now_ms: u64,
    ) -> Option<ReapAction> {
        if let Some(stamp) = exit_stamp(state, *snapshot, now_ms) {
            snapshot.stopped_at_ms = stamp;
        }
        reap_action(state, meta, *snapshot, now_ms)
    }

    fn started() -> EntrySnapshot {
        EntrySnapshot {
            started: true,
            ..snapshot(0, 0, 0)
        }
    }

    const MINUTE: u64 = 60_000;

    async fn stopped_entry(root: &std::path::Path) -> Arc<Entry> {
        for name in ["worker", "library", "firmware", "image.raw"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let runtime = Runtime::open(kumoba::RuntimeConfig::new(
            root.join("worker"),
            root.join("library"),
            root.join("firmware"),
            root.join("state"),
        ))
        .await
        .unwrap();
        let sandbox = runtime
            .create(SandboxConfig::new(root.join("image.raw")))
            .await
            .unwrap();
        Entry::new(meta(15, None), sandbox, 0)
    }

    async fn booting_service(
        root: &std::path::Path,
        boot_timeout: Duration,
    ) -> (Arc<Service>, String) {
        use std::os::unix::fs::PermissionsExt;
        for name in ["library", "firmware", "image.raw"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let worker = root.join("worker");
        std::fs::write(&worker, "#!/bin/sh\nexec /bin/sleep 600\n").unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = kumoba::RuntimeConfig::new(
            worker,
            root.join("library"),
            root.join("firmware"),
            root.join("state"),
        );
        config.boot_timeout = boot_timeout;
        let runtime = Runtime::open(config).await.unwrap();
        let (_access, receiver) = tokio::sync::mpsc::channel(1);
        let service = Service::open(
            runtime,
            SecretStore::new(),
            ServiceConfig {
                state_dir: root.join("daemon"),
                images: BTreeMap::from([("test".to_string(), root.join("image.raw"))]),
                view: root.join("kumoba-view"),
                max_running_source: crate::max_running::Source::Fixed,
                labels: BTreeMap::new(),
                drain: Drain::Off,
            },
            receiver,
            DroppedRecords::default(),
        )
        .await
        .unwrap();
        let created = service
            .create(
                CreateRequest {
                    image: "test".into(),
                    labels: BTreeMap::new(),
                    cpu: 1,
                    memory_mib: 512,
                    auto_stop_minutes: 1,
                    auto_delete_minutes: Some(1),
                    network: crate::model::NetworkSpec::default(),
                    start: false,
                    wait_ms: 0,
                },
                false,
            )
            .await
            .unwrap();
        (service, created.meta.id)
    }

    async fn begin_boot(
        service: &Arc<Service>,
        id: &str,
    ) -> tokio::task::JoinHandle<ApiResult<Summary>> {
        let entry = service.entry(id).await.unwrap();
        let booting = {
            let service = service.clone();
            let id = id.to_string();
            tokio::spawn(async move { service.start(&id).await })
        };
        while entry.sandbox.try_lock().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        booting
    }

    const PROMPTLY: Duration = Duration::from_millis(500);

    #[tokio::test]
    async fn listing_and_reaping_do_not_wait_for_a_boot() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_secs(60)).await;
        let entry = service.entry(&id).await.unwrap();
        let booting = begin_boot(&service, &id).await;
        entry.activity_ms.store(0, Ordering::SeqCst);

        let (listed, _) = tokio::time::timeout(PROMPTLY, service.list(&[], 10))
            .await
            .expect("list waited for the boot")
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, "stopped");
        assert_eq!(service.summary(&entry).unwrap().state, "stopped");
        tokio::time::timeout(PROMPTLY, service.reap())
            .await
            .expect("the reaper waited for the boot");

        assert!(!booting.is_finished());
        assert!(service.entry(&id).await.is_ok());
        booting.abort();
    }

    #[tokio::test]
    async fn stopping_or_deleting_a_booting_sandbox_waits_for_the_boot() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_secs(1)).await;
        let booting = begin_boot(&service, &id).await;
        let stopped = service.stop(&id).await.unwrap();
        assert!(booting.is_finished());
        assert!(booting.await.unwrap().is_err());
        assert_eq!(stopped.state, "stopped");
        let listed = service.list(&[], 10).await.unwrap().0;
        assert_eq!(listed[0].state, "stopped");

        let booting = begin_boot(&service, &id).await;
        service.delete(&id).await.unwrap();
        assert!(booting.await.unwrap().is_err());
        assert!(service.entry(&id).await.is_err());
        assert!(service.list(&[], 10).await.unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn uploads_past_the_slot_limit_wait_for_a_free_slot() {
        let root = tempfile::tempdir().unwrap();
        let entry = stopped_entry(root.path()).await;
        let mut held = Vec::new();
        for _ in 0..UPLOAD_SLOTS {
            held.push(entry.upload_slot().await);
        }
        let waiting = tokio::time::timeout(Duration::from_millis(100), entry.upload_slot()).await;
        assert!(waiting.is_err());
        held.pop();
        let freed = tokio::time::timeout(Duration::from_secs(5), entry.upload_slot()).await;
        assert!(freed.is_ok());
    }

    #[tokio::test]
    async fn reaching_a_running_sandbox_counts_as_activity() {
        let root = tempfile::tempdir().unwrap();
        let entry = stopped_entry(root.path()).await;
        entry.activity_ms.store(0, Ordering::SeqCst);
        assert!(matches!(
            entry.admit(State::Stopped),
            Err(ApiError::Status(409, _))
        ));
        assert_eq!(entry.snapshot().activity_ms, 0);
        entry.admit(State::Running).unwrap();
        assert!(entry.snapshot().activity_ms > 0);
        assert_eq!(
            reap_action(State::Running, &entry.meta(), entry.snapshot(), now_ms()),
            None
        );
    }

    #[test]
    fn running_sandboxes_stop_only_when_idle_past_their_limit() {
        let m = meta(15, None);
        assert_eq!(
            reap_action(State::Running, &m, snapshot(0, 0, 0), 15 * MINUTE),
            Some(ReapAction::Stop)
        );
        assert_eq!(
            reap_action(State::Running, &m, snapshot(0, 0, 0), 15 * MINUTE - 1),
            None
        );
        assert_eq!(
            reap_action(State::Running, &m, snapshot(0, 0, 1), 60 * MINUTE),
            None
        );
        assert_eq!(
            reap_action(State::Running, &meta(0, None), snapshot(0, 0, 0), u64::MAX),
            None
        );
        assert_eq!(
            reap_action(State::Running, &m, snapshot(10 * MINUTE, 0, 0), 24 * MINUTE),
            None
        );
    }

    #[test]
    fn stopped_sandboxes_delete_only_after_a_recorded_stop() {
        let m = meta(15, Some(30));
        assert_eq!(
            reap_action(State::Stopped, &m, snapshot(0, MINUTE, 0), 31 * MINUTE),
            Some(ReapAction::Delete)
        );
        assert_eq!(
            reap_action(State::Stopped, &m, snapshot(0, MINUTE, 0), 30 * MINUTE),
            None
        );
        assert_eq!(
            reap_action(State::Stopped, &m, snapshot(0, 0, 0), u64::MAX),
            None
        );
        assert_eq!(
            reap_action(
                State::Stopped,
                &meta(15, None),
                snapshot(0, MINUTE, 0),
                u64::MAX
            ),
            None
        );
        assert_eq!(
            reap_action(State::Stopped, &m, snapshot(0, MINUTE, 2), u64::MAX),
            None
        );
        assert_eq!(
            reap_action(State::Deleted, &m, snapshot(0, MINUTE, 0), u64::MAX),
            None
        );
        let restarted = snapshot(0, 5 * MINUTE + RESTART_DELETE_GRACE_MS, 0);
        assert_eq!(
            reap_action(
                State::Stopped,
                &m,
                restarted,
                5 * MINUTE + RESTART_DELETE_GRACE_MS + 29 * MINUTE
            ),
            None
        );
        assert_eq!(
            reap_action(
                State::Stopped,
                &m,
                restarted,
                5 * MINUTE + RESTART_DELETE_GRACE_MS + 30 * MINUTE
            ),
            Some(ReapAction::Delete)
        );
    }

    #[test]
    fn a_sandbox_that_exits_on_its_own_is_deleted_after_its_limit() {
        let m = meta(0, Some(30));
        let mut entry = started();
        assert_eq!(tick(State::Running, &m, &mut entry, MINUTE), None);
        assert_eq!(tick(State::Stopped, &m, &mut entry, 2 * MINUTE), None);
        assert_eq!(tick(State::Stopped, &m, &mut entry, 31 * MINUTE), None);
        assert_eq!(
            tick(State::Stopped, &m, &mut entry, 32 * MINUTE),
            Some(ReapAction::Delete)
        );
    }

    #[test]
    fn the_exit_time_is_recorded_once_per_run_and_only_after_a_start() {
        let mut never_started = snapshot(0, 0, 0);
        let m = meta(0, Some(30));
        assert_eq!(tick(State::Stopped, &m, &mut never_started, u64::MAX), None);
        assert_eq!(never_started.stopped_at_ms, 0);

        let mut entry = started();
        tick(State::Stopped, &m, &mut entry, 2 * MINUTE);
        tick(State::Stopped, &m, &mut entry, 10 * MINUTE);
        assert_eq!(entry.stopped_at_ms, 2 * MINUTE);

        entry.stopped_at_ms = 0;
        tick(State::Running, &m, &mut entry, 20 * MINUTE);
        assert_eq!(entry.stopped_at_ms, 0);
        tick(State::Stopped, &m, &mut entry, 40 * MINUTE);
        assert_eq!(entry.stopped_at_ms, 40 * MINUTE);
        assert_eq!(tick(State::Stopped, &m, &mut entry, 69 * MINUTE), None);
        assert_eq!(
            tick(State::Stopped, &m, &mut entry, 70 * MINUTE),
            Some(ReapAction::Delete)
        );

        let mut stopped_by_hand = EntrySnapshot {
            stopped_at_ms: 5 * MINUTE,
            ..started()
        };
        tick(State::Stopped, &m, &mut stopped_by_hand, 50 * MINUTE);
        assert_eq!(stopped_by_hand.stopped_at_ms, 5 * MINUTE);

        let mut kept = started();
        let keep = meta(0, None);
        assert_eq!(tick(State::Stopped, &keep, &mut kept, 3 * MINUTE), None);
        assert_eq!(kept.stopped_at_ms, 3 * MINUTE);
        assert_eq!(tick(State::Stopped, &keep, &mut kept, u64::MAX), None);

        let mut deleted = started();
        tick(State::Deleted, &m, &mut deleted, 3 * MINUTE);
        assert_eq!(deleted.stopped_at_ms, 0);
    }

    fn listed(id: &str, created_at_ms: u64) -> Summary {
        Summary {
            meta: Meta {
                id: id.into(),
                created_at_ms,
                ..meta(15, None)
            },
            state: "running",
            last_activity_at_ms: 0,
        }
    }

    fn ids(page: &(Vec<Summary>, bool)) -> (Vec<&str>, bool) {
        (
            page.0
                .iter()
                .map(|summary| summary.meta.id.as_str())
                .collect(),
            page.1,
        )
    }

    #[test]
    fn listing_keeps_the_newest_sandboxes_when_it_truncates() {
        let all = vec![
            listed("b", 2),
            listed("d", 4),
            listed("a", 1),
            listed("c", 3),
        ];
        assert_eq!(ids(&newest_first(all.clone(), 2)), (vec!["d", "c"], true));
        assert_eq!(
            ids(&newest_first(all.clone(), 4)),
            (vec!["d", "c", "b", "a"], false)
        );
        assert_eq!(ids(&newest_first(all, 0)), (vec![], true));
        assert_eq!(ids(&newest_first(vec![], 2)), (vec![], false));
    }

    #[test]
    fn sandboxes_created_in_the_same_millisecond_list_by_id() {
        let all = vec![
            listed("y", 5),
            listed("old", 1),
            listed("x", 5),
            listed("z", 5),
        ];
        assert_eq!(
            ids(&newest_first(all.clone(), 4)),
            (vec!["x", "y", "z", "old"], false)
        );
        assert_eq!(ids(&newest_first(all, 2)), (vec!["x", "y"], true));
    }
}
