use super::{Fleet, health::Host, health::State, route};
use crate::{
    http::Body,
    model::MAX_WAIT_MS,
    service::{ApiError, ApiResult},
};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

const FIRST_RETRY: Duration = Duration::from_millis(250);
const LAST_RETRY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoHost,
    ImageUnavailable(String),
    NoImage(String, Vec<String>),
    NoMatch(BTreeMap<String, String>),
    AllDraining,
    ExceedsHostMemory(u64),
}

impl Refusal {
    fn error(self) -> ApiError {
        match self {
            Refusal::NoHost => ApiError::Coded {
                status: 503,
                code: "host_unavailable",
                message: "no host in this fleet is available".into(),
            },
            Refusal::ImageUnavailable(image) => ApiError::Coded {
                status: 503,
                code: "host_unavailable",
                message: format!(
                    "every host in this fleet that serves image {image} is unavailable"
                ),
            },
            Refusal::NoImage(image, available) => {
                let available = if available.is_empty() {
                    "none".to_string()
                } else {
                    available.join(", ")
                };
                ApiError::Reasoned {
                    status: 400,
                    reason: "unknown_image",
                    message: format!(
                        "unknown image {image}: no available host in this fleet serves it; the images here are: {available}"
                    ),
                }
            }
            Refusal::NoMatch(labels) => ApiError::Reasoned {
                status: 409,
                reason: "no_matching_host",
                message: format!(
                    "no available host serving the image matches placement {labels:?}"
                ),
            },
            Refusal::AllDraining => ApiError::draining(
                "every host in this fleet that could take the sandbox is draining",
            ),
            Refusal::ExceedsHostMemory(memory_mib) => exceeds_host_memory(memory_mib),
        }
    }
}

fn exceeds_host_memory(memory_mib: u64) -> ApiError {
    ApiError::Coded {
        status: 422,
        code: "exceeds_host_memory",
        message: format!(
            "the sandbox needs {memory_mib} MiB of memory, more than the memory budget of any host in this fleet that could take it"
        ),
    }
}

pub fn candidates(
    hosts: &[Arc<Host>],
    unhealthy_after: u32,
    image: &str,
    placement: &BTreeMap<String, String>,
    memory_mib: u64,
) -> Result<Vec<Arc<Host>>, Refusal> {
    let healthy: Vec<&Arc<Host>> = hosts
        .iter()
        .filter(|host| matches!(host.state(unhealthy_after), State::Active | State::Draining))
        .collect();
    let serves = |host: &&Arc<Host>| host.images().iter().any(|each| each == image);
    let serving: Vec<&Arc<Host>> = healthy.iter().copied().filter(serves).collect();
    if serving.is_empty() {
        if hosts.iter().any(|host| serves(&host)) {
            return Err(Refusal::ImageUnavailable(image.to_string()));
        }
        if healthy.is_empty() {
            return Err(Refusal::NoHost);
        }
        let mut available: Vec<String> = healthy.iter().flat_map(|host| host.images()).collect();
        available.sort_unstable();
        available.dedup();
        return Err(Refusal::NoImage(image.to_string(), available));
    }
    let matching: Vec<&Arc<Host>> = serving
        .into_iter()
        .filter(|host| {
            let labels = host.labels();
            placement
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
        })
        .collect();
    if matching.is_empty() {
        return Err(Refusal::NoMatch(placement.clone()));
    }
    let mut active: Vec<Arc<Host>> = matching
        .into_iter()
        .filter(|host| host.state(unhealthy_after) == State::Active)
        .cloned()
        .collect();
    if active.is_empty() {
        return Err(Refusal::AllDraining);
    }
    let macos = |host: &Arc<Host>| host.image_kind(image).as_deref() == Some("macos");
    let requested = i64::try_from(memory_mib).unwrap_or(i64::MAX).max(1);
    active.retain(|host| {
        macos(host)
            || host
                .memory_budget_mib()
                .is_none_or(|budget| budget >= requested)
    });
    if active.is_empty() {
        return Err(Refusal::ExceedsHostMemory(memory_mib));
    }
    active.retain(|host| !macos(host) || host.free_macos_slots() > 0);
    let free = |host: &Arc<Host>| {
        if macos(host) {
            host.free_slots().min(host.free_macos_slots())
        } else {
            host.free_memory_mib().map_or(host.free_slots(), |memory| {
                host.free_slots().min(memory.div_euclid(requested))
            })
        }
    };
    let disk_room = |host: &Arc<Host>| host.free_disk_bytes().is_none_or(|free| free > 0);
    active.sort_by(|left, right| {
        disk_room(right)
            .cmp(&disk_room(left))
            .then_with(|| free(right).cmp(&free(left)))
            .then_with(|| left.record.host_id.cmp(&right.record.host_id))
    });
    Ok(active)
}

