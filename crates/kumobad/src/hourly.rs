use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    ops::ControlFlow,
    os::unix::fs::FileExt,
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};

pub const HOUR_MS: u64 = 3_600_000;

pub fn hour_of(ms: u64) -> u64 {
    ms / HOUR_MS * HOUR_MS
}

pub fn cutoff(now_ms: u64, retention: Duration) -> u64 {
    now_ms.saturating_sub(u64::try_from(retention.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    pub hour: u64,
    pub line: u64,
}

impl Cursor {
    pub fn parse(value: &str) -> Option<Self> {
        let (hour, line) = value.split_once(':')?;
        Some(Self {
            hour: hour.parse().ok()?,
            line: line.parse().ok()?,
        })
    }
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.hour, self.line)
    }
}

pub struct Scan<T> {
    pub items: Vec<T>,
    pub truncated: bool,
    pub last: Option<Cursor>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    Buffered,
    Synced,
}

struct Writer {
    open: Option<(u64, File)>,
    newest: u64,
}

pub struct HourlyLog {
    dir: PathBuf,
    durability: Durability,
    writer: Mutex<Writer>,
}

fn terminate(file: &File) -> std::io::Result<()> {
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(());
    }
    let mut last = [0u8; 1];
    file.read_exact_at(&mut last, length - 1)?;
    if last[0] != b'\n' {
        (&*file).write_all(b"\n")?;
    }
    Ok(())
}

impl HourlyLog {
    pub fn open(dir: PathBuf, durability: Durability) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let log = Self {
            dir,
            durability,
            writer: Mutex::new(Writer {
                open: None,
                newest: 0,
            }),
        };
        let newest = log.hours()?.last().copied().unwrap_or(0);
        log.lock().newest = newest;
        Ok(log)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Writer> {
        self.writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn file_for(&self, hour: u64) -> PathBuf {
        self.dir.join(format!("{hour}.jsonl"))
    }

    pub fn append<T: Serialize>(&self, hour: u64, value: &T) -> std::io::Result<()> {
        self.write(|_| hour, value)
    }

    pub fn append_in_order<T: Serialize>(&self, now_ms: u64, value: &T) -> std::io::Result<()> {
        self.write(|newest| hour_of(now_ms).max(newest), value)
    }

    fn write<T: Serialize>(&self, hour: impl FnOnce(u64) -> u64, value: &T) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
        line.push(b'\n');
        let mut writer = self.lock();
        let hour = hour(writer.newest);
        if writer.open.as_ref().is_none_or(|(open, _)| *open != hour) {
            writer.open = None;
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(self.file_for(hour))?;
            terminate(&file)?;
            if self.durability == Durability::Synced {
                File::open(&self.dir)?.sync_all()?;
            }
            writer.open = Some((hour, file));
        }
        writer.newest = writer.newest.max(hour);
        let (_, file) = writer.open.as_mut().expect("opened above");
        let written = file.write_all(&line).and_then(|()| match self.durability {
            Durability::Synced => file.sync_data(),
            Durability::Buffered => Ok(()),
        });
        if written.is_err() {
            writer.open = None;
        }
        written
    }

