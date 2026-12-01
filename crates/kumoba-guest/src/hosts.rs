pub(crate) fn with_sandbox(current: &str) -> Option<String> {
    let names = |name: &str| {
        current.lines().any(|line| {
            line.split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .skip(1)
                .any(|entry| entry == name)
        })
    };
    if names("sandbox") {
        return None;
    }
    let mut hosts = current.to_owned();
    if !hosts.is_empty() && !hosts.ends_with('\n') {
        hosts.push('\n');
    }
    hosts.push_str(if names("localhost") {
        "127.0.0.1 sandbox\n"
    } else {
        "127.0.0.1 localhost sandbox\n::1 localhost\n"
    });
    Some(hosts)
}

#[cfg(test)]
mod tests {
    use super::with_sandbox;

    #[test]
    fn empty_file_gets_localhost_and_sandbox() {
        assert_eq!(
            with_sandbox("").as_deref(),
            Some("127.0.0.1 localhost sandbox\n::1 localhost\n")
        );
    }

    #[test]
    fn localhost_only_file_gains_sandbox_and_keeps_its_lines() {
        let image = "127.0.0.1\tlocalhost localhost.localdomain\n::1\t\tlocalhost ip6-localhost";
        let hosts = with_sandbox(image).unwrap();
        assert!(hosts.starts_with(&format!("{image}\n")));
        assert!(hosts.ends_with("127.0.0.1 sandbox\n"));
        assert_eq!(with_sandbox(&hosts), None);
    }

    #[test]
    fn file_already_naming_sandbox_is_left_alone() {
        assert_eq!(
            with_sandbox("127.0.0.1 localhost sandbox\n::1 localhost\n"),
            None
        );
        assert_eq!(
            with_sandbox("10.0.0.5 db\n127.0.1.1   sandbox.local sandbox\n"),
            None
        );
    }

    #[test]
    fn other_hosts_are_kept_and_localhost_is_added_when_missing() {
        let image = "10.0.0.5 db\n# 127.0.0.1 localhost sandbox\n192.168.1.9 sandboxes\n";
        assert_eq!(
            with_sandbox(image).as_deref(),
            Some(
                "10.0.0.5 db\n# 127.0.0.1 localhost sandbox\n192.168.1.9 sandboxes\n127.0.0.1 localhost sandbox\n::1 localhost\n"
            )
        );
    }
}
