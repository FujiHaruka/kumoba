use super::{Fleet, health::Host, health::State, route};
use crate::{
    http::{Body, json_response, optional_param, query},
    service::{ApiError, ApiResult},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::{Method, Request, Response, body::Incoming};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::Arc};
use vstd::prelude::*;

fn reachable(fleet: &Fleet) -> Vec<Arc<Host>> {
    fleet
        .registry
        .hosts()
        .iter()
        .filter(|host| {
            matches!(
                host.state(fleet.unhealthy_after),
                State::Active | State::Draining
            )
        })
        .cloned()
        .collect()
}

#[derive(Clone, Copy)]
struct Reach {
    after: u32,
    timeout: std::time::Duration,
}

async fn each<T: Send + 'static>(
    fleet: &Fleet,
    hosts: Vec<Arc<Host>>,
    call: impl Fn(Arc<Host>, Reach) -> std::pin::Pin<Box<dyn Future<Output = T> + Send>>,
) -> Vec<(Arc<Host>, T)> {
    let mut calls = tokio::task::JoinSet::new();
    for (index, host) in hosts.iter().cloned().enumerate() {
        let future = call(
            host,
            Reach {
                after: fleet.unhealthy_after,
                timeout: fleet.read_timeout,
            },
        );
        calls.spawn(async move { (index, future.await) });
    }
    let mut results: Vec<Option<T>> = (0..hosts.len()).map(|_| None).collect();
    while let Some(joined) = calls.join_next().await {
        if let Ok((index, result)) = joined {
            results[index] = Some(result);
        }
    }
    hosts
        .into_iter()
        .zip(results)
        .filter_map(|(host, result)| result.map(|result| (host, result)))
        .collect()
}

