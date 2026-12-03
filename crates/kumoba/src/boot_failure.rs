use std::{
    fmt,
    io::{Read, Seek, SeekFrom},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::ExitStatus,
};

const TAIL_LINES: usize = 20;
const TAIL_BYTES: u64 = 4096;

#[derive(Debug, Clone)]
pub struct BootFailure {
    reason: String,
    log_tail: Vec<String>,
    log: Option<PathBuf>,
}

impl BootFailure {
    pub(crate) fn worker_exited(status: &Result<ExitStatus, String>, log: PathBuf) -> Self {
        Self::with_log(describe_exit(status), log)
    }

    pub(crate) fn with_log(reason: impl Into<String>, log: PathBuf) -> Self {
        Self {
            reason: reason.into(),
            log_tail: read_tail(&log),
            log: Some(log),
        }
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn log_tail(&self) -> &[String] {
        &self.log_tail
    }

    pub fn log(&self) -> Option<&Path> {
        self.log.as_deref()
    }

    pub fn forget_removed_log(&mut self) {
        if self.log.as_deref().is_some_and(|log| !log.exists()) {
            self.log = None;
        }
    }
}

impl fmt::Display for BootFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)?;
        match (&self.log, self.log_tail.is_empty()) {
            (Some(log), true) => write!(f, "; inspect {}", log.display())?,
            (Some(log), false) => write!(f, "; the last lines of {}:", log.display())?,
            (None, false) => f.write_str("; the last lines of its log:")?,
            (None, true) => {}
        }
        for line in &self.log_tail {
            write!(f, "\n{line}")?;
        }
        Ok(())
    }
}

fn describe_exit(status: &Result<ExitStatus, String>) -> String {
    match status {
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("worker exited with exit code {code}"),
            (None, Some(signal)) => format!("worker was killed by signal {signal}"),
            (None, None) => "worker exited with an unknown status".into(),
        },
        Err(error) => format!("worker ended with an unknown status: {error}"),
    }
}

fn read_tail(path: &Path) -> Vec<String> {
    let read = || -> std::io::Result<(Vec<u8>, bool)> {
        let mut file = std::fs::File::open(path)?;
        let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
        Ok((bytes, start == 0))
    };
    read()
        .map(|(bytes, whole)| tail_lines(&bytes, whole))
        .unwrap_or_default()
}

fn tail_lines(bytes: &[u8], whole: bool) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if !whole && lines.len() > 1 {
        lines.remove(0);
    }
    let mut kept: Vec<String> = lines
        .into_iter()
        .map(printable)
        .filter(|line| !line.is_empty())
        .collect();
    let skip = kept.len().saturating_sub(TAIL_LINES);
    kept.drain(..skip);
    kept
}

fn printable(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            } else {
                chars.next();
            }
        } else if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(raw: i32) -> Result<ExitStatus, String> {
        Ok(ExitStatus::from_raw(raw))
    }

    #[test]
    fn exit_statuses_read_as_a_code_or_a_signal() {
        assert_eq!(
            describe_exit(&exit(125 << 8)),
            "worker exited with exit code 125"
        );
        assert_eq!(describe_exit(&exit(0)), "worker exited with exit code 0");
        assert_eq!(describe_exit(&exit(9)), "worker was killed by signal 9");
        assert_eq!(
            describe_exit(&Err("no child process".into())),
            "worker ended with an unknown status: no child process"
        );
    }

    #[test]
    fn the_tail_keeps_the_last_non_empty_lines() {
        let log: String = (1..=30).map(|n| format!("line {n}\n\n")).collect();
        let tail = tail_lines(log.as_bytes(), true);
        assert_eq!(tail.len(), TAIL_LINES);
        assert_eq!(tail.first().unwrap(), "line 11");
        assert_eq!(tail.last().unwrap(), "line 30");
    }

    #[test]
    fn a_partial_first_line_is_dropped_unless_the_whole_log_was_read() {
        assert_eq!(tail_lines(b"ial line\nnext\n", false), ["next"]);
        assert_eq!(tail_lines(b"first\nnext", true), ["first", "next"]);
        assert_eq!(tail_lines(b"only a fragment", false), ["only a fragment"]);
    }

    #[test]
    fn the_tail_drops_escapes_and_control_characters() {
        let tail = tail_lines(
            b"\x1b[31mERROR\x1b[0m\tkrun failed\r\n\x07\x1b]x\n\xff ok\n",
            true,
        );
        assert_eq!(tail, ["ERROR krun failed", "x", "\u{fffd} ok"]);
    }

    #[test]
    fn a_long_log_is_read_only_from_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.log");
        let mut log = "x".repeat(1 << 20);
        log.push_str("\nthe reason\n");
        std::fs::write(&path, log).unwrap();
        assert_eq!(read_tail(&path), ["the reason"]);
        let quoted: usize = read_tail(&path).iter().map(String::len).sum();
        assert!(u64::try_from(quoted).unwrap() <= TAIL_BYTES);
    }

    #[test]
    fn a_missing_log_gives_an_empty_tail() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_tail(&dir.path().join("worker.log")).is_empty());
    }

    #[test]
    fn the_message_names_the_log_only_while_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.log");
        std::fs::write(&path, "kumoba-worker: start failed\n").unwrap();
        let mut failure = BootFailure::worker_exited(&exit(125 << 8), path.clone());
        failure.forget_removed_log();
        assert_eq!(
            failure.to_string(),
            format!(
                "worker exited with exit code 125; the last lines of {}:\nkumoba-worker: start failed",
                path.display()
            )
        );
        std::fs::remove_file(&path).unwrap();
        failure.forget_removed_log();
        assert_eq!(failure.log(), None);
        assert_eq!(
            failure.to_string(),
            "worker exited with exit code 125; the last lines of its log:\nkumoba-worker: start failed"
        );
    }

    #[test]
    fn an_empty_log_is_pointed_at_but_not_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.log");
        std::fs::write(&path, "\n\n").unwrap();
        let mut failure = BootFailure::with_log("agent readiness deadline exceeded", path.clone());
        assert_eq!(
            failure.to_string(),
            format!(
                "agent readiness deadline exceeded; inspect {}",
                path.display()
            )
        );
        std::fs::remove_file(&path).unwrap();
        failure.forget_removed_log();
        assert_eq!(failure.to_string(), "agent readiness deadline exceeded");
    }
}
