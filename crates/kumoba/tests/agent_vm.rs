use kumoba::{
    Command, DiskMode, HttpConnectPolicy, Network, Runtime, RuntimeConfig, SandboxConfig,
    SecretStore, Termination,
};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

fn required(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("set {name}; see scripts/test-vm.sh"))
        .into()
}

fn shell(script: &str) -> Command {
    Command::new("/bin/sh")
        .args(["-c", script])
        .timeout(Duration::from_secs(20))
}

#[tokio::test]
#[ignore = "requires a host worker, libkrun and a test image; run scripts/test-vm.sh"]
async fn agent_operations_survive_timeouts_aborts_and_run_concurrently()
-> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let runtime = Runtime::open(RuntimeConfig::for_host(
        required("KUMOBA_TEST_WORKER"),
        state.path(),
    )?)
    .await?;
    let mut config = SandboxConfig::new(required("KUMOBA_TEST_IMAGE"));
    config.vcpus = 2;
    config.memory_mib = 512;
    let mut sandbox = runtime.create(config).await?;
    sandbox.start().await?;
    let agent = sandbox.agent()?;

    let slow = agent.clone();
    let fast = agent.clone();
    let started = std::time::Instant::now();
    let (slow_out, fast_out) = tokio::join!(
        async move {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let summary = slow
                .exec_streamed(shell("sleep 2; echo slow"), &mut out, &mut err)
                .await;
            (summary, out)
        },
        async move {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let summary = fast
                .exec_streamed(shell("echo fast"), &mut out, &mut err)
                .await;
            (summary, out, started.elapsed())
        }
    );
    assert_eq!(slow_out.0?.termination, Termination::Exited(0));
    assert_eq!(slow_out.1, b"slow\n");
    let (fast_summary, fast_bytes, fast_elapsed) = fast_out;
    assert_eq!(fast_summary?.termination, Termination::Exited(0));
    assert_eq!(fast_bytes, b"fast\n");
    assert!(
        fast_elapsed < Duration::from_secs(2),
        "fast exec waited for slow exec"
    );

    let mut out = Vec::new();
    let mut err = Vec::new();
    let timed = agent
        .exec_streamed(
            Command::new("/bin/sh")
                .args(["-c", "echo $$ > /tmp/timed.pid; sleep 30"])
                .timeout(Duration::from_secs(1)),
            &mut out,
            &mut err,
        )
        .await?;
    assert_eq!(timed.termination, Termination::TimedOut);

    let aborted = agent.clone();
    let task = tokio::spawn(async move {
        let mut out = Vec::new();
        let mut err = Vec::new();
        aborted
            .exec_streamed(
                shell("echo $$ > /tmp/aborted.pid; sleep 30"),
                &mut out,
                &mut err,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    task.abort();
    let _ = task.await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let alive = agent
        .exec_streamed(
            shell("for f in /tmp/timed.pid /tmp/aborted.pid; do kill -0 $(cat $f) 2>/dev/null && echo alive || echo gone; done"),
            &mut out,
            &mut err,
        )
        .await?;
    assert_eq!(alive.termination, Termination::Exited(0));
    assert_eq!(String::from_utf8(out)?, "gone\ngone\n");

    let started = std::time::Instant::now();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let detached = agent
        .exec_streamed(
            shell("sleep 30 & echo $! > /tmp/bg.pid; echo started"),
            &mut out,
            &mut err,
        )
        .await?;
    assert_eq!(detached.termination, Termination::Exited(0));
    assert_eq!(out, b"started\n");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "exec waited for background child"
    );
    let mut out = Vec::new();
    let mut err = Vec::new();
    agent
        .exec_streamed(
            shell("kill -0 $(cat /tmp/bg.pid) && echo alive"),
            &mut out,
            &mut err,
        )
        .await?;
    assert_eq!(out, b"alive\n");

    let payload: Vec<u8> = (0..3 * 1024 * 1024 + 17)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    agent
        .write_all("/home/kumoba/deep/dir/data.bin", &payload, Some("kumoba"))
        .await?;
    let back = agent
        .read_all(
            "/home/kumoba/deep/dir/data.bin",
            16 * 1024 * 1024,
            Some("kumoba"),
        )
        .await?;
    assert_eq!(back, payload);
    let entries = agent.list("/home/kumoba/deep", Some("kumoba")).await?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "dir");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let whoami = agent
        .exec_streamed(
            shell("id -un; echo $HOME; stat -c %U /home/kumoba/deep/dir/data.bin").user("kumoba"),
            &mut out,
            &mut err,
        )
        .await?;
    assert_eq!(whoami.termination, Termination::Exited(0));
    assert_eq!(String::from_utf8(out)?, "kumoba\n/home/kumoba\nkumoba\n");

    sandbox.delete().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a host worker, libkrun and a test image; run scripts/test-vm.sh"]
async fn a_killed_layer_sandbox_boots_again_with_its_synced_writes()
-> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mut runtime_config = RuntimeConfig::for_host(required("KUMOBA_TEST_WORKER"), state.path())?;
    runtime_config.disk_mode = Some(DiskMode::Layer);
    let runtime = Runtime::open(runtime_config).await?;
    assert_eq!(runtime.disk_mode(), DiskMode::Layer);
    let mut config = SandboxConfig::new(required("KUMOBA_TEST_IMAGE"));
    config.memory_mib = 512;
    let mut sandbox = runtime.create(config).await?;
    for round in 0..3 {
        sandbox.start().await?;
        let written = sandbox
            .exec(shell(&format!(
                "mkdir -p /workspace && echo kept-{round} > /workspace/kept-{round} && dd if=/dev/urandom of=/workspace/bulk-{round} bs=1M count=16 2>/dev/null && sync && sha256sum /workspace/bulk-{round} > /workspace/bulk-{round}.sum && sync && dd if=/dev/zero of=/workspace/unsynced bs=1M count=8 2>/dev/null"
            )))
            .await?;
        assert!(written.success(), "{written:?}");
        sandbox.force_stop().await?;
    }
    sandbox.start().await?;
    let check = sandbox
        .exec(shell(
            "cat /workspace/kept-0 /workspace/kept-1 /workspace/kept-2 && cd /workspace && sha256sum -c bulk-0.sum bulk-1.sum bulk-2.sum >/dev/null && echo sums-ok",
        ))
        .await?;
    assert!(check.success(), "{check:?}");
    assert_eq!(check.stdout, b"kept-0\nkept-1\nkept-2\nsums-ok\n");
    sandbox.stop().await?;
    let snapshot = sandbox.snapshot().await?;
    let mut restored = runtime.restore(&snapshot).await?;
    restored.start().await?;
    let copied = restored
        .exec(shell("cat /workspace/kept-2 && cd /workspace && sha256sum -c bulk-2.sum >/dev/null && echo sums-ok"))
        .await?;
    assert_eq!(copied.stdout, b"kept-2\nsums-ok\n");
    restored.delete().await?;
    sandbox.delete().await?;
    runtime.delete_snapshot(&snapshot).await?;
    Ok(())
}

