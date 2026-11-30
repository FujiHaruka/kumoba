use std::{fmt::Display, io::Write};

pub fn line(line: impl Display) {
    write_line(&mut std::io::stderr().lock(), line);
}

fn write_line(out: &mut impl Write, line: impl Display) {
    let _ = writeln!(out, "{line}");
}

#[cfg(test)]
mod tests {
    use super::write_line;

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
        write_line(&mut written, serde_json::json!({"event": "ready"}));
        assert_eq!(written, b"{\"event\":\"ready\"}\n");
        write_line(&mut HungUp, "lost");
    }
}
