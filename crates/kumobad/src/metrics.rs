use crate::events::{Event, EventKind, StopReason};
use std::{
    collections::BTreeMap,
    fmt::{Display, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const BUCKETS: [f64; 14] = [
    0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0,
];

const STOP_REASONS: [StopReason; 5] = [
    StopReason::Api,
    StopReason::AutoStop,
    StopReason::GuestExit,
    StopReason::Crash,
    StopReason::Shutdown,
];

fn reason_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Api => "api",
        StopReason::AutoStop => "auto_stop",
        StopReason::GuestExit => "guest_exit",
        StopReason::Crash => "crash",
        StopReason::Shutdown => "shutdown",
    }
}

#[derive(Default)]
struct Histogram(Mutex<Observed>);

#[derive(Clone, Default)]
struct Observed {
    buckets: [u64; BUCKETS.len()],
    count: u64,
    sum: f64,
}

impl Histogram {
    fn observe(&self, took: Duration) {
        let seconds = took.as_secs_f64();
        let mut observed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (bound, bucket) in BUCKETS.iter().zip(observed.buckets.iter_mut()) {
            if seconds <= *bound {
                *bucket += 1;
            }
        }
        observed.count += 1;
        observed.sum += seconds;
    }

    fn snapshot(&self) -> Observed {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[derive(Default)]
pub struct Metrics {
    created: AtomicU64,
    started: AtomicU64,
    deleted: AtomicU64,
    stopped: [AtomicU64; STOP_REASONS.len()],
    refused: AtomicU64,
    boot_failures: AtomicU64,
    boot: Histogram,
    disk_copy: Histogram,
}

impl Metrics {
    pub fn record(&self, event: &Event) {
        let counter = match (event.kind, event.reason) {
            (EventKind::Created, _) => &self.created,
            (EventKind::Started, _) => &self.started,
            (EventKind::Deleted, _) => &self.deleted,
            (EventKind::Stopped, Some(reason)) => {
                &self.stopped[STOP_REASONS
                    .iter()
                    .position(|known| *known == reason)
                    .expect("every stop reason is listed")]
            }
            (EventKind::Stopped, None) | (EventKind::Dropped, _) => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn refused(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    pub fn boot_failed(&self) {
        self.boot_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub fn booted(&self, took: Duration) {
        self.boot.observe(took);
    }

    pub fn disk_copied(&self, took: Duration) {
        self.disk_copy.observe(took);
    }

    pub fn write_counters(&self, text: &mut Text) {
        let count = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        for (name, help, counter) in [
            (
                "kumobad_sandboxes_created_total",
                "Sandboxes created since kumobad started",
                &self.created,
            ),
            (
                "kumobad_sandboxes_started_total",
                "Sandbox starts that reached a running guest",
                &self.started,
            ),
            (
                "kumobad_sandboxes_deleted_total",
                "Sandboxes deleted",
                &self.deleted,
            ),
            (
                "kumobad_capacity_refusals_total",
                "Requests answered 429 capacity because every running slot was taken",
                &self.refused,
            ),
            (
                "kumobad_boot_failures_total",
                "Starts that failed while booting the guest",
                &self.boot_failures,
            ),
        ] {
            text.family(name, Kind::Counter, help);
            text.sample(name, &[], count(counter));
        }
        let name = "kumobad_sandboxes_stopped_total";
        text.family(name, Kind::Counter, "Sandbox stops, by reason");
        for (reason, counter) in STOP_REASONS.iter().zip(&self.stopped) {
            text.sample(name, &[("reason", reason_name(*reason))], count(counter));
        }
        text.histogram(
            "kumobad_boot_seconds",
            "Time from a start request to a running guest, for starts that succeeded",
            &self.boot.snapshot(),
        );
        text.histogram(
            "kumobad_disk_copy_seconds",
            "Time to prepare a new sandbox's disk from its image",
            &self.disk_copy.snapshot(),
        );
    }
}

pub fn response(text: Text) -> hyper::Response<crate::http::Body> {
    hyper::Response::builder()
        .status(200)
        .header("content-type", CONTENT_TYPE)
        .header("cache-control", "no-store")
        .body(crate::http::full(text.into_string()))
        .expect("static response headers")
}

pub async fn host(service: &crate::service::Service) -> Text {
    let mut text = Text::default();
    text.family(
        "kumobad_info",
        Kind::Gauge,
        "Always 1; the labels name this kumobad",
    );
    text.sample(
        "kumobad_info",
        &[
            ("version", env!("CARGO_PKG_VERSION")),
            ("host_id", service.host_id()),
        ],
        1,
    );
    let capacity = service.runtime.capacity();
    text.gauge("kumobad_running", "Running slots in use", capacity.running);
    text.gauge(
        "kumobad_max_running",
        "Running slots this host has",
        capacity.max_running,
    );
    if cfg!(target_os = "macos") {
        text.gauge(
            "kumobad_macos_running",
            "macOS running slots in use",
            capacity.macos_running,
        );
        text.gauge(
            "kumobad_macos_max_running",
            "macOS running slots this host has",
            capacity.macos_max_running,
        );
    }
    if let Ok((sandboxes, _)) = service.list(&[], None, usize::MAX).await {
        let count = |state: &str| {
            sandboxes
                .iter()
                .filter(|sandbox| sandbox.state == state)
                .count()
        };
        let name = "kumobad_sandboxes";
        text.family(name, Kind::Gauge, "Sandboxes on this host, by state");
        text.sample(name, &[("state", "running")], count("started"));
        text.sample(name, &[("state", "stopped")], count("stopped"));
        text.gauge(
            "kumobad_active_operations",
            "Commands, shells, file transfers, previews and live views open in sandboxes",
            sandboxes
                .iter()
                .map(|sandbox| sandbox.active_operations)
                .sum::<usize>(),
        );
        text.gauge(
            "kumobad_open_previews",
            "Preview and live view connections open in sandboxes",
            sandboxes
                .iter()
                .map(|sandbox| sandbox.open_previews)
                .sum::<usize>(),
        );
    }
    let drain = service.drain();
    text.gauge(
        "kumobad_draining",
        "1 while this host is draining and creates no sandboxes",
        u8::from(drain.is_on()),
    );
    text.gauge(
        "kumobad_drain_strict",
        "1 while the drain also refuses to start stopped sandboxes",
        u8::from(drain.is_strict()),
    );
    if let Some(disk) = disk(service.state_dir()) {
        text.gauge(
            "kumobad_disk_free_bytes",
            "Bytes free to kumobad in its state directory's filesystem",
            disk.free_bytes,
        );
        text.gauge(
            "kumobad_disk_total_bytes",
            "Size of the state directory's filesystem in bytes",
            disk.total_bytes,
        );
    }
    service.metrics.write_counters(&mut text);
    text
}

#[derive(Clone, Copy)]
pub enum Kind {
    Gauge,
    Counter,
    Histogram,
}

#[derive(Default)]
pub struct Text(String);

fn escape(value: &str, quotes: bool) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '"' if quotes => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped
}

fn labelled(name: &str, labels: &[(&str, &str)]) -> String {
    if labels.is_empty() {
        return name.to_string();
    }
    let pairs: Vec<String> = labels
        .iter()
        .map(|(key, value)| format!("{key}=\"{}\"", escape(value, true)))
        .collect();
    format!("{name}{{{}}}", pairs.join(","))
}

impl Text {
    pub fn family(&mut self, name: &str, kind: Kind, help: &str) {
        let kind = match kind {
            Kind::Gauge => "gauge",
            Kind::Counter => "counter",
            Kind::Histogram => "histogram",
        };
        let _ = writeln!(self.0, "# HELP {name} {}", escape(help, false));
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
    }

    pub fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: impl Display) {
        let _ = writeln!(self.0, "{} {value}", labelled(name, labels));
    }

    pub fn gauge(&mut self, name: &str, help: &str, value: impl Display) {
        self.family(name, Kind::Gauge, help);
        self.sample(name, &[], value);
    }

    fn histogram(&mut self, name: &str, help: &str, observed: &Observed) {
        self.family(name, Kind::Histogram, help);
        let bucket = format!("{name}_bucket");
        for (bound, count) in BUCKETS.iter().zip(observed.buckets) {
            self.sample(&bucket, &[("le", &bound.to_string())], count);
        }
        self.sample(&bucket, &[("le", "+Inf")], observed.count);
        self.sample(&format!("{name}_sum"), &[], observed.sum);
        self.sample(&format!("{name}_count"), &[], observed.count);
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

pub struct Disk {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

pub fn disk(path: &Path) -> Option<Disk> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stats) } != 0 {
        return None;
    }
    let unit = widen(stats.f_frsize);
    Some(Disk {
        free_bytes: widen(stats.f_bavail).saturating_mul(unit),
        total_bytes: widen(stats.f_blocks).saturating_mul(unit),
    })
}

fn widen(value: impl Into<u64>) -> u64 {
    value.into()
}

#[derive(Default)]
pub struct Relayed {
    order: Vec<String>,
    families: BTreeMap<String, (Vec<String>, Vec<String>)>,
}

impl Relayed {
    pub fn add(&mut self, text: &str, host_id: &str) {
        let host = format!("host=\"{}\"", escape(host_id, true));
        let mut current: Option<String> = None;
        for line in text.lines() {
            if let Some(rest) = line
                .strip_prefix("# HELP ")
                .or_else(|| line.strip_prefix("# TYPE "))
            {
                let Some(name) = rest.split(' ').next() else {
                    continue;
                };
                let (header, _) = self.family(name);
                if header.len() < 2 && !header.iter().any(|known| known == line) {
                    header.push(line.to_string());
                }
                current = Some(name.to_string());
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let split = line.find(['{', ' ']).unwrap_or(line.len());
            let (name, rest) = line.split_at(split);
            let relabelled = match rest.strip_prefix('{') {
                Some(labels) if labels.starts_with('}') => format!("{name}{{{host}{labels}"),
                Some(labels) => format!("{name}{{{host},{labels}"),
                None => format!("{name}{{{host}}}{rest}"),
            };
            let family = current.clone().unwrap_or_else(|| name.to_string());
            self.family(&family).1.push(relabelled);
        }
    }

    fn family(&mut self, name: &str) -> &mut (Vec<String>, Vec<String>) {
        if !self.families.contains_key(name) {
            self.order.push(name.to_string());
        }
        self.families.entry(name.to_string()).or_default()
    }

    pub fn write(self, text: &mut Text) {
        let mut families = self.families;
        for name in self.order {
            let Some((header, samples)) = families.remove(&name) else {
                continue;
            };
            if samples.is_empty() {
                continue;
            }
            for line in header.iter().chain(&samples) {
                let _ = writeln!(text.0, "{line}");
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::HashSet;

    pub fn check_format(text: &str) {
        let mut typed: HashSet<&str> = HashSet::new();
        let mut finished: HashSet<&str> = HashSet::new();
        let mut current: Option<&str> = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (name, kind) = rest.split_once(' ').expect("a TYPE names a kind");
                assert!(["gauge", "counter", "histogram"].contains(&kind), "{line}");
                assert!(typed.insert(name), "{name} is declared twice");
                if kind == "counter" {
                    assert!(name.ends_with("_total"), "{name}");
                }
                if let Some(previous) = current.replace(name) {
                    finished.insert(previous);
                }
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            let (series, value) = line.rsplit_once(' ').expect("a sample has a value");
            assert!(value.parse::<f64>().is_ok(), "{line}");
            let name = &series[..series.find('{').unwrap_or(series.len())];
            let family = current.expect("a sample follows its TYPE");
            assert!(
                name == family
                    || ["_bucket", "_sum", "_count"]
                        .iter()
                        .any(|suffix| name.strip_suffix(suffix) == Some(family)),
                "{name} is outside its family {family}"
            );
            assert!(!finished.contains(family), "{family} is split");
        }
    }

    fn samples(text: &str) -> Vec<(String, String)> {
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| {
                let (series, value) = line.rsplit_once(' ').unwrap();
                (series.to_string(), value.to_string())
            })
            .collect()
    }

    fn rendered(metrics: &Metrics) -> String {
        let mut text = Text::default();
        metrics.write_counters(&mut text);
        text.into_string()
    }

    #[test]
    fn each_event_counts_once_under_its_kind_and_reason() {
        let metrics = Metrics::default();
        let labels = BTreeMap::from([("team".to_string(), "a".to_string())]);
        for event in [
            Event::new(EventKind::Created, "s", labels.clone(), 1),
            Event::new(EventKind::Started, "s", labels.clone(), 2),
            Event::stopped("s", labels.clone(), 3, StopReason::Crash),
            Event::stopped("s", labels.clone(), 4, StopReason::AutoStop),
            Event::stopped("s", labels.clone(), 5, StopReason::AutoStop),
            Event::new(EventKind::Deleted, "s", labels.clone(), 6),
            Event::new(EventKind::Dropped, "s", labels, 7),
        ] {
            metrics.record(&event);
        }
        let text = rendered(&metrics);
        check_format(&text);
        let samples = samples(&text);
        for (series, value) in [
            ("kumobad_sandboxes_created_total", "1"),
            ("kumobad_sandboxes_started_total", "1"),
            ("kumobad_sandboxes_deleted_total", "1"),
            ("kumobad_sandboxes_stopped_total{reason=\"api\"}", "0"),
            ("kumobad_sandboxes_stopped_total{reason=\"auto_stop\"}", "2"),
            (
                "kumobad_sandboxes_stopped_total{reason=\"guest_exit\"}",
                "0",
            ),
            ("kumobad_sandboxes_stopped_total{reason=\"crash\"}", "1"),
            ("kumobad_sandboxes_stopped_total{reason=\"shutdown\"}", "0"),
        ] {
            assert!(
                samples.contains(&(series.to_string(), value.to_string())),
                "{series} {value} in {text}"
            );
        }
        assert!(!text.contains("team"));
    }

    #[test]
    fn histogram_buckets_are_cumulative_and_end_at_the_count() {
        let metrics = Metrics::default();
        for millis in [10, 700, 700, 130_000, 1_000_000] {
            metrics.booted(Duration::from_millis(millis));
        }
        let text = rendered(&metrics);
        check_format(&text);
        let buckets: Vec<(String, u64)> = samples(&text)
            .into_iter()
            .filter(|(series, _)| series.starts_with("kumobad_boot_seconds_bucket"))
            .map(|(series, value)| (series, value.parse().unwrap()))
            .collect();
        assert_eq!(buckets.len(), BUCKETS.len() + 1);
        assert!(buckets.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        let count = |le: &str| {
            buckets
                .iter()
                .find(|(series, _)| {
                    series == &format!("kumobad_boot_seconds_bucket{{le=\"{le}\"}}")
                })
                .unwrap()
                .1
        };
        assert_eq!(
            (
                count("0.05"),
                count("1"),
                count("120"),
                count("300"),
                count("600"),
                count("+Inf")
            ),
            (1, 3, 3, 4, 4, 5)
        );
        let samples = samples(&text);
        assert!(samples.contains(&("kumobad_boot_seconds_count".into(), "5".into())));
        let sum: f64 = samples
            .iter()
            .find(|(series, _)| series == "kumobad_boot_seconds_sum")
            .unwrap()
            .1
            .parse()
            .unwrap();
        assert!((sum - 1_131.41).abs() < 1e-6, "{sum}");
    }

    #[test]
    fn label_values_and_help_are_escaped() {
        let mut text = Text::default();
        text.family("kumobad_x", Kind::Gauge, "a \\ b\nc");
        text.sample("kumobad_x", &[("host", "a\"b\\c\nd")], 1);
        assert_eq!(
            text.into_string(),
            "# HELP kumobad_x a \\\\ b\\nc\n# TYPE kumobad_x gauge\nkumobad_x{host=\"a\\\"b\\\\c\\nd\"} 1\n"
        );
    }

    #[test]
    fn relayed_hosts_share_one_family_each_with_a_host_label() {
        let one = "# HELP kumobad_running Running sandboxes\n# TYPE kumobad_running gauge\nkumobad_running 2\n# HELP kumobad_boot_seconds Boot\n# TYPE kumobad_boot_seconds histogram\nkumobad_boot_seconds_bucket{le=\"1\"} 1\nkumobad_boot_seconds_bucket{le=\"+Inf\"} 1\nkumobad_boot_seconds_sum 0.5\nkumobad_boot_seconds_count 1\n";
        let two = "# HELP kumobad_running Running sandboxes\n# TYPE kumobad_running gauge\nkumobad_running 3\n# HELP kumobad_new A metric only a newer host has\n# TYPE kumobad_new gauge\nkumobad_new{} 7\n";
        let mut relayed = Relayed::default();
        relayed.add(one, "h1");
        relayed.add(two, "h\"2");
        let mut text = Text::default();
        relayed.write(&mut text);
        let text = text.into_string();
        check_format(&text);
        assert_eq!(
            text,
            "# HELP kumobad_running Running sandboxes\n# TYPE kumobad_running gauge\nkumobad_running{host=\"h1\"} 2\nkumobad_running{host=\"h\\\"2\"} 3\n# HELP kumobad_boot_seconds Boot\n# TYPE kumobad_boot_seconds histogram\nkumobad_boot_seconds_bucket{host=\"h1\",le=\"1\"} 1\nkumobad_boot_seconds_bucket{host=\"h1\",le=\"+Inf\"} 1\nkumobad_boot_seconds_sum{host=\"h1\"} 0.5\nkumobad_boot_seconds_count{host=\"h1\"} 1\n# HELP kumobad_new A metric only a newer host has\n# TYPE kumobad_new gauge\nkumobad_new{host=\"h\\\"2\"} 7\n"
        );
    }

    #[test]
    fn the_state_directory_reports_its_disk_and_a_missing_one_none() {
        let directory = tempfile::tempdir().unwrap();
        let disk = disk(directory.path()).unwrap();
        assert!(disk.total_bytes >= disk.free_bytes && disk.free_bytes > 0);
        assert!(super::disk(&directory.path().join("missing")).is_none());
    }
}
