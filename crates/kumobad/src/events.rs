use crate::hourly::{Cursor, Durability, HourlyLog};
use crate::model::NetworkMode;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

pub const RETENTION: Duration = Duration::from_secs(72 * 3600);
pub const MAX_PAGE: usize = 10_000;
pub const DEFAULT_PAGE: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Created,
    Started,
    Stopped,
    Deleted,
    Dropped,
    SecretsDropped,
    NetworkChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Api,
    AutoStop,
    GuestExit,
    Crash,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteReason {
    DiskPressure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reason {
    Stop(StopReason),
    Delete(DeleteReason),
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: EventKind,
    pub sandbox_id: String,
    pub labels: BTreeMap<String, String>,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_mode: Option<NetworkMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<NetworkMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<bool>,
}

impl Event {
    pub fn new(
        kind: EventKind,
        sandbox_id: &str,
        labels: BTreeMap<String, String>,
        at_ms: u64,
    ) -> Self {
        Self {
            kind,
            sandbox_id: sandbox_id.to_string(),
            labels,
            at_ms,
            reason: None,
            dropped: 0,
            secrets: Vec::new(),
            previous_mode: None,
            mode: None,
            revoked: None,
        }
    }

    pub fn stopped(
        sandbox_id: &str,
        labels: BTreeMap<String, String>,
        at_ms: u64,
        reason: StopReason,
    ) -> Self {
        Self {
            reason: Some(Reason::Stop(reason)),
            ..Self::new(EventKind::Stopped, sandbox_id, labels, at_ms)
        }
    }

    pub fn deleted(
        sandbox_id: &str,
        labels: BTreeMap<String, String>,
        at_ms: u64,
        reason: Option<DeleteReason>,
    ) -> Self {
        Self {
            reason: reason.map(Reason::Delete),
            ..Self::new(EventKind::Deleted, sandbox_id, labels, at_ms)
        }
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        match self.reason {
            Some(Reason::Stop(reason)) => Some(reason),
            _ => None,
        }
    }

    pub fn network_changed(
        sandbox_id: &str,
        labels: BTreeMap<String, String>,
        at_ms: u64,
        modes: (NetworkMode, NetworkMode),
        revoked: bool,
    ) -> Self {
        Self {
            previous_mode: Some(modes.0),
            mode: Some(modes.1),
            revoked: Some(revoked),
            ..Self::new(EventKind::NetworkChanged, sandbox_id, labels, at_ms)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCursor {
    pub log: String,
    pub position: Cursor,
}

impl EventCursor {
    pub fn parse(value: &str) -> Option<Self> {
        let (log, position) = value.split_once(':')?;
        (!log.is_empty() && log.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(())?;
        Some(Self {
            log: log.to_string(),
            position: Cursor::parse(position)?,
        })
    }
}

impl std::fmt::Display for EventCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.log, self.position)
    }
}

pub struct Page {
    pub events: Vec<Event>,
    pub truncated: bool,
    pub next_cursor: Option<EventCursor>,
    pub reset: bool,
    pub gap: bool,
}

pub struct EventLog {
    log: HourlyLog,
    dir: PathBuf,
    id: String,
    pruned: Mutex<Watermark>,
    dropped: Mutex<BTreeMap<String, Event>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunMark {
    #[serde(rename = "type")]
    kind: EventKind,
    sandbox_id: String,
    at_ms: u64,
}

const PRUNED: &str = "pruned-through";

struct Watermark {
    through: Option<Cursor>,
    stale: bool,
}

fn write_durably(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|error| error.error)?;
    std::fs::File::open(dir)?.sync_all()
}

fn pruned_through(dir: &Path) -> std::io::Result<Option<Cursor>> {
    match std::fs::read_to_string(dir.join(PRUNED)) {
        Ok(text) => Ok(Cursor::parse(text.trim())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn log_id(dir: &Path) -> std::io::Result<String> {
    let path = dir.join("log-id");
    match std::fs::read_to_string(&path) {
        Ok(id) if EventCursor::parse(&format!("{}:0:0", id.trim())).is_some() => {
            return Ok(id.trim().to_string());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut bytes = [0u8; 8];
    crate::preview::getrandom(&mut bytes)?;
    let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    write_durably(dir, "log-id", &id)?;
    Ok(id)
}

impl EventLog {
    pub fn open(dir: PathBuf) -> std::io::Result<Self> {
        let log = HourlyLog::open(dir.clone(), Durability::Synced)?;
        Ok(Self {
            log,
            id: log_id(&dir)?,
            pruned: Mutex::new(Watermark {
                through: pruned_through(&dir)?,
                stale: false,
            }),
            dir,
            dropped: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn last_runs(
        &self,
        sandboxes: &HashSet<String>,
    ) -> std::io::Result<HashMap<String, (EventKind, u64)>> {
        let mut runs = HashMap::new();
        self.log.visit::<RunMark>(
            None,
            |_| true,
            |_, mark| {
                if let Some(mark) = mark
                    && matches!(mark.kind, EventKind::Started | EventKind::Stopped)
                    && sandboxes.contains(&mark.sandbox_id)
                {
                    runs.insert(mark.sandbox_id, (mark.kind, mark.at_ms));
                }
                ControlFlow::Continue(())
            },
        )?;
        Ok(runs)
    }

    fn watermark(&self) -> std::sync::MutexGuard<'_, Watermark> {
        self.pruned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Event>> {
        self.dropped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn record(&self, event: Event, now_ms: u64) {
        self.flush_dropped(now_ms);
        if let Err(error) = self.log.append_in_order(now_ms, &event) {
            crate::service::log(
                "event_log_failed",
                &event.sandbox_id,
                Some(crate::service::ApiError::Io(error)),
            );
            let mut pending = self.pending();
            let marker = pending.entry(event.sandbox_id.clone()).or_insert_with(|| {
                Event::new(EventKind::Dropped, &event.sandbox_id, BTreeMap::new(), 0)
            });
            marker.labels = event.labels;
            marker.dropped += 1;
        }
    }

    pub fn flush_dropped(&self, now_ms: u64) {
        let mut pending = self.pending();
        while let Some((id, mut marker)) = pending.pop_first() {
            marker.at_ms = now_ms;
            if self.log.append_in_order(now_ms, &marker).is_err() {
                pending.insert(id, marker);
                return;
            }
        }
    }

    pub fn page(&self, cursor: Option<EventCursor>, limit: usize) -> std::io::Result<Page> {
        let reset = cursor.as_ref().is_some_and(|cursor| cursor.log != self.id);
        let position = cursor.filter(|_| !reset).map(|cursor| cursor.position);
        let watermark = self.watermark();
        let pruned = watermark.through;
        let before_oldest = |position: Cursor| -> std::io::Result<bool> {
            Ok(self
                .log
                .hours()?
                .first()
                .is_some_and(|oldest| position.hour < *oldest))
        };
        let gap = match position {
            None => false,
            Some(position) => {
                pruned.is_some_and(|pruned| position < pruned)
                    || ((pruned.is_none() || watermark.stale) && before_oldest(position)?)
            }
        };
        let scan =
            self.log
                .scan::<Event>(position, limit.clamp(1, MAX_PAGE), |_| true, |_| true)?;
        drop(watermark);
        let next = if gap {
            scan.last.max(pruned)
        } else {
            scan.last
        };
        Ok(Page {
            events: scan.items,
            truncated: scan.truncated,
            next_cursor: next.map(|position| EventCursor {
                log: self.id.clone(),
                position,
            }),
            reset,
            gap,
        })
    }

    pub fn prune(&self, now_ms: u64) -> std::io::Result<usize> {
        let mut last = None;
        for hour in self.log.expired(now_ms, RETENTION)?.into_iter().rev() {
            if let Some(position) = self.log.last_position(hour)? {
                last = Some(position);
                break;
            }
        }
        let mut pruned = self.watermark();
        if let Some(last) = last.filter(|last| Some(*last) > pruned.through) {
            match write_durably(&self.dir, PRUNED, &last.to_string()) {
                Ok(()) => {
                    pruned.through = Some(last);
                    pruned.stale = false;
                }
                Err(error) => {
                    pruned.stale = true;
                    crate::service::log(
                        "event_watermark_failed",
                        "",
                        Some(crate::service::ApiError::Io(error)),
                    );
                }
            }
        }
        self.log.prune(now_ms, RETENTION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hourly::HOUR_MS;

    fn kinds(page: &Page) -> Vec<(EventKind, &str)> {
        page.events
            .iter()
            .map(|event| (event.kind, event.sandbox_id.as_str()))
            .collect()
    }

    #[test]
    fn pages_resume_from_the_cursor_and_a_caught_up_reader_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        for (index, id) in ["a", "b", "c"].into_iter().enumerate() {
            log.record(
                Event::new(EventKind::Created, id, BTreeMap::new(), 1),
                HOUR_MS + index as u64,
            );
        }
        let first = log.page(None, 2).unwrap();
        assert_eq!(
            kinds(&first),
            [(EventKind::Created, "a"), (EventKind::Created, "b")]
        );
        assert!(first.truncated);
        let rest = log.page(first.next_cursor.clone(), 2).unwrap();
        assert_eq!(kinds(&rest), [(EventKind::Created, "c")]);
        assert!(!rest.truncated);
        let idle = log.page(rest.next_cursor.clone(), 2).unwrap();
        assert!(idle.events.is_empty());
        assert_eq!(idle.next_cursor, rest.next_cursor);
        log.record(
            Event::stopped("c", BTreeMap::new(), 7, StopReason::AutoStop),
            2 * HOUR_MS,
        );
        let reopened = EventLog::open(dir.path().join("events")).unwrap();
        let next = reopened.page(idle.next_cursor.clone(), 2).unwrap();
        assert_eq!(kinds(&next), [(EventKind::Stopped, "c")]);
        assert_eq!(next.events[0].stop_reason(), Some(StopReason::AutoStop));
        assert_eq!(log.page(None, 0).unwrap().events.len(), 1);
    }

    #[test]
    fn events_that_cannot_be_written_come_back_as_a_count_once_writing_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        let log = EventLog::open(path.clone()).unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, b"not a directory").unwrap();
        let labels = BTreeMap::from([("team".to_string(), "a".to_string())]);
        for kind in [EventKind::Created, EventKind::Started] {
            log.record(Event::new(kind, "sbx", labels.clone(), 5), HOUR_MS);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        log.record(
            Event::new(EventKind::Deleted, "sbx", labels.clone(), 9),
            HOUR_MS + 9,
        );
        let page = log.page(None, 10).unwrap();
        assert_eq!(
            kinds(&page),
            [(EventKind::Dropped, "sbx"), (EventKind::Deleted, "sbx")]
        );
        assert_eq!(page.events[0].dropped, 2);
        assert_eq!(page.events[0].labels, labels);
        assert!(
            !serde_json::to_string(&page.events[1])
                .unwrap()
                .contains("dropped")
        );
    }

    #[test]
    fn a_cursor_from_another_log_resets_and_a_pruned_hour_alone_is_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        let other = EventLog::open(dir.path().join("other")).unwrap();
        for (log, id) in [(&log, "here"), (&other, "there")] {
            log.record(
                Event::new(EventKind::Created, id, BTreeMap::new(), 1),
                HOUR_MS,
            );
        }
        let foreign = other.page(None, 10).unwrap().next_cursor.unwrap();
        let page = log.page(Some(foreign.clone()), 10).unwrap();
        assert!(page.reset && !page.gap);
        assert_eq!(kinds(&page), [(EventKind::Created, "here")]);
        let mine = page.next_cursor.unwrap();
        assert_ne!(mine.log, foreign.log);
        assert_eq!(EventCursor::parse(&mine.to_string()), Some(mine.clone()));
        assert_eq!(
            EventLog::open(dir.path().join("events")).unwrap().id,
            mine.log
        );

        log.record(
            Event::new(EventKind::Deleted, "here", BTreeMap::new(), 2),
            80 * HOUR_MS,
        );
        log.prune(80 * HOUR_MS).unwrap();
        let page = log.page(Some(mine.clone()), 10).unwrap();
        assert!(
            !page.gap && !page.reset,
            "nothing after the cursor was pruned"
        );
        assert_eq!(kinds(&page), [(EventKind::Deleted, "here")]);
        for junk in ["", "1:2", "zz:1:2", ":1:2", "ab:1"] {
            assert_eq!(EventCursor::parse(junk), None, "{junk}");
        }
    }

    fn created(log: &EventLog, id: &str, now_ms: u64) {
        log.record(
            Event::new(EventKind::Created, id, BTreeMap::new(), now_ms),
            now_ms,
        );
    }

    #[test]
    fn last_runs_keeps_only_the_last_run_mark_of_the_named_sandboxes() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        for (kind, id, at) in [
            (EventKind::Started, "kept", 1),
            (EventKind::Stopped, "kept", 2),
            (EventKind::Deleted, "kept", 3),
            (EventKind::Started, "gone", 4),
        ] {
            log.record(Event::new(kind, id, BTreeMap::new(), at), HOUR_MS + at);
        }
        let runs = log
            .last_runs(&HashSet::from(["kept".to_string(), "never".to_string()]))
            .unwrap();
        assert_eq!(
            runs,
            HashMap::from([("kept".to_string(), (EventKind::Stopped, 2))])
        );
    }

    #[test]
    fn an_idle_reader_whose_hour_was_pruned_sees_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        created(&log, "a", HOUR_MS);
        created(&log, "b", HOUR_MS + 1);
        let caught_up = log.page(None, 10).unwrap().next_cursor;
        log.prune(80 * HOUR_MS).unwrap();
        let reopened = EventLog::open(dir.path().join("events")).unwrap();
        for log in [&log, &reopened] {
            let page = log.page(caught_up.clone(), 10).unwrap();
            assert!(!page.gap && page.events.is_empty());
            assert_eq!(page.next_cursor, caught_up);
        }
    }

    #[test]
    fn a_gap_is_reported_once_for_events_pruned_after_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        created(&log, "read", HOUR_MS);
        let cursor = log.page(None, 10).unwrap().next_cursor;
        created(&log, "missed", HOUR_MS + 1);
        created(&log, "missed too", 2 * HOUR_MS);
        log.prune(80 * HOUR_MS).unwrap();
        let reopened = EventLog::open(dir.path().join("events")).unwrap();
        let page = reopened.page(cursor, 10).unwrap();
        assert!(page.gap && page.events.is_empty());
        let next = reopened.page(page.next_cursor.clone(), 10).unwrap();
        assert!(!next.gap, "the gap is reported again");
        assert_eq!(next.next_cursor, page.next_cursor);
        created(&reopened, "new", 80 * HOUR_MS);
        let fresh = reopened.page(next.next_cursor, 10).unwrap();
        assert_eq!(kinds(&fresh), [(EventKind::Created, "new")]);
        assert!(!fresh.gap);
    }

    #[test]
    fn a_log_pruned_before_it_kept_a_watermark_reports_the_gap_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        let log = EventLog::open(path.clone()).unwrap();
        created(&log, "read", HOUR_MS);
        let cursor = log.page(None, 10).unwrap().next_cursor;
        created(&log, "missed", HOUR_MS + 1);
        created(&log, "kept", 2 * HOUR_MS);
        std::fs::remove_file(path.join(format!("{HOUR_MS}.jsonl"))).unwrap();
        let upgraded = EventLog::open(path).unwrap();
        let page = upgraded.page(cursor, 10).unwrap();
        assert!(page.gap);
        assert_eq!(kinds(&page), [(EventKind::Created, "kept")]);
        let next = upgraded.page(page.next_cursor, 10).unwrap();
        assert!(!next.gap && next.events.is_empty());
    }

    #[test]
    fn a_watermark_that_cannot_be_saved_does_not_stop_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        let log = EventLog::open(path.clone()).unwrap();
        created(&log, "first", HOUR_MS);
        created(&log, "read", 2 * HOUR_MS);
        log.prune(74 * HOUR_MS).unwrap();
        let cursor = log.page(None, 10).unwrap().next_cursor;
        created(&log, "missed", 2 * HOUR_MS + 1);
        created(&log, "kept", 79 * HOUR_MS);
        std::fs::remove_file(path.join(PRUNED)).unwrap();
        std::fs::create_dir(path.join(PRUNED)).unwrap();
        std::fs::write(path.join(PRUNED).join("keep"), b"").unwrap();
        assert_eq!(log.prune(80 * HOUR_MS).unwrap(), 1);
        assert_eq!(log.log.hours().unwrap(), [79 * HOUR_MS]);
        let page = log.page(cursor, 10).unwrap();
        assert!(page.gap, "a missed event behind a stale watermark");
        assert_eq!(kinds(&page), [(EventKind::Created, "kept")]);
        assert!(!log.page(page.next_cursor, 10).unwrap().gap);
    }

    #[test]
    fn a_deleted_event_says_when_kumobad_deleted_it_to_free_disk() {
        let event = Event::deleted("sbx", BTreeMap::new(), 7, Some(DeleteReason::DiskPressure));
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "type": "deleted",
                "sandboxId": "sbx",
                "labels": {},
                "atMs": 7,
                "reason": "disk_pressure",
            })
        );
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), event);
        assert_eq!(event.stop_reason(), None);
        let plain = serde_json::to_value(Event::deleted("sbx", BTreeMap::new(), 7, None)).unwrap();
        assert!(plain.get("reason").is_none(), "{plain}");
        let stopped = Event::stopped("sbx", BTreeMap::new(), 7, StopReason::Crash);
        let read: Event = serde_json::from_value(serde_json::to_value(&stopped).unwrap()).unwrap();
        assert_eq!(read.stop_reason(), Some(StopReason::Crash));
    }

    #[test]
    fn the_wire_shape_names_the_type_and_reason_in_snake_case() {
        let event = Event::stopped(
            "sbx",
            BTreeMap::from([("k".to_string(), "v".to_string())]),
            42,
            StopReason::GuestExit,
        );
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({
                "type": "stopped",
                "sandboxId": "sbx",
                "labels": {"k": "v"},
                "atMs": 42,
                "reason": "guest_exit",
            })
        );
        let changed = Event::network_changed(
            "sbx",
            BTreeMap::new(),
            43,
            (NetworkMode::Open, NetworkMode::Blocked),
            false,
        );
        assert_eq!(
            serde_json::to_value(&changed).unwrap(),
            serde_json::json!({
                "type": "network_changed",
                "sandboxId": "sbx",
                "labels": {},
                "atMs": 43,
                "previousMode": "open",
                "mode": "blocked",
                "revoked": false,
            })
        );
    }

    #[test]
    fn a_line_of_a_type_this_version_does_not_know_is_skipped_and_read_past() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path().join("events")).unwrap();
        created(&log, "before", HOUR_MS);
        log.log
            .append_in_order(
                HOUR_MS + 1,
                &serde_json::json!({"type": "from_a_newer_kumobad", "sandboxId": "x", "labels": {}, "atMs": 2, "mode": "sideways"}),
            )
            .unwrap();
        log.record(
            Event::new(EventKind::Started, "after", BTreeMap::new(), 3),
            HOUR_MS + 2,
        );
        let first = log.page(None, 1).unwrap();
        assert_eq!(kinds(&first), [(EventKind::Created, "before")]);
        let rest = log.page(first.next_cursor, 10).unwrap();
        assert_eq!(kinds(&rest), [(EventKind::Started, "after")]);
        assert!(!rest.truncated && !rest.gap);
        let runs = log
            .last_runs(&HashSet::from(["x".to_string(), "after".to_string()]))
            .unwrap();
        assert_eq!(
            runs,
            HashMap::from([("after".to_string(), (EventKind::Started, 3))])
        );
    }
}
