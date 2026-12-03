use crate::events::{DeleteReason, Event, EventKind, StopReason};
use crate::model::{
    Archived, CreateRequest, MAX_IMAGE_NAME, MAX_WAIT_MS, Meta, NetworkMode, SecretSpec, Summary,
    UpdateRequest, Updated, check_label_keys, labels_match,
};
use crate::stderr::Level;
use kumoba::{
    EgressEndpoint, HttpConnectPolicy, Network, Reservation, Runtime, Sandbox, SandboxConfig,
    SecretChange, SecretId, SecretStore, SecretValue, State,
};
use serde::Serialize;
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
    #[error("{message}")]
    Reasoned {
        status: u16,
        reason: &'static str,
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
            ApiError::Status(status, _)
            | ApiError::Coded { status, .. }
            | ApiError::Reasoned { status, .. } => *status,
            ApiError::Sandbox(kumoba::Error::InvalidInput(_)) => 400,
            ApiError::Sandbox(kumoba::Error::NotRunning) => 409,
            ApiError::Sandbox(kumoba::Error::Deleted) => 404,
            ApiError::Sandbox(kumoba::Error::Capacity) => 429,
            ApiError::Sandbox(kumoba::Error::ExceedsHostMemory { .. }) => 422,
            ApiError::Sandbox(kumoba::Error::DiskFull { .. }) => 507,
            ApiError::Sandbox(kumoba::Error::Busy | kumoba::Error::InUse) => 409,
            ApiError::Sandbox(kumoba::Error::Guest(_)) => 422,
            _ => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            ApiError::Coded { code, .. } => return code,
            ApiError::Sandbox(kumoba::Error::ExceedsHostMemory { .. }) => {
                return "exceeds_host_memory";
            }
            _ => {}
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
            503 => "unavailable",
            504 => "gateway_timeout",
            507 => "disk_full",
            _ => "internal",
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        match self {
            ApiError::Reasoned { reason, .. } => Some(reason),
            ApiError::Sandbox(kumoba::Error::NotRunning) => Some("not_started"),
            ApiError::Sandbox(kumoba::Error::Busy | kumoba::Error::InUse) => Some("busy"),
            ApiError::Sandbox(kumoba::Error::Deleted) => Some("sandbox_not_found"),
            ApiError::Sandbox(kumoba::Error::OutcomeUnknown(_)) => Some("outcome_unknown"),
            _ => None,
        }
    }

    pub fn sandbox_not_found(id: &str) -> Self {
        ApiError::Reasoned {
            status: 404,
            reason: "sandbox_not_found",
            message: format!("sandbox {id} not found"),
        }
    }

    pub fn not_started(id: &str) -> Self {
        ApiError::Reasoned {
            status: 409,
            reason: "not_started",
            message: format!("sandbox {id} is not started"),
        }
    }

    pub fn unknown_image(name: &str, available: &[String]) -> Self {
        let available = if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        };
        ApiError::Reasoned {
            status: 400,
            reason: "unknown_image",
            message: format!("unknown image {name}; the images here are: {available}"),
        }
    }

    pub fn invalid_cursor() -> Self {
        ApiError::Reasoned {
            status: 400,
            reason: "invalid_cursor",
            message: "invalid cursor".into(),
        }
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

    pub fn not_idle(idle_ms: u64) -> Self {
        ApiError::Coded {
            status: 409,
            code: "not_idle",
            message: format!(
                "the sandbox has open operations or was active in the last {idle_ms} ms, so it was left running"
            ),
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
        crate::stderr::event(
            Level::Info,
            "drain",
            serde_json::json!({
                "draining": self.is_on(),
                "strict": self.is_strict(),
                "source": source,
            }),
        );
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

const DRAINING: &str = "kumobad is draining and creates no sandboxes";

const RESTART_DELETE_GRACE_MS: u64 = 60 * 60 * 1000;
const SHUTDOWN_PARALLEL: usize = 16;
const SHUTDOWN_STOP: Duration = Duration::from_secs(15);
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(60);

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
    operations: AtomicUsize,
    previews: AtomicUsize,
    last_state: std::sync::Mutex<State>,
    secrets: std::sync::Mutex<BTreeMap<String, (SecretId, Vec<String>)>>,
    uploads: Semaphore,
    deleted: AtomicBool,
    stop_intent: std::sync::Mutex<Option<(StopReason, SystemTime)>>,
    stopped_disk_bytes: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntrySnapshot {
    pub activity_ms: u64,
    pub stopped_at_ms: u64,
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
            && idle_for(snapshot, now_ms, minutes(meta.auto_stop_minutes)))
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

pub struct OperationGuard {
    entry: Arc<Entry>,
    preview: bool,
}

impl OperationGuard {
    pub fn entry(&self) -> &Arc<Entry> {
        &self.entry
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        self.entry.touch();
        if self.preview {
            self.entry.previews.fetch_sub(1, Ordering::SeqCst);
        }
        self.entry.operations.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn idle_for(snapshot: EntrySnapshot, now_ms: u64, idle_ms: u64) -> bool {
    snapshot.operations == 0 && now_ms.saturating_sub(snapshot.activity_ms) >= idle_ms
}

fn listed_idle(summary: &Summary, now_ms: u64, idle_ms: u64) -> bool {
    let seen = EntrySnapshot {
        activity_ms: summary.last_activity_at_ms,
        stopped_at_ms: 0,
        operations: summary.active_operations,
    };
    summary.state == state_name(State::Running) && idle_for(seen, now_ms, idle_ms)
}

impl Entry {
    fn new(meta: Meta, sandbox: Sandbox, stopped_at_ms: u64) -> Arc<Self> {
        let stopped_disk_bytes = AtomicU64::new(sandbox.disk_bytes().unwrap_or(0));
        Arc::new(Self {
            meta: std::sync::Mutex::new(meta),
            sandbox: Mutex::new(sandbox),
            activity_ms: AtomicU64::new(now_ms()),
            stopped_at_ms: AtomicU64::new(stopped_at_ms),
            operations: AtomicUsize::new(0),
            previews: AtomicUsize::new(0),
            last_state: std::sync::Mutex::new(State::Stopped),
            secrets: std::sync::Mutex::new(BTreeMap::new()),
            uploads: Semaphore::new(UPLOAD_SLOTS),
            deleted: AtomicBool::new(false),
            stop_intent: std::sync::Mutex::new(None),
            stopped_disk_bytes,
        })
    }

    fn note_stopped_disk(&self, sandbox: &Sandbox) {
        self.stopped_disk_bytes
            .store(sandbox.disk_bytes().unwrap_or(0), Ordering::SeqCst);
    }

    pub async fn upload_slot(&self) -> SemaphorePermit<'_> {
        self.uploads
            .acquire()
            .await
            .expect("upload slots are never closed")
    }

    pub fn snapshot(&self) -> EntrySnapshot {
        let operations = self.operations.load(Ordering::SeqCst);
        EntrySnapshot {
            activity_ms: self.activity_ms.load(Ordering::SeqCst),
            stopped_at_ms: self.stopped_at_ms.load(Ordering::SeqCst),
            operations,
        }
    }

    fn intent(&self) -> std::sync::MutexGuard<'_, Option<(StopReason, SystemTime)>> {
        self.stop_intent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn intend(&self, reason: Option<StopReason>) -> Option<(StopReason, SystemTime)> {
        std::mem::replace(
            &mut *self.intent(),
            reason.map(|reason| (reason, SystemTime::now())),
        )
    }

    fn intend_unless_set(&self, reason: StopReason) {
        self.intent().get_or_insert((reason, SystemTime::now()));
    }

    fn last_state(&self) -> State {
        *self.last_state.lock().expect("state lock")
    }

    pub fn touch(&self) {
        self.activity_ms.store(now_ms(), Ordering::SeqCst);
    }

    fn begin(self: &Arc<Self>, preview: bool) -> OperationGuard {
        if preview {
            self.previews.fetch_add(1, Ordering::SeqCst);
        }
        self.operations.fetch_add(1, Ordering::SeqCst);
        self.touch();
        OperationGuard {
            entry: self.clone(),
            preview,
        }
    }

    fn admit(&self, state: State) -> ApiResult<()> {
        if state != State::Running {
            return Err(ApiError::not_started(&self.meta().id));
        }
        self.touch();
        Ok(())
    }

    pub fn meta(&self) -> Meta {
        self.meta.lock().expect("meta lock").clone()
    }
}

struct Stale {
    since: u64,
    stopped: u64,
    id: String,
    entry: Arc<Entry>,
}

fn stopped_since(meta: &Meta) -> u64 {
    meta.stopped_at_ms.unwrap_or(meta.created_at_ms)
}

fn settled_since(meta: &Meta) -> u64 {
    stopped_since(meta).max(meta.imported_at_ms.unwrap_or(0))
}

const PRESSURE_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Pressure {
    sized: u64,
    freed: u64,
    refused: Option<(std::time::Instant, Option<u64>)>,
}

impl Pressure {
    fn reclaimable(&self, sizes: u64) -> u128 {
        if self.sized == 0 {
            return u128::from(sizes);
        }
        u128::from(sizes) * u128::from(self.freed) / u128::from(self.sized)
    }

    fn freed(&mut self, size: u64, measured: Option<u64>) {
        self.sized = self.sized.saturating_add(size);
        self.freed = self
            .freed
            .saturating_add(measured.map_or(size, |bytes| bytes.min(size)));
    }

    fn refused_at(&mut self, free: Option<u64>) {
        self.refused = Some((std::time::Instant::now(), free));
    }

    fn backing_off(&self, free: Option<u64>) -> bool {
        self.refused.is_some_and(|(at, then)| {
            at.elapsed() < PRESSURE_BACKOFF && free.zip(then).is_none_or(|(now, then)| now <= then)
        })
    }
}

pub struct ServiceConfig {
    pub state_dir: PathBuf,
    pub images: BTreeMap<String, PathBuf>,
    pub view: PathBuf,
    pub max_running_source: crate::max_running::Source,
    pub labels: BTreeMap<String, String>,
    pub drain: Drain,
    pub warm_spare_bytes: u64,
    pub prune_stopped_on_disk_pressure_ms: Option<u64>,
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrunedSandbox {
    pub id: String,
    pub created_at_ms: u64,
    pub stopped_at_ms: Option<u64>,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pruned {
    pub dry_run: bool,
    pub sandboxes: Vec<PrunedSandbox>,
    pub freed_bytes: u64,
}

pub struct Service {
    pub runtime: Runtime,
    pub preview_key: crate::preview::PreviewKey,
    pub access_log: Arc<crate::access_log::AccessLog>,
    pub events: Arc<crate::events::EventLog>,
    dropped: DroppedRecords,
    store: SecretStore,
    config: ServiceConfig,
    public_url: std::sync::RwLock<Option<String>>,
    pairing: std::sync::OnceLock<Arc<crate::pairing::Pairing>>,
    entries: RwLock<HashMap<String, Arc<Entry>>>,
    shutting_down: AtomicBool,
    disk_unreadable: AtomicBool,
    host_id: String,
    digests: crate::host::ImageDigests,
    warmer: Arc<crate::warm::Warmer>,
    drain: tokio::sync::watch::Sender<Drain>,
    disk_pressure: Mutex<Pressure>,
    pub metrics: crate::metrics::Metrics,
    #[cfg(test)]
    pub copy_gate: RwLock<()>,
    #[cfg(test)]
    pub delete_gate: RwLock<()>,
    #[cfg(test)]
    pub delete_secrets_gate: RwLock<()>,
    #[cfg(test)]
    pub delete_secrets_parked: AtomicBool,
    #[cfg(test)]
    pub persist_faults: std::sync::Mutex<std::collections::VecDeque<Option<PersistFault>>>,
    #[cfg(test)]
    pub secret_writes: AtomicUsize,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistFault {
    Before,
    After,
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
        NetworkMode::Allowlist => Network::HttpConnect(HttpConnectPolicy::allowlist(&spec.hosts)?),
    })
}

impl Service {
    pub async fn open(
        runtime: Runtime,
        store: SecretStore,
        config: ServiceConfig,
        mut access: tokio::sync::mpsc::Receiver<(kumoba::SandboxId, kumoba::AccessRecord)>,
        mut exits: tokio::sync::mpsc::UnboundedReceiver<kumoba::SandboxId>,
        dropped: DroppedRecords,
    ) -> ApiResult<Arc<Self>> {
        std::fs::create_dir_all(config.state_dir.join("meta"))?;
        let preview_key =
            crate::preview::PreviewKey::load_or_create(&config.state_dir.join("preview.key"))?;
        let access_log = Arc::new(crate::access_log::AccessLog::open(
            config.state_dir.join("access"),
        )?);
        let events = Arc::new(crate::events::EventLog::open(
            config.state_dir.join("events"),
        )?);
        let host_id = crate::host::load_or_create_host_id(&config.state_dir)
            .map_err(|error| ApiError::Status(500, error))?;
        let digests = crate::host::ImageDigests::open(&config.state_dir);
        if let Err(error) = runtime.collect_bases() {
            crate::stderr::event(
                Level::Warn,
                "bases_cleanup_failed",
                serde_json::json!({"error": error.to_string()}),
            );
        }
        let warmer = crate::warm::Warmer::start(runtime.clone(), config.warm_spare_bytes);
        for path in config.images.values() {
            digests.digest(path);
            warmer.request(path);
        }
        if config.drain.is_on() {
            config.drain.log("startup");
        }
        let drain = tokio::sync::watch::Sender::new(config.drain);
        let service = Arc::new(Self {
            runtime,
            preview_key,
            access_log,
            events,
            dropped,
            store,
            config,
            public_url: std::sync::RwLock::new(None),
            pairing: std::sync::OnceLock::new(),
            entries: RwLock::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            disk_unreadable: AtomicBool::new(false),
            host_id,
            digests,
            warmer,
            drain,
            disk_pressure: Mutex::new(Pressure::default()),
            metrics: crate::metrics::Metrics::default(),
            #[cfg(test)]
            copy_gate: RwLock::new(()),
            #[cfg(test)]
            delete_gate: RwLock::new(()),
            #[cfg(test)]
            delete_secrets_gate: RwLock::new(()),
            #[cfg(test)]
            delete_secrets_parked: AtomicBool::new(false),
            #[cfg(test)]
            persist_faults: std::sync::Mutex::default(),
            #[cfg(test)]
            secret_writes: AtomicUsize::new(0),
        });
        service.reconcile().await?;
        service.beat();
        let watcher = Arc::downgrade(&service);
        tokio::spawn(async move {
            while let Some(id) = exits.recv().await {
                let Some(service) = watcher.upgrade() else {
                    return;
                };
                tokio::spawn(async move { service.exited(&id.to_string()).await });
            }
        });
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

    async fn exited(&self, id: &str) {
        let Ok(entry) = self.entry(id).await else {
            return;
        };
        let mut sandbox = entry.sandbox.lock().await;
        if let Err(error) = self.observe(&entry, &mut sandbox) {
            log("exit_observe_failed", id, Some(error.into()));
        }
    }

    fn record(&self, event: Event) {
        self.metrics.record(&event);
        self.events.record(event, now_ms());
    }

    fn observe(&self, entry: &Entry, sandbox: &mut Sandbox) -> kumoba::Result<State> {
        let state = sandbox.state()?;
        if state != State::Running && entry.meta.lock().expect("meta lock").running() {
            let exit = sandbox.take_exit();
            let intended = entry.intend(None).and_then(|(reason, since)| {
                exit.as_ref()
                    .is_none_or(|exit| exit.at >= since)
                    .then_some(reason)
            });
            let reason = intended.unwrap_or(if exit.as_ref().is_some_and(kumoba::VmExit::clean) {
                StopReason::GuestExit
            } else {
                StopReason::Crash
            });
            let at = exit.map_or_else(now_ms, |exit| crate::access_log::epoch_ms(exit.at));
            self.record_stop(entry, at, reason);
            entry.stopped_at_ms.store(at, Ordering::SeqCst);
            entry.note_stopped_disk(sandbox);
        }
        *entry.last_state.lock().expect("state lock") = state;
        Ok(state)
    }

    async fn halt(
        &self,
        entry: &Entry,
        sandbox: &mut Sandbox,
        reason: StopReason,
    ) -> kumoba::Result<State> {
        entry.intend(Some(reason));
        match sandbox.stop().await {
            Ok(_) => self.stopped(entry, sandbox, reason),
            Err(error) => {
                if matches!(self.observe(entry, sandbox), Ok(State::Running)) {
                    entry.intend(None);
                }
                Err(error)
            }
        }
    }

    fn stopped(
        &self,
        entry: &Entry,
        sandbox: &mut Sandbox,
        reason: StopReason,
    ) -> kumoba::Result<State> {
        entry.intend(None);
        let at = sandbox
            .take_exit()
            .map_or_else(now_ms, |exit| crate::access_log::epoch_ms(exit.at));
        self.record_stop(entry, at, reason);
        entry.stopped_at_ms.store(at, Ordering::SeqCst);
        entry.note_stopped_disk(sandbox);
        self.observe(entry, sandbox)
    }

    fn record_stop(&self, entry: &Entry, at_ms: u64, reason: StopReason) {
        self.close_run(&mut entry.meta.lock().expect("meta lock"), at_ms, reason);
    }

    fn close_run(&self, meta: &mut Meta, at_ms: u64, reason: StopReason) {
        if !meta.running() {
            return;
        }
        meta.stopped_at_ms = Some(at_ms);
        if let Err(error) = self.persist(meta) {
            log("meta_persist_failed", &meta.id, Some(error));
        }
        self.record(Event::stopped(&meta.id, meta.labels.clone(), at_ms, reason));
    }

    fn record_start(&self, entry: &Entry) {
        entry.intend(None);
        entry.stopped_disk_bytes.store(0, Ordering::SeqCst);
        let mut meta = entry.meta.lock().expect("meta lock");
        let at_ms = now_ms();
        meta.started_at_ms = Some(at_ms);
        meta.stopped_at_ms = None;
        if let Err(error) = self.persist(&meta) {
            log("meta_persist_failed", &meta.id, Some(error));
        }
        let event = Event::new(EventKind::Started, &meta.id, meta.labels.clone(), at_ms);
        drop(meta);
        self.record(event);
    }

    fn record_deleted(&self, entry: &Entry, reason: Option<DeleteReason>) {
        if !entry.deleted.swap(true, Ordering::SeqCst) {
            self.record_removed(&entry.meta(), reason);
        }
    }

    fn record_removed(&self, meta: &Meta, reason: Option<DeleteReason>) {
        self.record(Event::deleted(
            &meta.id,
            meta.labels.clone(),
            now_ms(),
            reason,
        ));
    }

    pub async fn events_page(
        &self,
        cursor: Option<crate::events::EventCursor>,
        limit: usize,
    ) -> ApiResult<crate::events::Page> {
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || events.page(cursor, limit))
            .await
            .map_err(std::io::Error::other)?
            .map_err(ApiError::from)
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
        #[cfg(test)]
        let fault = self.persist_faults.lock().unwrap().pop_front().flatten();
        #[cfg(test)]
        if fault == Some(PersistFault::Before) {
            return Err(std::io::Error::other("injected failure before writing").into());
        }
        let path = self.meta_path(&meta.id);
        let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("meta dir"))?;
        serde_json::to_writer(&mut file, meta).map_err(std::io::Error::other)?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|error| error.error)?;
        #[cfg(test)]
        if fault == Some(PersistFault::After) {
            return Err(std::io::Error::other("injected failure after writing").into());
        }
        std::fs::File::open(path.parent().expect("meta dir"))?.sync_all()?;
        Ok(())
    }

    fn save_meta(&self, id: &str, next: &Meta, previous: &Meta) -> ApiResult<()> {
        match self.persist(next).or_else(|_| self.persist(next)) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.restore_meta(id, previous, error)),
        }
    }

    fn restore_meta(&self, id: &str, previous: &Meta, error: ApiError) -> ApiError {
        match self.persist(previous) {
            Ok(()) => error,
            Err(restore) => {
                let unknown = ApiError::Sandbox(kumoba::Error::OutcomeUnknown(format!(
                    "{error}; restoring the sandbox's saved settings failed too: {restore}"
                )));
                log_error("meta_restore_failed", id, unknown.to_string());
                unknown
            }
        }
    }

    fn align_with_log(&self, meta: &mut Meta, kind: EventKind, at_ms: u64) {
        let recorded = match (meta.started_at_ms, meta.stopped_at_ms) {
            (Some(started), None) => started,
            (_, Some(stopped)) => stopped,
            (None, None) => 0,
        };
        if at_ms <= recorded {
            return;
        }
        match kind {
            EventKind::Started => {
                meta.started_at_ms = Some(at_ms);
                meta.stopped_at_ms = None;
            }
            EventKind::Stopped => meta.stopped_at_ms = Some(at_ms),
            _ => return,
        }
        if let Err(error) = self.persist(meta) {
            log("meta_persist_failed", &meta.id, Some(error));
        }
    }

    fn heartbeat_path(&self) -> PathBuf {
        self.config.state_dir.join("heartbeat")
    }

    fn beat(&self) {
        let beat = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.heartbeat_path())
            .and_then(|file| file.set_modified(SystemTime::now()));
        if let Err(error) = beat {
            log("heartbeat_failed", "", Some(ApiError::Io(error)));
        }
    }

    async fn reconcile(&self) -> ApiResult<()> {
        let ids = self.runtime.list().await?;
        let names: std::collections::HashSet<String> =
            ids.iter().map(ToString::to_string).collect();
        let logged = self.events.last_runs(&names).unwrap_or_else(|error| {
            log("event_log_read_failed", "", Some(ApiError::Io(error)));
            HashMap::new()
        });
        let last_beat = std::fs::metadata(self.heartbeat_path())
            .and_then(|metadata| metadata.modified())
            .ok();
        let mut entries = self.entries.write().await;
        for id in ids {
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
            let mut meta = meta;
            let mut sandbox = self.runtime.get(id).await?;
            if let Some(&(kind, at_ms)) = logged.get(&key) {
                self.align_with_log(&mut meta, kind, at_ms);
            }
            if meta.running() {
                let seen = [sandbox.worker_log_modified(), last_beat]
                    .into_iter()
                    .flatten()
                    .map(crate::access_log::epoch_ms)
                    .chain(meta.started_at_ms)
                    .max();
                let died = seen.map_or_else(now_ms, |seen| seen.min(now_ms()));
                self.close_run(&mut meta, died, StopReason::Crash);
            }
            if meta.ephemeral {
                sandbox.delete().await?;
                match std::fs::remove_file(self.meta_path(&key)) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
                self.record_removed(&meta, None);
                log("run_deleted_after_restart", &key, None);
                continue;
            }
            if !sandbox.config().secrets.is_empty() {
                sandbox.update_secret_bindings(BTreeMap::new()).await?;
            }
            match network_policy(&meta.network) {
                Ok(policy) if policy != sandbox.config().network => {
                    let from = network_mode(&sandbox.config().network);
                    match sandbox.set_network(policy) {
                        Ok(revoked) => {
                            crate::stderr::event(
                                Level::Warn,
                                "network_reconciled",
                                serde_json::json!({
                                    "sandboxId": key,
                                    "from": from,
                                    "to": meta.network.mode,
                                }),
                            );
                            let at_ms = now_ms();
                            meta.network_changed_at_ms = Some(at_ms);
                            if let Err(error) = self.persist(&meta) {
                                log("meta_persist_failed", &key, Some(error));
                            }
                            self.record(Event::network_changed(
                                &key,
                                meta.labels.clone(),
                                at_ms,
                                (from, meta.network.mode),
                                revoked > 0,
                            ));
                        }
                        Err(error) => log_error("network_reconcile_failed", &key, error),
                    }
                }
                Ok(_) => {}
                Err(error) => log_error("network_reconcile_failed", &key, error),
            }
            entries.insert(
                key,
                Entry::new(meta, sandbox, now_ms() + RESTART_DELETE_GRACE_MS),
            );
        }
        Ok(())
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn set_pairing(&self, pairing: crate::pairing::Pairing) {
        let _ = self.pairing.set(Arc::new(pairing));
    }

    pub fn pairing(&self) -> Option<Arc<crate::pairing::Pairing>> {
        self.pairing.get().cloned()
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

    pub fn state_dir(&self) -> &std::path::Path {
        &self.config.state_dir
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
            disk_mode: self.runtime.disk_mode(),
            images: self
                .config
                .images
                .iter()
                .map(|(name, path)| {
                    let base_ready = self.runtime.base_ready(path);
                    if base_ready == Some(false) {
                        self.warmer.request(path);
                    }
                    ImageInfo {
                        name: name.clone(),
                        kind: crate::host::ImageKind::of(path),
                        digest: self.digests.digest(path),
                        base_ready,
                    }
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
            disk: None,
        }
    }

    pub fn image_path(&self, name: &str) -> ApiResult<PathBuf> {
        self.config
            .images
            .get(name)
            .cloned()
            .ok_or_else(|| ApiError::unknown_image(name, &self.image_names()))
    }

    pub async fn entry(&self, id: &str) -> ApiResult<Arc<Entry>> {
        self.entries
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::sandbox_not_found(id))
    }

    fn try_observe(&self, entry: &Entry) -> kumoba::Result<Option<State>> {
        let Ok(mut sandbox) = entry.sandbox.try_lock() else {
            return Ok(None);
        };
        self.observe(entry, &mut sandbox).map(Some)
    }

    pub async fn tally(&self) -> crate::metrics::Tally {
        let entries: Vec<Arc<Entry>> = self.entries.read().await.values().cloned().collect();
        let mut tally = crate::metrics::Tally::default();
        for entry in entries {
            let state = match self.try_observe(&entry) {
                Ok(Some(state)) => state,
                Ok(None) => entry.last_state(),
                Err(_) => continue,
            };
            match state {
                State::Running => tally.running += 1,
                State::Stopped => tally.stopped += 1,
                State::Deleted => continue,
            }
            tally.operations += entry.operations.load(Ordering::SeqCst);
            tally.previews += entry.previews.load(Ordering::SeqCst);
        }
        tally
    }

    pub fn summary(&self, entry: &Arc<Entry>) -> ApiResult<Summary> {
        let state = match self.try_observe(entry)? {
            Some(state) => state,
            None => entry.last_state(),
        };
        Ok(Summary {
            meta: entry.meta(),
            state: state_name(state),
            last_activity_at_ms: entry.activity_ms.load(Ordering::SeqCst),
            active_operations: entry.operations.load(Ordering::SeqCst),
            open_previews: entry.previews.load(Ordering::SeqCst),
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
        self.admit_lifecycle()?;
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

    fn admit_lifecycle(&self) -> ApiResult<()> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(ApiError::Status(503, "kumobad is shutting down".into()));
        }
        Ok(())
    }

    pub async fn create(&self, request: CreateRequest, ephemeral: bool) -> ApiResult<Summary> {
        self.admit_lifecycle()?;
        self.admit_new()?;
        let config = self.sandbox_config(&request)?;
        #[cfg(test)]
        let _gate = self.copy_gate.read().await;
        let sandbox = self.create_sandbox(config).await?;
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
            started_at_ms: None,
            stopped_at_ms: None,
            ephemeral,
            moved_from: None,
            imported_at_ms: None,
            network_changed_at_ms: None,
        };
        if let Err(error) = self.persist(&meta) {
            return Err(self.abandon(sandbox, &meta.id, error).await);
        }
        let entry = Entry::new(meta.clone(), sandbox, 0);
        self.entries
            .write()
            .await
            .insert(meta.id.clone(), entry.clone());
        self.record(Event::new(
            EventKind::Created,
            &meta.id,
            meta.labels,
            meta.created_at_ms,
        ));
        self.summary(&entry)
    }

    pub async fn export(&self, id: &str) -> ApiResult<(kumoba::Export, OperationGuard, u64)> {
        self.admit_lifecycle()?;
        let entry = self.entry(id).await?;
        let mut sandbox = entry.sandbox.lock().await;
        if self.observe(&entry, &mut sandbox)? != State::Stopped {
            return Err(ApiError::Status(
                409,
                "stop the sandbox before exporting it".into(),
            ));
        }
        let meta = entry.meta();
        let archived =
            serde_json::to_value(Archived::of(&meta)).expect("archived metadata serializes");
        let serde_json::Value::Object(host) = archived else {
            unreachable!("archived metadata is an object");
        };
        let export = sandbox.export(host).await?;
        let operation = entry.begin(false);
        drop(sandbox);
        Ok((export, operation, crate::model::stop_marker(&meta)))
    }

    pub async fn import<R: tokio::io::AsyncRead + Unpin>(
        &self,
        archive: R,
        moved_from: Option<String>,
    ) -> ApiResult<Summary> {
        self.admit_lifecycle()?;
        self.admit_new()?;
        if moved_from.as_deref().is_some_and(|key| {
            key.is_empty() || key.len() > MAX_IMAGE_NAME * 2 || key.chars().any(char::is_control)
        }) {
            return Err(ApiError::bad_request("invalid movedFrom"));
        }
        let importing = self.runtime.read_archive(archive).await?;
        let largest = self
            .config
            .images
            .values()
            .filter_map(|image| std::fs::metadata(image).ok())
            .filter(std::fs::Metadata::is_file)
            .map(|image| image.len())
            .max()
            .unwrap_or(0);
        if importing.info().disk_bytes > largest {
            return Err(ApiError::bad_request(format!(
                "the archive's disk holds {} bytes, more than any image on this host ({largest} bytes)",
                importing.info().disk_bytes
            )));
        }
        let archived: Archived =
            serde_json::from_value(serde_json::Value::Object(importing.info().host.clone()))
                .map_err(|error| {
                    ApiError::bad_request(format!(
                        "the archive's sandbox settings are unreadable: {error}"
                    ))
                })?;
        check_label_keys(&archived.labels).map_err(ApiError::bad_request)?;
        if archived.image.is_empty()
            || archived.image.len() > MAX_IMAGE_NAME
            || archived.image.chars().any(char::is_control)
        {
            return Err(ApiError::bad_request("the archive names an invalid image"));
        }
        let mut config = SandboxConfig::new(self.config.state_dir.join("imported"));
        config.network = network_policy(&archived.network)?;
        let sandbox = importing.finish(config).await?;
        let now = now_ms();
        let stopped_at_ms = archived.stopped_at_ms.map(|at| at.min(now));
        let meta = Meta {
            id: sandbox.id().to_string(),
            image: archived.image,
            labels: archived.labels,
            cpu: sandbox.config().vcpus,
            memory_mib: sandbox.config().memory_mib,
            auto_stop_minutes: archived.auto_stop_minutes,
            auto_delete_minutes: archived.auto_delete_minutes,
            network: archived.network,
            created_at_ms: archived.created_at_ms.unwrap_or(now).min(now),
            started_at_ms: stopped_at_ms.and(archived.started_at_ms.map(|at| at.min(now))),
            stopped_at_ms,
            ephemeral: false,
            moved_from,
            imported_at_ms: Some(now),
            network_changed_at_ms: None,
        };
        if let Err(error) = self.persist(&meta) {
            return Err(self.abandon(sandbox, &meta.id, error).await);
        }
        let entry = Entry::new(meta.clone(), sandbox, stopped_at_ms.unwrap_or(0));
        self.entries
            .write()
            .await
            .insert(meta.id.clone(), entry.clone());
        self.record(Event::new(
            EventKind::Created,
            &meta.id,
            meta.labels,
            meta.created_at_ms,
        ));
        self.summary(&entry)
    }

    pub async fn keep(&self, id: &str) -> ApiResult<()> {
        let entry = self.entry(id).await?;
        let mut meta = entry.meta.lock().expect("meta lock");
        let mut next = meta.clone();
        next.ephemeral = false;
        self.save_meta(id, &next, &meta)?;
        *meta = next;
        Ok(())
    }

    async fn abandon(&self, mut sandbox: Sandbox, id: &str, error: ApiError) -> ApiError {
        match std::fs::remove_file(self.meta_path(id)) {
            Err(remove) if remove.kind() != std::io::ErrorKind::NotFound => {
                log_error("meta_remove_failed", id, remove);
            }
            _ => {}
        }
        if let Err(delete) = sandbox.delete().await {
            log_error("sandbox_abandon_failed", id, delete);
        }
        error
    }

    pub async fn list(
        &self,
        filter: &[(String, String)],
        idle_ms: Option<u64>,
        limit: usize,
    ) -> ApiResult<(Vec<Summary>, bool)> {
        let entries: Vec<Arc<Entry>> = self.entries.read().await.values().cloned().collect();
        let mut matched = Vec::new();
        for entry in entries {
            if !labels_match(&entry.meta().labels, filter) {
                continue;
            }
            let summary = self.summary(&entry)?;
            if idle_ms.is_some_and(|idle_ms| !listed_idle(&summary, now_ms(), idle_ms)) {
                continue;
            }
            matched.push(summary);
        }
        Ok(newest_first(matched, limit))
    }

    pub async fn update(&self, id: &str, request: UpdateRequest) -> ApiResult<Updated> {
        if let Some(labels) = &request.labels {
            check_label_keys(labels).map_err(ApiError::bad_request)?;
        }
        if request.drop_unreachable_secrets && request.network.is_none() {
            return Err(ApiError::bad_request(
                "dropUnreachableSecrets needs network",
            ));
        }
        let entry = self.entry(id).await?;
        let Some(network) = &request.network else {
            let mut meta = entry.meta.lock().expect("meta lock");
            let mut next = meta.clone();
            apply_update(&mut next, &request);
            self.save_meta(id, &next, &meta)?;
            *meta = next;
            drop(meta);
            return Ok(Updated {
                summary: self.summary(&entry)?,
                dropped_secrets: None,
            });
        };
        let policy = network_policy(network)?;
        let mut sandbox = entry.sandbox.lock().await;
        if !request.drop_unreachable_secrets
            && (matches!(policy, Network::HttpConnect(_))
                || self.observe(&entry, &mut sandbox)? != State::Running)
        {
            self.refuse_unreachable(&entry, &policy)?;
        }
        let previous_mode = network_mode(&sandbox.config().network);
        let changed = policy != sandbox.config().network;
        let at_ms = now_ms();
        let (dropped_secrets, revoked, next) = {
            let mut meta = entry.meta.lock().expect("meta lock");
            let mut next = meta.clone();
            apply_update(&mut next, &request);
            if changed {
                next.network_changed_at_ms = Some(at_ms);
            }
            self.save_meta(id, &next, &meta)?;
            let switched = if request.drop_unreachable_secrets {
                self.drop_unreachable(id, &entry, &mut sandbox, policy)
                    .map(|(revoked, names)| (revoked, Some(names)))
            } else {
                sandbox
                    .set_network(policy)
                    .map(|revoked| (revoked, None))
                    .map_err(ApiError::from)
            };
            match switched {
                Ok((revoked, dropped)) => {
                    *meta = next.clone();
                    (dropped, revoked, next)
                }
                Err(error) => {
                    if let ApiError::Sandbox(kumoba::Error::OutcomeUnknown(message)) = &error {
                        log_error("network_rollback_failed", id, message.clone());
                    }
                    return Err(self.restore_meta(id, &meta, error));
                }
            }
        };
        if changed {
            self.record(Event::network_changed(
                id,
                next.labels.clone(),
                at_ms,
                (previous_mode, next.network.mode),
                revoked > 0,
            ));
        }
        if let Some(names) = dropped_secrets.as_ref().filter(|names| !names.is_empty()) {
            self.record(Event {
                secrets: names.clone(),
                ..Event::new(EventKind::SecretsDropped, id, next.labels, now_ms())
            });
            log("secrets_dropped", id, None);
        }
        let settled = sandbox.network_settled();
        drop(sandbox);
        let summary = self.summary(&entry)?;
        settled.await;
        Ok(Updated {
            summary,
            dropped_secrets,
        })
    }

    fn refuse_unreachable(&self, entry: &Entry, policy: &Network) -> ApiResult<()> {
        let secrets = entry.secrets.lock().expect("secrets lock").clone();
        let unreachable = self.store.unreachable(bound_ids(&secrets), policy)?;
        let names: Vec<&str> = secrets
            .iter()
            .filter(|(_, (secret, _))| unreachable.contains(secret))
            .map(|(name, _)| name.as_str())
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        Err(ApiError::bad_request(format!(
            "the new network reaches none of the hosts of secret {}; remove it first, or add dropUnreachableSecrets to remove it in the same call",
            names.join(", ")
        )))
    }

    fn drop_unreachable(
        &self,
        id: &str,
        entry: &Entry,
        sandbox: &mut Sandbox,
        policy: Network,
    ) -> ApiResult<(usize, Vec<String>)> {
        let current = entry.secrets.lock().expect("secrets lock").clone();
        let unreachable = self.store.unreachable(bound_ids(&current), &policy)?;
        let (gone, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = current
            .into_iter()
            .partition(|(_, (secret, _))| unreachable.contains(secret));
        let bindings = kept
            .values()
            .flat_map(|(secret, env_vars)| env_vars.iter().map(move |name| (name.clone(), *secret)))
            .collect();
        let revoked = sandbox.set_network_and_secrets(policy, bindings)?;
        *entry.secrets.lock().expect("secrets lock") = kept;
        for (secret, _) in gone.values() {
            if let Err(error) = self.store.delete(*secret) {
                log("secret_delete_failed", id, Some(error.into()));
            }
        }
        Ok((revoked, gone.into_keys().collect()))
    }

    pub async fn start(&self, id: &str) -> ApiResult<Summary> {
        self.boot(id, None).await
    }

    pub async fn start_reserved(&self, id: &str, reservation: Reservation) -> ApiResult<Summary> {
        self.boot(id, Some(reservation)).await
    }

    async fn boot(&self, id: &str, reservation: Option<Reservation>) -> ApiResult<Summary> {
        self.admit_lifecycle()?;
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            if self.observe(&entry, &mut sandbox)? != State::Running {
                self.admit_lifecycle()?;
                if reservation.is_none() && self.drain().is_strict() {
                    return Err(ApiError::draining(
                        "kumobad is draining strictly and starts no stopped sandboxes",
                    ));
                }
                let config = sandbox.config();
                if matches!(config.network, Network::Disabled) && !config.secrets.is_empty() {
                    return Err(ApiError::bad_request(
                        "the sandbox's network is blocked and it has secrets, so it can't start; open its network, or remove its secrets, for example with a network update that adds dropUnreachableSecrets",
                    ));
                }
                let boot = self.metrics.boot();
                let booted = match reservation {
                    Some(reservation) => sandbox.start_reserved(reservation).await,
                    None => sandbox.start().await,
                };
                boot.ended(&booted);
                booted?;
            }
            if !entry.meta.lock().expect("meta lock").running() {
                self.record_start(&entry);
            }
            entry.stopped_at_ms.store(0, Ordering::SeqCst);
            entry.touch();
            self.observe(&entry, &mut sandbox)?;
            if self.shutting_down.load(Ordering::SeqCst) {
                let _ = self.halt(&entry, &mut sandbox, StopReason::Shutdown).await;
                self.admit_lifecycle()?;
            }
        }
        self.summary(&entry)
    }

    pub async fn stop(&self, id: &str) -> ApiResult<Summary> {
        self.stop_when(id, None).await
    }

    pub async fn stop_if_idle(&self, id: &str, idle_ms: u64) -> ApiResult<Summary> {
        self.stop_when(id, Some(idle_ms)).await
    }

    async fn stop_when(&self, id: &str, idle_ms: Option<u64>) -> ApiResult<Summary> {
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            let state = self.observe(&entry, &mut sandbox)?;
            if let Some(idle_ms) = idle_ms
                && state == State::Running
                && !idle_for(entry.snapshot(), now_ms(), idle_ms)
            {
                return Err(ApiError::not_idle(idle_ms));
            }
            self.halt(&entry, &mut sandbox, StopReason::Api).await?;
        }
        self.summary(&entry)
    }

    async fn forget(&self, id: &str, entry: &Entry, reason: Option<DeleteReason>) {
        self.record_deleted(entry, reason);
        let secrets = std::mem::take(&mut *entry.secrets.lock().expect("secrets lock"));
        for (secret, _) in secrets.into_values() {
            let _ = self.store.delete(secret);
        }
        self.entries.write().await.remove(id);
        let _ = std::fs::remove_file(self.meta_path(id));
    }

    pub async fn delete_unchanged(&self, id: &str, stopped_at_ms: u64) -> ApiResult<()> {
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            let changed = self.observe(&entry, &mut sandbox)? != State::Stopped
                || crate::model::stop_marker(&entry.meta()) != stopped_at_ms
                || entry.operations.load(Ordering::SeqCst) > 0;
            if changed {
                return Err(ApiError::Status(
                    409,
                    "the sandbox changed since it was exported, so it was not deleted".into(),
                ));
            }
            sandbox.delete().await?;
        }
        self.forget(id, &entry, None).await;
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> ApiResult<()> {
        let entry = self.entry(id).await?;
        {
            let mut sandbox = entry.sandbox.lock().await;
            if self.observe(&entry, &mut sandbox)? == State::Running {
                self.halt(&entry, &mut sandbox, StopReason::Api).await?;
            }
            sandbox.delete().await?;
        }
        self.record_deleted(&entry, None);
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
        let mut staged = Vec::with_capacity(specs.len());
        let mut names = std::collections::BTreeSet::new();
        for spec in specs {
            if !names.insert(spec.name.clone()) {
                return Err(ApiError::bad_request(format!(
                    "secret {} is listed twice",
                    spec.name
                )));
            }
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
            staged.push((spec.name, scope, value, spec.env_vars));
        }
        let mut claimed = std::collections::BTreeSet::new();
        for env_var in staged.iter().flat_map(|(.., env_vars)| env_vars) {
            if !claimed.insert(env_var) {
                return Err(ApiError::bad_request(format!(
                    "environment variable {env_var} is listed for more than one secret"
                )));
            }
        }
        SecretStore::check_env_names(claimed)?;
        let entry = self.entry(id).await?;
        let mut sandbox = entry.sandbox.lock().await;
        if staged.iter().any(|(.., env_vars)| !env_vars.is_empty()) {
            let Network::HttpConnect(policy) = &sandbox.config().network else {
                return Err(ApiError::bad_request(
                    "a sandbox with secrets needs an open or allowlist network; change its network first",
                ));
            };
            if let Some((name, ..)) = staged.iter().find(|(_, scope, _, env_vars)| {
                !env_vars.is_empty() && !policy.allows_any_of(scope)
            }) {
                return Err(ApiError::bad_request(format!(
                    "secret {name} has no host the sandbox's network allows"
                )));
            }
        }
        let current = entry.secrets.lock().expect("secrets lock").clone();
        let mut backups = Vec::new();
        for (secret, _) in current.values() {
            backups.extend(self.store.backup(*secret)?);
        }
        let mut changes = Vec::with_capacity(staged.len());
        let mut env = Vec::with_capacity(staged.len());
        for (name, scope, value, env_vars) in staged {
            changes.push(match current.get(&name) {
                Some((id, _)) => SecretChange::Replace {
                    id: *id,
                    value,
                    scope,
                },
                None => SecretChange::Create {
                    name: format!("g_{}", unique_suffix()),
                    value,
                    scope,
                },
            });
            env.push((name, env_vars));
        }
        #[cfg(test)]
        self.secret_writes.fetch_add(1, Ordering::SeqCst);
        let ids = self.store.apply(changes)?;
        let next: BTreeMap<String, (SecretId, Vec<String>)> = env
            .into_iter()
            .zip(&ids)
            .map(|((name, env_vars), id)| (name, (*id, env_vars)))
            .collect();
        let bindings: BTreeMap<String, SecretId> = next
            .values()
            .flat_map(|(secret, env_vars)| env_vars.iter().map(move |name| (name.clone(), *secret)))
            .collect();
        if let Err(error) = sandbox.update_secret_bindings(bindings.clone()).await {
            let created = ids
                .iter()
                .filter(|id| !current.values().any(|(secret, _)| secret == *id));
            for secret in created {
                if let Err(error) = self.store.delete(*secret) {
                    log_error("secret_rollback_failed", id, error);
                }
            }
            for backup in backups {
                if let Err(error) = self.store.restore(backup) {
                    log_error("secret_rollback_failed", id, error);
                }
            }
            return Err(error.into());
        }
        for (name, (secret, _)) in &current {
            if !next.contains_key(name)
                && let Err(error) = self.store.delete(*secret)
            {
                log("secret_delete_failed", id, Some(error.into()));
            }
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
        let holds = |entry: &Entry| {
            let secrets = entry.secrets.lock().expect("secrets lock");
            names.iter().any(|name| secrets.contains_key(name))
        };
        for (id, entry) in entries {
            if !holds(&entry) {
                continue;
            }
            #[cfg(test)]
            let _gate = {
                self.delete_secrets_parked.store(true, Ordering::SeqCst);
                self.delete_secrets_gate.read().await
            };
            let mut sandbox = entry.sandbox.lock().await;
            if !holds(&entry) {
                continue;
            }
            let remaining: Vec<SecretSpecRef> = {
                let secrets = entry.secrets.lock().expect("secrets lock");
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
            sandbox.update_secret_bindings(bindings).await?;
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

    pub async fn live_socket(&self, id: &str) -> ApiResult<Option<PathBuf>> {
        let entry = self.entry(id).await?;
        let sandbox = entry.sandbox.lock().await;
        Ok(sandbox
            .screen_socket()
            .map(|screen| screen.with_file_name(LIVE_SOCKET)))
    }

    pub async fn live_view(&self, id: &str) -> ApiResult<Option<(OperationGuard, PathBuf)>> {
        let entry = self.entry(id).await?;
        let sandbox = entry.sandbox.lock().await;
        let Some(screen) = sandbox.screen_socket() else {
            return Ok(None);
        };
        let live = screen.with_file_name(LIVE_SOCKET);
        let unavailable = |detail: String| {
            ApiError::Status(422, format!("the live view did not start ({detail})"))
        };
        screen_answers(&screen).await.map_err(unavailable)?;
        if tokio::net::UnixStream::connect(&live).await.is_err() {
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
        let operation = entry.begin(false);
        drop(sandbox);
        Ok(Some((operation, live)))
    }

    pub async fn operation(&self, id: &str) -> ApiResult<OperationGuard> {
        Ok(self.entry(id).await?.begin(false))
    }

    pub async fn running_agent(
        &self,
        id: &str,
        command: Option<kumoba::Command>,
        preview: bool,
    ) -> ApiResult<(OperationGuard, kumoba::Agent, Option<kumoba::Command>)> {
        let entry = self.entry(id).await?;
        let mut sandbox = entry.sandbox.lock().await;
        entry.admit(sandbox.state()?)?;
        let prepared = command
            .map(|command| sandbox.prepare_command(command))
            .transpose()?;
        let agent = sandbox.agent()?;
        let operation = entry.begin(preview);
        drop(sandbox);
        Ok((operation, agent, prepared))
    }

    pub async fn reap(&self) {
        self.beat();
        self.flush_dropped_markers().await;
        if let Err(error) = self
            .access_log
            .prune(now_ms(), crate::access_log::RETENTION)
        {
            log("access_log_prune_failed", "", Some(ApiError::Io(error)));
        }
        self.events.flush_dropped(now_ms());
        if let Err(error) = self.events.prune(now_ms()) {
            log("event_log_prune_failed", "", Some(ApiError::Io(error)));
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
            let Ok(Some(state)) = self.try_observe(&entry) else {
                continue;
            };
            match reap_action(state, &meta, entry.snapshot(), now) {
                Some(ReapAction::Stop) => {
                    let Ok(mut sandbox) = entry.sandbox.try_lock() else {
                        continue;
                    };
                    if matches!(self.observe(&entry, &mut sandbox), Ok(State::Running))
                        && reap_action(State::Running, &meta, entry.snapshot(), now_ms())
                            == Some(ReapAction::Stop)
                    {
                        let result = self.halt(&entry, &mut sandbox, StopReason::AutoStop).await;
                        log("auto_stop", &id, result.err().map(ApiError::from));
                    }
                    continue;
                }
                Some(ReapAction::Delete) => {}
                None => continue,
            }
            let stopped_at = entry.stopped_at_ms.load(Ordering::SeqCst);
            if let Some(result) = self
                .delete_if_stopped(&id, &entry, None, |entry| {
                    entry.stopped_at_ms.load(Ordering::SeqCst) == stopped_at
                })
                .await
            {
                log("auto_delete", &id, result.err());
            }
        }
    }

    async fn delete_if_stopped(
        &self,
        id: &str,
        entry: &Entry,
        reason: Option<DeleteReason>,
        unchanged: impl FnOnce(&Entry) -> bool,
    ) -> Option<ApiResult<()>> {
        let Ok(mut sandbox) = entry.sandbox.try_lock() else {
            return None;
        };
        if !matches!(sandbox.state(), Ok(State::Stopped))
            || !unchanged(entry)
            || entry.operations.load(Ordering::SeqCst) > 0
        {
            return None;
        }
        let result = sandbox.delete().await;
        drop(sandbox);
        #[cfg(test)]
        let _gate = self.delete_gate.read().await;
        if result.is_ok() {
            self.forget(id, entry, reason).await;
        }
        Some(result.map_err(ApiError::from))
    }

    pub async fn disk(&self) -> Option<crate::host::Disk> {
        let space = match self.runtime.disk_space() {
            Ok(space) => {
                if self.disk_unreadable.swap(false, Ordering::SeqCst) {
                    log("disk_space_readable", "", None);
                }
                space
            }
            Err(error) => {
                if !self.disk_unreadable.swap(true, Ordering::SeqCst) {
                    log("disk_space_unreadable", "", Some(error.into()));
                }
                return None;
            }
        };
        let stopped_sandbox_bytes = self
            .entries
            .read()
            .await
            .values()
            .map(|entry| entry.stopped_disk_bytes.load(Ordering::SeqCst))
            .sum();
        Some(crate::host::Disk {
            free_bytes: space.free_bytes,
            total_bytes: space.total_bytes,
            stopped_sandbox_bytes,
            min_free_bytes: self.runtime.min_free_disk_bytes(),
        })
    }

    async fn stale_stopped(&self, older_than_ms: u64, since: fn(&Meta) -> u64) -> Vec<Stale> {
        let entries: Vec<(String, Arc<Entry>)> = self
            .entries
            .read()
            .await
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let now = now_ms();
        let mut stale = Vec::new();
        for (id, entry) in entries {
            let meta = entry.meta();
            let counted_from = since(&meta);
            if meta.ephemeral
                || meta.running()
                || now.saturating_sub(counted_from) < older_than_ms
                || !matches!(self.try_observe(&entry), Ok(Some(State::Stopped)))
            {
                continue;
            }
            stale.push(Stale {
                since: counted_from,
                stopped: stopped_since(&meta),
                id,
                entry,
            });
        }
        stale.sort_by(|left, right| {
            left.since
                .cmp(&right.since)
                .then_with(|| left.id.cmp(&right.id))
        });
        stale
    }

    async fn delete_stale(
        &self,
        stale: &Stale,
        reason: Option<DeleteReason>,
    ) -> Option<ApiResult<()>> {
        self.delete_if_stopped(&stale.id, &stale.entry, reason, |entry| {
            let meta = entry.meta();
            !meta.ephemeral && !meta.running() && stopped_since(&meta) == stale.stopped
        })
        .await
    }

    pub async fn prune_stopped(&self, older_than_ms: u64, dry_run: bool) -> ApiResult<Pruned> {
        self.admit_lifecycle()?;
        let mut pruned = Pruned {
            dry_run,
            sandboxes: Vec::new(),
            freed_bytes: 0,
        };
        for stale in self.stale_stopped(older_than_ms, stopped_since).await {
            let meta = stale.entry.meta();
            let bytes = stale.entry.stopped_disk_bytes.load(Ordering::SeqCst);
            if !dry_run {
                match self.delete_stale(&stale, None).await {
                    Some(Ok(())) => log("pruned", &stale.id, None),
                    Some(Err(error)) => {
                        log("prune_failed", &stale.id, Some(error));
                        continue;
                    }
                    None => continue,
                }
            }
            pruned.freed_bytes += bytes;
            pruned.sandboxes.push(PrunedSandbox {
                id: stale.id,
                created_at_ms: meta.created_at_ms,
                stopped_at_ms: meta.stopped_at_ms,
                bytes,
            });
        }
        Ok(pruned)
    }

    async fn copy_disk(&self, config: &SandboxConfig) -> kumoba::Result<Sandbox> {
        let copying = std::time::Instant::now();
        let created = self.runtime.create(config.clone()).await;
        if created.is_ok() {
            self.metrics.disk_copied(copying.elapsed());
        }
        created
    }

    async fn create_sandbox(&self, config: SandboxConfig) -> ApiResult<Sandbox> {
        let first = self.copy_disk(&config).await;
        let Some(older_than_ms) = self.config.prune_stopped_on_disk_pressure_ms else {
            return Ok(first?);
        };
        if !matches!(first, Err(kumoba::Error::DiskFull { .. })) {
            return Ok(first?);
        }
        let mut pressure = self.disk_pressure.lock().await;
        let mut stale = self
            .stale_stopped(older_than_ms, settled_since)
            .await
            .into_iter();
        let mut pruned = false;
        let mut poor = false;
        loop {
            let (refused, short) = match self.copy_disk(&config).await {
                Err(
                    refused @ kumoba::Error::DiskFull {
                        needed_bytes,
                        free_bytes,
                        min_free_bytes,
                    },
                ) => (
                    refused,
                    needed_bytes
                        .saturating_add(min_free_bytes)
                        .saturating_sub(free_bytes),
                ),
                created => return Ok(created?),
            };
            let free = self.free_bytes();
            if poor || (!pruned && pressure.backing_off(free)) {
                if pruned {
                    pressure.refused_at(free);
                }
                return Err(refused.into());
            }
            loop {
                let sizes: u64 = stale
                    .as_slice()
                    .iter()
                    .map(|stale| stale.entry.stopped_disk_bytes.load(Ordering::SeqCst))
                    .sum();
                let Some(candidate) = stale
                    .next()
                    .filter(|_| pressure.reclaimable(sizes) >= u128::from(short))
                else {
                    if pruned {
                        pressure.refused_at(free);
                    }
                    return Err(refused.into());
                };
                let size = candidate.entry.stopped_disk_bytes.load(Ordering::SeqCst);
                if let Some(measured) = self.prune_for_pressure(&candidate).await {
                    pressure.freed(size, measured);
                    pruned = true;
                    poor = measured.is_some_and(|bytes| bytes < size / 2);
                    break;
                }
            }
        }
    }

    fn free_bytes(&self) -> Option<u64> {
        self.runtime.disk_space().map(|space| space.free_bytes).ok()
    }

    async fn prune_for_pressure(&self, stale: &Stale) -> Option<Option<u64>> {
        let before = self.free_bytes();
        match self
            .delete_stale(stale, Some(DeleteReason::DiskPressure))
            .await
        {
            Some(Ok(())) => {
                let freed_bytes = before
                    .zip(self.free_bytes())
                    .map(|(before, after)| after.saturating_sub(before));
                crate::stderr::event(
                    Level::Info,
                    "disk_pressure_pruned",
                    serde_json::json!({"sandboxId": stale.id, "freedBytes": freed_bytes, "error": null}),
                );
                Some(freed_bytes)
            }
            Some(Err(error)) => {
                log("disk_pressure_prune_failed", &stale.id, Some(error));
                None
            }
            None => None,
        }
    }

    fn give_up(&self, entry: &Entry) {
        let reason = entry
            .intend(None)
            .map_or(StopReason::Shutdown, |(reason, _)| reason);
        self.record_stop(entry, now_ms(), reason);
    }

    pub async fn stop_all(self: &Arc<Self>) {
        self.stop_all_within(SHUTDOWN_DEADLINE).await;
    }

    pub async fn stop_all_within(self: &Arc<Self>, deadline: Duration) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let entries: Vec<Arc<Entry>> = self.entries.read().await.values().cloned().collect();
        for entry in &entries {
            entry.intend_unless_set(StopReason::Shutdown);
        }
        let slots = Arc::new(Semaphore::new(SHUTDOWN_PARALLEL));
        let mut stops = tokio::task::JoinSet::new();
        for entry in entries.iter().cloned() {
            let service = self.clone();
            let slots = slots.clone();
            stops.spawn(async move {
                let _slot = slots.acquire_owned().await;
                let _ = tokio::time::timeout(SHUTDOWN_STOP, async {
                    let mut sandbox = entry.sandbox.lock().await;
                    if matches!(service.observe(&entry, &mut sandbox), Ok(State::Running)) {
                        let _ = service
                            .halt(&entry, &mut sandbox, StopReason::Shutdown)
                            .await;
                    }
                })
                .await;
                service.give_up(&entry);
            });
        }
        let finished = tokio::time::timeout(deadline, async {
            while stops.join_next().await.is_some() {}
        })
        .await;
        drop(stops);
        if finished.is_err() {
            crate::stderr::event(
                Level::Warn,
                "shutdown_deadline",
                serde_json::json!({"sandboxId": "", "error": null}),
            );
            for entry in &entries {
                self.give_up(entry);
            }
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

fn apply_update(meta: &mut Meta, request: &UpdateRequest) {
    if let Some(labels) = &request.labels {
        meta.labels.clone_from(labels);
    }
    if let Some(network) = &request.network {
        meta.network = network.clone();
    }
    if let Some(minutes) = request.auto_stop_minutes {
        meta.auto_stop_minutes = minutes;
    }
    if let Some(minutes) = request.auto_delete_minutes {
        meta.auto_delete_minutes = minutes;
    }
}

fn bound_ids(
    secrets: &BTreeMap<String, (SecretId, Vec<String>)>,
) -> impl Iterator<Item = SecretId> + '_ {
    secrets
        .values()
        .filter(|(_, env_vars)| !env_vars.is_empty())
        .map(|(secret, _)| *secret)
}

fn network_mode(network: &Network) -> NetworkMode {
    match network {
        Network::HttpConnect(policy) if *policy == HttpConnectPolicy::public_web() => {
            NetworkMode::Open
        }
        Network::HttpConnect(_) => NetworkMode::Allowlist,
        _ => NetworkMode::Blocked,
    }
}

fn log_error(event: &str, id: &str, error: impl std::fmt::Display) {
    crate::stderr::event(
        Level::Error,
        event,
        serde_json::json!({"sandboxId": id, "error": error.to_string()}),
    );
}

pub(crate) fn log(event: &str, id: &str, error: Option<ApiError>) {
    crate::stderr::event(
        Level::Info,
        event,
        serde_json::json!({
            "sandboxId": id,
            "error": error.map(|error| error.to_string()),
        }),
    );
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

    fn allowlist(hosts: &[&str]) -> ApiResult<Network> {
        network_policy(&crate::model::NetworkSpec {
            mode: NetworkMode::Allowlist,
            hosts: hosts.iter().map(ToString::to_string).collect(),
        })
    }

    #[test]
    fn allowlists_take_address_ranges_and_ports() {
        let Network::HttpConnect(policy) =
            allowlist(&["10.20.0.0/16", "git.example.com:7999"]).unwrap()
        else {
            panic!("allowlist is an HTTP CONNECT policy");
        };
        assert_eq!(
            policy,
            HttpConnectPolicy::allowlist(["10.20.0.0/16", "git.example.com:7999"]).unwrap()
        );
        for (hosts, status) in [
            (vec!["10.20.0.1/16"], 400),
            (vec!["git.example.com:0"], 400),
            (vec!["git.example.com:65536"], 400),
            (vec!["fe80::1%eth0"], 400),
            (vec!["10.0.0.0/33"], 400),
        ] {
            let error = allowlist(&hosts).unwrap_err();
            assert_eq!(error.status(), status, "{hosts:?}");
        }
    }

    fn logged(event: &str, id: &str) -> Vec<serde_json::Value> {
        crate::stderr::recorded::matching(|line| line["event"] == event && line["sandboxId"] == id)
    }

    #[test]
    fn a_sandbox_event_is_an_error_exactly_when_it_carries_one() {
        log("auto_stop", "levels-ok", None);
        log(
            "auto_stop",
            "levels-failed",
            Some(ApiError::Io(std::io::Error::other("disk gone"))),
        );
        let ok = logged("auto_stop", "levels-ok");
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0]["level"], "info");
        assert_eq!(ok[0]["error"], serde_json::Value::Null);
        assert_eq!(ok[0]["type"], "kumobad");
        let failed = logged("auto_stop", "levels-failed");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0]["level"], "error");
        assert_eq!(failed[0]["error"], "disk gone");
    }

    #[test]
    fn a_drain_change_is_routine() {
        Drain::On { strict: true }.log("levels-test");
        let lines = crate::stderr::recorded::matching(|line| line["source"] == "levels-test");
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0],
            serde_json::json!({"type": "kumobad", "level": "info", "event": "drain", "draining": true, "strict": true, "source": "levels-test"})
        );
    }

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

    fn secret(name: &str, host: &str, env: &str) -> SecretSpec {
        SecretSpec {
            name: name.into(),
            value: format!("{name}-secret-value"),
            hosts: vec![host.into()],
            env_vars: vec![env.into()],
        }
    }

    fn bound(entry: &Entry) -> BTreeMap<String, SecretId> {
        entry
            .secrets
            .lock()
            .unwrap()
            .values()
            .flat_map(|(secret, env_vars)| env_vars.iter().map(move |name| (name.clone(), *secret)))
            .collect()
    }

    fn network(hosts: &[&str]) -> UpdateRequest {
        serde_json::from_value(serde_json::json!({
            "network": {"mode": "allowlist", "hosts": hosts},
            "dropUnreachableSecrets": true,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_started_sandbox_narrows_and_drops_unreachable_secrets_in_one_update() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com","other.example"]}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        service
            .put_secrets(
                &id,
                vec![
                    secret("api", "api.example.com", "API_TOKEN"),
                    secret("other", "other.example", "OTHER_TOKEN"),
                ],
            )
            .await
            .unwrap();
        let entry = service.entry(&id).await.unwrap();
        let seen = all_events(&service).await.len();

        let mut refused = network(&["other.example"]);
        refused.drop_unreachable_secrets = false;
        let error = service.update(&id, refused).await.unwrap_err();
        assert_eq!(error.status(), 400, "{error}");
        assert_eq!(
            entry.meta().network.hosts,
            ["api.example.com", "other.example"]
        );
        assert_eq!(bound(&entry).len(), 2);
        assert_eq!(store.list().unwrap().len(), 2);

        let updated = service
            .update(&id, network(&["other.example"]))
            .await
            .unwrap();
        assert_eq!(updated.dropped_secrets, Some(vec!["api".to_string()]));
        assert_eq!(updated.summary.state, "started");
        assert_eq!(updated.summary.meta.network.hosts, ["other.example"]);
        let answer = serde_json::to_value(&updated).unwrap();
        assert_eq!(answer["droppedSecrets"], serde_json::json!(["api"]));
        assert_eq!(
            answer["network"]["hosts"],
            serde_json::json!(["other.example"])
        );
        assert!(!answer.to_string().contains("secret-value"));
        assert_eq!(
            entry.secrets.lock().unwrap().keys().collect::<Vec<_>>(),
            ["other"]
        );
        let kept = bound(&entry);
        assert_eq!(entry.sandbox.lock().await.config().secrets, kept);
        assert_eq!(
            store
                .list()
                .unwrap()
                .iter()
                .map(|secret| secret.id)
                .collect::<Vec<_>>(),
            kept.values().copied().collect::<Vec<_>>()
        );
        let changed = next_event(&service, seen).await;
        assert_eq!(
            (changed.kind, changed.revoked),
            (EventKind::NetworkChanged, Some(false))
        );
        assert_eq!(
            updated.summary.meta.network_changed_at_ms,
            Some(changed.at_ms)
        );
        let event = next_event(&service, seen + 1).await;
        assert_eq!(event.kind, EventKind::SecretsDropped);
        assert_eq!(event.sandbox_id, id);
        assert_eq!(event.secrets, ["api"]);
        assert!(
            !serde_json::to_string(&event)
                .unwrap()
                .contains("secret-value")
        );

        let unchanged = service
            .update(&id, network(&["other.example"]))
            .await
            .unwrap();
        assert_eq!(unchanged.dropped_secrets, Some(Vec::new()));
        assert_eq!(all_events(&service).await.len(), seen + 2);

        let blocked =
            serde_json::from_str(r#"{"network":{"mode":"blocked"},"dropUnreachableSecrets":true}"#)
                .unwrap();
        let updated = service.update(&id, blocked).await.unwrap();
        assert_eq!(updated.dropped_secrets, Some(vec!["other".to_string()]));
        assert!(bound(&entry).is_empty());
        assert!(store.list().unwrap().is_empty());
        service.stop(&id).await.unwrap();
        service.start(&id).await.unwrap();
    }

    #[tokio::test]
    async fn a_stopped_sandbox_refuses_a_network_its_secrets_cannot_reach() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com","other.example"]}}"#,
        )
        .await;
        service
            .put_secrets(
                &id,
                vec![
                    secret("api", "api.example.com", "API_TOKEN"),
                    secret("other", "other.example", "OTHER_TOKEN"),
                ],
            )
            .await
            .unwrap();
        let entry = service.entry(&id).await.unwrap();
        let wide = allowlist(&["api.example.com", "other.example"]).unwrap();
        let mut refused = network(&["other.example"]);
        refused.drop_unreachable_secrets = false;
        let error = service.update(&id, refused).await.unwrap_err();
        assert_eq!((error.status(), error.code()), (400, "invalid_request"));
        assert!(
            error.to_string().contains("secret api;")
                && error.to_string().contains("dropUnreachableSecrets"),
            "{error}"
        );
        assert_eq!(service.summary(&entry).unwrap().state, "stopped");
        assert_eq!(
            entry.meta().network.hosts,
            ["api.example.com", "other.example"]
        );
        assert_eq!(entry.sandbox.lock().await.config().network, wide);
        assert_eq!(bound(&entry).len(), 2);
        assert_eq!(store.list().unwrap().len(), 2);

        let updated = service
            .update(&id, network(&["other.example"]))
            .await
            .unwrap();
        assert_eq!(updated.dropped_secrets, Some(vec!["api".to_string()]));
        assert_eq!(
            entry.sandbox.lock().await.config().network,
            allowlist(&["other.example"]).unwrap()
        );
        service.start(&id).await.unwrap();
        assert_consistent(&service, &store, &id, 0).await;
    }

    #[tokio::test]
    async fn blocked_stops_a_started_sandbox_but_a_stopped_one_needs_the_flag() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com"]}}"#,
        )
        .await;
        service
            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
            .await
            .unwrap();
        let blocked = || serde_json::from_str(r#"{"network":{"mode":"blocked"}}"#).unwrap();
        *service.persist_faults.lock().unwrap() = vec![Some(PersistFault::Before)].into();
        let error = service.update(&id, blocked()).await.unwrap_err();
        assert_eq!(error.status(), 400, "{error}");
        assert!(
            error.to_string().contains("secret api;")
                && error.to_string().contains("dropUnreachableSecrets"),
            "{error}"
        );
        assert_eq!(service.persist_faults.lock().unwrap().len(), 1);
        service.persist_faults.lock().unwrap().clear();
        assert_eq!(saved_network(&daemon, &id), NetworkMode::Allowlist);
        assert_eq!(store.list().unwrap().len(), 1);

        service.start(&id).await.unwrap();
        service.update(&id, blocked()).await.unwrap();
        let entry = service.entry(&id).await.unwrap();
        assert_eq!(bound(&entry).len(), 1);
        service.stop(&id).await.unwrap();
        let error = service.start(&id).await.unwrap_err();
        assert_eq!(error.status(), 400, "{error}");
        assert!(
            error.to_string().contains("open its network")
                && error.to_string().contains("dropUnreachableSecrets"),
            "{error}"
        );
        let dropped =
            serde_json::from_str(r#"{"network":{"mode":"blocked"},"dropUnreachableSecrets":true}"#)
                .unwrap();
        assert_eq!(
            service.update(&id, dropped).await.unwrap().dropped_secrets,
            Some(vec!["api".to_string()])
        );
        service.start(&id).await.unwrap();
    }

    #[tokio::test]
    async fn secrets_without_variables_never_block_a_network_change() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com","other.example"]}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        let spare = SecretSpec {
            env_vars: Vec::new(),
            ..secret("spare", "far.example", "UNUSED")
        };
        service
            .put_secrets(
                &id,
                vec![spare.clone(), secret("api", "api.example.com", "API_TOKEN")],
            )
            .await
            .unwrap();
        let mut refused = network(&["other.example"]);
        refused.drop_unreachable_secrets = false;
        let error = service.update(&id, refused).await.unwrap_err();
        assert!(
            error.to_string().contains("secret api;") && !error.to_string().contains("spare"),
            "{error}"
        );
        let updated = service
            .update(&id, network(&["other.example"]))
            .await
            .unwrap();
        assert_eq!(updated.dropped_secrets, Some(vec!["api".to_string()]));
        let entry = service.entry(&id).await.unwrap();
        assert_eq!(
            entry.secrets.lock().unwrap().keys().collect::<Vec<_>>(),
            ["spare"]
        );
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(entry.sandbox.lock().await.config().secrets.is_empty());
        service
            .update(
                &id,
                serde_json::from_str(r#"{"network":{"mode":"blocked"}}"#).unwrap(),
            )
            .await
            .unwrap();
        service.put_secrets(&id, vec![spare]).await.unwrap();
    }

    #[tokio::test]
    async fn two_secrets_cannot_claim_one_variable() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com","other.example"]}}"#,
        )
        .await;
        service
            .put_secrets(&id, vec![secret("api", "api.example.com", "TOKEN")])
            .await
            .unwrap();
        let error = service
            .put_secrets(
                &id,
                vec![
                    secret("api", "api.example.com", "TOKEN"),
                    secret("other", "other.example", "TOKEN"),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!((error.status(), error.code()), (400, "invalid_request"));
        assert!(error.to_string().contains("TOKEN"), "{error}");
        assert_eq!(store.list().unwrap().len(), 1);
        let entry = service.entry(&id).await.unwrap();
        assert_eq!(
            entry.secrets.lock().unwrap().keys().collect::<Vec<_>>(),
            ["api"]
        );
    }

    #[tokio::test]
    async fn a_failed_settings_save_never_leaves_a_sandbox_kumobad_did_not_answer_for() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let id = service
            .create(
                serde_json::from_str(r#"{"image":"default"}"#).unwrap(),
                true,
            )
            .await
            .unwrap()
            .meta
            .id;
        *service.persist_faults.lock().unwrap() =
            vec![Some(PersistFault::After), Some(PersistFault::After), None].into();
        assert!(service.keep(&id).await.is_err());
        let entry = service.entry(&id).await.unwrap();
        assert!(entry.meta().ephemeral);
        let saved: Meta = serde_json::from_slice(
            &std::fs::read(daemon.meta_dir().join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        assert!(saved.ephemeral);
        service.keep(&id).await.unwrap();
        assert!(!service.entry(&id).await.unwrap().meta().ephemeral);

        let before = runtime.list().await.unwrap().len();
        *service.persist_faults.lock().unwrap() = vec![Some(PersistFault::After)].into();
        assert!(
            service
                .create(
                    serde_json::from_str(r#"{"image":"default"}"#).unwrap(),
                    false
                )
                .await
                .is_err()
        );
        assert_eq!(runtime.list().await.unwrap().len(), before);
        assert_eq!(
            std::fs::read_dir(daemon.meta_dir()).unwrap().count(),
            before
        );
        assert_eq!(service.list(&[], None, 100).await.unwrap().0.len(), before);
    }

    #[tokio::test]
    async fn dropping_secrets_needs_a_network_and_works_on_a_stopped_sandbox() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com"]}}"#,
        )
        .await;
        service
            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
            .await
            .unwrap();
        let alone = serde_json::from_str(r#"{"dropUnreachableSecrets":true}"#).unwrap();
        let error = service.update(&id, alone).await.unwrap_err();
        assert_eq!(error.status(), 400);
        assert!(error.to_string().contains("needs network"), "{error}");
        assert_eq!(store.list().unwrap().len(), 1);

        let blocked =
            serde_json::from_str(r#"{"network":{"mode":"blocked"},"dropUnreachableSecrets":true}"#)
                .unwrap();
        let updated = service.update(&id, blocked).await.unwrap();
        assert_eq!(updated.dropped_secrets, Some(vec!["api".to_string()]));
        assert_eq!(updated.summary.meta.network.mode, NetworkMode::Blocked);
        assert!(store.list().unwrap().is_empty());
        let entry = service.entry(&id).await.unwrap();
        assert!(entry.sandbox.lock().await.config().secrets.is_empty());
        let open = serde_json::to_value(
            service
                .update(
                    &id,
                    serde_json::from_str(r#"{"labels":{"a":"b"}}"#).unwrap(),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(open.get("droppedSecrets").is_none());
    }

    async fn assert_consistent(service: &Service, store: &SecretStore, id: &str, round: usize) {
        let entry = service.entry(id).await.unwrap();
        let kept = bound(&entry);
        let sandbox = entry.sandbox.lock().await;
        assert_eq!(sandbox.config().secrets, kept, "round {round}");
        let network = sandbox.config().network.clone();
        drop(sandbox);
        assert_eq!(
            network_policy(&entry.meta().network).unwrap(),
            network,
            "round {round}"
        );
        assert!(
            store
                .unreachable(kept.values().copied(), &network)
                .unwrap()
                .is_empty(),
            "round {round}"
        );
        let mut live: Vec<_> = kept.values().copied().collect();
        live.sort();
        live.dedup();
        let mut stored: Vec<_> = store
            .list()
            .unwrap()
            .iter()
            .map(|secret| secret.id)
            .collect();
        stored.sort();
        assert_eq!(stored, live, "round {round}");
    }

    async fn with_two_secrets(service: &Service, id: &str) {
        service
            .update(id, network(&["api.example.com", "other.example"]))
            .await
            .unwrap();
        service
            .put_secrets(
                id,
                vec![
                    secret("api", "api.example.com", "API_TOKEN"),
                    secret("other", "other.example", "OTHER_TOKEN"),
                ],
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_delete_that_waited_for_the_sandbox_sees_the_secrets_a_drop_removed() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(&service, r#"{"image":"default"}"#).await;
        service.start(&id).await.unwrap();
        with_two_secrets(&service, &id).await;
        let gate = service.delete_secrets_gate.write().await;
        let deleting = {
            let service = service.clone();
            tokio::spawn(async move { service.delete_secrets(&["other".to_string()]).await })
        };
        while !service.delete_secrets_parked.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        let dropped = service
            .update(&id, network(&["other.example"]))
            .await
            .unwrap();
        assert_eq!(dropped.dropped_secrets, Some(vec!["api".to_string()]));
        drop(gate);
        assert_eq!(deleting.await.unwrap().unwrap(), ["other"]);
        assert!(bound(&service.entry(&id).await.unwrap()).is_empty());
        assert_consistent(&service, &store, &id, 0).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_secret_calls_never_leave_a_dropped_secret_bound() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(&service, r#"{"image":"default"}"#).await;
        service.start(&id).await.unwrap();
        for round in 0..40 {
            with_two_secrets(&service, &id).await;
            let barrier = Arc::new(tokio::sync::Barrier::new(4));
            let call = |kind: usize| {
                let (service, id, barrier) = (service.clone(), id.clone(), barrier.clone());
                tokio::spawn(async move {
                    barrier.wait().await;
                    match kind {
                        0 | 1 => service
                            .update(&id, network(&["other.example"]))
                            .await
                            .map(drop),
                        2 => service
                            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
                            .await
                            .map(drop),
                        _ => service
                            .delete_secrets(&["other".to_string()])
                            .await
                            .map(drop),
                    }
                })
            };
            let calls: Vec<_> = (0..4).map(call).collect();
            let mut results = Vec::new();
            for call in calls {
                results.push(call.await.unwrap());
            }
            results[0].as_ref().unwrap();
            results[1].as_ref().unwrap();
            results[3].as_ref().unwrap();
            assert_consistent(&service, &store, &id, round).await;
        }
    }

    #[tokio::test]
    async fn a_refused_secret_set_never_touches_the_secrets_in_use() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com","other.example"]}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        service
            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
            .await
            .unwrap();
        let entry = service.entry(&id).await.unwrap();
        let api = bound(&entry)["API_TOKEN"];
        let before = serde_json::to_value(store.get(api).unwrap().unwrap()).unwrap();
        let writes = service.secret_writes.load(Ordering::SeqCst);
        let widened = SecretSpec {
            value: "a-new-api-value".into(),
            hosts: vec!["api.example.com".into(), "other.example".into()],
            ..secret("api", "api.example.com", "API_TOKEN")
        };
        let refused = [
            (
                SecretSpec {
                    value: "short".into(),
                    ..secret("bad", "other.example", "BAD_TOKEN")
                },
                "visible ASCII",
            ),
            (
                secret("far", "far.example", "FAR_TOKEN"),
                "secret far has no host",
            ),
            (secret("path", "other.example", "PATH"), "reserved"),
            (
                secret("api", "other.example", "OTHER_TOKEN"),
                "listed twice",
            ),
        ];
        for (second, reason) in refused {
            let error = service
                .put_secrets(&id, vec![widened.clone(), second])
                .await
                .unwrap_err();
            assert_eq!(error.status(), 400, "{error}");
            assert!(error.to_string().contains(reason), "{error}");
            assert_eq!(
                serde_json::to_value(store.get(api).unwrap().unwrap()).unwrap(),
                before
            );
            assert_eq!(store.list().unwrap().len(), 1);
            assert_eq!(bound(&entry), [("API_TOKEN".to_string(), api)].into());
        }
        assert_eq!(service.secret_writes.load(Ordering::SeqCst), writes);
        service
            .update(
                &id,
                serde_json::from_str(r#"{"network":{"mode":"blocked"}}"#).unwrap(),
            )
            .await
            .unwrap();
        let error = service
            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
            .await
            .unwrap_err();
        assert_eq!(error.status(), 400, "{error}");
        assert_eq!(service.secret_writes.load(Ordering::SeqCst), writes);
        assert_eq!(
            serde_json::to_value(store.get(api).unwrap().unwrap()).unwrap(),
            before
        );
        assert_eq!(bound(&entry), [("API_TOKEN".to_string(), api)].into());
        assert_eq!(entry.sandbox.lock().await.config().secrets, bound(&entry));
    }

    fn saved_network(daemon: &crate::testing::Daemon, id: &str) -> NetworkMode {
        let meta: Meta = serde_json::from_slice(
            &std::fs::read(daemon.meta_dir().join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        meta.network.mode
    }

    #[tokio::test]
    async fn a_failed_settings_save_leaves_the_old_settings_or_says_the_outcome_is_unknown() {
        use PersistFault::{After, Before};
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.secret_store = Some(SecretStore::new());
            })
            .await;
        let service = daemon.service(runtime).await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"blocked"}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        let entry = service.entry(&id).await.unwrap();
        let open = || serde_json::from_str(r#"{"network":{"mode":"open"}}"#).unwrap();
        let labels = || serde_json::from_str(r#"{"labels":{"team":"a"}}"#).unwrap();
        type Case = (
            &'static str,
            fn() -> UpdateRequest,
            Vec<Option<PersistFault>>,
            u16,
        );
        let cases: [Case; 5] = [
            ("switch refused", open, vec![None, None], 422),
            (
                "switch refused, restore fails",
                open,
                vec![None, Some(Before)],
                500,
            ),
            (
                "save fails after writing",
                open,
                vec![Some(After), Some(After), None],
                500,
            ),
            (
                "save and restore fail",
                open,
                vec![Some(After), Some(After), Some(Before)],
                500,
            ),
            (
                "labels save fails",
                labels,
                vec![Some(After), Some(After), None],
                500,
            ),
        ];
        for (case, request, faults, status) in cases {
            *service.persist_faults.lock().unwrap() = faults.into();
            let error = service.update(&id, request()).await.unwrap_err();
            assert_eq!(error.status(), status, "{case}: {error}");
            assert!(service.persist_faults.lock().unwrap().is_empty(), "{case}");
            assert_eq!(entry.meta().network.mode, NetworkMode::Blocked, "{case}");
            assert!(entry.meta().labels.is_empty(), "{case}");
            let restored = !matches!(
                case,
                "switch refused, restore fails" | "save and restore fail"
            );
            if restored {
                assert_eq!(saved_network(&daemon, &id), NetworkMode::Blocked, "{case}");
            } else {
                assert!(error.to_string().contains("restoring"), "{case}: {error}");
                let logged = crate::stderr::recorded::matching(|line| {
                    line["event"] == "meta_restore_failed" && line["sandboxId"] == id.as_str()
                });
                assert_eq!(logged.last().unwrap()["level"], "error", "{case}");
            }
            assert_eq!(
                entry.sandbox.lock().await.config().network,
                Network::Disabled,
                "{case}"
            );
            assert_eq!(entry.meta().network_changed_at_ms, None, "{case}");
        }
        assert!(
            all_events(&service)
                .await
                .iter()
                .all(|event| event.kind != EventKind::NetworkChanged)
        );
    }

    #[tokio::test]
    async fn a_stopped_sandbox_records_its_network_change_with_nothing_revoked() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        let entry = service.entry(&id).await.unwrap();
        assert!(
            summary_json(&service, &entry)
                .get("networkChangedAtMs")
                .is_none()
        );
        let seen = all_events(&service).await.len();
        let open = || serde_json::from_str(r#"{"network":{"mode":"open"}}"#).unwrap();
        let summary = service.update(&id, open()).await.unwrap().summary;
        service.update(&id, open()).await.unwrap();
        let events = all_events(&service).await;
        assert_eq!(events.len(), seen + 1);
        let event = &events[seen];
        assert_eq!(
            (
                event.kind,
                event.sandbox_id.as_str(),
                event.previous_mode,
                event.mode,
                event.revoked
            ),
            (
                EventKind::NetworkChanged,
                id.as_str(),
                Some(NetworkMode::Blocked),
                Some(NetworkMode::Open),
                Some(false)
            )
        );
        assert_eq!(event.labels["team"], "a");
        assert_eq!(summary.meta.network_changed_at_ms, Some(event.at_ms));
        let saved: Meta = serde_json::from_slice(
            &std::fs::read(daemon.meta_dir().join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.network_changed_at_ms, Some(event.at_ms));

        let hosts = |hosts: &str| {
            serde_json::from_str(&format!(
                r#"{{"network":{{"mode":"allowlist","hosts":{hosts}}}}}"#
            ))
            .unwrap()
        };
        let narrowed = service
            .update(&id, hosts(r#"["b.example","a.example"]"#))
            .await
            .unwrap()
            .summary;
        for same in [
            r#"["a.example","b.example"]"#,
            r#"["a.example","b.example","a.example","b.example"]"#,
        ] {
            let summary = service.update(&id, hosts(same)).await.unwrap().summary;
            assert_eq!(
                summary.meta.network_changed_at_ms, narrowed.meta.network_changed_at_ms,
                "{same}"
            );
        }
        assert_eq!(all_events(&service).await.len(), seen + 2);
    }

    #[tokio::test]
    async fn a_network_change_whose_metadata_cannot_be_saved_changes_nothing() {
        let daemon = crate::testing::Daemon::with_trusting_guest();
        let (service, store) = daemon.service_with_secrets().await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"allowlist","hosts":["api.example.com"]}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        service
            .put_secrets(&id, vec![secret("api", "api.example.com", "API_TOKEN")])
            .await
            .unwrap();
        let path = daemon.meta_dir().join(format!("{id}.json"));
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("occupied"), b"x").unwrap();
        for body in [
            r#"{"labels":{"team":"a"}}"#,
            r#"{"network":{"mode":"blocked"}}"#,
            r#"{"network":{"mode":"blocked"},"dropUnreachableSecrets":true}"#,
        ] {
            let request = serde_json::from_str(body).unwrap();
            assert!(service.update(&id, request).await.is_err(), "{body}");
            let entry = service.entry(&id).await.unwrap();
            assert_eq!(entry.meta().network.mode, NetworkMode::Allowlist, "{body}");
            assert!(entry.meta().labels.is_empty(), "{body}");
            assert_eq!(
                entry.sandbox.lock().await.config().network,
                allowlist(&["api.example.com"]).unwrap(),
                "{body}"
            );
            assert_eq!(bound(&entry).len(), 1, "{body}");
        }
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, saved).unwrap();
        assert_consistent(&service, &store, &id, 0).await;
    }

    #[tokio::test]
    async fn a_saved_network_the_sandbox_never_took_is_applied_when_kumobad_starts() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let mut config = SandboxConfig::new(daemon.image());
        config.network = allowlist(&["api.example.com", "other.example"]).unwrap();
        let id = runtime.create(config).await.unwrap().id();
        let meta_dir = daemon.meta_dir();
        std::fs::create_dir_all(&meta_dir).unwrap();
        std::fs::write(
            meta_dir.join(format!("{id}.json")),
            format!(
                r#"{{"id":"{id}","image":"default","labels":{{}},"cpu":1,"memoryMib":512,"autoStopMinutes":0,"autoDeleteMinutes":null,"network":{{"mode":"allowlist","hosts":["other.example"]}},"createdAtMs":0}}"#
            ),
        )
        .unwrap();
        let before = now_ms();
        let service = daemon.service(runtime).await;
        let entry = service.entry(&id.to_string()).await.unwrap();
        assert_eq!(
            entry.sandbox.lock().await.config().network,
            allowlist(&["other.example"]).unwrap()
        );
        let events = all_events(&service).await;
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        assert_eq!(
            (event.kind, event.previous_mode, event.mode, event.revoked),
            (
                EventKind::NetworkChanged,
                Some(NetworkMode::Allowlist),
                Some(NetworkMode::Allowlist),
                Some(false)
            )
        );
        assert!(event.at_ms >= before);
        assert_eq!(entry.meta().network_changed_at_ms, Some(event.at_ms));
        let saved: Meta =
            serde_json::from_slice(&std::fs::read(meta_dir.join(format!("{id}.json"))).unwrap())
                .unwrap();
        assert_eq!(saved.network_changed_at_ms, Some(event.at_ms));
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
            started_at_ms: None,
            stopped_at_ms: None,
            ephemeral: false,
            moved_from: None,
            imported_at_ms: None,
            network_changed_at_ms: None,
        }
    }

    fn snapshot(activity_ms: u64, stopped_at_ms: u64, operations: usize) -> EntrySnapshot {
        EntrySnapshot {
            activity_ms,
            stopped_at_ms,
            operations,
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
                warm_spare_bytes: 0,
                prune_stopped_on_disk_pressure_ms: None,
            },
            receiver,
            tokio::sync::mpsc::unbounded_channel().1,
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
                    placement: serde_json::Map::new(),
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

    fn scraped(text: crate::metrics::Text) -> String {
        let text = text.into_string();
        crate::metrics::tests::check_format(&text);
        text
    }

    #[tokio::test]
    async fn a_scrape_does_not_wait_for_a_boot() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_secs(60)).await;
        let booting = begin_boot(&service, &id).await;
        let during = tokio::time::timeout(PROMPTLY, crate::metrics::host(&service))
            .await
            .expect("the scrape waited for the boot");
        let during = scraped(during);
        assert!(!booting.is_finished());
        assert!(during.contains("\nkumobad_running 1\n"), "{during}");
        assert!(during.contains("\nkumobad_boot_failures_total 0\n"));
        booting.abort();
        assert!(booting.await.unwrap_err().is_cancelled());
        let after = scraped(crate::metrics::host(&service).await);
        assert!(
            after.contains("\nkumobad_boot_cancellations_total 1\n"),
            "{after}"
        );
        assert!(after.contains("\nkumobad_boot_failures_total 0\n"));
        assert!(after.contains("\nkumobad_boot_seconds_count 0\n"));
    }

    #[tokio::test]
    async fn a_failed_boot_is_counted_and_not_timed() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_millis(200)).await;
        assert!(service.start(&id).await.is_err());
        let after = scraped(crate::metrics::host(&service).await);
        assert!(
            after.contains("\nkumobad_boot_failures_total 1\n"),
            "{after}"
        );
        assert!(after.contains("\nkumobad_boot_seconds_count 0\n"));
        assert!(after.contains("\nkumobad_boot_cancellations_total 0\n"));
        assert!(after.contains("\nkumobad_sandboxes_started_total 0\n"));
        assert!(after.contains("\nkumobad_disk_copy_seconds_count 1\n"));
    }

    #[tokio::test]
    async fn listing_and_reaping_do_not_wait_for_a_boot() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_secs(60)).await;
        let entry = service.entry(&id).await.unwrap();
        let booting = begin_boot(&service, &id).await;
        entry.activity_ms.store(0, Ordering::SeqCst);

        let (listed, _) = tokio::time::timeout(PROMPTLY, service.list(&[], None, 10))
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
        let listed = service.list(&[], None, 10).await.unwrap().0;
        assert_eq!(listed[0].state, "stopped");

        let booting = begin_boot(&service, &id).await;
        service.delete(&id).await.unwrap();
        assert!(booting.await.unwrap().is_err());
        assert!(service.entry(&id).await.is_err());
        assert!(service.list(&[], None, 10).await.unwrap().0.is_empty());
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

    #[test]
    fn a_shared_code_carries_the_reason_behind_it() {
        let cases = [
            (
                ApiError::Sandbox(kumoba::Error::NotRunning),
                409,
                "conflict",
                Some("not_started"),
            ),
            (
                ApiError::Sandbox(kumoba::Error::Busy),
                409,
                "conflict",
                Some("busy"),
            ),
            (
                ApiError::Sandbox(kumoba::Error::InUse),
                409,
                "conflict",
                Some("busy"),
            ),
            (
                ApiError::Sandbox(kumoba::Error::Deleted),
                404,
                "not_found",
                Some("sandbox_not_found"),
            ),
            (
                ApiError::Sandbox(kumoba::Error::OutcomeUnknown("worker exited".into())),
                500,
                "internal",
                Some("outcome_unknown"),
            ),
            (
                ApiError::sandbox_not_found("sbx-1"),
                404,
                "not_found",
                Some("sandbox_not_found"),
            ),
            (
                ApiError::not_started("sbx-1"),
                409,
                "conflict",
                Some("not_started"),
            ),
            (
                ApiError::unknown_image("x", &[]),
                400,
                "invalid_request",
                Some("unknown_image"),
            ),
            (
                ApiError::invalid_cursor(),
                400,
                "invalid_request",
                Some("invalid_cursor"),
            ),
            (ApiError::not_idle(5), 409, "not_idle", None),
            (
                ApiError::Sandbox(kumoba::Error::Capacity),
                429,
                "capacity",
                None,
            ),
            (ApiError::bad_request("bad"), 400, "invalid_request", None),
        ];
        for (error, status, code, reason) in cases {
            assert_eq!(
                (error.status(), error.code(), error.reason()),
                (status, code, reason),
                "{error}"
            );
        }
        assert_eq!(
            ApiError::not_started("sbx-1").to_string(),
            "sandbox sbx-1 is not started"
        );
        assert_eq!(
            ApiError::unknown_image("nope", &["default".into(), "macos".into()]).to_string(),
            "unknown image nope; the images here are: default, macos"
        );
    }

    #[tokio::test]
    async fn reaching_a_running_sandbox_counts_as_activity() {
        let root = tempfile::tempdir().unwrap();
        let entry = stopped_entry(root.path()).await;
        entry.activity_ms.store(0, Ordering::SeqCst);
        assert!(matches!(
            entry.admit(State::Stopped),
            Err(ApiError::Reasoned {
                status: 409,
                reason: "not_started",
                ..
            })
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

    fn listed(id: &str, created_at_ms: u64) -> Summary {
        Summary {
            meta: Meta {
                id: id.into(),
                created_at_ms,
                ..meta(15, None)
            },
            state: "running",
            last_activity_at_ms: 0,
            active_operations: 0,
            open_previews: 0,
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
    fn the_idle_filter_judges_the_summary_it_returns() {
        let started = |active_operations, last_activity_at_ms| Summary {
            state: state_name(State::Running),
            active_operations,
            last_activity_at_ms,
            ..listed("sbx", 0)
        };
        assert!(listed_idle(&started(0, 1_000), 2_000, 1_000));
        assert!(!listed_idle(&started(0, 1_001), 2_000, 1_000));
        assert!(!listed_idle(&started(1, 0), u64::MAX, 0));
        let stopped = Summary {
            state: state_name(State::Stopped),
            ..started(0, 0)
        };
        assert!(!listed_idle(&stopped, u64::MAX, 0));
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

    fn feed(events: &[Event]) -> Vec<(EventKind, &str, Option<StopReason>)> {
        events
            .iter()
            .map(|event| (event.kind, event.sandbox_id.as_str(), event.stop_reason()))
            .collect()
    }

    async fn all_events(service: &Service) -> Vec<Event> {
        service.events_page(None, 1000).await.unwrap().events
    }

    async fn proxy_status(egress: &std::path::Path, target: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut client = tokio::net::UnixStream::connect(egress).await.unwrap();
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut status = [0u8; 12];
        tokio::time::timeout(Duration::from_secs(10), client.read_exact(&mut status))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(status.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_sandbox_started_blocked_takes_an_allowlist_while_started() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"blocked"}}"#,
        )
        .await;
        assert_eq!(service.start(&id).await.unwrap().state, "started");
        let boot = daemon.last_boot();
        let egress = boot.join("egress.sock");
        assert_eq!(
            proxy_status(&egress, "allowed.invalid:443").await,
            "HTTP/1.1 403"
        );
        let allowlist =
            serde_json::from_str(r#"{"network":{"mode":"allowlist","hosts":["allowed.invalid"]}}"#)
                .unwrap();
        let summary = service.update(&id, allowlist).await.unwrap().summary;
        assert_eq!(summary.state, "started");
        assert_eq!(summary.meta.network.mode, NetworkMode::Allowlist);
        assert_ne!(
            proxy_status(&egress, "allowed.invalid:443").await,
            "HTTP/1.1 403"
        );
        assert_eq!(
            proxy_status(&egress, "other.invalid:443").await,
            "HTTP/1.1 403"
        );
        let blocked = serde_json::from_str(r#"{"network":{"mode":"blocked"}}"#).unwrap();
        service.update(&id, blocked).await.unwrap();
        assert_eq!(
            proxy_status(&egress, "allowed.invalid:443").await,
            "HTTP/1.1 403"
        );
        assert_eq!(daemon.last_boot(), boot);
    }

    #[tokio::test]
    async fn a_failed_ca_install_still_starts_blocked_but_keeps_its_network_off() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.secret_store = Some(SecretStore::new());
            })
            .await;
        let service = daemon.service(runtime).await;
        let id = created(
            &service,
            r#"{"image":"default","network":{"mode":"blocked"}}"#,
        )
        .await;
        assert_eq!(service.start(&id).await.unwrap().state, "started");
        let open = serde_json::from_str(r#"{"network":{"mode":"open"}}"#).unwrap();
        let error = service.update(&id, open).await.unwrap_err();
        assert_eq!((error.status(), error.code()), (422, "guest_error"));
        let entry = service.entry(&id).await.unwrap();
        let summary = service.summary(&entry).unwrap();
        assert_eq!(summary.state, "started");
        assert_eq!(summary.meta.network.mode, NetworkMode::Blocked);
        let egress = daemon.last_boot().join("egress.sock");
        assert_eq!(
            proxy_status(&egress, "example.com:443").await,
            "HTTP/1.1 403"
        );
        let networked = created(&service, r#"{"image":"default","network":{"mode":"open"}}"#).await;
        assert!(service.start(&networked).await.is_err());
    }

    async fn created(service: &Service, body: &str) -> String {
        service
            .create(serde_json::from_str(body).unwrap(), false)
            .await
            .unwrap()
            .meta
            .id
    }

    const BLOCKED: &str =
        r#"{"image":"default","labels":{"team":"a"},"network":{"mode":"blocked"}}"#;

    #[tokio::test]
    async fn an_auto_stopped_and_auto_deleted_sandbox_keeps_its_exact_times_in_the_feed() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(
            &service,
            r#"{"image":"default","labels":{"team":"a"},"autoStopMinutes":1,"autoDeleteMinutes":0,"network":{"mode":"blocked"}}"#,
        )
        .await;
        let before_start = now_ms();
        assert_eq!(service.start(&id).await.unwrap().state, "started");
        let after_start = now_ms();
        let entry = service.entry(&id).await.unwrap();
        entry.activity_ms.store(0, Ordering::SeqCst);
        let before_stop = now_ms();
        service.reap().await;
        let after_stop = now_ms();
        let summary = service.summary(&entry).unwrap();
        assert_eq!(summary.state, "stopped");
        let stopped_at = summary
            .meta
            .stopped_at_ms
            .expect("a stopped sandbox has a stop time");
        assert!((before_stop..=after_stop).contains(&stopped_at));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while service.entry(&id).await.is_ok() {
            assert!(tokio::time::Instant::now() < deadline, "never auto-deleted");
            tokio::time::sleep(Duration::from_millis(5)).await;
            service.reap().await;
        }
        let after_delete = now_ms();

        service.events.prune(now_ms() + 24 * 3_600_000).unwrap();
        let events = all_events(&service).await;
        assert_eq!(
            feed(&events),
            [
                (EventKind::Created, id.as_str(), None),
                (EventKind::Started, id.as_str(), None),
                (EventKind::Stopped, id.as_str(), Some(StopReason::AutoStop)),
                (EventKind::Deleted, id.as_str(), None),
            ]
        );
        let labels = BTreeMap::from([("team".to_string(), "a".to_string())]);
        assert!(events.iter().all(|event| event.labels == labels));
        assert!((before_start..=after_start).contains(&events[1].at_ms));
        assert_eq!(events[2].at_ms, stopped_at);
        assert!((after_stop..=after_delete).contains(&events[3].at_ms));
    }

    async fn holding_proxy() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if client.read_exact(&mut byte).await.is_err() {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let established = b"HTTP/1.1 200 Connection Established\r\n\r\n";
                    if client.write_all(established).await.is_err() {
                        return;
                    }
                    let mut sink = [0u8; 256];
                    while matches!(client.read(&mut sink).await, Ok(read) if read > 0) {}
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    async fn held_tunnel(egress: &std::path::Path, target: &str) -> tokio::net::UnixStream {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut client = tokio::net::UnixStream::connect(egress).await.unwrap();
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let established = b"HTTP/1.1 200 Connection Established\r\n\r\n";
        let mut answer = vec![0u8; established.len()];
        tokio::time::timeout(Duration::from_secs(10), client.read_exact(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer, established);
        client
    }

    type Records = Arc<std::sync::Mutex<Vec<kumoba::AccessRecord>>>;

    fn revoked_records(records: &Records, host: &str) -> usize {
        records
            .lock()
            .unwrap()
            .iter()
            .filter(|record| {
                record.host == host && record.decision == kumoba::AccessDecision::Revoked
            })
            .count()
    }

    fn summary_json(service: &Service, entry: &Arc<Entry>) -> serde_json::Value {
        serde_json::to_value(service.summary(entry).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn narrowing_a_started_sandbox_records_one_network_change_at_the_summary_time() {
        use tokio::io::AsyncReadExt;
        let proxy = holding_proxy().await;
        let records = Records::default();
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.egress =
                    Arc::new(kumoba::EgressConfig::parse("", Some(&proxy), "").unwrap());
                let records = records.clone();
                config.access_sink = Some(kumoba::AccessSink::new(move |_, record| {
                    records.lock().unwrap().push(record);
                }));
            })
            .await;
        let service = daemon.service(runtime.clone()).await;
        let id = created(
            &service,
            r#"{"image":"default","labels":{"team":"a"},"network":{"mode":"allowlist","hosts":["93.184.216.34","93.184.216.35"]}}"#,
        )
        .await;
        service.start(&id).await.unwrap();
        let egress = daemon.last_boot().join("egress.sock");
        let mut dropped = held_tunnel(&egress, "93.184.216.34:443").await;
        let mut kept = held_tunnel(&egress, "93.184.216.35:443").await;
        let seen = all_events(&service).await.len();
        let narrower = || {
            serde_json::from_str(r#"{"network":{"mode":"allowlist","hosts":["93.184.216.35"]}}"#)
                .unwrap()
        };

        let before = now_ms();
        let updated = service.update(&id, narrower()).await.unwrap();
        let after = now_ms();
        let mut byte = [0u8; 1];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), dropped.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        let events = all_events(&service).await;
        assert_eq!(events.len(), seen + 1, "{events:?}");
        let event = serde_json::to_value(&events[seen]).unwrap();
        let at = event["atMs"].as_u64().unwrap();
        assert!((before..=after).contains(&at), "{before} {at} {after}");
        assert_eq!(
            event,
            serde_json::json!({
                "type": "network_changed",
                "sandboxId": id,
                "labels": {"team": "a"},
                "atMs": at,
                "previousMode": "allowlist",
                "mode": "allowlist",
                "revoked": true,
            })
        );
        assert_eq!(
            serde_json::to_value(&updated).unwrap()["networkChangedAtMs"],
            at
        );
        let entry = service.entry(&id).await.unwrap();
        assert_eq!(summary_json(&service, &entry)["networkChangedAtMs"], at);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while revoked_records(&records, "93.184.216.34") == 0 {
            assert!(tokio::time::Instant::now() < deadline, "no revoked record");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(revoked_records(&records, "93.184.216.35"), 0);

        service.update(&id, narrower()).await.unwrap();
        let labels = serde_json::from_str(r#"{"labels":{"team":"b"}}"#).unwrap();
        service.update(&id, labels).await.unwrap();
        assert_eq!(all_events(&service).await.len(), seen + 1);
        assert_eq!(summary_json(&service, &entry)["networkChangedAtMs"], at);

        let blocked = serde_json::from_str(r#"{"network":{"mode":"blocked"}}"#).unwrap();
        let blocked_at = service.update(&id, blocked).await.unwrap().summary.meta;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), kept.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        let event = next_event(&service, seen + 1).await;
        assert_eq!(
            (event.kind, event.previous_mode, event.mode, event.revoked),
            (
                EventKind::NetworkChanged,
                Some(NetworkMode::Allowlist),
                Some(NetworkMode::Blocked),
                Some(true)
            )
        );
        assert_eq!(event.labels["team"], "b");
        assert_eq!(blocked_at.network_changed_at_ms, Some(event.at_ms));
        drop(entry);

        let service = reopen(&daemon, &runtime, service).await;
        let entry = service.entry(&id).await.unwrap();
        let summary = summary_json(&service, &entry);
        assert_eq!(summary["state"], "stopped");
        assert_eq!(summary["networkChangedAtMs"], event.at_ms);
        let changes = all_events(&service)
            .await
            .into_iter()
            .filter(|event| event.kind == EventKind::NetworkChanged)
            .count();
        assert_eq!(changes, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_updates_and_a_delete_record_events_in_the_order_they_took_effect() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let update = |id: &str, by: &str, network: &str| {
            let service = service.clone();
            let id = id.to_string();
            let request: UpdateRequest = serde_json::from_str(&format!(
                r#"{{"labels":{{"by":"{by}"}},"network":{network}}}"#
            ))
            .unwrap();
            tokio::spawn(async move { service.update(&id, request).await })
        };
        let open = r#"{"mode":"open"}"#;
        let allowlist = r#"{"mode":"allowlist","hosts":["x.example"]}"#;
        for _ in 0..30 {
            let id = created(&service, BLOCKED).await;
            let (first, second) = tokio::join!(update(&id, "a", open), update(&id, "b", allowlist));
            first.unwrap().unwrap();
            second.unwrap().unwrap();
            let entry = service.entry(&id).await.unwrap();
            let changes: Vec<Event> = all_events(&service)
                .await
                .into_iter()
                .filter(|event| event.sandbox_id == id && event.kind == EventKind::NetworkChanged)
                .collect();
            assert_eq!(changes.len(), 2, "{changes:?}");
            assert_eq!(changes[0].previous_mode, Some(NetworkMode::Blocked));
            assert_eq!(changes[1].previous_mode, changes[0].mode);
            assert_eq!(changes[1].mode, Some(entry.meta().network.mode));
            assert_eq!(entry.meta().network_changed_at_ms, Some(changes[1].at_ms));
            for change in &changes {
                let by = if change.mode == Some(NetworkMode::Open) {
                    "a"
                } else {
                    "b"
                };
                assert_eq!(change.labels["by"], by, "{changes:?}");
            }

            let patched = update(&id, "c", open);
            let deleted = {
                let service = service.clone();
                let id = id.clone();
                tokio::spawn(async move { service.delete(&id).await })
            };
            let _ = patched.await.unwrap();
            deleted.await.unwrap().unwrap();
            let kinds: Vec<EventKind> = all_events(&service)
                .await
                .into_iter()
                .filter(|event| event.sandbox_id == id)
                .map(|event| event.kind)
                .collect();
            assert_eq!(kinds.last(), Some(&EventKind::Deleted), "{kinds:?}");
        }
    }

    async fn next_event(service: &Service, seen: usize) -> Event {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let events = all_events(service).await;
            if events.len() > seen {
                return events[seen].clone();
            }
            assert!(tokio::time::Instant::now() < deadline, "no event arrived");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_vm_that_ends_on_its_own_is_recorded_when_the_worker_exits() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        for (code, reason) in [(0, StopReason::GuestExit), (125, StopReason::Crash)] {
            service.start(&id).await.unwrap();
            let seen = all_events(&service).await.len();
            let ended = now_ms();
            daemon.end_last_boot(code);
            let event = next_event(&service, seen).await;
            let recorded = now_ms();
            assert_eq!(
                (event.kind, event.stop_reason()),
                (EventKind::Stopped, Some(reason))
            );
            assert!(
                (ended..=recorded).contains(&event.at_ms),
                "stamped at {} for an exit between {ended} and {recorded}",
                event.at_ms
            );
            let entry = service.entry(&id).await.unwrap();
            assert_eq!(entry.meta().stopped_at_ms, Some(event.at_ms));
            assert_eq!(entry.snapshot().stopped_at_ms, event.at_ms);
        }
        service.stop(&id).await.unwrap();
        assert_eq!(all_events(&service).await.len(), 5);
    }

    #[tokio::test]
    async fn a_failed_boot_records_no_run() {
        let root = tempfile::tempdir().unwrap();
        let (service, id) = booting_service(root.path(), Duration::from_millis(200)).await;
        assert!(service.start(&id).await.is_err());
        service.stop(&id).await.unwrap();
        assert_eq!(
            feed(&all_events(&service).await),
            [(EventKind::Created, id.as_str(), None)]
        );
        assert_eq!(service.entry(&id).await.unwrap().meta().stopped_at_ms, None);
    }

    async fn shut(runtime: &Runtime, old: Arc<Service>) {
        let ids = runtime.list().await.unwrap();
        drop(old);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        for id in ids {
            while runtime.get(id).await.is_err() {
                assert!(tokio::time::Instant::now() < deadline, "{id} stayed locked");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    async fn reopen(
        daemon: &crate::testing::Daemon,
        runtime: &Runtime,
        old: Arc<Service>,
    ) -> Arc<Service> {
        shut(runtime, old).await;
        daemon.service(runtime.clone()).await
    }

    fn forget_on_disk(daemon: &crate::testing::Daemon, id: &str, field: &str) {
        let path = daemon.meta_dir().join(format!("{id}.json"));
        let mut meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(meta.as_object_mut().unwrap().remove(field).is_some());
        std::fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn stop_times_survive_a_restart_and_a_lost_daemon_closes_its_runs() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let stopped = created(&service, BLOCKED).await;
        let running = created(&service, BLOCKED).await;
        let unsaved = created(&service, BLOCKED).await;
        let idle = created(&service, BLOCKED).await;
        service.start(&stopped).await.unwrap();
        let stopped_at = service
            .stop(&stopped)
            .await
            .unwrap()
            .meta
            .stopped_at_ms
            .unwrap();
        let started_at = service
            .start(&running)
            .await
            .unwrap()
            .meta
            .started_at_ms
            .unwrap();
        service.start(&unsaved).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        shut(&runtime, service).await;
        let died = started_at + (now_ms() - started_at) / 2;
        std::fs::File::options()
            .write(true)
            .open(
                daemon
                    .state_dir()
                    .join("sandboxes")
                    .join(&running)
                    .join("worker.log"),
            )
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_millis(died))
            .unwrap();
        forget_on_disk(&daemon, &stopped, "stoppedAtMs");
        forget_on_disk(&daemon, &unsaved, "startedAtMs");
        let service = daemon.service(runtime.clone()).await;
        let after_restart = now_ms();

        let summary = |id: &str| {
            let service = service.clone();
            let id = id.to_string();
            async move {
                let entry = service.entry(&id).await.unwrap();
                serde_json::to_value(service.summary(&entry).unwrap()).unwrap()
            }
        };
        let kept = summary(&stopped).await;
        assert_eq!(kept["state"], "stopped");
        assert_eq!(kept["stoppedAtMs"], stopped_at);
        assert_eq!(summary(&running).await["stoppedAtMs"], died);
        let unsaved_at = summary(&unsaved).await["stoppedAtMs"].as_u64().unwrap();
        assert!(unsaved_at <= after_restart);
        assert!(summary(&idle).await.get("stoppedAtMs").is_none());

        let events = all_events(&service).await;
        let mut stops: Vec<_> = events
            .iter()
            .filter(|event| event.kind == EventKind::Stopped)
            .map(|event| (event.sandbox_id.as_str(), event.stop_reason(), event.at_ms))
            .collect();
        let mut expected = vec![
            (stopped.as_str(), Some(StopReason::Api), stopped_at),
            (running.as_str(), Some(StopReason::Crash), died),
            (unsaved.as_str(), Some(StopReason::Crash), unsaved_at),
        ];
        stops.sort_by(|left, right| left.0.cmp(right.0));
        expected.sort_by(|left, right| left.0.cmp(right.0));
        assert_eq!(stops, expected);
        let unsaved_start = events
            .iter()
            .find(|event| event.sandbox_id == unsaved && event.kind == EventKind::Started)
            .unwrap();
        assert_eq!(unsaved_at, unsaved_start.at_ms);
        let service = reopen(&daemon, &runtime, service).await;
        assert_eq!(all_events(&service).await, events);
    }

    #[tokio::test]
    async fn a_run_sandbox_left_by_a_restart_is_stopped_and_deleted_in_the_feed() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let id = service
            .create(serde_json::from_str(BLOCKED).unwrap(), true)
            .await
            .unwrap()
            .meta
            .id;
        service.start(&id).await.unwrap();
        let service = reopen(&daemon, &runtime, service).await;
        assert!(service.entry(&id).await.is_err());
        assert_eq!(
            feed(&all_events(&service).await),
            [
                (EventKind::Created, id.as_str(), None),
                (EventKind::Started, id.as_str(), None),
                (EventKind::Stopped, id.as_str(), Some(StopReason::Crash)),
                (EventKind::Deleted, id.as_str(), None),
            ]
        );
    }

    #[tokio::test]
    async fn a_cancelled_or_failing_api_stop_is_still_recorded_as_api() {
        use std::os::unix::fs::PermissionsExt;
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        service.start(&id).await.unwrap();
        let seen = all_events(&service).await.len();
        let _cut_short_or_finished =
            tokio::time::timeout(Duration::from_millis(5), service.stop(&id)).await;
        let event = next_event(&service, seen).await;
        assert_eq!(
            (event.kind, event.stop_reason()),
            (EventKind::Stopped, Some(StopReason::Api))
        );

        service.start(&id).await.unwrap();
        let directory = daemon.state_dir().join("sandboxes").join(&id);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = service.stop(&id).await;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(failed.is_err());
        let events = all_events(&service).await;
        assert_eq!(
            feed(&events[seen + 1..]),
            [
                (EventKind::Started, id.as_str(), None),
                (EventKind::Stopped, id.as_str(), Some(StopReason::Api)),
            ]
        );
        service.start(&id).await.unwrap();
        let seen = all_events(&service).await.len();
        daemon.end_last_boot(0);
        let event = next_event(&service, seen).await;
        assert_eq!(event.stop_reason(), Some(StopReason::GuestExit));
    }

    #[tokio::test]
    async fn an_exit_seen_late_keeps_the_time_the_worker_ended() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        daemon.ignore_exits();
        let service = daemon.service(runtime.clone()).await;
        let late = created(&service, BLOCKED).await;
        let before_shutdown = created(&service, BLOCKED).await;
        service.start(&late).await.unwrap();
        daemon.end_last_boot(0);
        let ended = daemon.until_last_boot_ended().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let entry = service.entry(&late).await.unwrap();
        assert_eq!(service.summary(&entry).unwrap().state, "stopped");
        let stop = all_events(&service).await.pop().unwrap();
        assert_eq!(
            (stop.kind, stop.stop_reason()),
            (EventKind::Stopped, Some(StopReason::GuestExit))
        );
        assert!(stop.at_ms <= ended, "{} after {ended}", stop.at_ms);

        service.start(&before_shutdown).await.unwrap();
        daemon.end_last_boot(0);
        daemon.until_last_boot_ended().await;
        service.stop_all().await;
        let stop = all_events(&service).await.pop().unwrap();
        assert_eq!(
            (stop.sandbox_id.as_str(), stop.stop_reason()),
            (before_shutdown.as_str(), Some(StopReason::GuestExit))
        );
        for result in [
            service.start(&late).await.err(),
            service
                .create(serde_json::from_str(BLOCKED).unwrap(), false)
                .await
                .err(),
        ] {
            assert_eq!(result.map(|error| error.status()), Some(503));
        }
    }

    #[tokio::test]
    async fn a_vm_killed_while_kumobad_shuts_down_records_shutdown() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        service.start(&id).await.unwrap();
        let entry = service.entry(&id).await.unwrap();
        let held = entry.sandbox.lock().await;
        let stopping = {
            let service = service.clone();
            tokio::spawn(async move { service.stop_all().await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        daemon.end_last_boot(143);
        daemon.until_last_boot_ended().await;
        drop(held);
        stopping.await.unwrap();
        let stop = all_events(&service).await.pop().unwrap();
        assert_eq!(
            (stop.kind, stop.stop_reason()),
            (EventKind::Stopped, Some(StopReason::Shutdown))
        );
    }

    #[tokio::test]
    async fn a_shutdown_past_its_deadline_still_closes_every_run_with_its_intent() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let stuck = created(&service, BLOCKED).await;
        let stopping = created(&service, BLOCKED).await;
        service.start(&stuck).await.unwrap();
        service.start(&stopping).await.unwrap();
        let stuck_entry = service.entry(&stuck).await.unwrap();
        let stopping_entry = service.entry(&stopping).await.unwrap();
        let _stuck = stuck_entry.sandbox.lock().await;
        let _stopping = stopping_entry.sandbox.lock().await;
        stopping_entry.intend(Some(StopReason::Api));
        let begun = std::time::Instant::now();
        service.stop_all_within(Duration::from_millis(200)).await;
        assert!(begun.elapsed() < Duration::from_secs(2));
        let mut stops: Vec<_> = all_events(&service)
            .await
            .into_iter()
            .filter(|event| event.kind == EventKind::Stopped)
            .map(|event| (event.sandbox_id.clone(), event.stop_reason()))
            .collect();
        stops.sort_by(|left, right| left.0.cmp(&right.0));
        let mut expected = vec![
            (stuck, Some(StopReason::Shutdown)),
            (stopping, Some(StopReason::Api)),
        ];
        expected.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(stops, expected);
    }

    #[tokio::test]
    async fn a_daemon_lost_with_its_vms_is_stamped_at_its_last_heartbeat() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let id = created(&service, BLOCKED).await;
        service.start(&id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let before_beat = now_ms();
        service.reap().await;
        shut(&runtime, service).await;
        let started = std::fs::metadata(
            daemon
                .state_dir()
                .join("sandboxes")
                .join(&id)
                .join("worker.log"),
        )
        .unwrap()
        .modified()
        .unwrap();
        assert!(crate::access_log::epoch_ms(started) < before_beat);
        let service = daemon.service(runtime.clone()).await;
        let entry = service.entry(&id).await.unwrap();
        let stopped = entry.meta().stopped_at_ms.unwrap();
        assert!(
            stopped >= before_beat,
            "{stopped} is before the last heartbeat {before_beat}"
        );
    }

    #[tokio::test]
    async fn a_new_run_does_not_report_the_previous_runs_exit() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        let mut sandbox = runtime
            .create(SandboxConfig::new(daemon.image()))
            .await
            .unwrap();
        sandbox.start().await.unwrap();
        daemon.end_last_boot(0);
        daemon.until_last_boot_ended().await;
        assert_eq!(sandbox.state().unwrap(), State::Stopped);
        sandbox.start().await.unwrap();
        assert!(sandbox.take_exit().is_none());
        sandbox.stop().await.unwrap();
        assert!(sandbox.take_exit().is_some_and(|exit| exit.clean()));
    }

    #[tokio::test]
    async fn a_shutdown_records_a_stop_for_every_running_sandbox() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let first = created(&service, BLOCKED).await;
        let second = created(&service, BLOCKED).await;
        let idle = created(&service, BLOCKED).await;
        service.start(&first).await.unwrap();
        service.start(&second).await.unwrap();
        let before = now_ms();
        service.stop_all().await;
        let after = now_ms();
        let mut stops: Vec<_> = all_events(&service)
            .await
            .into_iter()
            .filter(|event| event.kind == EventKind::Stopped)
            .map(|event| {
                assert!((before..=after).contains(&event.at_ms));
                (event.sandbox_id.clone(), event.stop_reason())
            })
            .collect();
        stops.sort_by(|left, right| left.0.cmp(&right.0));
        let mut expected = vec![
            (first, Some(StopReason::Shutdown)),
            (second, Some(StopReason::Shutdown)),
        ];
        expected.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(stops, expected);
        assert!(
            service
                .entry(&idle)
                .await
                .unwrap()
                .meta()
                .stopped_at_ms
                .is_none()
        );
    }

    #[tokio::test]
    async fn racing_deletes_record_one_deletion() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        let entry = service.entry(&id).await.unwrap();
        let held = entry.sandbox.lock().await;
        let deletes: Vec<_> = (0..2)
            .map(|_| {
                let service = service.clone();
                let id = id.clone();
                tokio::spawn(async move { service.delete(&id).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(held);
        for delete in deletes {
            let _ = delete.await.unwrap();
        }
        service.reap().await;
        assert_eq!(
            feed(&all_events(&service).await),
            [
                (EventKind::Created, id.as_str(), None),
                (EventKind::Deleted, id.as_str(), None),
            ]
        );
    }

    #[tokio::test]
    async fn deleting_a_running_sandbox_records_its_stop_then_its_deletion() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let id = created(&service, BLOCKED).await;
        service.start(&id).await.unwrap();
        service.delete(&id).await.unwrap();
        assert_eq!(
            feed(&all_events(&service).await),
            [
                (EventKind::Created, id.as_str(), None),
                (EventKind::Started, id.as_str(), None),
                (EventKind::Stopped, id.as_str(), Some(StopReason::Api)),
                (EventKind::Deleted, id.as_str(), None),
            ]
        );
    }
}
