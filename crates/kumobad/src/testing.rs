use crate::service::{Drain, DroppedRecords, Service, ServiceConfig};
use kumoba::{Runtime, RuntimeConfig, SecretStore};
use std::{
    collections::BTreeMap, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration,
};

pub struct Daemon {
    root: tempfile::TempDir,
}

impl Daemon {
    pub fn new() -> Self {
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let worker = root.path().join("worker");
        std::fs::write(&worker, "#!/bin/sh\nexec /bin/cat >/dev/null\n").unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.path().join("default.raw"), b"disk").unwrap();
        Self { root }
    }

    pub async fn runtime(&self) -> Runtime {
        self.runtime_booting_for(Duration::from_secs(60)).await
    }

    pub async fn runtime_booting_for(&self, boot_timeout: Duration) -> Runtime {
        self.runtime_with(boot_timeout, 2).await
    }

    pub async fn runtime_with(&self, boot_timeout: Duration, max_running: usize) -> Runtime {
        let worker = self.root.path().join("worker");
        let mut config =
            RuntimeConfig::new(&worker, &worker, &worker, self.root.path().join("runtime"));
        config.boot_timeout = boot_timeout;
        config.max_running = max_running;
        Runtime::open(config).await.unwrap()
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
        let (_, access) = tokio::sync::mpsc::channel(1);
        Service::open(
            runtime,
            SecretStore::new(),
            ServiceConfig {
                state_dir: self.root.path().join("state"),
                images: BTreeMap::from([("default".to_string(), self.image())]),
                view: self.root.path().join("kumoba-view"),
                max_running_source,
                labels,
                drain,
            },
            access,
            DroppedRecords::default(),
        )
        .await
        .unwrap()
    }
}
