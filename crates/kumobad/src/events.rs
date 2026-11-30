use crate::hourly::{Cursor, Durability, HourlyLog};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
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
    pub reason: Option<StopReason>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped: u64,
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
        }
    }

    pub fn stopped(
        sandbox_id: &str,
        labels: BTreeMap<String, String>,
        at_ms: u64,
        reason: StopReason,
    ) -> Self {
        Self {
            reason: Some(reason),
            ..Self::new(EventKind::Stopped, sandbox_id, labels, at_ms)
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
    id: String,
    dropped: Mutex<BTreeMap<String, Event>>,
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
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, id.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(&path).map_err(|error| error.error)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(id)
}

impl EventLog {
    pub fn open(dir: PathBuf) -> std::io::Result<Self> {
        let log = HourlyLog::open(dir.clone(), Durability::Synced)?;
        Ok(Self {
            log,
            id: log_id(&dir)?,
            dropped: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn last_runs(&self) -> std::io::Result<HashMap<String, (EventKind, u64)>> {
        let scan = self.log.scan::<Event>(
            None,
            usize::MAX,
            |_| true,
            |event| matches!(event.kind, EventKind::Started | EventKind::Stopped),
        )?;
        Ok(scan
            .items
            .into_iter()
            .map(|event| (event.sandbox_id, (event.kind, event.at_ms)))
            .collect())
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
        let gap = match position {
            Some(position) => !self.log.hours()?.contains(&position.hour),
            None => false,
        };
        let scan =
            self.log
                .scan::<Event>(position, limit.clamp(1, MAX_PAGE), |_| true, |_| true)?;
        Ok(Page {
            events: scan.items,
            truncated: scan.truncated,
            next_cursor: scan.last.map(|position| EventCursor {
                log: self.id.clone(),
                position,
            }),
            reset,
            gap,
        })
    }

    pub fn prune(&self, now_ms: u64) -> std::io::Result<usize> {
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
        assert_eq!(next.events[0].reason, Some(StopReason::AutoStop));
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
    fn a_cursor_from_another_log_resets_and_one_past_retention_reports_a_gap() {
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
        assert!(page.gap && !page.reset);
        assert_eq!(kinds(&page), [(EventKind::Deleted, "here")]);
        let current = log.page(page.next_cursor.clone(), 10).unwrap();
        assert!(!current.gap && current.events.is_empty());
        for junk in ["", "1:2", "zz:1:2", ":1:2", "ab:1"] {
            assert_eq!(EventCursor::parse(junk), None, "{junk}");
        }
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
    }
}
