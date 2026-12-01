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
pub struct Tally {
    pub running: usize,
    pub stopped: usize,
    pub operations: usize,
    pub previews: usize,
}

fn boot_was_tried(error: &kumoba::Error) -> bool {
    !matches!(
        error,
        kumoba::Error::Capacity
            | kumoba::Error::Busy
            | kumoba::Error::InUse
            | kumoba::Error::Deleted
            | kumoba::Error::InvalidInput(_)
    )
}

pub struct Boot<'a> {
    metrics: &'a Metrics,
    begun: std::time::Instant,
    open: bool,
}

impl Boot<'_> {
    pub fn ended(mut self, result: &kumoba::Result<()>) {
        self.open = false;
        match result {
            Ok(()) => self.metrics.boot.observe(self.begun.elapsed()),
            Err(error) if boot_was_tried(error) => {
                self.metrics.boot_failures.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {}
        }
    }
}

impl Drop for Boot<'_> {
    fn drop(&mut self) {
        if self.open {
            self.metrics
                .boot_cancellations
                .fetch_add(1, Ordering::Relaxed);
        }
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
    boot_cancellations: AtomicU64,
    boot: Histogram,
    disk_copy: Histogram,
}

impl Metrics {
    pub fn record(&self, event: &Event) {
        let counter = match (event.kind, event.stop_reason()) {
            (EventKind::Created, _) => &self.created,
            (EventKind::Started, _) => &self.started,
            (EventKind::Deleted, _) => &self.deleted,
            (EventKind::Stopped, Some(reason)) => {
                &self.stopped[STOP_REASONS
                    .iter()
                    .position(|known| *known == reason)
                    .expect("every stop reason is listed")]
            }
            (EventKind::Stopped, None)
            | (EventKind::Dropped | EventKind::SecretsDropped | EventKind::NetworkChanged, _) => {
                return;
            }
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn refused(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    pub fn boot(&self) -> Boot<'_> {
        Boot {
            metrics: self,
            begun: std::time::Instant::now(),
            open: true,
        }
    }

    #[cfg(test)]
    fn booted(&self, took: Duration) {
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
            (
                "kumobad_boot_cancellations_total",
                "Boots abandoned because the request that began them ended first",
                &self.boot_cancellations,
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
    let tally = service.tally().await;
    let name = "kumobad_sandboxes";
    text.family(name, Kind::Gauge, "Sandboxes on this host, by state");
    text.sample(name, &[("state", "running")], tally.running);
    text.sample(name, &[("state", "stopped")], tally.stopped);
    text.gauge(
        "kumobad_active_operations",
        "Commands, shells, file transfers, previews and live views open in sandboxes",
        tally.operations,
    );
    text.gauge(
        "kumobad_open_previews",
        "Preview and live view connections open in sandboxes",
        tally.previews,
    );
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
    let state_dir = service.state_dir().to_path_buf();
    let disk = tokio::task::spawn_blocking(move || disk(&state_dir))
        .await
        .ok()
        .flatten();
    if let Some(disk) = disk {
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

struct Parsed {
    name: String,
    help: Option<String>,
    kind: Option<String>,
    samples: Vec<String>,
}

fn valid_name(name: &str, colons: bool) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(|first| {
        first.is_ascii_alphabetic() || first == '_' || (colons && first == ':')
    }) && characters.all(|character| {
        character.is_ascii_alphanumeric() || character == '_' || (colons && character == ':')
    })
}

type Labels = Vec<(String, String)>;

fn labels(text: &str) -> Result<(Labels, &str), String> {
    let mut rest = text;
    let mut found: Vec<(String, String)> = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix('}') {
            return Ok((found, after));
        }
        let (name, after) = rest.split_once("=\"").ok_or("a label has no value")?;
        if !valid_name(name, false) || found.iter().any(|(known, _)| known == name) {
            return Err(format!("bad or repeated label name {name:?}"));
        }
        let mut value = String::new();
        let mut characters = after.char_indices();
        let end = loop {
            match characters.next().ok_or("a label value is not closed")? {
                (index, '"') => break index,
                (_, '\\') => match characters.next().map(|(_, escaped)| escaped) {
                    Some('\\') => value.push('\\'),
                    Some('"') => value.push('"'),
                    Some('n') => value.push('\n'),
                    _ => return Err("a label value has a bad escape".into()),
                },
                (_, character) => value.push(character),
            }
        };
        found.push((name.to_string(), value));
        rest = &after[end + 1..];
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with('}') {
            return Err("labels are not separated by commas".into());
        }
    }
}

fn sample(line: &str, host: &str) -> Result<(String, String), String> {
    let split = line.find(['{', ' ']).ok_or("a sample has no value")?;
    let (name, rest) = line.split_at(split);
    if !valid_name(name, true) {
        return Err(format!("bad metric name {name:?}"));
    }
    let (mut found, rest) = match rest.strip_prefix('{') {
        Some(rest) => labels(rest)?,
        None => (Vec::new(), rest),
    };
    let rest = rest.strip_prefix(' ').ok_or("a sample has no value")?;
    let mut fields = rest.split(' ');
    let value = fields.next().unwrap_or_default();
    value
        .parse::<f64>()
        .map_err(|_| format!("bad sample value {value:?}"))?;
    match (fields.next(), fields.next()) {
        (None, _) => {}
        (Some(timestamp), None) if timestamp.parse::<i64>().is_ok() => {}
        _ => return Err("a sample has more than a value and a timestamp".into()),
    }
    for (label, _) in &mut found {
        if label == "host" {
            *label = "exported_host".into();
        }
    }
    if found
        .iter()
        .filter(|(label, _)| label == "exported_host")
        .count()
        > 1
    {
        return Err("a sample has host and exported_host".into());
    }
    let mut pairs = vec![("host", host)];
    pairs.extend(
        found
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    );
    Ok((
        name.to_string(),
        format!("{} {rest}", labelled(name, &pairs)),
    ))
}

fn parse(text: &str, host: &str) -> Result<Vec<Parsed>, String> {
    if !text.is_empty() && !text.ends_with('\n') {
        return Err("the body does not end with a newline".into());
    }
    let mut families: Vec<Parsed> = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let header = line
            .strip_prefix("# HELP ")
            .map(|rest| (true, rest))
            .or_else(|| line.strip_prefix("# TYPE ").map(|rest| (false, rest)));
        if let Some((help, rest)) = header {
            let (name, value) = rest.split_once(' ').unwrap_or((rest, ""));
            if !valid_name(name, true) || name.starts_with("kumobad_fleet_") {
                return Err(format!("bad family name {name:?}"));
            }
            if !help && !["counter", "gauge", "histogram", "summary", "untyped"].contains(&value) {
                return Err(format!("bad type {value:?}"));
            }
            let current = families.last().is_some_and(|family| family.name == name);
            if !current {
                if families.iter().any(|family| family.name == name) {
                    return Err(format!("{name} is split"));
                }
                families.push(Parsed {
                    name: name.to_string(),
                    help: None,
                    kind: None,
                    samples: Vec::new(),
                });
            }
            let family = families.last_mut().expect("a family was just found");
            let slot = if help {
                &mut family.help
            } else {
                &mut family.kind
            };
            if slot.is_some() || !family.samples.is_empty() {
                return Err(format!("{name} repeats its HELP or TYPE"));
            }
            *slot = Some(if help {
                line.to_string()
            } else {
                value.to_string()
            });
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let (name, rendered) = sample(line, host)?;
        let family = families
            .last_mut()
            .filter(|family| family.kind.is_some())
            .ok_or("a sample comes before any TYPE")?;
        let suffixed = ["_bucket", "_sum", "_count"]
            .iter()
            .any(|suffix| name.strip_suffix(suffix) == Some(family.name.as_str()));
        if name != family.name && !suffixed {
            return Err(format!("{name} is outside its family {}", family.name));
        }
        family.samples.push(rendered);
    }
    if families.iter().any(|family| family.kind.is_none()) {
        return Err("a family has no TYPE".into());
    }
    Ok(families)
}

#[derive(Default)]
pub struct Relayed {
    order: Vec<String>,
    families: BTreeMap<String, Parsed>,
}

impl Relayed {
    pub fn add(&mut self, text: &str, host_id: &str) -> Result<(), String> {
        for family in parse(text, host_id)? {
            match self.families.get_mut(&family.name) {
                Some(known) if known.kind == family.kind => known.samples.extend(family.samples),
                Some(_) => {}
                None => {
                    self.order.push(family.name.clone());
                    self.families.insert(family.name.clone(), family);
                }
            }
        }
        Ok(())
    }

    pub fn write(self, text: &mut Text) {
        let mut families = self.families;
        for name in self.order {
            let Some(family) = families.remove(&name) else {
                continue;
            };
            if family.samples.is_empty() {
                continue;
            }
            if let Some(help) = &family.help {
                let _ = writeln!(text.0, "{help}");
            }
            let kind = family.kind.as_deref().unwrap_or("untyped");
            let _ = writeln!(text.0, "# TYPE {name} {kind}");
            for line in &family.samples {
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
        relayed.add(one, "h1").unwrap();
        relayed.add(two, "h\"2").unwrap();
        let mut text = Text::default();
        relayed.write(&mut text);
        let text = text.into_string();
        check_format(&text);
        assert_eq!(
            text,
            "# HELP kumobad_running Running sandboxes\n# TYPE kumobad_running gauge\nkumobad_running{host=\"h1\"} 2\nkumobad_running{host=\"h\\\"2\"} 3\n# HELP kumobad_boot_seconds Boot\n# TYPE kumobad_boot_seconds histogram\nkumobad_boot_seconds_bucket{host=\"h1\",le=\"1\"} 1\nkumobad_boot_seconds_bucket{host=\"h1\",le=\"+Inf\"} 1\nkumobad_boot_seconds_sum{host=\"h1\"} 0.5\nkumobad_boot_seconds_count{host=\"h1\"} 1\n# HELP kumobad_new A metric only a newer host has\n# TYPE kumobad_new gauge\nkumobad_new{host=\"h\\\"2\"} 7\n"
        );
    }

    const GOOD: &str =
        "# HELP kumobad_running Running\n# TYPE kumobad_running gauge\nkumobad_running 1\n";

    fn relayed(bodies: &[(&str, &str)]) -> (String, Vec<bool>) {
        let mut relayed = Relayed::default();
        let accepted = bodies
            .iter()
            .map(|(host, body)| relayed.add(body, host).is_ok())
            .collect();
        let mut text = Text::default();
        relayed.write(&mut text);
        let text = text.into_string();
        check_format(&text);
        (text, accepted)
    }

    #[test]
    fn a_host_body_that_is_not_clean_exposition_is_dropped_whole() {
        for bad in [
            "<html><body>proxy error</body></html>\n",
            "# HELP kumobad_fleet_host_state x\n# TYPE kumobad_fleet_host_state gauge\nkumobad_fleet_host_state{state=\"active\"} 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running 1\nkumobad_runn",
            "# TYPE kumobad_running gauge\nkumobad_running{state=\"a} 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running{state=\"a\\q\"} 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running{1state=\"a\"} 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running{a=\"1\",a=\"2\"} 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running one\n",
            "# TYPE kumobad_running gauge\nkumobad_other 1\n",
            "kumobad_running 1\n",
            "# TYPE kumobad_running gauge\n# TYPE kumobad_running gauge\nkumobad_running 1\n",
            "# TYPE kumobad_running gauge\nkumobad_running 1\n# TYPE kumobad_x gauge\nkumobad_x 1\nkumobad_running 2\n",
            "# TYPE kumobad_running gauge\nkumobad_running 1",
            "# TYPE 9bad gauge\n",
            "# TYPE kumobad_running weird\nkumobad_running 1\n",
        ] {
            let (text, accepted) = relayed(&[("good", GOOD), ("bad", bad)]);
            assert_eq!(accepted, [true, false], "{bad:?}");
            assert!(!text.contains("host=\"bad\""), "{bad:?} leaked into {text}");
            assert!(
                text.contains("kumobad_running{host=\"good\"} 1\n"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_host_label_from_a_host_is_kept_as_exported_host() {
        let body = "# TYPE kumobad_running gauge\nkumobad_running{host=\"evil\",le=\"a\\\"b\"} 1 1700000000000\n";
        let (text, accepted) = relayed(&[("h1", body)]);
        assert_eq!(accepted, [true]);
        assert_eq!(
            text,
            "# TYPE kumobad_running gauge\nkumobad_running{host=\"h1\",exported_host=\"evil\",le=\"a\\\"b\"} 1 1700000000000\n"
        );
        let clash =
            "# TYPE kumobad_running gauge\nkumobad_running{host=\"a\",exported_host=\"b\"} 1\n";
        assert_eq!(relayed(&[("h1", clash)]).1, [false]);
    }

    #[test]
    fn a_family_whose_type_disagrees_with_an_earlier_host_is_left_out() {
        let counter = "# TYPE kumobad_running counter\nkumobad_running 5\n# TYPE kumobad_draining gauge\nkumobad_draining 0\n";
        let (text, accepted) = relayed(&[("h1", GOOD), ("h2", counter)]);
        assert_eq!(accepted, [true, true]);
        assert!(text.contains("kumobad_running{host=\"h1\"} 1\n"));
        assert!(!text.contains("kumobad_running{host=\"h2\"}"), "{text}");
        assert!(text.contains("kumobad_draining{host=\"h2\"} 0\n"), "{text}");
    }

    #[test]
    fn the_state_directory_reports_its_disk_and_a_missing_one_none() {
        let directory = tempfile::tempdir().unwrap();
        let disk = disk(directory.path()).unwrap();
        assert!(disk.total_bytes >= disk.free_bytes && disk.free_bytes > 0);
        assert!(super::disk(&directory.path().join("missing")).is_none());
    }
}
