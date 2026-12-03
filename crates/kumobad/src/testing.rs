use crate::service::{Drain, DroppedRecords, Service, ServiceConfig};
use base64::{Engine, engine::general_purpose::STANDARD};
use kumoba::{ExitSink, Runtime, RuntimeConfig, SandboxId, SecretStore};
use kumoba_protocol::{ExecEvent, OutputKind, Request, Response, VERSION, receive, send};
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::mpsc::UnboundedReceiver};

pub struct Daemon {
    root: tempfile::TempDir,
    guest: bool,
    exits: Mutex<Option<UnboundedReceiver<SandboxId>>>,
}

fn booting_worker(root: &Path) -> String {
    let boots = root.join("boots");
    format!(
        "#!/bin/sh\nread -r config\ndir=${{config#*\\\"socket\\\":\\\"}}\ndir=${{dir%%/agent.sock\\\"*}}\nprintf '%s\\n' \"$dir\" >> '{}'\nwhile [ ! -e \"$dir/exit\" ]; do /bin/sleep 0.02; done\nexit \"$(/bin/cat \"$dir/exit\")\"\n",
        boots.display()
    )
}

fn end(dir: &Path, code: u8) {
    let staged = dir.join("exit.staged");
    std::fs::write(&staged, code.to_string()).unwrap();
    std::fs::rename(staged, dir.join("exit")).unwrap();
}

async fn hold_open(mut stream: tokio::net::UnixStream) {
    use tokio::io::AsyncWriteExt;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).await.is_err() {
            return;
        }
        head.push(byte[0]);
    }
    if stream
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n: open\n\n")
        .await
        .is_err()
    {
        return;
    }
    let mut rest = [0u8; 64];
    while matches!(stream.read(&mut rest).await, Ok(count) if count > 0) {}
}

async fn serve_guest(dir: PathBuf, bundle: PathBuf) {
    let Ok(listener) = tokio::net::UnixListener::bind(dir.join("agent.sock")) else {
        return;
    };
    while let Ok((mut stream, _)) = listener.accept().await {
        let dir = dir.clone();
        let bundle = bundle.clone();
        tokio::spawn(async move {
            while let Ok(request) = receive::<_, Request>(&mut stream).await {
                if matches!(request, Request::Exec(_)) {
                    let started = ExecEvent::Output {
                        stream: OutputKind::Stdout,
                        data: STANDARD.encode("started\n"),
                    };
                    if send(&mut stream, &started).await.is_ok() && stream.read_u8().await.is_ok() {
                        let mut rest = [0u8; 64];
                        while matches!(stream.read(&mut rest).await, Ok(count) if count > 0) {}
                    }
                    return;
                }
                if matches!(request, Request::Connect { .. }) {
                    if send(&mut stream, &Response::Connected).await.is_ok()
                        && stream.read_u8().await.is_ok()
                    {
                        hold_open(stream).await;
                    }
                    return;
                }
                let response = match request {
                    Request::Hello => Response::Hello {
                        version: VERSION,
                        arch: std::env::consts::ARCH.into(),
                        desktop: false,
                        desktop_startup_timeout: false,
                        shell: false,
                        os: "linux".into(),
                        clock: false,
                        upload: false,
                    },
                    Request::Read { path, .. }
                        if path == "/etc/ssl/certs/ca-certificates.crt" && !bundle.exists() =>
                    {
                        Response::Ok
                    }
                    Request::Shutdown => {
                        end(&dir, 0);
                        Response::Ok
                    }
                    Request::Read { .. } => Response::Data(String::new()),
                    Request::Write { .. } => Response::Ok,
                    _ => Response::Error("not supported by the test guest".into()),
                };
                if send(&mut stream, &response).await.is_err() || stream.read_u8().await.is_err() {
                    return;
                }
            }
        });
    }
}

pub const DISK_FLOOR: u64 = 1 << 30;

pub fn bytes_under(directory: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                return 0;
            };
            if metadata.is_dir() {
                bytes_under(&path)
            } else if metadata.is_file() && metadata.nlink() == 1 {
                metadata.blocks() * 512
            } else {
                0
            }
        })
        .sum()
}

impl Daemon {
    pub fn new() -> Self {
        Self::with_worker(false, |_| "#!/bin/sh\nexec /bin/cat >/dev/null\n".into())
    }