async fn call(
    host: &Host,
    reach: Reach,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> ApiResult<(u16, Value)> {
    let upstream = host.upstream(reach.after)?;
    host.guard(
        reach.after,
        upstream.json(method, path, body, reach.timeout),
    )
    .await
}

async fn get(host: &Host, reach: Reach, path: &str) -> ApiResult<Value> {
    let (status, value) = call(host, reach, Method::GET, path, None).await?;
    if status == 200 {
        Ok(value)
    } else {
        Err(ApiError::Status(
            status,
            value["message"]
                .as_str()
                .unwrap_or("the host refused")
                .to_string(),
        ))
    }
}

pub fn images(fleet: &Fleet) -> Response<Body> {
    let mut names: Vec<String> = reachable(fleet)
        .iter()
        .flat_map(|host| host.images())
        .collect();
    names.sort();
    names.dedup();
    json_response(200, json!({"images": names}))
}

pub async fn capacity(fleet: &Fleet) -> Response<Body> {
    let hosts = fleet.registry.hosts().to_vec();
    let answers = each(fleet, hosts, |host, after| {
        Box::pin(async move { get(&host, after, "/v1/capacity").await })
    })
    .await;
    let mut total = Map::new();
    let mut listed = Vec::new();
    let mut any_active = false;
    let mut budget_everywhere = true;
    for (host, answer) in answers {
        let state = host.state(fleet.unhealthy_after);
        let mut entry = json!({"hostId": host.record.host_id, "state": state});
        if let Ok(capacity) = answer
            && matches!(state, State::Active | State::Draining)
        {
            any_active |= state == State::Active;
            budget_everywhere &= capacity["memoryMibBudget"].is_u64();
            for field in [
                "running",
                "maxRunning",
                "macosRunning",
                "macosMaxRunning",
                "memoryMibInUse",
                "memoryMibBudget",
            ] {
                if let Some(number) = capacity[field].as_u64() {
                    let sum = added(
                        total.get(field).and_then(Value::as_u64).unwrap_or(0),
                        number,
                    );
                    total.insert(field.into(), sum.into());
                }
            }
            for (key, value) in capacity.as_object().into_iter().flatten() {
                entry[key] = value.clone();
            }
        }
        listed.push(entry);
    }
    for field in ["running", "maxRunning"] {
        total.entry(field).or_insert(0.into());
    }
    if !budget_everywhere {
        total.remove("memoryMibBudget");
    }
    total.insert("draining".into(), (!any_active).into());
    total.insert("hosts".into(), listed.into());
    json_response(200, Value::Object(total))
}

verus! {

fn added(sum: u64, number: u64) -> (r: u64)
    ensures
        r >= sum,
        r >= number,
        sum + number <= u64::MAX ==> r == sum + number,
        sum + number > u64::MAX ==> r == u64::MAX,
{
    sum.saturating_add(number)
}

}

pub async fn list(fleet: &Fleet, request: &Request<Incoming>) -> ApiResult<Response<Body>> {
    let params = query(request);
    let limit = match optional_param(&params, "limit") {
        Some(value) => value.parse::<usize>().map_err(|_| {
            ApiError::bad_request(format!(
                "invalid limit {value:?}: expected a whole number of 0 or more"
            ))
        })?,
        None => 1000,
    };
    crate::model::label_filter(
        params
            .iter()
            .filter(|(key, _)| key == "label")
            .map(|(_, value)| value.as_str()),
    )
    .map_err(ApiError::bad_request)?;
    let path = format!(
        "/v1/sandboxes?{}",
        request.uri().query().unwrap_or_default()
    );
    let answers = each(
        fleet,
        fleet.registry.hosts().to_vec(),
        move |host, after| {
            let path = path.clone();
            Box::pin(async move { get(&host, after, &path).await })
        },
    )
    .await;
    let mut sandboxes = Vec::new();
    let mut truncated = false;
    let mut unavailable = Vec::new();
    for (host, answer) in answers {
        match answer {
            Ok(page) => {
                truncated |= page["truncated"].as_bool().unwrap_or(false);
                for mut sandbox in page["sandboxes"].as_array().cloned().unwrap_or_default() {
                    route::tag(&host.record.host_id, &mut sandbox, "id");
                    sandboxes.push(sandbox);
                }
            }
            Err(_) => unavailable.push(host.record.host_id.clone()),
        }
    }
    sandboxes.sort_by(|left, right| {
        right["createdAtMs"]
            .as_u64()
            .cmp(&left["createdAtMs"].as_u64())
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
    if sandboxes.len() > limit {
        sandboxes.truncate(limit);
        truncated = true;
    }
    let mut reply =
        json!({"sandboxes": sandboxes, "truncated": truncated || !unavailable.is_empty()});
    if !unavailable.is_empty() {
        reply["unavailableHosts"] = unavailable.into();
    }
    Ok(json_response(200, reply))
}

pub type Positions = BTreeMap<String, Option<String>>;

fn forget_removed(fleet: &Fleet, positions: &mut Positions) -> Vec<String> {
    let known: std::collections::BTreeSet<String> = fleet
        .registry
        .hosts()
        .iter()
        .map(|host| host.record.host_id.clone())
        .collect();
    let removed: Vec<String> = positions
        .keys()
        .filter(|id| !known.contains(*id))
        .cloned()
        .collect();
    for id in &removed {
        positions.remove(id);
    }
    removed
}

fn read_cursor(text: &str) -> ApiResult<Positions> {
    URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(ApiError::invalid_cursor)
}

#[cfg(test)]
pub fn positions(text: &str) -> Positions {
    read_cursor(text).unwrap()
}

fn write_cursor(positions: &Positions) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(positions).expect("cursor serializes"))
}

pub async fn access_log(fleet: &Fleet, request: &Request<Incoming>) -> ApiResult<Response<Body>> {
    let params = query(request);
    let mut positions = optional_param(&params, "cursor")
        .map(|text| read_cursor(&text))
        .transpose()?;
    let shared: Vec<(String, String)> = params
        .iter()
        .filter(|(key, _)| key != "cursor")
        .cloned()
        .collect();
    let hosts: Vec<Arc<Host>> = fleet
        .registry
        .hosts()
        .iter()
        .filter(|host| {
            positions.as_ref().is_none_or(|positions| {
                positions
                    .get(&host.record.host_id)
                    .is_none_or(Option::is_some)
            })
        })
        .cloned()
        .collect();
    let starting = positions.clone();
    let answers = each(fleet, hosts, move |host, after| {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &shared {
            query.append_pair(key, value);
        }
        if let Some(Some(cursor)) = starting
            .as_ref()
            .and_then(|positions| positions.get(&host.record.host_id))
            && !cursor.is_empty()
        {
            query.append_pair("cursor", cursor);
        }
        let path = format!("/v1/access-log?{}", query.finish());
        Box::pin(async move { get(&host, after, &path).await })
    })
    .await;
    let previous = positions.clone().unwrap_or_default();
    let positions = positions.get_or_insert_with(BTreeMap::new);
    let mut entries = Vec::new();
    let mut more = false;
    let mut unavailable = Vec::new();
    for (host, answer) in answers {
        let host_id = host.record.host_id.clone();
        match answer {
            Ok(page) => {
                for mut entry in page["entries"].as_array().cloned().unwrap_or_default() {
                    route::tag(&host_id, &mut entry, "sandboxId");
                    entries.push(entry);
                }
                let next = page["nextCursor"].as_str().map(str::to_string);
                if page["truncated"].as_bool().unwrap_or(false) && next.is_some() {
                    more = true;
                    positions.insert(host_id, next);
                } else {
                    positions.insert(host_id, None);
                }
            }
            Err(_) => {
                let kept = previous
                    .get(&host_id)
                    .cloned()
                    .unwrap_or_else(|| Some(String::new()));
                positions.insert(host_id.clone(), kept);
                unavailable.push(host_id);
            }
        }
    }
    let removed = forget_removed(fleet, positions);
    let pending = positions.values().any(Option::is_some);
    let mut reply = json!({
        "entries": entries,
        "truncated": more,
        "nextCursor": pending.then(|| write_cursor(positions)),
    });
    if !removed.is_empty() {
        reply["removedHosts"] = removed.into();
    }
    if !unavailable.is_empty() {
        reply["unavailableHosts"] = unavailable.into();
    }
    Ok(json_response(200, reply))
}

pub async fn events(fleet: &Fleet, request: &Request<Incoming>) -> ApiResult<Response<Body>> {
    let params = query(request);
    let previous = optional_param(&params, "cursor")
        .map(|text| read_cursor(&text))
        .transpose()?
        .unwrap_or_default();
    let limit: Vec<(String, String)> = params
        .iter()
        .filter(|(key, _)| key == "limit")
        .cloned()
        .collect();
    let starting = previous.clone();
    let answers = each(
        fleet,
        fleet.registry.hosts().to_vec(),
        move |host, after| {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            for (key, value) in &limit {
                query.append_pair(key, value);
            }
            if let Some(Some(cursor)) = starting.get(&host.record.host_id) {
                query.append_pair("cursor", cursor);
            }
            let path = format!("/v1/events?{}", query.finish());
            Box::pin(async move { get(&host, after, &path).await })
        },
    )
    .await;
    let mut positions = Positions::new();
    let mut events = Vec::new();
    let mut truncated = false;
    let mut reset = Vec::new();
    let mut gap = Vec::new();
    let mut unavailable = Vec::new();
    for (host, answer) in answers {
        let host_id = host.record.host_id.clone();
        match answer {
            Ok(page) => {
                for mut event in page["events"].as_array().cloned().unwrap_or_default() {
                    route::tag(&host_id, &mut event, "sandboxId");
                    events.push(event);
                }
                truncated |= page["truncated"].as_bool().unwrap_or(false);
                if page["reset"] == true {
                    reset.push(host_id.clone());
                }
                if page["gap"] == true {
                    gap.push(host_id.clone());
                }
                let next = page["nextCursor"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| previous.get(&host_id).cloned().flatten());
                if next.is_some() {
                    positions.insert(host_id, next);
                }
            }
            Err(_) => {
                if let Some(position) = previous.get(&host_id) {
                    positions.insert(host_id.clone(), position.clone());
                }
                unavailable.push(host_id);
            }
        }
    }
    let removed = forget_removed(fleet, &mut positions);
    let mut reply = json!({
        "events": events,
        "truncated": truncated,
        "nextCursor": (!positions.is_empty()).then(|| write_cursor(&positions)),
        "reset": !reset.is_empty(),
        "gap": !gap.is_empty(),
    });
    for (field, hosts) in [
        ("removedHosts", removed),
        ("resetHosts", reset),
        ("gapHosts", gap),
        ("unavailableHosts", unavailable),
    ] {
        if !hosts.is_empty() {
            reply[field] = hosts.into();
        }
    }
    Ok(json_response(200, reply))
}

pub async fn delete_secrets(
    fleet: &Fleet,
    request: Request<Incoming>,
) -> ApiResult<Response<Body>> {
    let body: Value = crate::http::read_json(request.into_body()).await?;
    let answers = each(
        fleet,
        fleet.registry.hosts().to_vec(),
        move |host, after| {
            let body = body.clone();
            Box::pin(async move {
                let (status, value) = call(
                    &host,
                    after,
                    Method::POST,
                    "/v1/secrets/delete",
                    Some(&body),
                )
                .await?;
                if status == 200 {
                    Ok(value)
                } else {
                    Err(ApiError::Status(
                        status,
                        value["message"].as_str().unwrap_or("").to_string(),
                    ))
                }
            })
        },
    )
    .await;
    let mut deleted = std::collections::BTreeSet::new();
    let mut failed = Vec::new();
    let mut done = Vec::new();
    for (host, answer) in answers {
        match answer {
            Ok(value) => {
                for name in value["deletedNames"].as_array().into_iter().flatten() {
                    if let Some(name) = name.as_str() {
                        deleted.insert(name.to_string());
                    }
                }
                done.push(host.record.host_id.clone());
            }
            Err(error) => {
                failed.push(json!({"hostId": host.record.host_id, "message": error.to_string()}));
            }
        }
    }
    if failed.is_empty() {
        return Ok(json_response(200, json!({"deletedNames": deleted})));
    }
    Ok(json_response(
        503,
        json!({
            "error": "host_unavailable",
            "message": format!(
                "the secrets were deleted on {} of {} hosts; repeat the call to delete them on the rest",
                done.len(),
                done.len() + failed.len()
            ),
            "deletedNames": deleted,
            "deletedOnHosts": done,
            "failedHosts": failed,
        }),
    ))
}

enum PruneFailure {
    Answered(u16, Value),
    Lost(ApiError, bool),
}

impl PruneFailure {
    fn entry(&self, host_id: &str, dry_run: bool) -> Value {
        match self {
            Self::Answered(status, body) => json!({
                "hostId": host_id,
                "status": status,
                "message": body["message"]
                    .as_str()
                    .map_or_else(|| format!("it answered {status}"), str::to_string),
            }),
            Self::Lost(error, reached) => {
                let mut entry = json!({"hostId": host_id, "message": error.to_string()});
                if *reached && !dry_run {
                    entry["message"] = format!("{error}; {MAY_HAVE_PRUNED}").into();
                    entry["mayHavePruned"] = true.into();
                }
                entry
            }
        }
    }
}

const MAY_HAVE_PRUNED: &str = "some of its stopped sandboxes may already be deleted; see its deleted events in GET /v1/events";

async fn prune_on(
    host: &Host,
    unhealthy_after: u32,
    timeout: Option<std::time::Duration>,
    path: &str,
    dry_run: bool,
) -> Result<Value, PruneFailure> {
    use http_body_util::BodyExt;
    let host_id = &host.record.host_id;
    let lost = |why: String| PruneFailure::Lost(super::upstream::unavailable(host_id, &why), true);
    let upstream = host
        .upstream(unhealthy_after)
        .map_err(|error| PruneFailure::Lost(error, false))?;
    let request = Request::post(path)
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .map_err(|error| PruneFailure::Lost(ApiError::Status(500, error.to_string()), false))?;
    let call = async {
        let response = upstream
            .send_tracked(request)
            .await
            .map_err(|failure| PruneFailure::Lost(failure.error, failure.reached))?;
        let status = response.status().as_u16();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|error| lost(format!("its answer broke off: {error}")))?
            .to_bytes();
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| lost(format!("it sent an unreadable reply (HTTP {status})")))?;
        Ok((status, value))
    };
    let guarded = host.guard(unhealthy_after, async { Ok(call.await) });
    let answered = match timeout {
        Some(timeout) => tokio::time::timeout(timeout, guarded).await.map_err(|_| {
            lost(format!(
                "the prune did not answer within {} s; prune this host alone to wait for it",
                timeout.as_secs_f32()
            ))
        })?,
        None => guarded.await,
    };
    let (status, value) = answered.map_err(|error| PruneFailure::Lost(error, true))??;
    if status != 200 {
        return Err(PruneFailure::Answered(status, value));
    }
    if !value["sandboxes"].is_array() || !value["freedBytes"].is_u64() {
        return Err(lost("it sent an unreadable prune reply".into()));
    }
    if value["dryRun"].as_bool() != Some(dry_run) {
        return Err(lost(format!(
            "it answered with dryRun {} when {dry_run} was asked",
            value["dryRun"]
        )));
    }
    Ok(value)
}

