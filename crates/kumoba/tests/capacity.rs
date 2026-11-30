use kumoba::{Error, Runtime, RuntimeConfig, SandboxConfig};
use std::{
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

struct Store {
    state: tempfile::TempDir,
    image: tempfile::NamedTempFile,
}

impl Store {
    fn new() -> Self {
        let state = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let image = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(image.path(), b"template").unwrap();
        Self { state, image }
    }

    async fn runtime(&self, max_running: usize) -> Runtime {
        let exe = std::env::current_exe().unwrap();
        let mut config = RuntimeConfig::new(&exe, &exe, &exe, self.state.path());
        config.max_running = max_running;
        Runtime::open(config).await.unwrap()
    }

    fn config(&self) -> SandboxConfig {
        SandboxConfig::new(self.image.path())
    }
}

#[tokio::test]
async fn a_reservation_holds_a_running_slot_until_it_is_dropped() {
    let store = Store::new();
    let runtime = store.runtime(2).await;
    assert_eq!(runtime.capacity().running, 0);
    assert_eq!(runtime.capacity().max_running, 2);
    let first = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    let second = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(runtime.capacity().running, 2);
    let begun = Instant::now();
    assert!(matches!(
        runtime.reserve(&store.config(), Duration::ZERO).await,
        Err(Error::Capacity)
    ));
    assert!(begun.elapsed() < Duration::from_secs(1));
    drop(first);
    assert_eq!(runtime.capacity().running, 1);
    let third = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(runtime.capacity().running, 2);
    drop((second, third));
    assert_eq!(runtime.capacity().running, 0);
    assert_eq!(runtime.capacity().macos_running, 0);
}

#[tokio::test]
async fn a_reservation_waits_for_a_slot_only_until_its_deadline() {
    let store = Store::new();
    let runtime = store.runtime(1).await;
    let held = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    let begun = Instant::now();
    assert!(matches!(
        runtime
            .reserve(&store.config(), Duration::from_millis(100))
            .await,
        Err(Error::Capacity)
    ));
    assert!(begun.elapsed() >= Duration::from_millis(100));
    let waiting = {
        let runtime = runtime.clone();
        let config = store.config();
        tokio::spawn(async move { runtime.reserve(&config, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished());
    drop(held);
    let granted = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(runtime.capacity().running, 1);
    drop(granted);
    assert_eq!(runtime.capacity().running, 0);
}

#[tokio::test]
async fn an_invalid_sandbox_is_refused_as_invalid_even_at_the_limit() {
    let store = Store::new();
    let runtime = store.runtime(1).await;
    let _held = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    let mut config = store.config();
    config.vcpus = 0;
    assert!(matches!(
        runtime.reserve(&config, Duration::ZERO).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn a_start_needs_a_free_slot_or_a_reservation_from_its_own_runtime() {
    let store = Store::new();
    let runtime = store.runtime(1).await;
    let mut sandbox = runtime.create(store.config()).await.unwrap();
    let held = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    assert!(matches!(sandbox.start().await, Err(Error::Capacity)));
    let other = Store::new();
    let foreign = other
        .runtime(1)
        .await
        .reserve(&other.config(), Duration::ZERO)
        .await
        .unwrap();
    assert!(matches!(
        sandbox.start_reserved(foreign).await,
        Err(Error::InvalidInput(_))
    ));
    drop(held);
    assert_eq!(runtime.capacity().running, 0);
    sandbox.delete().await.unwrap();
}
