use super::{Fleet, upstream};
use crate::{
    catalog::Operation,
    http::{Body, Listener, closing, error_response, json_response, known_params, query},
    service::{ApiError, ApiResult},
};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, StreamBody};
use hyper::{Request, Response, body::Frame, body::Incoming};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};

pub fn split(id: &str) -> Option<(&str, &str)> {
    id.split_once('.')
        .filter(|(host, sandbox)| !host.is_empty() && !sandbox.is_empty())
}

pub fn join(host_id: &str, sandbox_id: &str) -> String {
    format!("{host_id}.{sandbox_id}")
}

pub fn tag(host_id: &str, value: &mut Value, field: &str) {
    if let Some(id) = value[field].as_str() {
        value[field] = join(host_id, id).into();
    }
}

pub fn fleet_only(what: &str) -> ApiError {
    ApiError::bad_request(format!("this is a kumobad fleet: {what}"))
}

impl crate::listen::Handler for Fleet {
    async fn handle(
        self: Arc<Self>,
        request: Request<Incoming>,
        listener: Listener,
    ) -> Response<Body> {
        let path = request.uri().path();
        if path == "/healthz" {
            return closing(json_response(200, json!({"ok": true})));
        }
        if path.starts_with("/v1/preview/") {
            return super::preview::forward(&self, request, listener == Listener::Browser)
                .await
                .unwrap_or_else(error_response);
        }
        if listener == Listener::Browser {
            return closing(json_response(
                404,
                json!({"error": "not_found", "message": "this listener serves previews only"}),
            ));
        }
        if !crate::http::authorized(&request, &self.tokens) {
            return closing(json_response(401, crate::http::unauthorized_body()));
        }
        if path == "/metrics" && request.method() == hyper::Method::GET {
            return super::merge::metrics(&self).await;
        }
        route(&self, request).await.unwrap_or_else(error_response)
    }
}

async fn route(fleet: &Arc<Fleet>, request: Request<Incoming>) -> ApiResult<Response<Body>> {
    if request.uri().path() == "/v1/fleet/hosts" {
        if request.method() != hyper::Method::GET {
            return Err(ApiError::Status(404, "route not found".into()));
        }
        return Ok(json_response(200, json!({"hosts": fleet.describe_hosts()})));
    }
    let Some(resolved) = crate::catalog::resolve(request.method(), request.uri().path()) else {
        return Err(ApiError::Status(404, "route not found".into()));
    };
    known_params(&query(&request), resolved.query)?;
    let id = resolved.id.unwrap_or_default();
    match resolved.operation {
        Operation::Commands => Ok(json_response(200, crate::catalog::catalog())),
        Operation::Info => Err(fleet_only("read each host's info from GET /v1/fleet/hosts")),
        Operation::Drain | Operation::Undrain => Err(fleet_only(
            "drain one host with `kumobad fleet drain <host>`",
        )),
        Operation::PruneStopped => super::merge::prune(fleet, &request).await,
        Operation::Images => Ok(super::merge::images(fleet)),
        Operation::Capacity => Ok(super::merge::capacity(fleet).await),
        Operation::List => super::merge::list(fleet, &request).await,
        Operation::AccessLog => super::merge::access_log(fleet, &request).await,
        Operation::Events => super::merge::events(fleet, &request).await,
        Operation::DeleteSecrets => super::merge::delete_secrets(fleet, request).await,
        Operation::Create => super::place::create(fleet, request, false).await,
        Operation::Run => super::place::create(fleet, request, true).await,
        Operation::Import => super::place::import(fleet, request).await,
        operation @ (Operation::Get
        | Operation::Update
        | Operation::Delete
        | Operation::Start
        | Operation::Stop
        | Operation::SetSecrets
        | Operation::Expose
        | Operation::Desktop
        | Operation::Exec
        | Operation::Shell
        | Operation::Export
        | Operation::ReadFile
        | Operation::WriteFile
        | Operation::ListFiles) => forward(fleet, request, operation, &id).await,
    }
}

async fn forward(
    fleet: &Arc<Fleet>,
    request: Request<Incoming>,
    operation: Operation,
    id: &str,
) -> ApiResult<Response<Body>> {
    let (host_id, sandbox_id) = split(id).ok_or_else(|| ApiError::sandbox_not_found(id))?;
    let host = fleet
        .registry
        .host(host_id)
        .ok_or_else(|| ApiError::Reasoned {
            status: 404,
            reason: "sandbox_not_found",
            message: format!("sandbox {id} not found: no host {host_id} in this fleet"),
        })?;
    let upstream = host.upstream(fleet.unhealthy_after)?;
    let mut request = request;
    let path = request.uri().path().replacen(
        &format!("/v1/sandboxes/{id}"),
        &format!("/v1/sandboxes/{sandbox_id}"),
        1,
    );
    let target = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    *request.uri_mut() = target
        .parse()
        .map_err(|_| ApiError::bad_request("invalid path"))?;
    request
        .headers_mut()
        .remove(hyper::header::TRANSFER_ENCODING);
    let after = fleet.unhealthy_after;
    let safe = request.method() == hyper::Method::GET;
    let client = (operation == Operation::Shell).then(|| hyper::upgrade::on(&mut request));
    let connected = std::sync::atomic::AtomicBool::new(false);
    let sent = host
        .guard(after, async {
            Ok(upstream.send_watched(request, &connected).await)
        })
        .await;
    let reached = connected.load(std::sync::atomic::Ordering::SeqCst);
    let response = match sent {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) if failure.reached && !safe => return Ok(outcome_unknown(&failure.error)),
        Ok(Err(failure)) => return Err(failure.error),
        Err(error) if reached && !safe => return Ok(outcome_unknown(&error)),
        Err(error) => return Err(error),
    };
    if let Some(client) = client {
        return Ok(upstream::splice(response, client));
    }
    let rewritten = match operation {
        Operation::Get | Operation::Update | Operation::Start | Operation::Stop => {
            rewrite_json(&host, after, response, |value| tag(host_id, value, "id")).await
        }
        Operation::Expose | Operation::Desktop => {
            rewrite_json(&host, after, response, |value| fleet.relink(host_id, value)).await
        }
        _ => return Ok(upstream::respond(response)),
    };
    match rewritten {
        Err(error) if !safe => Ok(outcome_unknown(&error)),
        other => other,
    }
}