fn pruned_report(dry_run: bool, pruned: Vec<(String, Value)>, failed: Vec<Value>) -> Value {
    let mut sandboxes = Vec::new();
    let mut freed_bytes = 0u64;
    let mut hosts = Vec::new();
    for (host_id, answer) in pruned {
        let freed = answer["freedBytes"].as_u64().unwrap_or(0);
        freed_bytes = freed_bytes.saturating_add(freed);
        for mut sandbox in answer["sandboxes"].as_array().cloned().unwrap_or_default() {
            route::tag(&host_id, &mut sandbox, "id");
            sandboxes.push(sandbox);
        }
        hosts.push(json!({"hostId": host_id, "freedBytes": freed}));
    }
    let since = |sandbox: &Value| {
        sandbox["stoppedAtMs"]
            .as_u64()
            .or_else(|| sandbox["createdAtMs"].as_u64())
    };
    sandboxes.sort_by(|left, right| {
        since(left)
            .cmp(&since(right))
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
    let mut report = json!({
        "dryRun": dry_run,
        "sandboxes": sandboxes,
        "freedBytes": freed_bytes,
        "hosts": hosts,
    });
    if !failed.is_empty() {
        report["failedHosts"] = failed.into();
    }
    report
}

pub async fn prune(fleet: &Fleet, request: &Request<Incoming>) -> ApiResult<Response<Body>> {
    let params = query(request);
    let (older_than_ms, dry_run) = crate::http::prune_params(&params)?;
    let path = format!(
        "/v1/sandboxes/prune-stopped?olderThanMs={older_than_ms}{}",
        if dry_run { "&dryRun=true" } else { "" }
    );
    if let Some(host_id) = optional_param(&params, "host") {
        let host = fleet
            .registry
            .host(&host_id)
            .ok_or_else(|| ApiError::bad_request(format!("no host {host_id} in this fleet")))?;
        return Ok(
            match prune_on(&host, fleet.unhealthy_after, None, &path, dry_run).await {
                Ok(answer) => json_response(
                    200,
                    pruned_report(dry_run, vec![(host_id, answer)], Vec::new()),
                ),
                Err(PruneFailure::Answered(status, body)) => json_response(status, body),
                Err(PruneFailure::Lost(error, reached)) => {
                    let mut body = json!({"error": error.code(), "message": error.to_string()});
                    if reached && !dry_run {
                        body["message"] = format!("{error}; {MAY_HAVE_PRUNED}").into();
                        body["mayHavePruned"] = true.into();
                    }
                    json_response(error.status(), body)
                }
            },
        );
    }
    let hosts = fleet.registry.hosts().to_vec();
    let asked: Vec<String> = hosts
        .iter()
        .map(|host| host.record.host_id.clone())
        .collect();
    let answers = each(fleet, hosts, move |host, reach| {
        let path = path.clone();
        Box::pin(
            async move { prune_on(&host, reach.after, Some(reach.timeout), &path, dry_run).await },
        )
    })
    .await;
    let mut pruned = Vec::new();
    let mut failed = Vec::new();
    let mut answered = std::collections::BTreeSet::new();
    for (host, answer) in answers {
        let host_id = host.record.host_id.clone();
        answered.insert(host_id.clone());
        match answer {
            Ok(value) => pruned.push((host_id, value)),
            Err(failure) => failed.push(failure.entry(&host_id, dry_run)),
        }
    }
    for host_id in asked.iter().filter(|id| !answered.contains(*id)) {
        let lost = PruneFailure::Lost(
            super::upstream::unavailable(host_id, "the fleet lost its call to this host"),
            true,
        );
        failed.push(lost.entry(host_id, dry_run));
    }
    if !pruned.is_empty() {
        return Ok(json_response(200, pruned_report(dry_run, pruned, failed)));
    }
    let maybe = failed.iter().any(|entry| entry["mayHavePruned"] == true);
    let message = if failed.is_empty() {
        "this fleet has no hosts to prune".to_string()
    } else if maybe {
        "no host in this fleet confirmed a prune, but some may have pruned: see the deleted events in GET /v1/events of each host in failedHosts with mayHavePruned".to_string()
    } else {
        format!(
            "no host in this fleet pruned; see failedHosts for each of the {}",
            failed.len()
        )
    };
    let mut body = pruned_report(dry_run, pruned, failed);
    body["error"] = "host_unavailable".into();
    body["message"] = message.into();
    Ok(json_response(503, body))
}

const SCRAPE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const SCRAPE_LIMIT: usize = 4 << 20;
const SCRAPE_TOTAL: usize = 32 << 20;

async fn scrape(
    host: &Host,
    after: u32,
    budget: Arc<std::sync::atomic::AtomicUsize>,
) -> Result<Vec<u8>, String> {
    use http_body_util::BodyExt;
    use std::sync::atomic::Ordering;
    let upstream = host.upstream(after).map_err(|error| error.to_string())?;
    let request = Request::get("/metrics")
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .map_err(|error| error.to_string())?;
    tokio::time::timeout(SCRAPE_TIMEOUT, async {
        let response = upstream
            .send(request)
            .await
            .map_err(|error| error.to_string())?;
        if response.status() != 200 {
            return Err(format!("/metrics answered {}", response.status()));
        }
        let plain = response
            .headers()
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/plain"));
        if !plain {
            return Err("/metrics is not text/plain".into());
        }
        let mut body = response.into_body();
        let mut collected = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| error.to_string())?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            let spent = budget.fetch_add(data.len(), Ordering::Relaxed) + data.len();
            if collected.len() + data.len() > SCRAPE_LIMIT || spent > SCRAPE_TOTAL {
                return Err("/metrics is too large".into());
            }
            collected.extend_from_slice(&data);
        }
        Ok(collected)
    })
    .await
    .map_err(|_| "/metrics did not answer in time".to_string())?
}