fn placement(body: &mut Value) -> ApiResult<BTreeMap<String, String>> {
    match body
        .as_object_mut()
        .and_then(|body| body.remove("placement"))
    {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(value) => serde_json::from_value(value).map_err(|_| {
            ApiError::bad_request(
                "placement must be an object of string labels, such as {\"zone\": \"a\"}",
            )
        }),
    }
}

enum Tried {
    Placed(Response<Body>),
    Full,
    TooSmall,
    DiskFull,
    Draining,
    Unavailable(ApiError),
}

async fn try_host(
    host: &Host,
    unhealthy_after: u32,
    path: &str,
    body: &Value,
    run: bool,
    start: bool,
) -> ApiResult<Tried> {
    let upstream = match host.upstream(unhealthy_after) {
        Ok(upstream) => upstream,
        Err(error) => return Ok(Tried::Unavailable(error)),
    };
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|error| ApiError::Status(500, error.to_string()))?;
    let connected = std::sync::atomic::AtomicBool::new(false);
    let sent = host
        .guard(unhealthy_after, async {
            Ok(upstream.send_watched(request, &connected).await)
        })
        .await;
    let response = match sent {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) if !failure.reached => return Ok(Tried::Unavailable(failure.error)),
        Ok(Err(failure)) => return Ok(Tried::Placed(may_exist(failure.error))),
        Err(error) if connected.load(std::sync::atomic::Ordering::SeqCst) => {
            return Ok(Tried::Placed(may_exist(error)));
        }
        Err(error) => return Ok(Tried::Unavailable(error)),
    };
    let status = response.status().as_u16();
    if status == 503 {
        let bytes = host
            .collect(unhealthy_after, response.into_body())
            .await
            .unwrap_or_default();
        let why = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| "it answered 503".into());
        return Ok(Tried::Unavailable(super::upstream::unavailable(
            &host.record.host_id,
            &why,
        )));
    }
    if status == 507 {
        let _ = host.collect(unhealthy_after, response.into_body()).await;
        return Ok(Tried::DiskFull);
    }
    if status == 429 || status == 409 || status == 422 {
        let (parts, body) = response.into_parts();
        let bytes = host
            .collect(unhealthy_after, body)
            .await
            .unwrap_or_default();
        let code = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value["error"].as_str().map(str::to_string));
        if status == 429 {
            return Ok(Tried::Full);
        }
        if code.as_deref() == Some("exceeds_host_memory") {
            return Ok(Tried::TooSmall);
        }
        if code.as_deref() == Some("draining") {
            return Ok(Tried::Draining);
        }
        return Ok(Tried::Placed(Response::from_parts(
            parts,
            crate::http::full(bytes),
        )));
    }
    if start && response.status().is_success() {
        host.note_placed();
    }
    let host_id = &host.record.host_id;
    if run {
        return Ok(Tried::Placed(route::tag_events(host_id, response)));
    }
    let rewritten = route::rewrite_json(host, unhealthy_after, response, |value| {
        route::tag(host_id, value, "id");
    })
    .await;
    Ok(Tried::Placed(rewritten.unwrap_or_else(may_exist)))
}

fn may_exist(error: ApiError) -> Response<Body> {
    crate::http::json_response(
        error.status(),
        serde_json::json!({
            "error": error.code(),
            "reason": "may_exist",
            "message": format!("{error}; the sandbox may exist on that host, so look for it there before trying again"),
            "mayExist": true,
        }),
    )
}

