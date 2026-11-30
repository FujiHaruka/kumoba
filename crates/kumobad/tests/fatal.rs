use std::process::Command;

fn fatal_line(args: &[&str], env: &[(&str, &str)]) -> (serde_json::Value, i32) {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kumobad"))
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("KUMOBA_HOME", home.path())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let mut lines = stderr.lines();
    let line = serde_json::from_str(lines.next().unwrap_or_default())
        .unwrap_or_else(|_| panic!("the first line is not JSON: {stderr:?}"));
    assert_eq!(lines.next(), None, "{stderr:?}");
    (line, output.status.code().unwrap())
}

#[test]
fn a_daemon_that_cannot_start_says_why_in_an_error_line() {
    let (line, code) = fatal_line(&[], &[]);
    assert_eq!(code, 1);
    assert_eq!(line["type"], "kumobad");
    assert_eq!(line["event"], "fatal");
    assert_eq!(line["level"], "error");
    assert!(line["error"].as_str().unwrap().contains("no images"));
}

#[test]
fn a_fleet_that_cannot_start_says_why_in_an_error_line() {
    for args in [&[][..], &["serve"][..]] {
        let mut fleet = vec!["fleet"];
        fleet.extend_from_slice(args);
        let (line, code) = fatal_line(&fleet, &[("KUMOBA_FLEET_POLL_MS", "1")]);
        assert_eq!(code, 1);
        assert_eq!(line["type"], "kumobad");
        assert_eq!(line["event"], "fatal");
        assert_eq!(line["level"], "error");
        assert!(
            line["error"]
                .as_str()
                .unwrap()
                .contains("KUMOBA_FLEET_POLL_MS")
        );
    }
}

#[test]
fn a_fleet_command_still_prints_its_failure_as_text() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kumobad"))
        .args(["fleet", "nonsense"])
        .env_clear()
        .env("HOME", home.path())
        .env("KUMOBA_HOME", home.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("kumobad fleet: unknown fleet command"),
        "{stderr}"
    );
}
