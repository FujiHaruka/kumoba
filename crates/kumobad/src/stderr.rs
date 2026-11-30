use std::{fmt::Display, io::Write};

use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
    Info,
}

pub fn event(level: Level, event: &str, fields: Value) {
    let line = structured(level, event, fields);
    #[cfg(test)]
    recorded::push(&line);
    write_line(&mut std::io::stderr().lock(), line);
}

fn structured(level: Level, event: &str, fields: Value) -> Value {
    debug_assert!(fields.is_object(), "log fields must be an object");
    let mut line = match fields {
        Value::Object(fields) => fields,
        _ => Map::new(),
    };
    let level = match (level, line.get("error")) {
        (Level::Info, Some(error)) if !error.is_null() => Level::Error,
        _ => level,
    };
    line.insert("type".into(), "kumobad".into());
    line.insert("level".into(), serde_json::json!(level));
    line.insert("event".into(), event.into());
    Value::Object(line)
}

fn write_line(out: &mut impl Write, line: impl Display) {
    let _ = writeln!(out, "{line}");
}

#[cfg(test)]
pub mod recorded {
    use serde_json::Value;
    use std::sync::Mutex;

    static LINES: Mutex<Vec<Value>> = Mutex::new(Vec::new());

    pub(super) fn push(line: &Value) {
        LINES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line.clone());
    }

    pub fn matching(predicate: impl Fn(&Value) -> bool) -> Vec<Value> {
        LINES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|line| predicate(line))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Level, structured, write_line};
    use serde_json::json;

    struct HungUp;

    impl std::io::Write for HungUp {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }
    }

    #[test]
    fn a_log_line_ends_with_a_newline_and_a_dead_stderr_is_ignored() {
        let mut written = Vec::new();
        write_line(&mut written, json!({"event": "ready"}));
        assert_eq!(written, b"{\"event\":\"ready\"}\n");
        write_line(&mut HungUp, "lost");
    }

    #[test]
    fn every_line_carries_its_type_level_and_event_over_any_field_of_the_same_name() {
        for (level, name) in [
            (Level::Error, "error"),
            (Level::Warn, "warn"),
            (Level::Info, "info"),
        ] {
            let line = structured(
                level,
                "ready",
                json!({"type": "other", "level": "debug", "event": "other", "socket": "/s"}),
            );
            assert_eq!(
                line,
                json!({"type": "kumobad", "level": name, "event": "ready", "socket": "/s"})
            );
        }
    }

    #[test]
    fn an_error_makes_a_routine_line_an_error_and_leaves_a_warning_a_warning() {
        for (level, name, failed_name) in [
            (Level::Error, "error", "error"),
            (Level::Warn, "warn", "warn"),
            (Level::Info, "info", "error"),
        ] {
            let failed = structured(level, "auto_stop", json!({"error": "broke"}));
            assert_eq!(failed["level"], failed_name);
            assert_eq!(failed["error"], "broke");
            let fine = structured(level, "auto_stop", json!({"error": null}));
            assert_eq!(fine["level"], name);
            assert_eq!(structured(level, "ready", json!({}))["level"], name);
        }
    }

    fn sources(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn no_source_builds_a_kumobad_line_without_a_level() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&src, &mut files);
        assert!(files.len() > 10);
        let offenders: Vec<_> = files
            .iter()
            .filter(|path| {
                let text: String = std::fs::read_to_string(path)
                    .unwrap()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                text.split("\"type\":\"kumobad\"")
                    .skip(1)
                    .any(|rest| !rest.starts_with(",\"level\":"))
            })
            .collect();
        assert!(offenders.is_empty(), "{offenders:?}");
    }

    fn function_of(lines: &[&str], index: usize) -> Option<String> {
        lines[..=index].iter().rev().find_map(|line| {
            let mut words = line.split_whitespace().skip_while(|word| {
                [
                    "pub",
                    "pub(crate)",
                    "pub(super)",
                    "async",
                    "const",
                    "unsafe",
                ]
                .contains(word)
            });
            (words.next() == Some("fn")).then(|| {
                words
                    .next()
                    .unwrap_or_default()
                    .split(['(', '<'])
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
        })
    }

    #[test]
    fn only_command_line_paths_write_to_stderr_outside_this_module() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&src, &mut files);
        let allowed = [
            ("main.rs", "main"),
            ("main.rs", "host_command"),
            ("main.rs", "print_pair_code"),
            ("fleet/mod.rs", "main"),
            ("fleet/mod.rs", "read_code"),
        ];
        let mut offenders = Vec::new();
        for path in &files {
            let relative = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .to_string();
            if relative == "stderr.rs" || relative.starts_with("bin/") {
                continue;
            }
            let text = std::fs::read_to_string(path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                if !["eprintln!", "eprint!", "stderr()", "io::stderr"]
                    .iter()
                    .any(|writer| line.contains(writer))
                {
                    continue;
                }
                let function = function_of(&lines, index).unwrap_or_default();
                if !allowed.contains(&(relative.as_str(), function.as_str())) {
                    offenders.push(format!("{relative}:{} in {function}", index + 1));
                }
            }
        }
        assert!(offenders.is_empty(), "{offenders:?}");
    }

    #[test]
    fn the_stderr_guard_names_the_function_a_line_is_in() {
        let lines = [
            "pub async fn serve(",
            "    let x = 1;",
            "    fn helper<T>(value: T) {",
            "        eprintln!(\"x\");",
        ];
        assert_eq!(function_of(&lines, 1).as_deref(), Some("serve"));
        assert_eq!(function_of(&lines, 3).as_deref(), Some("helper"));
        assert_eq!(function_of(&lines[1..2], 0), None);
    }
}
