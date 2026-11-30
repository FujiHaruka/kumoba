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
        self.runtime_within(max_running, None).await
    }

    async fn runtime_within(&self, max_running: usize, budget_mib: Option<u64>) -> Runtime {
        let exe = std::env::current_exe().unwrap();
        let mut config = RuntimeConfig::new(&exe, &exe, &exe, self.state.path());
        config.max_running = max_running;
        config.memory_budget_mib = budget_mib;
        Runtime::open(config).await.unwrap()
    }

    fn sized(&self, memory_mib: u32) -> SandboxConfig {
        let mut config = self.config();
        config.memory_mib = memory_mib;
        config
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

#[tokio::test]
async fn waiters_get_freed_slots_in_the_order_they_asked() {
    let store = Store::new();
    let runtime = store.runtime(1).await;
    let held = runtime
        .reserve(&store.config(), Duration::ZERO)
        .await
        .unwrap();
    let first = {
        let runtime = runtime.clone();
        let config = store.config();
        tokio::spawn(async move { runtime.reserve(&config, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(held);
    assert!(matches!(
        runtime.reserve(&store.config(), Duration::ZERO).await,
        Err(Error::Capacity)
    ));
    let granted = tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(runtime.capacity().running, 1);
    drop(granted);
}

fn macos_image(root: &std::path::Path) -> SandboxConfig {
    let image = root.join("macos-image");
    std::fs::create_dir(&image).unwrap();
    std::fs::write(
        image.join("machine.json"),
        br#"{"cpus":2,"memory_mib":4096}"#,
    )
    .unwrap();
    SandboxConfig::new(image)
}

#[tokio::test]
async fn a_macos_waiter_holds_no_slot_of_one_kind_while_it_waits_for_the_other() {
    let store = Store::new();
    let runtime = store.runtime(4).await;
    let macos = macos_image(store.state.path());
    let linux: Vec<_> = hold(&runtime, &store.config(), 4).await;
    let waiter = {
        let runtime = runtime.clone();
        let macos = macos.clone();
        tokio::spawn(async move { runtime.reserve(&macos, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.capacity().macos_running, 0);
    drop(linux);
    let granted = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        (runtime.capacity().running, runtime.capacity().macos_running),
        (1, 1)
    );
    drop(granted);

    let first = runtime.reserve(&macos, Duration::ZERO).await.unwrap();
    let second = runtime.reserve(&macos, Duration::ZERO).await.unwrap();
    let waiter = {
        let runtime = runtime.clone();
        let macos = macos.clone();
        tokio::spawn(async move { runtime.reserve(&macos, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.capacity().running, 2);
    drop(first);
    let granted = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        (runtime.capacity().running, runtime.capacity().macos_running),
        (2, 2)
    );
    drop((second, granted));
    assert!(
        runtime
            .reserve(&macos, Duration::from_millis(50))
            .await
            .is_ok()
    );
}

async fn hold(runtime: &Runtime, config: &SandboxConfig, count: usize) -> Vec<kumoba::Reservation> {
    let mut held = Vec::new();
    for _ in 0..count {
        held.push(runtime.reserve(config, Duration::ZERO).await.unwrap());
    }
    held
}

const HOST_16_GIB_LESS_2_GIB_RESERVED: u64 = 16 * 1024 - 2 * 1024;

#[tokio::test]
async fn a_memory_budget_admits_sandboxes_by_their_size() {
    let store = Store::new();
    let runtime = store
        .runtime_within(8, Some(HOST_16_GIB_LESS_2_GIB_RESERVED))
        .await;
    let mut held = Vec::new();
    for mib in [4096, 4096, 6144] {
        held.push(
            runtime
                .reserve(&store.sized(mib), Duration::ZERO)
                .await
                .unwrap(),
        );
    }
    let capacity = runtime.capacity();
    assert_eq!(
        (
            capacity.running,
            capacity.memory_mib_in_use,
            capacity.memory_mib_budget
        ),
        (3, 14336, Some(14336))
    );
    let begun = Instant::now();
    assert!(matches!(
        runtime.reserve(&store.sized(4096), Duration::ZERO).await,
        Err(Error::Capacity)
    ));
    assert!(begun.elapsed() < Duration::from_secs(1));
    let mut sandbox = runtime.create(store.sized(4096)).await.unwrap();
    assert!(matches!(sandbox.start().await, Err(Error::Capacity)));
    drop(held);
    assert_eq!(runtime.capacity().memory_mib_in_use, 0);
    sandbox.delete().await.unwrap();
}

#[tokio::test]
async fn without_a_budget_memory_is_counted_but_never_refused() {
    let store = Store::new();
    let runtime = store.runtime(4).await;
    let held = hold(&runtime, &store.sized(16384), 4).await;
    let capacity = runtime.capacity();
    assert_eq!(
        (capacity.memory_mib_in_use, capacity.memory_mib_budget),
        (65536, None)
    );
    drop(held);
}

#[tokio::test]
async fn a_sandbox_larger_than_the_budget_is_refused_before_any_disk_is_copied() {
    let store = Store::new();
    let runtime = store.runtime_within(8, Some(8192)).await;
    let begun = Instant::now();
    assert!(matches!(
        runtime
            .reserve(&store.sized(8448), Duration::from_secs(10))
            .await,
        Err(Error::ExceedsHostMemory {
            memory_mib: 8448,
            budget_mib: 8192
        })
    ));
    assert!(begun.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        runtime.create(store.sized(8448)).await,
        Err(Error::ExceedsHostMemory { .. })
    ));
    assert!(runtime.list().await.unwrap().is_empty());
    assert_eq!(runtime.capacity().running, 0);
}

#[tokio::test]
async fn a_large_waiter_keeps_its_turn_ahead_of_small_requests() {
    let store = Store::new();
    let runtime = store.runtime_within(8, Some(8192)).await;
    let first = runtime
        .reserve(&store.sized(6144), Duration::ZERO)
        .await
        .unwrap();
    let large = {
        let runtime = runtime.clone();
        let config = store.sized(4096);
        tokio::spawn(async move { runtime.reserve(&config, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(
        runtime.reserve(&store.sized(1024), Duration::ZERO).await,
        Err(Error::Capacity)
    ));
    drop(first);
    let large = tokio::time::timeout(Duration::from_secs(5), large)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(runtime.capacity().memory_mib_in_use, 4096);
    drop(large);
}

#[tokio::test]
async fn a_macos_reservation_counts_the_memory_its_image_sets() {
    let store = Store::new();
    let runtime = store.runtime_within(4, Some(6144)).await;
    let mut macos = macos_image(store.state.path());
    macos.memory_mib = 512;
    let held = runtime.reserve(&macos, Duration::ZERO).await.unwrap();
    assert_eq!(
        (
            runtime.capacity().memory_mib_in_use,
            runtime.capacity().macos_running
        ),
        (4096, 1)
    );
    assert!(matches!(
        runtime.reserve(&macos, Duration::ZERO).await,
        Err(Error::Capacity)
    ));
    drop(held);
}

#[tokio::test]
async fn a_start_refuses_a_reservation_smaller_than_the_sandbox() {
    let store = Store::new();
    let runtime = store.runtime_within(4, Some(8192)).await;
    let mut sandbox = runtime.create(store.sized(2048)).await.unwrap();
    let small = runtime
        .reserve(&store.sized(1024), Duration::ZERO)
        .await
        .unwrap();
    assert!(matches!(
        sandbox.start_reserved(small).await,
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(runtime.capacity().memory_mib_in_use, 0);
    sandbox.delete().await.unwrap();
}

#[tokio::test]
async fn a_runtime_refuses_a_memory_budget_that_holds_no_sandbox() {
    let store = Store::new();
    let exe = std::env::current_exe().unwrap();
    let mut config = RuntimeConfig::new(&exe, &exe, &exe, store.state.path());
    config.memory_budget_mib = Some(255);
    assert!(matches!(
        Runtime::open(config.clone()).await,
        Err(Error::InvalidInput(_))
    ));
    config.memory_budget_mib = Some(256);
    assert!(Runtime::open(config).await.is_ok());
}

#[tokio::test]
async fn a_create_or_snapshot_short_of_disk_is_refused_before_any_copy() {
    let store = Store::new();
    let exe = std::env::current_exe().unwrap();
    let id = {
        let runtime = store.runtime(1).await;
        let free = runtime.disk_space().unwrap();
        assert!(free.total_bytes >= free.free_bytes && free.total_bytes > 0);
        runtime.create(store.config()).await.unwrap().id()
    };
    let mut config = RuntimeConfig::new(&exe, &exe, &exe, store.state.path());
    config.min_free_disk_bytes = u64::MAX >> 1;
    let runtime = Runtime::open(config).await.unwrap();
    let begun = Instant::now();
    assert!(matches!(
        runtime.create(store.config()).await,
        Err(Error::DiskFull { min_free_bytes, .. }) if min_free_bytes == u64::MAX >> 1
    ));
    assert!(begun.elapsed() < Duration::from_secs(1));
    assert_eq!(runtime.list().await.unwrap(), [id]);
    let sandboxes = std::fs::read_dir(store.state.path().join("sandboxes"))
        .unwrap()
        .count();
    assert_eq!(sandboxes, 1);
    let mut sandbox = runtime.get(id).await.unwrap();
    assert!(sandbox.disk_bytes().unwrap() > 0);
    assert!(matches!(
        sandbox.snapshot().await,
        Err(Error::DiskFull { .. })
    ));
    assert_eq!(
        std::fs::read_dir(store.state.path().join("snapshots"))
            .unwrap()
            .count(),
        0
    );
    sandbox.delete().await.unwrap();
}
