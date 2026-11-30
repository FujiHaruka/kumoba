use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

const OLD: &str = "0123456789abcdef0123456789abcdef";
const NEW: &str = "fedcba9876543210fedcba9876543210";

fn write(path: &Path, contents: &str, mode: u32) {
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn parsed(line: &str) -> serde_json::Value {
    serde_json::from_str(line).unwrap_or_else(|_| panic!("a stderr line is not JSON: {line}"))
}

fn next_event(
    lines: &mpsc::Receiver<String>,
    seen: &mut Vec<serde_json::Value>,
    event: &str,
) -> serde_json::Value {
    loop {
        let line = parsed(
            &lines
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("no {event} line")),
        );
        seen.push(line.clone());
        if line["event"] == event {
            return line;
        }
    }
}

#[test]
fn a_hangup_reloads_the_tokens_and_leaves_kumobad_running() {
    let home = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let root = home.path();
    let worker = root.join("worker");
    write(&worker, "#!/bin/sh\nexec /bin/cat >/dev/null\n", 0o755);
    write(&root.join("default.raw"), "disk", 0o600);
    let (token, next) = (root.join("token"), root.join("next"));
    write(&token, OLD, 0o644);
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_kumobad"))
        .env_clear()
        .env("HOME", root)
        .env("KUMOBA_HOME", root)
        .env(
            "KUMOBAD_IMAGES",
            format!("default={}", root.join("default.raw").display()),
        )
        .env("KUMOBAD_WORKER", &worker)
        .env("KUMOBAD_LIBKRUN", &worker)
        .env("KUMOBAD_LIBKRUNFW", &worker)
        .env("KUMOBAD_SOCKET", root.join("kumobad.sock"))
        .env("KUMOBAD_TOKEN_FILE", &token)
        .env("KUMOBAD_TOKEN_FILE_NEXT", &next)
        .env("KUMOBAD_MAX_RUNNING", "auto")
        .env("KUMOBAD_RESERVED_MEMORY_MIB", u64::MAX.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = daemon.stderr.take().unwrap();
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = sender.send(line);
        }
    });
    let pid = libc::pid_t::try_from(daemon.id()).unwrap();
    let mut seen = Vec::new();
    let readable = next_event(&lines, &mut seen, "token_file_readable");
    assert_eq!(readable["mode"], "0644");
    assert_eq!(readable["level"], "warn");
    assert!(readable.get("token").is_none());
    assert_eq!(next_event(&lines, &mut seen, "ready")["level"], "info");
    let short = next_event(&lines, &mut seen, "max_running_short_of_memory");
    assert_eq!(short["level"], "warn");
    assert_eq!(short["maxRunning"], 1);

    write(&next, NEW, 0o600);
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    let reloaded = next_event(&lines, &mut seen, "token_reloaded");
    assert_eq!(reloaded["ok"], true);
    assert_eq!(reloaded["level"], "info");
    assert_eq!(reloaded["next"], true);
    assert!(!reloaded.to_string().contains(NEW));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        daemon.try_wait().unwrap().is_none(),
        "SIGHUP stopped kumobad"
    );

    write(&token, "short", 0o600);
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    let refused = next_event(&lines, &mut seen, "token_reloaded");
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["level"], "error");
    assert!(refused["error"].as_str().unwrap().contains("32 bytes"));

    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    assert!(daemon.wait().unwrap().success());
    seen.extend(lines.iter().map(|line| parsed(&line)));
    for line in &seen {
        assert_eq!(line["type"], "kumobad", "{line}");
        assert!(
            ["error", "warn", "info"].contains(&line["level"].as_str().unwrap_or("")),
            "{line}"
        );
    }
}