    pub fn hours(&self) -> std::io::Result<Vec<u64>> {
        let mut hours = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let name = entry?.file_name();
            if let Some(hour) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".jsonl"))
                .and_then(|stem| stem.parse().ok())
            {
                hours.push(hour);
            }
        }
        hours.sort_unstable();
        Ok(hours)
    }

    pub fn visit<T: DeserializeOwned>(
        &self,
        cursor: Option<Cursor>,
        wanted_hour: impl Fn(u64) -> bool,
        mut visit: impl FnMut(Cursor, Option<T>) -> ControlFlow<()>,
    ) -> std::io::Result<()> {
        for hour in self.hours()? {
            if !wanted_hour(hour) || cursor.is_some_and(|cursor| hour < cursor.hour) {
                continue;
            }
            let file = match File::open(self.file_for(hour)) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            for index in 0.. {
                line.clear();
                if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                    break;
                }
                if cursor.is_some_and(|cursor| hour == cursor.hour && index <= cursor.line) {
                    continue;
                }
                let item = serde_json::from_slice::<T>(&line).ok();
                if visit(Cursor { hour, line: index }, item).is_break() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    pub fn scan<T: DeserializeOwned>(
        &self,
        cursor: Option<Cursor>,
        limit: usize,
        wanted_hour: impl Fn(u64) -> bool,
        keep: impl Fn(&T) -> bool,
    ) -> std::io::Result<Scan<T>> {
        let mut items = Vec::new();
        let mut last = cursor;
        let mut truncated = false;
        self.visit::<T>(cursor, wanted_hour, |position, item| {
            if let Some(item) = item.filter(|item| keep(item)) {
                if items.len() >= limit {
                    truncated = true;
                    return ControlFlow::Break(());
                }
                items.push(item);
            }
            last = Some(position);
            ControlFlow::Continue(())
        })?;
        Ok(Scan {
            items,
            truncated,
            last,
        })
    }

    pub fn last_position(&self, hour: u64) -> std::io::Result<Option<Cursor>> {
        let mut last = None;
        self.visit::<serde::de::IgnoredAny>(
            None,
            |candidate| candidate == hour,
            |position, _| {
                last = Some(position);
                ControlFlow::Continue(())
            },
        )?;
        Ok(last)
    }

    pub fn expired(&self, now_ms: u64, retention: Duration) -> std::io::Result<Vec<u64>> {
        let cutoff = cutoff(now_ms, retention);
        Ok(self
            .hours()?
            .into_iter()
            .filter(|hour| hour + HOUR_MS <= cutoff)
            .collect())
    }

    pub fn prune(&self, now_ms: u64, retention: Duration) -> std::io::Result<usize> {
        let cutoff = cutoff(now_ms, retention);
        let mut removed = 0;
        for hour in self.expired(now_ms, retention)? {
            std::fs::remove_file(self.file_for(hour))?;
            removed += 1;
        }
        let mut writer = self.lock();
        if writer
            .open
            .as_ref()
            .is_some_and(|(hour, _)| hour + HOUR_MS <= cutoff)
        {
            writer.open = None;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(log: &HourlyLog, cursor: Option<Cursor>) -> (Vec<u64>, Option<Cursor>) {
        let scan = log.scan::<u64>(cursor, 100, |_| true, |_| true).unwrap();
        (scan.items, scan.last)
    }

    #[test]
    fn a_torn_last_line_is_not_read_and_is_sealed_before_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let log = HourlyLog::open(path.clone(), Durability::Synced).unwrap();
        log.append(HOUR_MS, &1u64).unwrap();
        let file = path.join(format!("{HOUR_MS}.jsonl"));
        let mut torn = OpenOptions::new().append(true).open(&file).unwrap();
        torn.write_all(b"[2,").unwrap();
        let (items, last) = lines(&log, None);
        assert_eq!(items, [1]);
        assert_eq!(
            last,
            Some(Cursor {
                hour: HOUR_MS,
                line: 0
            })
        );

        let reopened = HourlyLog::open(path, Durability::Synced).unwrap();
        reopened.append(HOUR_MS, &3u64).unwrap();
        let (items, last) = lines(&reopened, last);
        assert_eq!(items, [3]);
        assert_eq!(
            last,
            Some(Cursor {
                hour: HOUR_MS,
                line: 2
            })
        );
        assert_eq!(std::fs::read_to_string(file).unwrap(), "1\n[2,\n3\n");
    }

    #[test]
    fn appends_in_order_never_go_back_to_an_older_hour() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let log = HourlyLog::open(path.clone(), Durability::Buffered).unwrap();
        log.append_in_order(5 * HOUR_MS + 1, &1u64).unwrap();
        log.append_in_order(4 * HOUR_MS, &2u64).unwrap();
        assert_eq!(log.hours().unwrap(), [5 * HOUR_MS]);
        let reopened = HourlyLog::open(path, Durability::Buffered).unwrap();
        reopened.append_in_order(3 * HOUR_MS, &3u64).unwrap();
        reopened.append_in_order(6 * HOUR_MS, &4u64).unwrap();
        assert_eq!(reopened.hours().unwrap(), [5 * HOUR_MS, 6 * HOUR_MS]);
        assert_eq!(lines(&reopened, None).0, [1, 2, 3, 4]);
    }

    #[test]
    fn a_cursor_into_a_pruned_hour_resumes_at_the_oldest_kept_one() {
        let dir = tempfile::tempdir().unwrap();
        let log = HourlyLog::open(dir.path().join("log"), Durability::Buffered).unwrap();
        log.append(HOUR_MS, &1u64).unwrap();
        log.append(10 * HOUR_MS, &2u64).unwrap();
        let first = Cursor {
            hour: HOUR_MS,
            line: 0,
        };
        assert_eq!(
            log.prune(10 * HOUR_MS, Duration::from_secs(3600)).unwrap(),
            1
        );
        assert_eq!(lines(&log, Some(first)).0, [2]);
    }
}