fn proxy_connect(target: &str) -> Command {
    shell(&format!(
        "printf 'CONNECT {target} HTTP/1.1\\r\\n\\r\\n' | nc -w 3 127.0.0.1 3128 | head -c 12"
    ))
}

#[tokio::test]
#[ignore = "requires a host worker, libkrun and a test image; run scripts/test-vm.sh"]
async fn a_sandbox_started_blocked_opens_its_network_while_started()
-> Result<(), Box<dyn std::error::Error>> {
    let state = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mut runtime_config = RuntimeConfig::for_host(required("KUMOBA_TEST_WORKER"), state.path())?;
    runtime_config.secret_store = Some(SecretStore::new());
    let runtime = Runtime::open(runtime_config).await?;
    let mut config = SandboxConfig::new(required("KUMOBA_TEST_IMAGE"));
    config.memory_mib = 512;
    let mut sandbox = runtime.create(config).await?;
    sandbox.start().await?;

    for target in ["example.com:443", "169.254.169.254:80"] {
        let refused = sandbox.exec(proxy_connect(target)).await?;
        assert_eq!(refused.stdout, b"HTTP/1.1 403", "{target}: {refused:?}");
    }
    let direct = sandbox
        .exec(shell(
            "nc -w 3 93.184.216.34 443 </dev/null && echo reached || echo unreachable",
        ))
        .await?;
    assert_eq!(direct.stdout, b"unreachable\n", "{direct:?}");

    sandbox.set_network(Network::HttpConnect(HttpConnectPolicy::allowlist([
        "example.com",
    ])?))?;
    let allowed = sandbox.exec(proxy_connect("example.com:443")).await?;
    assert!(
        allowed.stdout.starts_with(b"HTTP/1.1 ") && allowed.stdout != b"HTTP/1.1 403",
        "{allowed:?}"
    );
    let unlisted = sandbox.exec(proxy_connect("example.org:443")).await?;
    assert_eq!(unlisted.stdout, b"HTTP/1.1 403", "{unlisted:?}");
    let trust = sandbox
        .exec(shell("test -s /tmp/kumoba-ca-bundle.pem && echo trusted"))
        .await?;
    assert_eq!(trust.stdout, b"trusted\n", "{trust:?}");

    sandbox.set_network(Network::Disabled)?;
    let blocked = sandbox.exec(proxy_connect("example.com:443")).await?;
    assert_eq!(blocked.stdout, b"HTTP/1.1 403", "{blocked:?}");
    sandbox.delete().await?;
    Ok(())
}
