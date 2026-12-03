use super::{
    hosts::{HostRecord, Store},
    upstream::Upstream,
};
use crate::service::ApiError;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime},
};
use vstd::prelude::*;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const POLL_TIMEOUT: Duration = Duration::from_secs(5);

fn major_minor(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.split(['.', '-', '+']);
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

pub fn accepted_versions(fleet: &str) -> Vec<String> {
    let Some((major, minor)) = major_minor(fleet) else {
        return Vec::new();
    };
    let mut accepted = vec![format!("{major}.{minor}")];
    if minor > 0 {
        accepted.push(format!("{major}.{}", minor - 1));
    }
    accepted
}

pub fn no_info() -> String {
    format!(
        "the host answers 404 for GET /v1/info, so it runs a kumoba release from before host info; this fleet ({VERSION}) needs hosts on {}",
        accepted_versions(VERSION)
            .iter()
            .map(|each| format!("{each}.x"))
            .collect::<Vec<_>>()
            .join(" or ")
    )
}

pub fn check_version(fleet: &str, host: &str) -> Result<(), String> {
    let accepted = accepted_versions(fleet);
    let ok = major_minor(host).is_some_and(|(major, minor)| {
        accepted
            .iter()
            .any(|each| *each == format!("{major}.{minor}"))
    });
    if ok {
        Ok(())
    } else {
        Err(format!(
            "host runs kumoba {host}; this fleet ({fleet}) accepts {}",
            accepted
                .iter()
                .map(|each| format!("{each}.x"))
                .collect::<Vec<_>>()
                .join(" and ")
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Active,
    Draining,
    Unhealthy,
    Refused,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub polled: bool,
    pub failures: u32,
    pub info: Option<Value>,
    pub capacity: Option<Value>,
    pub last_error: Option<String>,
    pub version_refused: Option<String>,
    pub identity_refused: Option<String>,
    pub placed: u64,
}

pub struct Host {
    pub record: HostRecord,
    pub upstream: Result<Upstream, String>,
    status: Mutex<Status>,
    failures: tokio::sync::watch::Sender<u32>,
}

impl Host {
    pub fn new(record: HostRecord, store: &Store) -> Self {
        let upstream = store.credentials(&record).and_then(|credentials| {
            Upstream::new(
                &record.host_id,
                &record.url,
                record.preview_url.as_deref(),
                &credentials,
            )
        });
        Self {
            record,
            upstream,
            status: Mutex::new(Status::default()),
            failures: tokio::sync::watch::Sender::new(0),
        }
    }

    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut status);
        self.failures.send_replace(status.failures);
    }

    pub async fn collect(
        &self,
        unhealthy_after: u32,
        body: hyper::body::Incoming,
    ) -> Result<bytes::Bytes, ApiError> {
        use http_body_util::BodyExt;
        let host_id = &self.record.host_id;
        let read = async {
            tokio::time::timeout(super::upstream::READ_TIMEOUT, body.collect())
                .await
                .map_err(|_| {
                    super::upstream::unavailable(
                        host_id,
                        "its answer did not finish within the read timeout",
                    )
                })?
                .map(http_body_util::Collected::to_bytes)
                .map_err(|error| {
                    super::upstream::unavailable(host_id, &format!("its answer broke off: {error}"))
                })
        };
        self.guard(unhealthy_after, read).await
    }

    pub async fn guard<T>(
        &self,
        unhealthy_after: u32,
        call: impl Future<Output = Result<T, ApiError>>,
    ) -> Result<T, ApiError> {
        let mut failures = self.failures.subscribe();
        tokio::select! {
            result = call => result,
            _ = failures.wait_for(|failures| *failures >= unhealthy_after) => Err(
                super::upstream::unavailable(
                    &self.record.host_id,
                    "it stopped answering health checks while the call waited",
                ),
            ),
        }
    }

    pub fn note_placed(&self) {
        self.update(|status| status.placed += 1);
    }

    pub fn state(&self, unhealthy_after: u32) -> State {
        let status = self.status();
        if self.upstream.is_err() || status.identity_refused.is_some() {
            return State::Refused;
        }
        if !status.polled || status.failures >= unhealthy_after {
            return State::Unhealthy;
        }
        if status.version_refused.is_some() {
            return State::Refused;
        }
        if status.info.is_none() {
            return State::Unhealthy;
        }
        if status
            .info
            .as_ref()
            .and_then(|info| info["draining"].as_bool())
            .unwrap_or(false)
        {
            return State::Draining;
        }
        State::Active
    }

    pub fn upstream(&self, unhealthy_after: u32) -> Result<&Upstream, ApiError> {
        let upstream = self
            .upstream
            .as_ref()
            .map_err(|why| super::upstream::unavailable(&self.record.host_id, why))?;
        let status = self.status();
        if let Some(why) = status.identity_refused {
            return Err(super::upstream::unavailable(&self.record.host_id, &why));
        }
        if !status.polled || status.failures >= unhealthy_after {
            return Err(super::upstream::unavailable(
                &self.record.host_id,
                status
                    .last_error
                    .as_deref()
                    .unwrap_or("it has not answered a health check yet"),
            ));
        }
        Ok(upstream)
    }

    pub fn labels(&self) -> BTreeMap<String, String> {
        let mut labels: BTreeMap<String, String> = self
            .status()
            .info
            .as_ref()
            .and_then(|info| serde_json::from_value(info["labels"].clone()).ok())
            .unwrap_or_default();
        labels.extend(self.record.labels.clone());
        labels
    }

    pub fn image_kind(&self, image: &str) -> Option<String> {
        self.status()
            .info
            .as_ref()
            .and_then(|info| info["images"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .find(|each| each["name"] == image)
            .and_then(|each| each["kind"].as_str().map(str::to_string))
    }

    pub fn free_macos_slots(&self) -> i64 {
        let status = self.status();
        let Some(capacity) = status.capacity.as_ref() else {
            return 0;
        };
        let number = |name: &str| capacity[name].as_i64().unwrap_or(0);
        room(number("macosMaxRunning"), number("macosRunning"), 0)
    }

    pub fn images(&self) -> Vec<String> {
        self.status()
            .info
            .as_ref()
            .and_then(|info| info["images"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|image| image["name"].as_str().map(str::to_string))
            .collect()
    }

    pub fn memory_budget_mib(&self) -> Option<i64> {
        let status = self.status();
        status.capacity.as_ref()?["memoryMibBudget"].as_i64()
    }

    pub fn free_memory_mib(&self) -> Option<i64> {
        let status = self.status();
        let capacity = status.capacity.as_ref()?;
        let budget = capacity["memoryMibBudget"].as_i64()?;
        Some(room(
            budget,
            capacity["memoryMibInUse"].as_i64().unwrap_or(0),
            0,
        ))
    }

    pub fn free_disk_bytes(&self) -> Option<i64> {
        let status = self.status();
        let disk = &status.capacity.as_ref()?["disk"];
        let free = disk["freeBytes"].as_i64()?;
        Some(room(free, disk["minFreeBytes"].as_i64().unwrap_or(0), 0))
    }

    pub fn platform(&self) -> Option<(String, u64)> {
        let status = self.status();
        let info = status.info.as_ref()?;
        Some((
            info["platform"]["arch"].as_str()?.to_string(),
            info["guestProtocolVersion"].as_u64()?,
        ))
    }

    pub fn free_slots(&self) -> i64 {
        let status = self.status();
        let Some(capacity) = status.capacity.as_ref() else {
            return 0;
        };
        let number = |name: &str| capacity[name].as_i64().unwrap_or(0);
        room(number("maxRunning"), number("running"), status.placed)
    }

    pub async fn poll(&self) {
        let Ok(upstream) = &self.upstream else {
            return;
        };
        let checked = tokio::time::timeout(POLL_TIMEOUT, async {
            let get =
                |path: &'static str| upstream.json(hyper::Method::GET, path, None, POLL_TIMEOUT);
            let answered = |(status, value): (u16, Value), path: &str| {
                if status == 200 {
                    Ok(value)
                } else {
                    Err(format!(
                        "{path} answered {status}: {}",
                        value["message"].as_str().unwrap_or("")
                    ))
                }
            };
            let error = |error: ApiError| error.to_string();
            answered(get("/healthz").await.map_err(error)?, "/healthz")?;
            let capacity = answered(get("/v1/capacity").await.map_err(error)?, "/v1/capacity")?;
            let info = match get("/v1/info").await.map_err(error)? {
                (404, _) => return Ok(Err(no_info())),
                answer => answered(answer, "/v1/info")?,
            };
            Ok::<_, String>(Ok((capacity, info)))
        })
        .await
        .unwrap_or_else(|_| Err("the health check timed out".into()));
        self.update(|status| {
            status.polled = true;
            match checked {
                Ok(Err(old)) => {
                    status.failures = 0;
                    status.last_error = None;
                    status.version_refused = Some(old);
                    status.info = None;
                    status.capacity = None;
                }
                Ok(Ok((capacity, info))) => {
                    status.failures = 0;
                    status.last_error = None;
                    status.version_refused = info["version"]
                        .as_str()
                        .map(|version| check_version(VERSION, version).err())
                        .unwrap_or_else(|| Some("the host reports no version".into()));
                    status.identity_refused = match info["hostId"].as_str() {
                        Some(id) if id == self.record.host_id => None,
                        reported => Some(format!(
                            "the host at {} now reports hostId {}, not {}: its state directory was replaced or copied from another host; remove and add it again",
                            self.record.url,
                            reported.unwrap_or("nothing"),
                            self.record.host_id
                        )),
                    };
                    status.capacity = Some(capacity);
                    status.info = Some(info);
                    status.placed = 0;
                }
                Err(why) => {
                    status.failures += 1;
                    status.last_error = Some(why);
                }
            }
        });
    }

    pub fn describe(&self, unhealthy_after: u32) -> Value {
        let status = self.status();
        let info = status.info.clone().unwrap_or(Value::Null);
        json!({
            "hostId": self.record.host_id,
            "url": self.record.url,
            "previewUrl": self.record.preview_url,
            "labels": self.labels(),
            "state": self.state(unhealthy_after),
            "version": info["version"],
            "guestProtocolVersion": info["guestProtocolVersion"],
            "hypervisorAvailable": info["platform"]["hypervisorAvailable"],
            "images": self.images(),
            "draining": info["draining"].as_bool().unwrap_or(false),
            "drainStrict": info["drainStrict"].as_bool().unwrap_or(false),
            "capacity": status.capacity,
            "lastError": status
                .identity_refused
                .clone()
                .or(status.version_refused.clone())
                .or(status.last_error.clone())
                .or_else(|| self.upstream.as_ref().err().cloned()),
        })
    }
}

verus! {

spec fn clamped(exact: int) -> int {
    if exact < i64::MIN {
        i64::MIN as int
    } else if exact > i64::MAX {
        i64::MAX as int
    } else {
        exact
    }
}

fn room(total: i64, taken: i64, placed: u64) -> (r: i64)
    ensures
        r == clamped(total - taken - placed),
        r > 0 <==> total - taken - placed > 0,
        r <= total - taken - placed || r == i64::MIN,
{
    let exact = i128::from(total) - i128::from(taken) - i128::from(placed);
    i64::try_from(exact).unwrap_or(if exact < 0 { i64::MIN } else { i64::MAX })
}

proof fn room_keeps_the_ranking(fewer: int, more: int)
    requires
        fewer <= more,
    ensures
        clamped(fewer) <= clamped(more),
{
}

}

pub struct Registry {
    store: Store,
    modified: Mutex<Option<SystemTime>>,
    hosts: RwLock<Arc<Vec<Arc<Host>>>>,
}

impl Registry {
    pub fn open(store: Store) -> Result<Self, String> {
        let registry = Self {
            store,
            modified: Mutex::new(None),
            hosts: RwLock::new(Arc::new(Vec::new())),
        };
        registry.refresh()?;
        Ok(registry)
    }

    pub fn hosts(&self) -> Arc<Vec<Arc<Host>>> {
        self.hosts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn describe(&self, unhealthy_after: u32) -> Vec<Value> {
        self.hosts()
            .iter()
            .map(|host| host.describe(unhealthy_after))
            .collect()
    }

    pub fn host(&self, host_id: &str) -> Option<Arc<Host>> {
        self.hosts()
            .iter()
            .find(|host| host.record.host_id == host_id)
            .cloned()
    }

    pub fn refresh(&self) -> Result<bool, String> {
        let modified = std::fs::metadata(self.store.path())
            .and_then(|meta| meta.modified())
            .ok();
        let mut seen = self
            .modified
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *seen == modified && modified.is_some() {
            return Ok(false);
        }
        let records = self.store.load()?;
        let current = self.hosts();
        let hosts = records
            .into_iter()
            .map(|record| {
                current
                    .iter()
                    .find(|host| host.record == record)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(Host::new(record, &self.store)))
            })
            .collect();
        *self
            .hosts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(hosts);
        *seen = modified;
        Ok(true)
    }

    pub async fn poll_all(&self) {
        if let Err(error) = self.refresh() {
            crate::stderr::event(
                crate::stderr::Level::Error,
                "fleet_hosts_unreadable",
                json!({"error": error}),
            );
        }
        let mut polls = tokio::task::JoinSet::new();
        for host in self.hosts().to_vec() {
            polls.spawn(async move { host.poll().await });
        }
        while polls.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fleet_takes_its_own_minor_version_and_the_one_before() {
        assert!(check_version("0.10.0", "0.10.3").is_ok());
        assert!(check_version("0.10.2", "0.9.0").is_ok());
        let error = check_version("0.10.0", "0.8.1").unwrap_err();
        assert_eq!(
            error,
            "host runs kumoba 0.8.1; this fleet (0.10.0) accepts 0.10.x and 0.9.x"
        );
        assert!(check_version("0.10.0", "0.11.0").is_err());
        assert!(check_version("0.10.0", "1.10.0").is_err());
        assert!(check_version("1.0.0", "1.0.5").is_ok());
        assert!(check_version("1.0.0", "0.9.0").is_err());
        assert!(check_version("0.10.0", "garbage").is_err());
    }
}