pub async fn metrics(fleet: &Fleet) -> Response<Body> {
    use crate::metrics::{Kind, Relayed, Text};
    let hosts = fleet.registry.hosts().to_vec();
    let budget = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let answers: BTreeMap<String, Result<Vec<u8>, String>> =
        each(fleet, reachable(fleet), |host, reach| {
            let budget = budget.clone();
            Box::pin(async move { scrape(&host, reach.after, budget).await })
        })
        .await
        .into_iter()
        .map(|(host, answer)| (host.record.host_id.clone(), answer))
        .collect();
    let mut relayed = Relayed::default();
    let mut read = std::collections::BTreeSet::new();
    for (host_id, answer) in &answers {
        let added = answer
            .as_ref()
            .map_err(String::clone)
            .and_then(|bytes| std::str::from_utf8(bytes).map_err(|error| error.to_string()))
            .and_then(|text| relayed.add(text, host_id));
        if added.is_ok() {
            read.insert(host_id.as_str());
        }
    }
    let mut text = Text::default();
    text.family(
        "kumobad_fleet_info",
        Kind::Gauge,
        "Always 1; the label names this fleet's version",
    );
    text.sample(
        "kumobad_fleet_info",
        &[("version", super::health::VERSION)],
        1,
    );
    let name = "kumobad_fleet_host_state";
    text.family(
        name,
        Kind::Gauge,
        "1 for each host's current state: active, draining, unhealthy or refused",
    );
    for host in &hosts {
        let state = host.state(fleet.unhealthy_after);
        for (candidate, label) in [
            (State::Active, "active"),
            (State::Draining, "draining"),
            (State::Unhealthy, "unhealthy"),
            (State::Refused, "refused"),
        ] {
            text.sample(
                name,
                &[("host", &host.record.host_id), ("state", label)],
                u8::from(state == candidate),
            );
        }
    }
    let polled: Vec<(Arc<Host>, Value)> = reachable(fleet)
        .into_iter()
        .filter_map(|host| {
            let capacity = host.status().capacity?;
            Some((host, capacity))
        })
        .collect();
    for (name, field, help) in [
        (
            "kumobad_fleet_host_running",
            "running",
            "Running slots in use on each active or draining host, as of its last health check",
        ),
        (
            "kumobad_fleet_host_max_running",
            "maxRunning",
            "Running slots each active or draining host has, as of its last health check",
        ),
        (
            "kumobad_fleet_host_draining",
            "draining",
            "1 while an active or draining host reports a drain, as of its last health check",
        ),
    ] {
        text.family(name, Kind::Gauge, help);
        for (host, capacity) in &polled {
            let value = capacity[field]
                .as_u64()
                .or_else(|| capacity[field].as_bool().map(u64::from))
                .unwrap_or(0);
            text.sample(name, &[("host", &host.record.host_id)], value);
        }
    }
    let name = "kumobad_fleet_host_metrics_up";
    text.family(
        name,
        Kind::Gauge,
        "1 when the fleet read the host's own /metrics for this scrape",
    );
    for host in &hosts {
        let up = read.contains(host.record.host_id.as_str());
        text.sample(name, &[("host", &host.record.host_id)], u8::from(up));
    }
    let name = "kumobad_fleet_capacity_refusals_total";
    text.family(
        name,
        Kind::Counter,
        "Requests the fleet answered 429 capacity because no host had a free slot",
    );
    text.sample(
        name,
        &[],
        fleet.refused.load(std::sync::atomic::Ordering::Relaxed),
    );
    relayed.write(&mut text);
    crate::metrics::response(text)
}