pub async fn create(
    fleet: &Arc<Fleet>,
    request: Request<Incoming>,
    run: bool,
) -> ApiResult<Response<Body>> {
    let mut body: Value = crate::http::read_json(request.into_body()).await?;
    let placement = placement(&mut body)?;
    let image = body["image"].as_str().unwrap_or("default").to_string();
    let memory_mib = body["memoryMib"]
        .as_u64()
        .unwrap_or(u64::from(crate::model::DEFAULT_MEMORY_MIB));
    let start = run || body["start"] == true;
    let wait_ms = match &body["waitMs"] {
        Value::Null => 0,
        value => value.as_u64().ok_or_else(|| {
            ApiError::bad_request("waitMs must be a whole number of milliseconds")
        })?,
    };
    if wait_ms > MAX_WAIT_MS {
        return Err(ApiError::bad_request(format!(
            "waitMs is at most {MAX_WAIT_MS}"
        )));
    }
    let path = if run { "/v1/run" } else { "/v1/sandboxes" };
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut retry = FIRST_RETRY;
    loop {
        let hosts = fleet.registry.hosts();
        let candidates = candidates(
            &hosts,
            fleet.unhealthy_after,
            &image,
            &placement,
            memory_mib,
        )
        .map_err(Refusal::error)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if start && let Some(object) = body.as_object_mut() {
            let wait = if candidates.len() == 1 {
                remaining.as_millis()
            } else {
                0
            };
            object.insert("waitMs".into(), u64::try_from(wait).unwrap_or(0).into());
        }
        let mut outcome = Refusal::AllDraining.error();
        let mut full = candidates.is_empty();
        let mut too_small = 0;
        let mut disk_full = Vec::new();
        let mut unavailable = false;
        for host in &candidates {
            match try_host(host, fleet.unhealthy_after, path, &body, run, start).await? {
                Tried::Placed(response) => return Ok(response),
                Tried::Full => full = true,
                Tried::TooSmall => too_small += 1,
                Tried::DiskFull => disk_full.push(host.record.host_id.clone()),
                Tried::Draining => {}
                Tried::Unavailable(error) => {
                    unavailable = true;
                    outcome = error;
                }
            }
        }
        if too_small > 0 && too_small == candidates.len() {
            return Err(exceeds_host_memory(memory_mib));
        }
        if !disk_full.is_empty() && !full && !unavailable {
            return Ok(crate::http::json_response(
                507,
                serde_json::json!({
                    "error": "disk_full",
                    "message": format!(
                        "every host in this fleet that could take the sandbox is short of disk: {}; prune their stopped sandboxes or free space on them",
                        disk_full.join(", ")
                    ),
                    "diskFullHosts": disk_full,
                }),
            ));
        }
        if full {
            outcome = ApiError::Status(
                429,
                "every host in this fleet that could take the sandbox is at its running limit"
                    .into(),
            );
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !start || remaining.is_zero() {
            if outcome.status() == 429 {
                fleet
                    .refused
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return Err(outcome);
        }
        tokio::time::sleep(remaining.min(retry)).await;
        retry = (retry * 2).min(LAST_RETRY);
    }
}

pub fn room_for(host: &Host, assigned: &BTreeMap<String, u64>, needed: u64) -> bool {
    let sent = assigned.get(&host.record.host_id).copied().unwrap_or(0);
    host.free_disk_bytes()
        .is_none_or(|free| i128::from(free) - i128::from(sent) >= i128::from(needed))
}

pub fn import_targets(
    hosts: &[Arc<Host>],
    unhealthy_after: u32,
    source: Option<&Host>,
    assigned: &BTreeMap<String, u64>,
    needed: u64,
) -> Result<Vec<Arc<Host>>, ApiError> {
    let excluded = source.map(|source| source.record.host_id.as_str());
    let others: Vec<&Arc<Host>> = hosts
        .iter()
        .filter(|host| Some(host.record.host_id.as_str()) != excluded)
        .collect();
    let mut active: Vec<Arc<Host>> = others
        .iter()
        .copied()
        .filter(|host| host.state(unhealthy_after) == State::Active)
        .filter(|host| source.is_none_or(|source| host.platform() == source.platform()))
        .cloned()
        .collect();
    if active.is_empty() {
        let draining = others
            .iter()
            .any(|host| host.state(unhealthy_after) == State::Draining);
        return Err(if draining {
            Refusal::AllDraining.error()
        } else {
            Refusal::NoHost.error()
        });
    }
    active.retain(|host| room_for(host, assigned, needed));
    if active.is_empty() {
        return Err(ApiError::Coded {
            status: 507,
            code: "disk_full",
            message: "no host in this fleet that could take the sandbox has room for its disk"
                .into(),
        });
    }
    let sent = |host: &Arc<Host>| assigned.get(&host.record.host_id).copied().unwrap_or(0);
    active.sort_by(|left, right| {
        sent(left)
            .cmp(&sent(right))
            .then_with(|| right.free_disk_bytes().cmp(&left.free_disk_bytes()))
            .then_with(|| right.free_slots().cmp(&left.free_slots()))
            .then_with(|| left.record.host_id.cmp(&right.record.host_id))
    });
    Ok(active)
}

pub async fn import(fleet: &Arc<Fleet>, request: Request<Incoming>) -> ApiResult<Response<Body>> {
    let params = crate::http::query(&request);
    let needed = request
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let host = match import_host(fleet, &params, needed) {
        Ok(host) => host,
        Err(error) => return Ok(crate::http::refuse_upload(request.into_body(), error).await),
    };
    let moved_from = crate::http::optional_param(&params, "movedFrom");
    send_import(
        &host,
        fleet.unhealthy_after,
        request.into_body(),
        moved_from.as_deref(),
    )
    .await
}

fn import_host(
    fleet: &Arc<Fleet>,
    params: &[(String, String)],
    needed: u64,
) -> ApiResult<Arc<Host>> {
    let named = crate::http::optional_param(params, "host");
    Ok(match named {
        Some(host_id) => {
            let host = fleet
                .registry
                .host(&host_id)
                .ok_or_else(|| ApiError::bad_request(format!("no host {host_id} in this fleet")))?;
            match host.state(fleet.unhealthy_after) {
                State::Active => host,
                State::Draining => {
                    return Err(ApiError::draining(&format!("host {host_id} is draining")));
                }
                State::Unhealthy | State::Refused => {
                    return Err(super::upstream::unavailable(&host_id, "it is not healthy"));
                }
            }
        }
        None => import_targets(
            &fleet.registry.hosts(),
            fleet.unhealthy_after,
            None,
            &BTreeMap::new(),
            needed,
        )?
        .remove(0),
    })
}

pub async fn send_import<B>(
    host: &Arc<Host>,
    unhealthy_after: u32,
    body: B,
    moved_from: Option<&str>,
) -> ApiResult<Response<Body>>
where
    B: hyper::body::Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let upstream = host.upstream(unhealthy_after)?;
    let path = match moved_from {
        Some(key) => format!(
            "/v1/sandboxes/import?movedFrom={}",
            url::form_urlencoded::byte_serialize(key.as_bytes()).collect::<String>()
        ),
        None => "/v1/sandboxes/import".into(),
    };
    let request = Request::post(path)
        .header("content-type", crate::http::ARCHIVE_TYPE)
        .body(body)
        .map_err(|error| ApiError::Status(500, error.to_string()))?;
    let connected = std::sync::atomic::AtomicBool::new(false);
    let sent = host
        .guard(unhealthy_after, async {
            Ok(upstream.send_watched(request, &connected).await)
        })
        .await;
    let response = match sent {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) if failure.reached => return Ok(may_exist(failure.error)),
        Ok(Err(failure)) => return Err(failure.error),
        Err(error) if connected.load(std::sync::atomic::Ordering::SeqCst) => {
            return Ok(may_exist(error));
        }
        Err(error) => return Err(error),
    };
    let host_id = &host.record.host_id;
    Ok(
        route::rewrite_json(host, unhealthy_after, response, |value| {
            route::tag(host_id, value, "id");
        })
        .await
        .unwrap_or_else(may_exist),
    )
}
