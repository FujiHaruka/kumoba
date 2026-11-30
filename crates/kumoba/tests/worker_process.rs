use kumoba::{Runtime, RuntimeConfig, SandboxConfig};
use std::{os::unix::fs::PermissionsExt, time::Duration};

#[tokio::test]
async fn a_worker_runs_in_its_own_process_group() {
    let root = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let recorded = root.path().join("pgid");
    let worker = root.path().join("worker");
    std::fs::write(
        &worker,
        format!(
            "#!/bin/sh\n/bin/ps -o pgid= -p $$ > {}\nexec /bin/cat >/dev/null\n",
            recorded.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let image = root.path().join("default.raw");
    std::fs::write(&image, b"disk").unwrap();
    let mut config = RuntimeConfig::new(&worker, &worker, &worker, root.path().join("runtime"));
    config.boot_timeout = Duration::from_secs(30);
    let runtime = Runtime::open(config).await.unwrap();
    let mut sandbox = runtime.create(SandboxConfig::new(&image)).await.unwrap();
    let booting = tokio::spawn(async move {
        let _ = sandbox.start().await;
    });
    let mut pgid = String::new();
    for _ in 0..200 {
        pgid = std::fs::read_to_string(&recorded).unwrap_or_default();
        if !pgid.trim().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    booting.abort();
    let worker_group: i32 = pgid.trim().parse().unwrap();
    let own_group = unsafe { libc::getpgrp() };
    assert_ne!(worker_group, own_group);
}