    pub fn with_guest() -> Self {
        Self::with_worker(true, booting_worker)
    }

    pub fn with_failing_worker(stderr: &'static str, code: u8) -> Self {
        Self::with_worker(false, |_| {
            format!("#!/bin/sh\nread -r config\nprintf '%s\\n' '{stderr}' >&2\nexit {code}\n")
        })
    }

    pub fn with_worker_dying_at_once(stderr: &'static str, code: u8) -> Self {
        Self::with_worker(false, |_| {
            format!("#!/bin/sh\nexec 0<&-\nprintf '%s\\n' '{stderr}' >&2\nexit {code}\n")
        })
    }

    pub fn with_trusting_guest() -> Self {
        let daemon = Self::with_guest();
        std::fs::write(daemon.root.path().join("ca-bundle"), b"").unwrap();
        daemon
    }

    fn with_worker(guest: bool, script: impl Fn(&Path) -> String) -> Self {
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let worker = root.path().join("worker");
        std::fs::write(&worker, script(root.path())).unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.path().join("default.raw"), [b'k'; 512]).unwrap();
        Self {
            root,
            guest,
            exits: Mutex::new(None),
        }
    }

    fn boots(&self) -> Vec<PathBuf> {
        std::fs::read_to_string(self.root.path().join("boots"))
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .collect()
    }

    fn serve_guests(&self) {
        let boots = self.root.path().join("boots");
        let bundle = self.root.path().join("ca-bundle");
        tokio::spawn(async move {
            let mut served = 0;
            loop {
                let dirs: Vec<PathBuf> = std::fs::read_to_string(&boots)
                    .unwrap_or_default()
                    .lines()
                    .map(PathBuf::from)
                    .collect();
                for dir in dirs.into_iter().skip(served) {
                    served += 1;
                    tokio::spawn(serve_guest(dir, bundle.clone()));
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
    }

    pub async fn until_last_boot_ended(&self) -> u64 {
        let dir = self.last_boot();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while dir.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker never exited"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let ended = crate::service::now_ms();
        tokio::time::sleep(Duration::from_millis(50)).await;
        ended
    }

    pub fn ignore_exits(&self) {
        self.exits.lock().unwrap().take();
    }

    pub fn end_last_boot(&self, code: u8) {
        end(&self.last_boot(), code);
    }

    pub fn last_boot(&self) -> PathBuf {
        self.boots().pop().expect("a sandbox booted")
    }

    pub async fn runtime(&self) -> Runtime {
        self.runtime_booting_for(Duration::from_secs(60)).await
    }

    pub async fn runtime_booting_for(&self, boot_timeout: Duration) -> Runtime {
        self.runtime_with(boot_timeout, 2).await
    }

    pub async fn runtime_with(&self, boot_timeout: Duration, max_running: usize) -> Runtime {
        self.runtime_within(boot_timeout, max_running, None).await
    }

    pub async fn runtime_within(
        &self,
        boot_timeout: Duration,
        max_running: usize,
        memory_budget_mib: Option<u64>,
    ) -> Runtime {
        self.runtime_tuned(boot_timeout, |config| {
            config.max_running = max_running;
            config.memory_budget_mib = memory_budget_mib;
        })
        .await
    }

    pub async fn runtime_tuned(
        &self,
        boot_timeout: Duration,
        tune: impl FnOnce(&mut RuntimeConfig),
    ) -> Runtime {
        let worker = self.root.path().join("worker");
        let mut config =
            RuntimeConfig::new(&worker, &worker, &worker, self.root.path().join("runtime"));
        config.boot_timeout = boot_timeout;
        tune(&mut config);
        let (exit_tx, exits) = tokio::sync::mpsc::unbounded_channel();
        config.exit_sink = Some(ExitSink::new(move |id| {
            let _ = exit_tx.send(id);
        }));
        *self.exits.lock().unwrap() = Some(exits);
        if self.guest {
            self.serve_guests();
        }
        Runtime::open(config).await.unwrap()
    }

    pub async fn runtime_with_disk_budget(&self) -> (Runtime, Arc<AtomicU64>) {
        let budget = Arc::new(AtomicU64::new(u64::MAX >> 1));
        let disk = budget.clone();
        let runtime = self
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.min_free_disk_bytes = DISK_FLOOR;
                config.disk_probe = kumoba::DiskProbe::new(move |state| {
                    Ok(kumoba::DiskSpace {
                        free_bytes: disk
                            .load(Ordering::SeqCst)
                            .saturating_sub(bytes_under(&state.join("sandboxes"))),
                        total_bytes: u64::MAX >> 1,
                    })
                });
            })
            .await;
        (runtime, budget)
    }

    pub fn fill_disk(&self, budget: &AtomicU64) {
        let used = bytes_under(&self.state_dir().join("sandboxes"));
        budget.store(DISK_FLOOR + used - 1, Ordering::SeqCst);
    }

    pub fn image(&self) -> PathBuf {
        self.root.path().join("default.raw")
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.path().join("runtime")
    }

    pub fn meta_dir(&self) -> PathBuf {
        self.root.path().join("state").join("meta")
    }

    pub async fn service(&self, runtime: Runtime) -> Arc<Service> {
        self.open_service(
            runtime,
            crate::max_running::Source::Fixed,
            BTreeMap::new(),
            Drain::Off,
        )
        .await
    }

    pub async fn service_with_secrets(&self) -> (Arc<Service>, SecretStore) {
        let store = SecretStore::new();
        let runtime = self
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.secret_store = Some(store.clone());
            })
            .await;
        (self.service_sharing(runtime, store.clone()).await, store)
    }

    pub async fn service_sharing(&self, runtime: Runtime, store: SecretStore) -> Arc<Service> {
        self.open_service_with(
            runtime,
            store,
            crate::max_running::Source::Fixed,
            BTreeMap::new(),
            Drain::Off,
        )
        .await
    }

    pub async fn service_pruning_on_disk_pressure(
        &self,
        runtime: Runtime,
        older_than_ms: u64,
    ) -> Arc<Service> {
        self.open_service_configured(runtime, SecretStore::new(), |config| {
            config.prune_stopped_on_disk_pressure_ms = Some(older_than_ms);
        })
        .await
    }

    pub async fn service_limited_by(
        &self,
        runtime: Runtime,
        max_running_source: crate::max_running::Source,
    ) -> Arc<Service> {
        self.open_service(runtime, max_running_source, BTreeMap::new(), Drain::Off)
            .await
    }

    pub async fn service_with(
        &self,
        runtime: Runtime,
        labels: BTreeMap<String, String>,
        drain: Drain,
    ) -> Arc<Service> {
        self.open_service(runtime, crate::max_running::Source::Fixed, labels, drain)
            .await
    }

    async fn open_service(
        &self,
        runtime: Runtime,
        max_running_source: crate::max_running::Source,
        labels: BTreeMap<String, String>,
        drain: Drain,
    ) -> Arc<Service> {
        self.open_service_with(
            runtime,
            SecretStore::new(),
            max_running_source,
            labels,
            drain,
        )
        .await
    }

    async fn open_service_with(
        &self,
        runtime: Runtime,
        store: SecretStore,
        max_running_source: crate::max_running::Source,
        labels: BTreeMap<String, String>,
        drain: Drain,
    ) -> Arc<Service> {
        self.open_service_configured(runtime, store, |config| {
            config.max_running_source = max_running_source;
            config.labels = labels;
            config.drain = drain;
        })
        .await
    }

    async fn open_service_configured(
        &self,
        runtime: Runtime,
        store: SecretStore,
        tune: impl FnOnce(&mut ServiceConfig),
    ) -> Arc<Service> {
        let (_, access) = tokio::sync::mpsc::channel(1);
        let exits = self
            .exits
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1);
        let mut config = ServiceConfig {
            state_dir: self.root.path().join("state"),
            images: BTreeMap::from([("default".to_string(), self.image())]),
            view: self.root.path().join("kumoba-view"),
            max_running_source: crate::max_running::Source::Fixed,
            labels: BTreeMap::new(),
            drain: Drain::Off,
            warm_spare_bytes: 0,
            prune_stopped_on_disk_pressure_ms: None,
        };
        tune(&mut config);
        Service::open(
            runtime,
            store,
            config,
            access,
            exits,
            DroppedRecords::default(),
        )
        .await
        .unwrap()
    }
}
