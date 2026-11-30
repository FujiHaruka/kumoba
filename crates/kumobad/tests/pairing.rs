use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

fn write(path: &Path, contents: &str, mode: u32) {
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn kumobad(root: &Path) -> Command {
    let worker = root.join("worker");
    let mut command = Command::new(env!("CARGO_BIN_EXE_kumobad"));
    command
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
        .env("KUMOBAD_LISTEN", "127.0.0.1:0")
        .env("KUMOBAD_PREVIEW_LISTEN", "127.0.0.1:0")
        .stdin(Stdio::null());
    command
}

fn post(socket: &Path, path: &str, body: &str) -> (u16, serde_json::Value) {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nhost: k\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let status = reply[9..12].parse().unwrap();
    let body = &reply[reply.find("\r\n\r\n").unwrap() + 4..];
    let body = body
        .find('{')
        .map(|start| &body[start..=body.rfind('}').unwrap()])
        .unwrap_or("null");
    (status, serde_json::from_str(body).unwrap())
}

fn parsed(line: &str) -> serde_json::Value {
    serde_json::from_str(line).unwrap_or_else(|_| panic!("a stderr line is not JSON: {line}"))
}

fn csr() -> String {
    let key = rcgen::KeyPair::generate().unwrap();
    rcgen::CertificateParams::new(Vec::<String>::new())
        .unwrap()
        .serialize_request(&key)
        .unwrap()
        .pem()
        .unwrap()
}

#[test]
fn host_init_prints_a_code_the_daemon_accepts_once() {
    let home = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let root = home.path();
    write(
        &root.join("worker"),
        "#!/bin/sh\nexec /bin/cat >/dev/null\n",
        0o755,
    );
    write(&root.join("default.raw"), "disk", 0o600);

    let bogus = kumobad(root).args(["host", "bogus"]).output().unwrap();
    assert_eq!(bogus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bogus.stderr).contains("usage: kumobad host"));
    assert!(!root.join("kumobad.sock").exists());

    let init = kumobad(root)
        .args(["host", "init", "--address", "localhost"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let code = String::from_utf8(init.stdout).unwrap();
    let json = URL_SAFE_NO_PAD
        .decode(code.trim().strip_prefix("kfp1.").unwrap())
        .unwrap();
    let code: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let token = code["pairingToken"].as_str().unwrap().to_string();

    let mut daemon = kumobad(root)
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
    let mut seen = Vec::new();
    let mut next_event = |event: &str| loop {
        let line = parsed(
            &lines
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("no {event} line")),
        );
        seen.push(line.clone());
        if line["event"] == event {
            break line;
        }
    };
    let ready = next_event("ready");
    assert_eq!(ready["level"], "info");
    assert_eq!(ready["pairing"], true);
    assert_eq!(ready["tls"], "mutual");

    let body = serde_json::json!({"pairingToken": token, "csr": csr()}).to_string();
    let socket = root.join("kumobad.sock");
    let (status, paired) = post(&socket, "/v1/pair", &body);
    assert_eq!(status, 200, "{paired}");
    assert_eq!(
        paired["token"].as_str().unwrap(),
        std::fs::read_to_string(root.join("token")).unwrap().trim()
    );
    assert_eq!(paired["name"], "kumobad-fleet");
    let logged = next_event("paired");
    assert_eq!(logged["level"], "info");
    assert_eq!(logged["name"], "kumobad-fleet");
    let (status, _) = post(&socket, "/v1/pair", &body);
    assert_eq!(status, 403);
    assert_eq!(next_event("pair_refused")["level"], "warn");

    assert_eq!(
        unsafe { libc::kill(libc::pid_t::try_from(daemon.id()).unwrap(), libc::SIGTERM) },
        0
    );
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
