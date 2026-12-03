use std::{
    fmt,
    io::{Read, Seek, SeekFrom},
    os::unix::{fs::OpenOptionsExt, process::ExitStatusExt},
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
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let start = file.metadata()?.len().saturating_sub(TAIL_BYTES + 1);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES + 1).read_to_end(&mut bytes)?;
        if start == 0 && u64::try_from(bytes.len()).is_ok_and(|len| len <= TAIL_BYTES) {
            return Ok((bytes, false));
        }
        let cut = bytes.first() != Some(&b'\n');
        bytes.remove(0);
        Ok((bytes, cut))
    };
    read()
        .map(|(bytes, cut)| tail_lines(&bytes, cut))
        .unwrap_or_default()
}

fn tail_lines(bytes: &[u8], cut: bool) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut kept: Vec<String> = text
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            let line = printable(line);
            if cut && index == 0 && !line.is_empty() {
                format!("...{line}")
            } else {
                line
            }
        })
        .filter(|line| !line.is_empty())
        .collect();
    if cut && kept.len() > 1 && kept[0].starts_with("...") {
        kept.remove(0);
    }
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
        let tail = tail_lines(log.as_bytes(), false);
        assert_eq!(tail.len(), TAIL_LINES);
        assert_eq!(tail.first().unwrap(), "line 11");
        assert_eq!(tail.last().unwrap(), "line 30");
    }

    #[test]
    fn a_cut_first_line_is_dropped_only_when_another_line_remains() {
        assert_eq!(tail_lines(b"ial line\nnext\n", true), ["next"]);
        assert_eq!(tail_lines(b"first\nnext", false), ["first", "next"]);
        assert_eq!(tail_lines(b"only a fragment", true), ["...only a fragment"]);
        assert_eq!(tail_lines(b"long reason\n", true), ["...long reason"]);
    }

    #[test]
    fn a_long_final_line_keeps_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.log");
        std::fs::write(&path, format!("start\n{}the reason\n", "x".repeat(5000))).unwrap();
        let tail = read_tail(&path);
        assert_eq!(tail.len(), 1);
        assert!(tail[0].starts_with("...x"));
        assert!(tail[0].ends_with("the reason"));
    }

    #[test]
    fn a_line_that_starts_exactly_at_the_cut_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.log");
        let last = format!("{}\n", "y".repeat(4095));
        std::fs::write(&path, format!("before\n{last}")).unwrap();
        assert_eq!(read_tail(&path), [last.trim_end()]);
    }

    #[test]
    fn a_symlinked_log_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "not the worker's\n").unwrap();
        let path = dir.path().join("worker.log");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(read_tail(&path).is_empty());
    }

    #[test]
    fn the_tail_drops_escapes_and_control_characters() {
        let tail = tail_lines(
            b"\x1b[31mERROR\x1b[0m\tkrun failed\r\n\x07\x1b]x\n\xff ok\n",
            false,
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