fn outcome_unknown(error: &ApiError) -> Response<Body> {
    json_response(
        503,
        json!({
            "error": "host_unavailable",
            "reason": "outcome_unknown",
            "message": format!("{error}; the call may have taken effect on that host, so check before repeating it"),
        }),
    )
}

pub async fn rewrite_json(
    host: &super::health::Host,
    unhealthy_after: u32,
    response: Response<Incoming>,
    change: impl FnOnce(&mut Value),
) -> ApiResult<Response<Body>> {
    if !response.status().is_success() {
        return Ok(upstream::respond(response));
    }
    let status = response.status().as_u16();
    let bytes = host.collect(unhealthy_after, response.into_body()).await?;
    let mut value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::Status(502, "the host sent an unreadable reply".into()))?;
    change(&mut value);
    Ok(json_response(status, value))
}

fn tag_line(host_id: &str, line: Bytes) -> Bytes {
    if line.len() > 1024 || !line.windows(16).any(|w| w == br#""type":"sandbox""#) {
        return line;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&line) else {
        return line;
    };
    if value["type"] != "sandbox" {
        return line;
    }
    tag(host_id, &mut value, "id");
    let mut text = value.to_string();
    text.push('\n');
    Bytes::from(text)
}

pub fn tag_events(host_id: &str, response: Response<Incoming>) -> Response<Body> {
    if !response.status().is_success() {
        return upstream::respond(response);
    }
    let (parts, mut body) = response.into_parts();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let host_id = host_id.to_string();
    tokio::spawn(async move {
        let mut pending = BytesMut::new();
        while let Some(frame) = body.frame().await {
            let data = match frame {
                Ok(frame) => match frame.into_data() {
                    Ok(data) => data,
                    Err(_) => continue,
                },
                Err(error) => {
                    let _ = sender.send(Err(std::io::Error::other(error))).await;
                    return;
                }
            };
            pending.extend_from_slice(&data);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line = pending.split_to(end + 1).freeze();
                if sender.send(Ok(tag_line(&host_id, line))).await.is_err() {
                    return;
                }
            }
        }
        if !pending.is_empty() {
            let _ = sender.send(Ok(tag_line(&host_id, pending.freeze()))).await;
        }
    });
    let stream = ReceiverStream::new(receiver).map(|item| item.map(Frame::data));
    Response::from_parts(parts, BodyExt::boxed(StreamBody::new(stream)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_carry_their_host_before_the_first_dot() {
        assert_eq!(split("a1b2.6a0b-uuid"), Some(("a1b2", "6a0b-uuid")));
        assert_eq!(split("6a0b-uuid"), None);
        assert_eq!(split(".x"), None);
        assert_eq!(split("x."), None);
        assert_eq!(join("a1b2", "6a0b"), "a1b2.6a0b");
    }

    #[test]
    fn only_the_sandbox_event_of_a_run_is_tagged() {
        let tagged = tag_line(
            "h1",
            Bytes::from_static(b"{\"id\":\"s1\",\"type\":\"sandbox\"}\n"),
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&tagged).unwrap(),
            json!({"id": "h1.s1", "type": "sandbox"})
        );
        assert!(tagged.ends_with(b"\n"));
        let output =
            Bytes::from_static(b"{\"data\":\"InR5cGUiOiJzYW5kYm94Ig==\",\"type\":\"stdout\"}\n");
        assert_eq!(tag_line("h1", output.clone()), output);
        let mimic = Bytes::from_static(
            b"{\"data\":\"\\\"type\\\":\\\"sandbox\\\"\",\"type\":\"stdout\"}\n",
        );
        assert_eq!(tag_line("h1", mimic.clone()), mimic);
        let mut long = br#"{"type":"sandbox","id":""#.to_vec();
        long.extend(std::iter::repeat_n(b'a', 2048));
        long.extend_from_slice(b"\"}\n");
        let long = Bytes::from(long);
        assert_eq!(
            tag_line("h1", long.clone()),
            long,
            "only a sandbox event of kumobad's size, an id, is parsed"
        );
        let event = format!("{}\n", json!({"type": "sandbox", "id": uuid_like()}));
        assert!(event.len() < 1024);
        assert!(tag_line("h1", Bytes::from(event)).starts_with(br#"{"id":"h1."#));
    }

    fn uuid_like() -> String {
        "6a0b2c4d-1e2f-4a5b-8c9d-0e1f2a3b4c5d".into()
    }
}
