use crate::hourly::{Cursor, Durability, HourlyLog};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex, time::Duration};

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

pub struct Page {
    pub events: Vec<Event>,
    pub truncated: bool,
    pub next_cursor: Option<Cursor>,
}

pub struct EventLog {
    log: HourlyLog,
    dropped: Mutex<BTreeMap<String, Event>>,
}

impl EventLog {
    pub fn open(dir: PathBuf) -> std::io::Result<Self> {
        Ok(Self {
            log: HourlyLog::open(dir, Durability::Synced)?,
            dropped: Mutex::new(BTreeMap::new()),
        })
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

    pub fn page(&self, cursor: Option<Cursor>, limit: usize) -> std::io::Result<Page> {
        let scan = self
            .log
            .scan::<Event>(cursor, limit.clamp(1, MAX_PAGE), |_| true, |_| true)?;
        Ok(Page {
            events: scan.items,
            truncated: scan.truncated,
            next_cursor: scan.last,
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
        let rest = log.page(first.next_cursor, 2).unwrap();
        assert_eq!(kinds(&rest), [(EventKind::Created, "c")]);
        assert!(!rest.truncated);
        let idle = log.page(rest.next_cursor, 2).unwrap();
        assert!(idle.events.is_empty());
        assert_eq!(idle.next_cursor, rest.next_cursor);
        log.record(
            Event::stopped("c", BTreeMap::new(), 7, StopReason::AutoStop),
            2 * HOUR_MS,
        );
        let reopened = EventLog::open(dir.path().join("events")).unwrap();
        let next = reopened.page(idle.next_cursor, 2).unwrap();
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
