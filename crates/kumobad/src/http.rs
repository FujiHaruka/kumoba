use crate::{
    catalog::Operation,
    model::{
        CreateRequest, DeleteSecretsRequest, ExecRequest, RunRequest, SecretsRequest, UpdateRequest,
    },
    service::{ApiError, ApiResult, Service},
    stderr::Level,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::BoxBody};
use hyper::{
    Request, Response,
    body::{Frame, Incoming},
};
use kumoba::{Command, Termination};
use kumoba_protocol::MAX_DATA;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{convert::Infallible, pin::Pin, sync::Arc, task::Poll, time::Duration};
use tokio::{io::AsyncWrite, sync::mpsc};
use tokio_stream::{StreamExt, wrappers::ReceiverStream};
use tokio_util::sync::PollSender;

pub type Body = BoxBody<Bytes, std::io::Error>;
const JSON_LIMIT: usize = 1024 * 1024;

pub(crate) fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

pub(crate) fn json_response(status: u16, value: Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(full(value.to_string()))
        .expect("static response headers")
}

const CAPACITY_RETRY_SECONDS: &str = "5";

pub(crate) fn unauthorized_body() -> Value {
    json!({"error": "unauthorized", "message": "the bearer token is missing or does not match this daemon's token"})
}

pub(crate) fn error_response(error: ApiError) -> Response<Body> {
    let mut body = json!({"error": error.code(), "message": error.to_string()});
    if let Some(reason) = error.reason() {
        body["reason"] = reason.into();
    }
    let mut response = json_response(error.status(), body);
    if error.status() == 429 {
        response.headers_mut().insert(
            hyper::header::RETRY_AFTER,
            hyper::header::HeaderValue::from_static(CAPACITY_RETRY_SECONDS),
        );
    }
    response
}

fn error_event(error: &ApiError) -> Value {
    let mut event = json!({"type": "error", "error": error.code(), "message": error.to_string()});
    if let Some(reason) = error.reason() {
        event["reason"] = reason.into();
    }
    event
}

fn stream_response(content_type: &str, receiver: mpsc::Receiver<Bytes>) -> Response<Body> {
    let stream =
        ReceiverStream::new(receiver).map(|bytes| Ok::<_, std::io::Error>(Frame::data(bytes)));
    Response::builder()
        .status(200)
        .header("content-type", content_type)
        .header("cache-control", "no-store")
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .expect("static response headers")
}

pub(crate) async fn read_json<T: DeserializeOwned>(body: Incoming) -> ApiResult<T> {
    read_json_within(body, JSON_LIMIT, Duration::from_secs(30)).await
}

async fn read_json_within<T: DeserializeOwned>(
    body: Incoming,
    limit: usize,
    timeout: Duration,
) -> ApiResult<T> {
    let bytes = tokio::time::timeout(timeout, Limited::new(body, limit).collect())
        .await
        .map_err(|_| ApiError::Status(408, "request body timed out".into()))?
        .map_err(|_| ApiError::Status(413, "request body too large".into()))?
        .to_bytes();
    let bytes = if bytes.is_empty() {
        Bytes::from_static(b"{}")
    } else {
        bytes
    };
    serde_json::from_slice(&bytes).map_err(|error| ApiError::bad_request(body_error(&error)))
}

fn body_error(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let at = format!(" at line {} column {}", error.line(), error.column());
    if !matches!(error.classify(), Category::Data) {
        return format!("the request body is not valid JSON{at}");
    }
    let text = error.to_string();
    let text = text.strip_suffix(&at).unwrap_or(&text);
    let expected = text
        .rsplit_once(", expected ")
        .map(|(_, expected)| format!(", expected {expected}"))
        .unwrap_or_default();
    for prefix in ["invalid type: ", "invalid value: "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let kind = rest
                .split(['`', '"', ','])
                .next()
                .unwrap_or_default()
                .trim();
            return format!("{prefix}{kind}{expected}{at}");
        }
    }
    if text.starts_with("unknown variant ") {
        return format!("unknown variant{expected}{at}");
    }
    format!("{text}{at}")
}

pub(crate) fn query(request: &Request<Incoming>) -> Vec<(String, String)> {
    request
        .uri()
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn required_param(params: &[(String, String)], name: &str) -> ApiResult<String> {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| ApiError::bad_request(format!("missing {name}")))
}

pub(crate) fn prune_params(params: &[(String, String)]) -> ApiResult<(u64, bool)> {
    let older_than_ms = required_param(params, "olderThanMs")?
        .parse::<u64>()
        .map_err(|_| {
            ApiError::bad_request("invalid olderThanMs: expected a whole number of milliseconds")
        })?;
    let dry_run = match optional_param(params, "dryRun").as_deref() {
        None | Some("false" | "0") => false,
        Some("true" | "1") => true,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "invalid dryRun {other:?}: expected true or false"
            )));
        }
    };
    Ok((older_than_ms, dry_run))
}

pub(crate) fn known_params(
    params: &[(String, String)],
    allowed: &[crate::catalog::Param],
) -> ApiResult<()> {
    let Some((unknown, _)) = params
        .iter()
        .find(|(key, _)| !allowed.iter().any(|param| param.name == key))
    else {
        return Ok(());
    };
    let names: Vec<&str> = allowed.iter().map(|param| param.name).collect();
    Err(ApiError::bad_request(if names.is_empty() {
        format!("unknown query parameter {unknown}: this route takes none")
    } else {
        format!(
            "unknown query parameter {unknown}: this route takes {}",
            names.join(", ")
        )
    }))
}

pub(crate) fn optional_param(params: &[(String, String)], name: &str) -> Option<String> {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn millis_param(params: &[(String, String)], name: &str) -> ApiResult<Option<u64>> {
    optional_param(params, name)
        .map(|value| {
            value.parse::<u64>().map_err(|_| {
                ApiError::bad_request(format!(
                    "invalid {name} {value:?}: expected a whole number of milliseconds"
                ))
            })
        })
        .transpose()
}

pub fn authorized(request: &Request<Incoming>, tokens: &crate::tokens::Tokens) -> bool {
    request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|presented| tokens.accepts(presented.as_bytes()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    Api,
    Browser,
    Pairing(Option<std::net::IpAddr>),
}

const PAIR_LIMIT: usize = 16 * 1024;
const PAIR_BODY_TIMEOUT: Duration = Duration::from_secs(10);

fn pair_refused(status: u16, code: &str, message: impl Into<String>) -> Response<Body> {
    json_response(status, json!({"error": code, "message": message.into()}))
}

async fn pair(
    request: Request<Incoming>,
    service: Arc<Service>,
    tokens: Arc<crate::tokens::Tokens>,
    peer: crate::pairing::Peer,
) -> Response<Body> {
    use crate::pairing::Refusal;
    let Some(pairing) = service.pairing() else {
        return pair_refused(
            404,
            "not_found",
            "pairing is not set up on this host: run kumobad host init",
        );
    };
    let body = match read_json_within::<crate::pairing::PairRequest>(
        request.into_body(),
        PAIR_LIMIT,
        PAIR_BODY_TIMEOUT,
    )
    .await
    {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    let host_id = service.host_id().to_string();
    let token = tokens.current();
    let outcome = tokio::task::spawn_blocking(move || {
        pairing.pair(
            &body,
            &token,
            &host_id,
            peer,
            std::time::Instant::now(),
            crate::service::now_ms(),
        )
    })
    .await
    .unwrap_or_else(|error| Err(Refusal::Internal(error.to_string())));
    match outcome {
        Ok(paired) => {
            crate::stderr::event(
                Level::Info,
                "paired",
                json!({
                    "name": paired.name,
                    "notAfterMs": paired.not_after_ms,
                }),
            );
            json_response(
                200,
                serde_json::to_value(paired).expect("a pairing reply serializes"),
            )
        }
        Err(Refusal::Locked(wait)) => {
            let mut response = pair_refused(
                429,
                "rate_limited",
                "too many failed pairing attempts; try again later",
            );
            response.headers_mut().insert(
                hyper::header::RETRY_AFTER,
                hyper::header::HeaderValue::from(wait.as_secs().max(1)),
            );
            response
        }
        Err(Refusal::Token) => {
            crate::stderr::event(
                Level::Warn,
                "pair_refused",
                json!({"reason": "unknown, used or expired pairing token"}),
            );
            pair_refused(
                403,
                "forbidden",
                "the pairing token is unknown, used or expired: print a new code with kumobad host pair-code",
            )
        }
        Err(Refusal::Invalid(message)) => pair_refused(400, "invalid_request", message),
        Err(Refusal::Stale) => {
            crate::stderr::event(
                Level::Warn,
                "pair_refused",
                json!({"reason": "the client CA on disk is not the one kumobad has loaded"}),
            );
            pair_refused(
                503,
                "unavailable",
                "the host's client CA was replaced on disk but kumobad has not loaded it yet: send kumobad SIGHUP, then pair again with the same code",
            )
        }
        Err(Refusal::Internal(message)) => {
            crate::stderr::event(Level::Error, "pair_failed", json!({"error": message}));
            pair_refused(500, "internal", "pairing failed on the host")
        }
    }
}

pub(crate) fn closing(mut response: Response<Body>) -> Response<Body> {
    response.headers_mut().insert(
        hyper::header::CONNECTION,
        hyper::header::HeaderValue::from_static("close"),
    );
    response
}

pub struct Api {
    pub service: Arc<Service>,
    pub tokens: Arc<crate::tokens::Tokens>,
}

impl crate::listen::Handler for Api {
    async fn handle(
        self: Arc<Self>,
        request: Request<Incoming>,
        listener: Listener,
    ) -> Response<Body> {
        handle(request, self.service.clone(), self.tokens.clone(), listener)
            .await
            .unwrap_or_else(|never| match never {})
    }
}

pub async fn handle(
    request: Request<Incoming>,
    service: Arc<Service>,
    tokens: Arc<crate::tokens::Tokens>,
    listener: Listener,
) -> Result<Response<Body>, Infallible> {
    let pairing = request.method() == hyper::Method::POST && request.uri().path() == "/v1/pair";
    if matches!(listener, Listener::Pairing(_)) && !pairing {
        return Ok(closing(json_response(
            403,
            json!({"error": "forbidden", "message": "this connection has no client certificate, so it may only call POST /v1/pair"}),
        )));
    }
    if pairing && listener != Listener::Browser {
        let peer = match listener {
            Listener::Pairing(peer) => peer,
            Listener::Api | Listener::Browser => None,
        };
        return Ok(closing(pair(request, service, tokens, peer).await));
    }
    if request.uri().path() == "/healthz" {
        return Ok(closing(json_response(200, json!({"ok": true}))));
    }
    if request.uri().path().starts_with("/v1/preview/") {
        let response = preview(request, service, listener == Listener::Browser)
            .await
            .unwrap_or_else(error_response);
        return Ok(if response.status() == 403 {
            closing(response)
        } else {
            response
        });
    }
    if listener == Listener::Browser {
        return Ok(closing(json_response(
            404,
            json!({"error": "not_found", "message": "this listener serves previews only"}),
        )));
    }
    if !authorized(&request, &tokens) {
        return Ok(closing(json_response(401, unauthorized_body())));
    }
    if request.uri().path() == "/metrics" && request.method() == hyper::Method::GET {
        return Ok(crate::metrics::response(
            crate::metrics::host(&service).await,
        ));
    }
    let response = route(request, service.clone())
        .await
        .unwrap_or_else(error_response);
    if response.status() == 429 {
        service.metrics.refused();
    }
    Ok(response)
}

async fn detached<T, F>(
    service: Arc<Service>,
    operation: impl FnOnce(Arc<Service>) -> F,
) -> ApiResult<T>
where
    T: Send + 'static,
    F: Future<Output = ApiResult<T>> + Send + 'static,
{
    tokio::spawn(operation(service))
        .await
        .map_err(|error| ApiError::Io(std::io::Error::other(error)))?
}

async fn route(mut request: Request<Incoming>, service: Arc<Service>) -> ApiResult<Response<Body>> {
    let Some(resolved) = crate::catalog::resolve(request.method(), request.uri().path()) else {
        return Err(ApiError::Status(404, "route not found".into()));
    };
    known_params(&query(&request), resolved.query)?;
    let id = resolved.id.unwrap_or_default();
    match resolved.operation {
        Operation::Commands => Ok(json_response(200, crate::catalog::catalog())),
        Operation::Images => Ok(json_response(200, json!({"images": service.image_names()}))),
        Operation::Capacity => {
            let mut value = capacity(
                service.runtime.capacity(),
                service.max_running_source(),
                service.drain(),
            );
            if let Some(disk) = service.disk().await {
                value["disk"] = json!(disk);
            }
            Ok(json_response(200, value))
        }
        Operation::PruneStopped => {
            let params = query(&request);
            let (older_than_ms, dry_run) = prune_params(&params)?;
            if let Some(host) = optional_param(&params, "host")
                && host != service.host_id()
            {
                return Err(ApiError::bad_request(format!(
                    "this is host {}, not {host}",
                    service.host_id()
                )));
            }
            let pruning = service.clone();
            let pruned =
                tokio::spawn(async move { pruning.prune_stopped(older_than_ms, dry_run).await })
                    .await
                    .map_err(|error| {
                        ApiError::Status(500, format!("the prune failed: {error}"))
                    })??;
            Ok(json_response(
                200,
                serde_json::to_value(pruned).expect("pruned serializes"),
            ))
        }
        Operation::Drain => {
            let strict = match optional_param(&query(&request), "strict").as_deref() {
                None | Some("false" | "0") => false,
                Some("true" | "1") => true,
                Some(other) => {
                    return Err(ApiError::bad_request(format!(
                        "invalid strict {other:?}: expected true or false"
                    )));
                }
            };
            service.set_drain(crate::service::Drain::On { strict });
            Ok(json_response(
                200,
                json!({"draining": true, "strict": strict}),
            ))
        }
        Operation::Undrain => {
            service.set_drain(crate::service::Drain::Off);
            Ok(json_response(200, json!({"draining": false})))
        }
        Operation::Info => {
            let mut info = service.info();
            info.disk = service.disk().await;
            Ok(json_response(
                200,
                serde_json::to_value(info).expect("info serializes"),
            ))
        }
        Operation::AccessLog => {
            let params = query(&request);
            let now = crate::service::now_ms();
            let number = |name: &str, default: u64| -> ApiResult<u64> {
                optional_param(&params, name)
                    .map(|value| {
                        value
                            .parse()
                            .map_err(|_| ApiError::Status(400, format!("invalid {name}")))
                    })
                    .unwrap_or(Ok(default))
            };
            let since_ms = number("sinceMs", now.saturating_sub(2 * 3_600_000))?;
            let until_ms = number("untilMs", now)?;
            let limit = usize::try_from(number("limit", 10_000)?).unwrap_or(usize::MAX);
            let cursor = optional_param(&params, "cursor")
                .map(|value| {
                    crate::access_log::Cursor::parse(&value).ok_or_else(ApiError::invalid_cursor)
                })
                .transpose()?;
            let page = service
                .access_entries(since_ms, until_ms, limit, cursor)
                .await?;
            Ok(json_response(
                200,
                json!({
                    "entries": page.entries,
                    "truncated": page.truncated,
                    "nextCursor": page.next_cursor.map(|cursor| cursor.to_string()),
                }),
            ))
        }
        Operation::Events => {
            let params = query(&request);
            let limit = optional_param(&params, "limit")
                .map(|value| {
                    value
                        .parse::<usize>()
                        .map_err(|_| ApiError::bad_request("invalid limit"))
                })
                .transpose()?
                .unwrap_or(crate::events::DEFAULT_PAGE);
            let cursor = optional_param(&params, "cursor")
                .map(|value| {
                    crate::events::EventCursor::parse(&value).ok_or_else(ApiError::invalid_cursor)
                })
                .transpose()?;
            let page = service.events_page(cursor, limit).await?;
            Ok(json_response(
                200,
                json!({
                    "events": page.events,
                    "truncated": page.truncated,
                    "nextCursor": page.next_cursor.map(|cursor| cursor.to_string()),
                    "reset": page.reset,
                    "gap": page.gap,
                }),
            ))
        }
        Operation::Create => {
            let body: CreateRequest = read_json(request.into_body()).await?;
            if body.start {
                return launch(service, body, false, |_, summary| async move {
                    Ok(json_response(200, serde_json::to_value(summary).unwrap()))
                })
                .await;
            }
            if body.wait_ms > 0 {
                return Err(ApiError::bad_request("waitMs needs start"));
            }
            let (reply, response) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                if let Err(Ok(summary)) = reply.send(service.create(body, false).await) {
                    discard(&service, &summary.meta.id, false).await;
                }
            });
            let summary = response
                .await
                .map_err(|error| ApiError::Io(std::io::Error::other(error)))??;
            Ok(json_response(200, serde_json::to_value(summary).unwrap()))
        }
        Operation::List => {
            let params = query(&request);
            let limit = optional_param(&params, "limit")
                .map(|value| {
                    value.parse::<usize>().map_err(|_| {
                        ApiError::bad_request(format!(
                            "invalid limit {value:?}: expected a whole number of 0 or more"
                        ))
                    })
                })
                .transpose()?
                .unwrap_or(1000);
            let filter = crate::model::label_filter(
                params
                    .iter()
                    .filter(|(key, _)| key == "label")
                    .map(|(_, value)| value.as_str()),
            )
            .map_err(ApiError::bad_request)?;
            let idle = match optional_param(&params, "idle").as_deref() {
                None | Some("false") => false,
                Some("true") => true,
                Some(other) => {
                    return Err(ApiError::bad_request(format!(
                        "invalid idle {other:?}: expected true or false"
                    )));
                }
            };
            let idle_for_ms = millis_param(&params, "idleForMs")?;
            if idle_for_ms.is_some() && !idle {
                return Err(ApiError::bad_request("idleForMs needs idle=true"));
            }
            let idle_ms = idle.then(|| idle_for_ms.unwrap_or(0));
            let (sandboxes, truncated) = service.list(&filter, idle_ms, limit).await?;
            Ok(json_response(
                200,
                json!({"sandboxes": sandboxes, "truncated": truncated}),
            ))
        }
        Operation::Get => {
            let entry = service.entry(&id).await?;
            Ok(json_response(
                200,
                serde_json::to_value(service.summary(&entry)?).unwrap(),
            ))
        }
        Operation::Update => {
            let body: UpdateRequest = read_json(request.into_body()).await?;
            Ok(json_response(
                200,
                serde_json::to_value(service.update(&id, body).await?).unwrap(),
            ))
        }
        Operation::Delete => {
            let unchanged = optional_param(&query(&request), "ifStoppedAtMs")
                .map(|value| {
                    value.parse::<u64>().map_err(|_| {
                        ApiError::bad_request("invalid ifStoppedAtMs: expected a whole number")
                    })
                })
                .transpose()?;
            detached(service, move |service| async move {
                match unchanged {
                    Some(stopped_at_ms) => service.delete_unchanged(&id, stopped_at_ms).await,
                    None => service.delete(&id).await,
                }
            })
            .await?;
            Ok(json_response(200, json!({"deleted": true})))
        }
        Operation::Start => Ok(json_response(
            200,
            serde_json::to_value(service.start(&id).await?).unwrap(),
        )),
        Operation::Stop => {
            let idle_ms = millis_param(&query(&request), "ifIdleForMs")?;
            let summary = detached(service, move |service| async move {
                match idle_ms {
                    Some(idle_ms) => service.stop_if_idle(&id, idle_ms).await,
                    None => service.stop(&id).await,
                }
            })
            .await?;
            Ok(json_response(200, serde_json::to_value(summary).unwrap()))
        }
        Operation::SetSecrets => {
            let body: SecretsRequest = read_json(request.into_body()).await?;
            let mounted = service.put_secrets(&id, body.secrets).await?;
            Ok(json_response(200, json!({"mountedEnvVars": mounted})))
        }
        Operation::DeleteSecrets => {
            let body: DeleteSecretsRequest = read_json(request.into_body()).await?;
            let deleted = service.delete_secrets(&body.names).await?;
            Ok(json_response(200, json!({"deletedNames": deleted})))
        }
        Operation::Expose => {
            let body: crate::model::PreviewRequest = read_json(request.into_body()).await?;
            service.entry(&id).await?.touch();
            let exp_ms =
                crate::service::now_ms() + u64::from(body.ttl_seconds.clamp(1, 3600)) * 1000;
            let token = service.preview_key.sign(&crate::preview::PreviewClaims {
                sandbox_id: id,
                port: body.port,
                exp_ms,
                host_view: false,
                view: false,
                access: crate::preview::Access::Control,
            });
            let path = format!("/v1/preview/{token}/");
            Ok(json_response(
                200,
                json!({"url": service.public_link(&path), "path": path, "expiresAtMs": exp_ms}),
            ))
        }
        Operation::Desktop => {
            let body: crate::model::DesktopRequest = read_json(request.into_body()).await?;
            desktop(&service, id, body).await
        }
        Operation::Exec => {
            let body: ExecRequest = read_json(request.into_body()).await?;
            exec(service, &id, body, false).await
        }
        Operation::Run => {
            let body: RunRequest = read_json(request.into_body()).await?;
            run(service, body).await
        }
        Operation::Shell => {
            let upgrading = request
                .headers()
                .get(hyper::header::UPGRADE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.eq_ignore_ascii_case(crate::terminal::PROTOCOL));
            if !upgrading {
                return Err(ApiError::Status(
                    426,
                    "shell is interactive: use the kumoba CLI 0.3 or later, or upgrade the connection to kumoba-shell.v1".into(),
                ));
            }
            let upgrade = hyper::upgrade::on(&mut request);
            let body: crate::model::ShellRequest = read_json(request.into_body()).await?;
            shell(service, id, body, upgrade).await
        }
        Operation::ReadFile => {
            let params = query(&request);
            let user = optional_param(&params, "user");
            download(service, &id, &required_param(&params, "path")?, user).await
        }
        Operation::WriteFile => {
            let params = query(&request);
            let path = required_param(&params, "path")?;
            let user = optional_param(&params, "user");
            upload(service, &id, &path, user.as_deref(), request.into_body()).await
        }
        Operation::Export => export(service, &id).await,
        Operation::Import => {
            let moved_from = optional_param(&query(&request), "movedFrom");
            let (reader, draining) = body_reader(request.into_body());
            match service.import(reader, moved_from).await {
                Ok(summary) => Ok(json_response(200, serde_json::to_value(summary).unwrap())),
                Err(error) => {
                    let _ = tokio::time::timeout(UPLOAD_IDLE, draining).await;
                    Ok(closing(error_response(error)))
                }
            }
        }
        Operation::ListFiles => {
            let params = query(&request);
            let (_operation, agent, _) = service.running_agent(&id, None, false).await?;
            let user = optional_param(&params, "user");
            let entries = agent
                .list(&required_param(&params, "path")?, user.as_deref())
                .await?;
            Ok(json_response(200, json!({"entries": entries})))
        }
    }
}

const PATH_LOOKUP: &str = "/usr/bin/env";

async fn shell(
    service: Arc<Service>,
    id: String,
    body: crate::model::ShellRequest,
    upgrade: hyper::upgrade::OnUpgrade,
) -> ApiResult<Response<Body>> {
    let login = body.argv.is_empty();
    let (program, args) = match body.argv.split_first() {
        None => ("/bin/sh".to_string(), Vec::new()),
        Some((program, args)) if program.starts_with('/') => (program.clone(), args.to_vec()),
        Some(_) => (PATH_LOOKUP.to_string(), body.argv.clone()),
    };
    let mut command = Command::new(program)
        .args(args)
        .timeout(Duration::from_secs(3600));
    for (name, value) in body.env {
        command = command.env(name, value);
    }
    if let Some(cwd) = body.cwd {
        command = command.cwd(kumoba::GuestPath::new(cwd)?);
    }
    if let Some(user) = body.user {
        command = command.user(user);
    }
    let entry = service.entry(&id).await?;
    if !service.supports_shell(&entry).await {
        return Err(ApiError::Status(
            422,
            "this sandbox's image has no shell support; boot it from an image of kumoba 0.3 or later"
                .into(),
        ));
    }
    let (operation, agent, command) = service.running_agent(&id, Some(command), false).await?;
    let (mut sender, mut receiver) = agent
        .shell(
            command.expect("prepared command"),
            body.rows,
            body.cols,
            login,
        )
        .await?;
    tokio::spawn(async move {
        let _operation = operation;
        let Ok(upgraded) = upgrade.await else {
            return;
        };
        let (mut client_reader, mut client_writer) =
            tokio::io::split(hyper_util::rt::TokioIo::new(upgraded));
        let from_client = async {
            while let Ok(Some(frame)) = crate::terminal::read_frame(&mut client_reader).await {
                let input = match frame {
                    crate::terminal::Frame::Data(data) => {
                        kumoba::ShellInput::Data(STANDARD.encode(data))
                    }
                    crate::terminal::Frame::Resize { rows, cols } => {
                        kumoba::ShellInput::Resize { rows, cols }
                    }
                    crate::terminal::Frame::Eof => kumoba::ShellInput::Eof,
                    crate::terminal::Frame::Exit(_) => break,
                };
                if sender.send(&input).await.is_err() {
                    break;
                }
            }
        };
        let to_client = async {
            loop {
                let frame = match receiver.next().await {
                    Ok(Some(kumoba::ShellOutput::Data(data))) => match STANDARD.decode(data) {
                        Ok(bytes) => crate::terminal::Frame::Data(bytes),
                        Err(_) => break,
                    },
                    Ok(Some(kumoba::ShellOutput::Exit { code, signal })) => {
                        let status = code.or(signal.map(|signal| 128 + signal)).unwrap_or(1);
                        let _ = crate::terminal::write_frame(
                            &mut client_writer,
                            &crate::terminal::Frame::Exit(status),
                        )
                        .await;
                        break;
                    }
                    Ok(None) | Err(_) => break,
                };
                if crate::terminal::write_frame(&mut client_writer, &frame)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        };
        tokio::select! {
            () = from_client => {}
            () = to_client => {}
        }
    });
    Response::builder()
        .status(101)
        .header(hyper::header::CONNECTION, "upgrade")
        .header(hyper::header::UPGRADE, crate::terminal::PROTOCOL)
        .body(full(Bytes::new()))
        .map_err(|error| ApiError::Status(500, error.to_string()))
}
const DESKTOP_HELPER: &str = "/usr/local/bin/kumoba-desktop";
const DESKTOP_VNC_PORT: u16 = 6080;
const DESKTOP_STREAM_PORT: u16 = 6090;

const STREAM_VIEW: (u16, &str) = (DESKTOP_STREAM_PORT, "stream");
const VNC_VIEW: (u16, &str) = (DESKTOP_VNC_PORT, "vnc");

const VIEW_TOKENS_ENV: &str = "KUMOBA_DESKTOP_VIEW_TOKENS";

fn helper_tokens(tokens: &crate::preview::ViewTokens) -> (&'static str, &'static str, String) {
    (
        VIEW_TOKENS_ENV,
        "stdin",
        format!("{}\n{}\n", tokens.control, tokens.watch),
    )
}

fn offers_watch(view: (u16, &str), processes: &Value) -> bool {
    view == STREAM_VIEW && processes.get("watch").and_then(Value::as_bool) == Some(true)
}

const ENGINE_PATHS: [&str; 5] = ["", "index.html", "viewer.js", "view.js", "stream"];

fn watch_may_ask(
    claims: &crate::preview::PreviewClaims,
    method: &hyper::Method,
    rest: &str,
) -> bool {
    (claims.host_view || claims.view)
        && method == hyper::Method::GET
        && ENGINE_PATHS.contains(&rest)
}

fn forwarded_target(
    key: &crate::preview::PreviewKey,
    claims: &crate::preview::PreviewClaims,
    guest_stream: bool,
    rest: &str,
    query: Option<&str>,
) -> String {
    let engine = match claims.access {
        crate::preview::Access::Watch => claims.host_view || claims.view,
        crate::preview::Access::Control => claims.host_view || claims.view || guest_stream,
    };
    if !engine {
        return match query {
            Some(query) => format!("/{rest}?{query}"),
            None => format!("/{rest}"),
        };
    }
    let tokens = key.view_tokens(&claims.sandbox_id);
    format!(
        "/{rest}?{}",
        with_view_token(query, tokens.for_access(claims.access))
    )
}

fn with_view_token(query: Option<&str>, token: &str) -> String {
    query
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("token="))
        .chain(std::iter::once(format!("token={token}").as_str()))
        .collect::<Vec<_>>()
        .join("&")
}

fn grants_watch(head: &str) -> bool {
    head.split("\r\n").skip(1).any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("x-kumoba-access") && value.trim() == "watch"
        })
    })
}

async fn grants_watching(mut engine: tokio::net::UnixStream, watch: &str) -> bool {
    use tokio::io::AsyncWriteExt;
    let probe = format!(
        "GET /?token={watch} HTTP/1.1\r\nhost: 127.0.0.1:{DESKTOP_STREAM_PORT}\r\nconnection: close\r\n\r\n"
    );
    let answer = tokio::time::timeout(Duration::from_secs(5), async {
        engine.write_all(probe.as_bytes()).await?;
        read_head(&mut engine).await
    })
    .await;
    answer
        .is_ok_and(|head| head.is_ok_and(|(head, _)| grants_watch(&String::from_utf8_lossy(&head))))
}

fn desktop_view(requested: crate::model::DesktopViewer, processes: &Value) -> (u16, &'static str) {
    let running = processes.get("view").and_then(Value::as_bool) == Some(true);
    if requested == crate::model::DesktopViewer::Stream && running {
        STREAM_VIEW
    } else {
        VNC_VIEW
    }
}

async fn listening(agent: &kumoba::Agent, port: u16, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if agent.connect(port).await.is_ok() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

struct DesktopLink<'a> {
    view: (u16, &'a str),
    host_view: bool,
    watch: bool,
    ttl_seconds: u32,
    processes: &'a Value,
}

fn desktop_link(service: &Service, id: &str, link: DesktopLink<'_>) -> Response<Body> {
    let DesktopLink {
        view,
        host_view,
        watch,
        ttl_seconds,
        processes,
    } = link;
    let (port, name) = view;
    let exp_ms = crate::service::now_ms() + u64::from(ttl_seconds.clamp(1, 3600)) * 1000;
    let path = |access| {
        let token = service.preview_key.sign(&crate::preview::PreviewClaims {
            sandbox_id: id.to_string(),
            port,
            exp_ms,
            host_view,
            view: view == STREAM_VIEW,
            access,
        });
        format!("/v1/preview/{token}/")
    };
    let base = path(crate::preview::Access::Control);
    let viewer = if view == VNC_VIEW {
        format!(
            "{base}vnc.html?autoconnect=1&resize=remote&path={}",
            url::form_urlencoded::byte_serialize(base.trim_start_matches('/').as_bytes())
                .collect::<String>()
        )
    } else {
        base
    };
    let mut body = json!({
        "url": service.public_link(&viewer),
        "path": viewer,
        "expiresAtMs": exp_ms,
        "processes": processes,
        "viewer": name,
    });
    if watch && view == STREAM_VIEW {
        let watch = path(crate::preview::Access::Watch);
        body["watchUrl"] = json!(service.public_link(&watch));
        body["watchPath"] = json!(watch);
    }
    json_response(200, body)
}

async fn desktop(
    service: &Service,
    id: String,
    body: crate::model::DesktopRequest,
) -> ApiResult<Response<Body>> {
    if let Some((_operation, live)) = service.live_view(&id).await? {
        let tokens = service.preview_key.view_tokens(&id);
        let watch = match tokio::net::UnixStream::connect(&live).await {
            Ok(engine) => grants_watching(engine, &tokens.watch).await,
            Err(_) => false,
        };
        return Ok(desktop_link(
            service,
            &id,
            DesktopLink {
                view: STREAM_VIEW,
                host_view: true,
                watch,
                ttl_seconds: body.ttl_seconds,
                processes: &json!({"view": true}),
            },
        ));
    }
    let mut command = Command::new(DESKTOP_HELPER)
        .arg("start")
        .timeout(Duration::from_secs(90))
        .output_limit(64 * 1024);
    if body.viewer == crate::model::DesktopViewer::Stream {
        let (name, value, input) = helper_tokens(&service.preview_key.view_tokens(&id));
        command = command.env(name, value).stdin(input);
    }
    if let Some(user) = body.user {
        command = command.user(user);
    }
    let (_operation, agent, command) = service.running_agent(&id, Some(command), false).await?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let no_desktop = |detail: String| {
        ApiError::Status(
            422,
            format!("the desktop did not start; this image may not include one ({detail})"),
        )
    };
    let summary = agent
        .exec_streamed(command.expect("prepared command"), &mut stdout, &mut stderr)
        .await
        .map_err(|error| no_desktop(error.to_string()))?;
    if !matches!(summary.termination, Termination::Exited(0)) {
        let detail = String::from_utf8_lossy(if stderr.is_empty() { &stdout } else { &stderr })
            .trim()
            .to_string();
        return Err(no_desktop(detail));
    }
    let processes = String::from_utf8_lossy(&stdout)
        .lines()
        .last()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .unwrap_or(Value::Null);
    let mut view = desktop_view(body.viewer, &processes);
    if view == STREAM_VIEW && !listening(&agent, view.0, Duration::from_secs(10)).await {
        view = VNC_VIEW;
    }
    let (port, name) = view;
    if !listening(&agent, port, Duration::from_secs(30)).await {
        return Err(no_desktop(format!(
            "the {name} live view did not start listening"
        )));
    }
    Ok(desktop_link(
        service,
        &id,
        DesktopLink {
            view,
            host_view: false,
            watch: offers_watch(view, &processes),
            ttl_seconds: body.ttl_seconds,
            processes: &processes,
        },
    ))
}

async fn run(service: Arc<Service>, body: RunRequest) -> ApiResult<Response<Body>> {
    let (create, exec_request) = body.split();
    launch(service, create, true, |service, summary| async move {
        exec(service, &summary.meta.id, exec_request, true).await
    })
    .await
}

fn capacity(
    capacity: kumoba::Capacity,
    source: crate::max_running::Source,
    drain: crate::service::Drain,
) -> Value {
    let mut value = json!({
        "running": capacity.running,
        "maxRunning": capacity.max_running,
        "maxRunningSource": source,
        "memoryMibInUse": capacity.memory_mib_in_use,
        "draining": drain.is_on(),
        "drainStrict": drain.is_strict(),
    });
    if let Some(budget) = capacity.memory_mib_budget {
        value["memoryMibBudget"] = budget.into();
    }
    if cfg!(target_os = "macos") {
        value["macosRunning"] = capacity.macos_running.into();
        value["macosMaxRunning"] = capacity.macos_max_running.into();
    }
    value
}

async fn launch<F, Fut>(
    service: Arc<Service>,
    create: CreateRequest,
    ephemeral: bool,
    then: F,
) -> ApiResult<Response<Body>>
where
    F: FnOnce(Arc<Service>, crate::model::Summary) -> Fut + Send + 'static,
    Fut: Future<Output = ApiResult<Response<Body>>> + Send,
{
    let (mut reply, response) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let reserved = tokio::select! {
            reserved = service.reserve(&create) => reserved,
            () = reply.closed() => return,
        };
        let reservation = match reserved {
            Ok(reservation) => reservation,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let creating = service.create(create, true);
        tokio::pin!(creating);
        let created = tokio::select! {
            created = &mut creating => created,
            () = reply.closed() => {
                drop(reservation);
                if let Ok(summary) = creating.await {
                    discard(&service, &summary.meta.id, ephemeral).await;
                }
                return;
            }
        };
        let id = match created {
            Ok(summary) => summary.meta.id,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let started = tokio::select! {
            started = async {
                let _running = if ephemeral {
                    Some(service.operation(&id).await?)
                } else {
                    None
                };
                let mut summary = service.start_reserved(&id, reservation).await?;
                summary.meta.ephemeral = ephemeral;
                then(service.clone(), summary).await
            } => Some(started),
            () = reply.closed() => None,
        };
        match started {
            Some(Ok(response)) => deliver(&service, reply, response, &id, ephemeral).await,
            Some(Err(mut error)) => {
                discard(&service, &id, ephemeral).await;
                if let ApiError::Sandbox(kumoba::Error::BootFailed(failure)) = &mut error {
                    failure.forget_removed_log();
                }
                let _ = reply.send(Err(error));
            }
            None => discard(&service, &id, ephemeral).await,
        }
    });
    response.await.unwrap_or_else(|_| {
        Err(ApiError::Status(
            500,
            "the sandbox stopped starting unexpectedly".into(),
        ))
    })
}

type Reply = tokio::sync::oneshot::Sender<ApiResult<Response<Body>>>;

async fn deliver(
    service: &Service,
    reply: Reply,
    response: Response<Body>,
    id: &str,
    ephemeral: bool,
) {
    if ephemeral {
        let _ = reply.send(Ok(response));
        return;
    }
    if reply.send(Ok(response)).is_err() {
        discard(service, id, ephemeral).await;
    } else if let Err(error) = service.keep(id).await {
        crate::service::log("create_keep_failed", id, Some(error));
    }
}

async fn discard(service: &Service, id: &str, ephemeral: bool) {
    if let Err(error) = service.delete(id).await {
        let event = if ephemeral {
            "run_delete_failed"
        } else {
            "create_delete_failed"
        };
        crate::service::log(event, id, Some(error));
    }
}

struct EventWriter {
    sender: PollSender<Bytes>,
    kind: &'static str,
}

impl AsyncWrite for EventWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.sender.poll_reserve(context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(_)) => Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into())),
            Poll::Ready(Ok(())) => {
                let mut line =
                    json!({"type": self.kind, "data": STANDARD.encode(data)}).to_string();
                line.push('\n');
                match self.sender.send_item(Bytes::from(line)) {
                    Ok(()) => Poll::Ready(Ok(data.len())),
                    Err(_) => Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into())),
                }
            }
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

async fn exec(
    service: Arc<Service>,
    id: &str,
    body: ExecRequest,
    ephemeral: bool,
) -> ApiResult<Response<Body>> {
    let Some((program, args)) = body.argv.split_first() else {
        return Err(ApiError::bad_request("argv must not be empty"));
    };
    let (program, args) = if program.starts_with('/') {
        (program.clone(), args.to_vec())
    } else {
        (PATH_LOOKUP.to_string(), body.argv.clone())
    };
    let mut command = Command::new(program)
        .args(args)
        .timeout(Duration::from_millis(body.timeout_ms))
        .output_limit(kumoba_protocol::MAX_OUTPUT_LIMIT);
    for (name, value) in body.env {
        command = command.env(name, value);
    }
    if let Some(cwd) = body.cwd {
        command = command.cwd(kumoba::GuestPath::new(cwd)?);
    }
    if let Some(user) = body.user {
        command = command.user(user);
    }
    let (operation, agent, command) = service.running_agent(id, Some(command), false).await?;
    let command = command.expect("prepared command");
    let (sender, receiver) = mpsc::channel::<Bytes>(32);
    let id = id.to_string();
    if ephemeral {
        let mut line = json!({"type": "sandbox", "id": id}).to_string();
        line.push('\n');
        let _ = sender.try_send(Bytes::from(line));
    }
    tokio::spawn(async move {
        let mut stdout = EventWriter {
            sender: PollSender::new(sender.clone()),
            kind: "stdout",
        };
        let mut stderr = EventWriter {
            sender: PollSender::new(sender.clone()),
            kind: "stderr",
        };
        let result = tokio::select! {
            result = agent.exec_streamed(command, &mut stdout, &mut stderr) => Some(result),
            () = sender.closed() => None,
        };
        drop(operation);
        let event = result.map(|result| match result {
            Ok(summary) => match summary.termination {
                Termination::Exited(code) => {
                    json!({"type": "exit", "exitCode": code, "timedOut": false})
                }
                Termination::Signaled(signal) => {
                    json!({"type": "exit", "exitCode": 128 + signal, "signal": signal, "timedOut": false})
                }
                Termination::TimedOut => {
                    json!({"type": "exit", "exitCode": null, "timedOut": true})
                }
            },
            Err(error) => error_event(&ApiError::Sandbox(error)),
        });
        if ephemeral && let Err(error) = service.delete(&id).await {
            crate::service::log("run_delete_failed", &id, Some(error));
        }
        if let Some(event) = event {
            let mut line = event.to_string();
            line.push('\n');
            let _ = sender.send(Bytes::from(line)).await;
        }
    });
    Ok(stream_response("application/x-ndjson", receiver))
}

async fn download(
    service: Arc<Service>,
    id: &str,
    path: &str,
    user: Option<String>,
) -> ApiResult<Response<Body>> {
    let (operation, agent, _) = service.running_agent(id, None, false).await?;
    let mut first = agent.read_at(path, 0, MAX_DATA, user.as_deref()).await?;
    let path = path.to_string();
    let (sender, receiver) = mpsc::channel::<Bytes>(4);
    let size = first.size;
    first.data.truncate(remaining(size, 0));
    tokio::spawn(async move {
        let _operation = operation;
        let mut offset = first.data.len() as u64;
        if sender.send(Bytes::from(first.data)).await.is_err() {
            return;
        }
        while offset < size {
            match agent
                .read_at(&path, offset, MAX_DATA, user.as_deref())
                .await
            {
                Ok(mut chunk) if !chunk.data.is_empty() => {
                    chunk.data.truncate(remaining(size, offset));
                    offset += chunk.data.len() as u64;
                    if sender.send(Bytes::from(chunk.data)).await.is_err() {
                        return;
                    }
                }
                _ => return,
            }
        }
    });
    Ok(sized_stream_response(size, receiver))
}

pub const ARCHIVE_TYPE: &str = "application/vnd.kumoba.sandbox";

async fn export(service: Arc<Service>, id: &str) -> ApiResult<Response<Body>> {
    let (mut export, operation, stopped_at_ms) = service.export(id).await?;
    let length = export.len();
    let (sender, receiver) = mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::spawn(async move {
        let _operation = operation;
        while let Some(chunk) = export.next().await {
            if !matches!(
                tokio::time::timeout(UPLOAD_IDLE, sender.send(chunk)).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
    });
    let stream = ReceiverStream::new(receiver).map(|item| item.map(Frame::data));
    Ok(Response::builder()
        .status(200)
        .header("content-type", ARCHIVE_TYPE)
        .header("content-length", length)
        .header("x-file-size", length)
        .header(STOP_MARKER, stopped_at_ms)
        .header(
            "content-disposition",
            format!("attachment; filename=\"{id}.kumoba\""),
        )
        .header("cache-control", "no-store")
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .expect("static response headers"))
}

pub(crate) async fn refuse_upload(mut body: Incoming, error: ApiError) -> Response<Body> {
    let mut discarded = 0u64;
    while discarded < REFUSED_BODY_DRAIN {
        match tokio::time::timeout(UPLOAD_IDLE, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    discarded += data.len() as u64;
                }
            }
            _ => break,
        }
    }
    closing(error_response(error))
}

pub const STOP_MARKER: &str = "kumoba-stopped-at-ms";
const REFUSED_BODY_DRAIN: u64 = 64 * 1024 * 1024;

fn body_reader(
    mut body: Incoming,
) -> (
    impl tokio::io::AsyncRead + Unpin,
    tokio::task::JoinHandle<()>,
) {
    let (sender, receiver) = mpsc::channel::<std::io::Result<Bytes>>(4);
    let task = tokio::spawn(async move {
        let mut forwarding = true;
        let mut discarded = 0u64;
        loop {
            let item = match tokio::time::timeout(UPLOAD_IDLE, body.frame()).await {
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body timed out",
                )),
                Ok(None) => return,
                Ok(Some(Err(error))) => Err(std::io::Error::other(error)),
                Ok(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => Ok(data),
                    Err(_) => continue,
                },
            };
            if !forwarding {
                match item {
                    Ok(data) if discarded < REFUSED_BODY_DRAIN => {
                        discarded += data.len() as u64;
                        continue;
                    }
                    _ => return,
                }
            }
            let failed = item.is_err();
            if failed {
                let _ = sender.send(item).await;
                return;
            }
            if sender.send(item).await.is_err() {
                forwarding = false;
            }
        }
    });
    (
        tokio_util::io::StreamReader::new(ReceiverStream::new(receiver)),
        task,
    )
}

fn remaining(size: u64, offset: u64) -> usize {
    usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX)
}

fn sized_stream_response(size: u64, receiver: mpsc::Receiver<Bytes>) -> Response<Body> {
    let mut response = stream_response("application/octet-stream", receiver);
    let headers = response.headers_mut();
    headers.insert(hyper::header::CONTENT_LENGTH, size.into());
    headers.insert("x-file-size", size.into());
    response
}

const UPLOAD_IDLE: Duration = Duration::from_secs(60);
const UPLOAD_KEEPALIVE: Duration = Duration::from_secs(30);

async fn upload(
    service: Arc<Service>,
    id: &str,
    path: &str,
    user: Option<&str>,
    mut body: Incoming,
) -> ApiResult<Response<Body>> {
    let (operation, agent, _) = service.running_agent(id, None, false).await?;
    let _slot = operation.entry().upload_slot().await;
    let mut upload = None;
    let mut buffer = BytesMut::with_capacity(MAX_DATA);
    let mut written = 0u64;
    let mut sent = tokio::time::Instant::now();
    while let Some(frame) = tokio::time::timeout(UPLOAD_IDLE, body.frame())
        .await
        .map_err(|_| ApiError::Status(408, "request body timed out".into()))?
    {
        let frame = frame.map_err(|error| ApiError::bad_request(error.to_string()))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buffer.extend_from_slice(&data);
        while buffer.len() >= MAX_DATA
            || (upload.is_some() && !buffer.is_empty() && sent.elapsed() >= UPLOAD_KEEPALIVE)
        {
            let chunk = buffer.split_to(buffer.len().min(MAX_DATA));
            if upload.is_none() {
                upload = Some(agent.upload(path, user).await?);
            }
            if let Some(upload) = upload.as_mut() {
                upload.write(&chunk).await?;
            }
            written += chunk.len() as u64;
            sent = tokio::time::Instant::now();
        }
    }
    let mut upload = match upload {
        Some(upload) => upload,
        None => agent.upload(path, user).await?,
    };
    if !buffer.is_empty() {
        upload.write(&buffer).await?;
        written += buffer.len() as u64;
    }
    upload.commit().await?;
    Ok(json_response(200, json!({"written": written})))
}

const PREVIEW_HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const PREVIEW_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const PREVIEW_READ_CHUNK: usize = 64 * 1024;
const PREVIEW_REQUEST_LIMIT: usize = 10 * 1024 * 1024;
const FORWARDED_REQUEST_HEADERS: &[&str] = &[
    "accept",
    "accept-encoding",
    "accept-language",
    "connection",
    "content-type",
    "sec-websocket-extensions",
    "sec-websocket-key",
    "sec-websocket-protocol",
    "sec-websocket-version",
    "upgrade",
    "user-agent",
];
const UPGRADE_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "sec-websocket-accept",
    "sec-websocket-extensions",
    "sec-websocket-protocol",
    "upgrade",
];
const PLAIN_RESPONSE_HEADERS: &[&str] = &[];

const GUEST_ORIGIN: &str = "http://guest.invalid";

fn declared_length(head: &str) -> Option<usize> {
    head.split("\r\n").skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

fn preview_location(token: &str, requested: &str, location: &str) -> Option<String> {
    if location.chars().any(char::is_control) {
        return None;
    }
    let base = url::Url::parse(&format!("{GUEST_ORIGIN}{requested}")).ok()?;
    let resolved = base.join(location).ok()?;
    if resolved.scheme() != "http"
        || resolved.host_str() != Some("guest.invalid")
        || resolved.port().is_some()
        || !resolved.username().is_empty()
        || resolved.password().is_some()
    {
        return None;
    }
    let mut target = format!(
        "/v1/preview/{token}/{}",
        resolved.path().trim_start_matches('/')
    );
    if let Some(query) = resolved.query() {
        target.push('?');
        target.push_str(query);
    }
    if let Some(fragment) = resolved.fragment() {
        target.push('#');
        target.push_str(fragment);
    }
    Some(target)
}
const BROWSER_RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-encoding",
    "content-language",
    "location",
];

async fn read_head(stream: &mut tokio::net::UnixStream) -> ApiResult<(Vec<u8>, Vec<u8>)> {
    use tokio::io::AsyncReadExt;
    let read = async {
        let mut buffer = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let count = stream.read(&mut chunk).await?;
            if count == 0 {
                return Err(ApiError::Status(
                    502,
                    "guest preview closed the connection".into(),
                ));
            }
            buffer.extend_from_slice(&chunk[..count]);
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let rest = buffer.split_off(end + 4);
                return Ok((buffer, rest));
            }
            if buffer.len() > 64 * 1024 {
                return Err(ApiError::Status(
                    502,
                    "guest preview header too large".into(),
                ));
            }
        }
    };
    tokio::time::timeout(PREVIEW_HEAD_TIMEOUT, read)
        .await
        .map_err(|_| ApiError::Status(504, "guest preview did not respond".into()))?
}

struct GuestBody<G> {
    tunnel: tokio::net::UnixStream,
    pending: Bytes,
    remaining: Option<u64>,
    scratch: Box<[u8]>,
    idle: Pin<Box<tokio::time::Sleep>>,
    _keep: G,
}

impl<G> GuestBody<G> {
    fn new(
        tunnel: tokio::net::UnixStream,
        mut pending: Bytes,
        length: Option<u64>,
        keep: G,
    ) -> Self {
        if let Some(length) = length {
            pending.truncate(usize::try_from(length).unwrap_or(usize::MAX));
        }
        Self {
            tunnel,
            pending,
            remaining: length,
            scratch: vec![0; PREVIEW_READ_CHUNK].into_boxed_slice(),
            idle: Box::pin(tokio::time::sleep(PREVIEW_IDLE_TIMEOUT)),
            _keep: keep,
        }
    }

    fn sent(&mut self, data: Bytes) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        if let Some(remaining) = self.remaining.as_mut() {
            *remaining = remaining.saturating_sub(data.len() as u64);
        }
        Poll::Ready(Some(Ok(Frame::data(data))))
    }
}

impl<G: Unpin> hyper::body::Body for GuestBody<G> {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        use std::{future::Future, io::ErrorKind};
        use tokio::io::AsyncRead;
        let this = self.get_mut();
        if !this.pending.is_empty() {
            let data = std::mem::take(&mut this.pending);
            return this.sent(data);
        }
        let wanted = match this.remaining {
            Some(0) => return Poll::Ready(None),
            Some(remaining) => usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(PREVIEW_READ_CHUNK),
            None => PREVIEW_READ_CHUNK,
        };
        let mut read = tokio::io::ReadBuf::new(&mut this.scratch[..wanted]);
        let polled = Pin::new(&mut this.tunnel)
            .poll_read(cx, &mut read)
            .map_ok(|()| Bytes::copy_from_slice(read.filled()));
        match polled {
            Poll::Ready(Ok(data)) if data.is_empty() && this.remaining.is_some() => {
                Poll::Ready(Some(Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "guest preview closed before the declared length",
                ))))
            }
            Poll::Ready(Ok(data)) if data.is_empty() => Poll::Ready(None),
            Poll::Ready(Ok(data)) => {
                this.idle
                    .as_mut()
                    .reset(tokio::time::Instant::now() + PREVIEW_IDLE_TIMEOUT);
                this.sent(data)
            }
            Poll::Ready(Err(error)) => Poll::Ready(Some(Err(error))),
            Poll::Pending => match this.idle.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(Some(Err(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "guest preview went quiet",
                )))),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == Some(0)
    }
}

async fn forward_request<B, C, F>(
    request: &mut Request<B>,
    connect: C,
    target: &str,
    port: u16,
) -> ApiResult<tokio::net::UnixStream>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    C: FnOnce() -> F,
    F: Future<Output = ApiResult<tokio::net::UnixStream>>,
{
    use tokio::io::AsyncWriteExt;
    let upgrading = request.headers().contains_key("upgrade");
    let body = if upgrading {
        Bytes::new()
    } else {
        tokio::time::timeout(
            Duration::from_secs(30),
            Limited::new(request.body_mut(), PREVIEW_REQUEST_LIMIT).collect(),
        )
        .await
        .map_err(|_| ApiError::Status(408, "request body timed out".into()))?
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                ApiError::Status(413, "preview request body too large".into())
            } else {
                ApiError::bad_request(error.to_string())
            }
        })?
        .to_bytes()
    };
    let framed = ["content-length", "transfer-encoding"]
        .iter()
        .any(|name| request.headers().contains_key(*name));
    let version = if upgrading { "HTTP/1.1" } else { "HTTP/1.0" };
    let mut head = format!("{} {target} {version}\r\n", request.method());
    for (name, value) in request.headers() {
        if !FORWARDED_REQUEST_HEADERS.contains(&name.as_str())
            || (!upgrading && name.as_str() == "connection")
        {
            continue;
        }
        if let Ok(value) = value.to_str() {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if framed || !body.is_empty() {
        head.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    head.push_str(&format!("host: 127.0.0.1:{port}\r\n\r\n"));
    let mut tunnel = connect().await?;
    tunnel.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        let _ = tokio::time::timeout(Duration::from_secs(30), tunnel.write_all(&body)).await;
    }
    Ok(tunnel)
}

pub(crate) fn preview_head(
    status: u16,
    browse: bool,
) -> (hyper::http::response::Builder, &'static [&'static str]) {
    let allowed: &[&str] = match (status, browse) {
        (101, _) => UPGRADE_RESPONSE_HEADERS,
        (_, true) => BROWSER_RESPONSE_HEADERS,
        (_, false) => PLAIN_RESPONSE_HEADERS,
    };
    let mut builder = Response::builder()
        .status(status)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff");
    if status != 101 && !browse {
        builder = builder
            .header("content-type", "application/octet-stream")
            .header("content-security-policy", "sandbox")
            .header("content-disposition", "attachment");
    }
    (builder, allowed)
}

async fn relay_response<B, G>(
    mut tunnel: tokio::net::UnixStream,
    request: &mut Request<B>,
    token: &str,
    target: &str,
    browse: bool,
    access: crate::preview::Access,
    keep: G,
) -> ApiResult<Response<Body>>
where
    G: Send + Sync + Unpin + 'static,
{
    use tokio::io::AsyncWriteExt;
    let (response_head, leftover) = read_head(&mut tunnel).await?;
    let text = String::from_utf8_lossy(&response_head);
    let mut lines = text.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| ApiError::Status(502, "guest preview sent an invalid status".into()))?;
    if access == crate::preview::Access::Watch && !grants_watch(&text) {
        return Err(ApiError::Status(
            409,
            "the live view was started without watch links; ask for the desktop link again".into(),
        ));
    }
    let (mut builder, allowed) = preview_head(status, browse);
    for line in lines.filter(|line| !line.is_empty()) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if name == "location" && allowed.contains(&"location") {
                if let Some(target) = preview_location(token, target, value.trim()) {
                    builder = builder.header(name, target);
                }
            } else if allowed.contains(&name.as_str()) {
                builder = builder.header(name, value.trim());
            }
        }
    }
    if status != 101 {
        let bodyless =
            request.method() == hyper::Method::HEAD || matches!(status, 100..=199 | 204 | 304);
        if bodyless {
            return builder
                .body(full(Bytes::new()))
                .map_err(|error| ApiError::Status(502, error.to_string()));
        }
        let length = declared_length(&text).map(|length| length as u64);
        if let Some(length) = length {
            builder = builder.header("content-length", length);
        }
        return builder
            .body(GuestBody::new(tunnel, Bytes::from(leftover), length, keep).boxed())
            .map_err(|error| ApiError::Status(502, error.to_string()));
    }
    let upgrade = hyper::upgrade::on(request);
    tokio::spawn(async move {
        let _keep = keep;
        let Ok(upgraded) = upgrade.await else {
            return;
        };
        let mut client = hyper_util::rt::TokioIo::new(upgraded);
        if !leftover.is_empty() && client.write_all(&leftover).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut tunnel).await;
    });
    builder
        .body(full(Bytes::new()))
        .map_err(|error| ApiError::Status(502, error.to_string()))
}

async fn preview(
    mut request: Request<Incoming>,
    service: Arc<Service>,
    browse: bool,
) -> ApiResult<Response<Body>> {
    let path = request
        .uri()
        .path()
        .trim_start_matches("/v1/preview/")
        .to_string();
    let (token, rest) = path.split_once('/').unwrap_or((path.as_str(), ""));
    let claims = service
        .preview_key
        .verify(token, crate::service::now_ms())
        .ok_or_else(|| ApiError::Status(403, "preview token is invalid or expired".into()))?;
    if claims.access == crate::preview::Access::Watch
        && !watch_may_ask(&claims, request.method(), rest)
    {
        return Err(ApiError::Status(
            403,
            "a watch link opens only a live view".into(),
        ));
    }
    let (operation, agent, _) = service
        .running_agent(&claims.sandbox_id, None, true)
        .await?;
    let guest_stream = claims.port == DESKTOP_STREAM_PORT
        && !claims.host_view
        && service.live_socket(&claims.sandbox_id).await?.is_none();
    let connect = || async {
        if claims.host_view {
            let Some(live) = service.live_socket(&claims.sandbox_id).await? else {
                return Err(ApiError::not_started(&claims.sandbox_id));
            };
            tokio::net::UnixStream::connect(&live).await.map_err(|_| {
                ApiError::Status(
                    502,
                    "the live view is not running; ask for the desktop link again".into(),
                )
            })
        } else {
            Ok(agent.connect(claims.port).await?)
        }
    };
    let target = match request.uri().query() {
        Some(query) => format!("/{rest}?{query}"),
        None => format!("/{rest}"),
    };
    let forwarded = forwarded_target(
        &service.preview_key,
        &claims,
        guest_stream,
        rest,
        request.uri().query(),
    );
    let tunnel = forward_request(&mut request, connect, &forwarded, claims.port).await?;
    relay_response(
        tunnel,
        &mut request,
        token,
        &target,
        browse,
        claims.access,
        operation,
    )
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_body_error_names_the_field_but_never_a_value() {
        let error = |body: &str| {
            super::body_error(
                &serde_json::from_str::<crate::model::SecretsRequest>(body).expect_err("refused"),
            )
        };
        assert_eq!(
            error(r#"{"secrets":"S3CRET"}"#),
            "invalid type: string, expected a sequence at line 1 column 19"
        );
        let item = error(r#"{"secrets":["S3CRET"]}"#);
        assert!(
            item.starts_with("invalid type: string, expected struct SecretSpec at line 1"),
            "{item}"
        );
        assert_eq!(
            error(r#"{"secrets":"S3CRET, expected S3CRET"}"#),
            "invalid type: string, expected a sequence at line 1 column 36"
        );
        assert_eq!(
            error(r#"{"secrets":[{"name":"S3CRET"}]}"#),
            "missing field `value` at line 1 column 29"
        );
        assert!(error(r#"{"secrets":[{"nope":1}]}"#).starts_with("unknown field `nope`, expected"),);
        assert_eq!(
            error(r#"{"secrets": S3CRET}"#),
            "the request body is not valid JSON at line 1 column 13"
        );
        assert_eq!(
            error(r#"{"secrets": ["#),
            "the request body is not valid JSON at line 1 column 13"
        );
    }

    use bytes::Bytes;
    use http_body_util::{BodyExt, Full, StreamBody};
    use hyper::{
        Request,
        body::{Frame, Incoming},
    };
    use std::{convert::Infallible, sync::Arc, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    async fn relayed<F, Fut>(method: &str, guest: F) -> (Served, Arc<()>)
    where
        F: FnOnce(UnixStream) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (tunnel, guest_end) = UnixStream::pair().unwrap();
        tokio::spawn(guest(guest_end));
        let keep = Arc::new(());
        let mut request = Request::builder()
            .method(method)
            .uri("/v1/preview/tok/")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = super::relay_response(
            tunnel,
            &mut request,
            "tok",
            "/",
            true,
            crate::preview::Access::Control,
            keep.clone(),
        )
        .await
        .unwrap();
        (serve_once(response).await, keep)
    }

    type Served = Result<hyper::Response<Incoming>, hyper::Error>;

    async fn collect(response: Served) -> Result<Bytes, String> {
        response
            .map_err(|error| error.to_string())?
            .into_body()
            .collect()
            .await
            .map(http_body_util::Collected::to_bytes)
            .map_err(|error| error.to_string())
    }

    async fn released(keep: &Arc<()>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(keep) > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the activity guard outlives the response");
    }

    async fn next_data(body: &mut Incoming) -> Option<Bytes> {
        loop {
            match body.frame().await?.ok()?.into_data() {
                Ok(data) => return Some(data),
                Err(_) => continue,
            }
        }
    }

    #[tokio::test]
    async fn a_preview_response_over_a_mebibyte_arrives_whole() {
        let size = 3 * 1024 * 1024;
        let (response, _) = relayed("GET", move |mut guest: UnixStream| async move {
            let head = format!(
                "HTTP/1.0 200 OK\r\ncontent-type: text/javascript\r\ncontent-length: {size}\r\n\r\n"
            );
            guest.write_all(head.as_bytes()).await.unwrap();
            guest.write_all(&vec![b'j'; size]).await.unwrap();
        })
        .await;
        let response = response.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers().get("content-length").unwrap(),
            &size.to_string()
        );
        assert_eq!(collect(Ok(response)).await.unwrap().len(), size);
    }

    #[tokio::test]
    async fn a_preview_response_cut_short_fails_at_the_client() {
        let (response, _) = relayed("GET", |mut guest: UnixStream| async move {
            guest
                .write_all(b"HTTP/1.0 200 OK\r\ncontent-length: 100\r\n\r\nonly ten b")
                .await
                .unwrap();
        })
        .await;
        assert!(collect(response).await.is_err());
    }

    #[tokio::test]
    async fn a_preview_response_without_a_length_runs_until_the_guest_closes() {
        let (response, _) = relayed("GET", |mut guest: UnixStream| async move {
            guest
                .write_all(b"HTTP/1.0 200 OK\r\ncontent-type: text/plain\r\n\r\nfirst ")
                .await
                .unwrap();
            guest.write_all(b"second").await.unwrap();
        })
        .await;
        assert_eq!(collect(response).await.unwrap(), "first second");
    }

    #[tokio::test]
    async fn server_sent_events_reach_the_client_as_they_are_sent() {
        let (send_more, mut more) = tokio::sync::mpsc::channel::<&'static [u8]>(1);
        let (closed, client_gone) = tokio::sync::oneshot::channel::<()>();
        let (response, keep) = tokio::time::timeout(
            Duration::from_secs(5),
            relayed("GET", move |mut guest: UnixStream| async move {
                guest
                    .write_all(
                        b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: one\n\n",
                    )
                    .await
                    .unwrap();
                let event = more.recv().await.unwrap();
                guest.write_all(event).await.unwrap();
                let mut probe = [0u8; 1];
                if guest.read(&mut probe).await.unwrap_or(0) == 0 {
                    let _ = closed.send(());
                }
            }),
        )
        .await
        .expect("the response head waits for the whole stream");
        let mut body = response.unwrap().into_body();
        let first = tokio::time::timeout(Duration::from_secs(5), next_data(&mut body))
            .await
            .expect("the first event waits for the whole stream");
        assert_eq!(first.as_deref(), Some(&b"data: one\n\n"[..]));
        assert_eq!(Arc::strong_count(&keep), 2);
        send_more.send(b"data: two\n\n").await.unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), next_data(&mut body))
            .await
            .unwrap();
        assert_eq!(second.as_deref(), Some(&b"data: two\n\n"[..]));
        drop(body);
        tokio::time::timeout(Duration::from_secs(5), client_gone)
            .await
            .expect("the guest connection outlives the client")
            .unwrap();
        released(&keep).await;
    }

    #[tokio::test]
    async fn the_activity_guard_is_held_until_the_body_is_sent() {
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let (response, keep) = relayed("GET", move |mut guest: UnixStream| async move {
            guest
                .write_all(b"HTTP/1.0 200 OK\r\ncontent-length: 4\r\n\r\nab")
                .await
                .unwrap();
            let _ = wait.await;
            guest.write_all(b"cd").await.unwrap();
        })
        .await;
        assert_eq!(Arc::strong_count(&keep), 2);
        release.send(()).unwrap();
        assert_eq!(collect(response).await.unwrap(), "abcd");
        released(&keep).await;
    }

    #[tokio::test]
    async fn a_head_or_no_content_answer_does_not_wait_for_a_body() {
        for (method, head) in [
            (
                "HEAD",
                &b"HTTP/1.0 200 OK\r\ncontent-length: 512\r\n\r\n"[..],
            ),
            ("GET", &b"HTTP/1.0 204 No Content\r\n\r\n"[..]),
            (
                "GET",
                &b"HTTP/1.0 304 Not Modified\r\ncontent-length: 512\r\n\r\n"[..],
            ),
        ] {
            let (response, _) = tokio::time::timeout(
                Duration::from_secs(5),
                relayed(method, move |mut guest: UnixStream| async move {
                    guest.write_all(head).await.unwrap();
                    std::future::pending::<()>().await;
                }),
            )
            .await
            .expect("a bodyless answer waits for a body");
            assert!(collect(response).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_preview_upgrade_relays_both_ways_and_holds_the_guard() {
        use hyper_util::rt::TokioIo;
        let (tunnel, mut guest) = UnixStream::pair().unwrap();
        tokio::spawn(async move {
            guest
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade\r\nupgrade: websocket\r\n\r\n")
                .await
                .unwrap();
            let mut frame = [0u8; 4];
            guest.read_exact(&mut frame).await.unwrap();
            guest.write_all(&frame).await.unwrap();
        });
        let keep = Arc::new(());
        let held = keep.clone();
        let tunnel = std::sync::Mutex::new(Some(tunnel));
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |mut request: Request<Incoming>| {
                let tunnel = tunnel.lock().unwrap().take().unwrap();
                let held = held.clone();
                async move {
                    super::relay_response(
                        tunnel,
                        &mut request,
                        "tok",
                        "/",
                        true,
                        crate::preview::Access::Control,
                        held,
                    )
                    .await
                    .map_err(|error| error.to_string())
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(server_io), service)
                .with_upgrades()
                .await;
        });
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(client_io))
                .await
                .unwrap();
        tokio::spawn(connection.with_upgrades());
        let response = sender
            .send_request(
                Request::get("/v1/preview/tok/")
                    .header("connection", "Upgrade")
                    .header("upgrade", "websocket")
                    .body(http_body_util::Empty::<Bytes>::new())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 101);
        assert_eq!(response.headers().get("upgrade").unwrap(), "websocket");
        let mut upgraded = TokioIo::new(hyper::upgrade::on(response).await.unwrap());
        upgraded.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(5), upgraded.read_exact(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed, b"ping");
        assert_eq!(Arc::strong_count(&keep), 2);
        drop(upgraded);
        released(&keep).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_guest_that_goes_quiet_mid_body_fails_at_the_client() {
        let (response, keep) = relayed("GET", |mut guest: UnixStream| async move {
            guest
                .write_all(b"HTTP/1.0 200 OK\r\ncontent-type: text/plain\r\n\r\nsome")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        })
        .await;
        assert!(collect(response).await.is_err());
        released(&keep).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_guest_that_trickles_its_head_times_out() {
        let (tunnel, mut guest) = UnixStream::pair().unwrap();
        tokio::spawn(async move {
            guest.write_all(b"HTTP/1.0 200 OK\r\n").await.unwrap();
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if guest.write_all(b"x-slow: 1\r\n").await.is_err() {
                    return;
                }
            }
        });
        let mut request = Request::get("/v1/preview/tok/")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let started = tokio::time::Instant::now();
        let error = super::relay_response(
            tunnel,
            &mut request,
            "tok",
            "/",
            true,
            crate::preview::Access::Control,
            (),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), 504);
        assert!(started.elapsed() <= Duration::from_secs(60));
    }

    async fn guest_receives<B>(mut request: Request<B>) -> (u16, String)
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let (tunnel, mut guest) = UnixStream::pair().unwrap();
        let reader = tokio::spawn(async move {
            let mut received = Vec::new();
            guest.read_to_end(&mut received).await.map(|_| received)
        });
        let status =
            match super::forward_request(&mut request, || async { Ok(tunnel) }, "/submit", 8080)
                .await
            {
                Ok(mut tunnel) => {
                    tunnel.shutdown().await.unwrap();
                    200
                }
                Err(error) => error.status(),
            };
        let received = reader.await.unwrap().unwrap();
        (status, String::from_utf8(received).unwrap())
    }

    async fn connected_after<B>(mut request: Request<B>) -> (u16, Option<Duration>)
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let started = tokio::time::Instant::now();
        let connected = Arc::new(std::sync::Mutex::new(None));
        let record = connected.clone();
        let connect = || async move {
            *record.lock().unwrap() = Some(started.elapsed());
            let (tunnel, mut guest) = UnixStream::pair().unwrap();
            tokio::spawn(async move {
                let mut sink = Vec::new();
                let _ = guest.read_to_end(&mut sink).await;
            });
            Ok(tunnel)
        };
        let status = match super::forward_request(&mut request, connect, "/submit", 8080).await {
            Ok(_) => 200,
            Err(error) => error.status(),
        };
        let at = *connected.lock().unwrap();
        (status, at)
    }

    #[tokio::test]
    async fn a_preview_connects_to_the_guest_only_once_the_body_has_arrived() {
        let (sender, body) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(1);
        tokio::spawn(async move {
            sender
                .send(Ok(Frame::data(Bytes::from_static(b"name="))))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            sender
                .send(Ok(Frame::data(Bytes::from_static(b"a"))))
                .await
                .unwrap();
        });
        let request = Request::post("/v1/preview/tok/submit")
            .body(StreamBody::new(
                tokio_stream::wrappers::ReceiverStream::new(body),
            ))
            .unwrap();
        let (status, at) = connected_after(request).await;
        assert_eq!(status, 200);
        assert!(
            at.expect("connected") >= Duration::from_millis(300),
            "{at:?}"
        );
    }

    #[tokio::test]
    async fn a_preview_body_over_the_cap_never_opens_a_guest_connection() {
        let half: &'static [u8] = vec![b'x'; super::PREVIEW_REQUEST_LIMIT / 2 + 1].leak();
        let request = Request::post("/v1/preview/tok/submit")
            .body(chunks(vec![half, half]))
            .unwrap();
        assert_eq!(connected_after(request).await, (413, None));
    }

    fn chunks(
        parts: Vec<&'static [u8]>,
    ) -> StreamBody<impl tokio_stream::Stream<Item = Result<Frame<Bytes>, Infallible>> + Unpin>
    {
        StreamBody::new(tokio_stream::iter(
            parts
                .into_iter()
                .map(|part| Ok(Frame::data(Bytes::from_static(part)))),
        ))
    }

    #[tokio::test]
    async fn a_preview_post_reaches_the_guest_with_its_body() {
        let request = Request::post("/v1/preview/tok/submit")
            .header("content-type", "application/json")
            .header("content-length", "12")
            .body(Full::new(Bytes::from_static(b"{\"name\":\"a\"}")))
            .unwrap();
        assert_eq!(
            guest_receives(request).await,
            (
                200,
                "POST /submit HTTP/1.0\r\ncontent-type: application/json\r\ncontent-length: 12\r\nhost: 127.0.0.1:8080\r\n\r\n{\"name\":\"a\"}".into()
            )
        );
    }

    #[tokio::test]
    async fn a_chunked_preview_body_reaches_the_guest_with_a_fixed_length() {
        let request = Request::put("/v1/preview/tok/submit")
            .header("transfer-encoding", "chunked")
            .body(chunks(vec![b"one ", b"two ", b"three"]))
            .unwrap();
        assert_eq!(
            guest_receives(request).await,
            (
                200,
                "PUT /submit HTTP/1.0\r\ncontent-length: 13\r\nhost: 127.0.0.1:8080\r\n\r\none two three".into()
            )
        );
    }

    #[tokio::test]
    async fn an_empty_preview_post_still_says_it_has_no_body() {
        let request = Request::post("/v1/preview/tok/submit")
            .header("content-length", "0")
            .body(Full::new(Bytes::new()))
            .unwrap();
        assert_eq!(
            guest_receives(request).await,
            (
                200,
                "POST /submit HTTP/1.0\r\ncontent-length: 0\r\nhost: 127.0.0.1:8080\r\n\r\n".into()
            )
        );
    }

    #[tokio::test]
    async fn a_preview_get_is_relayed_without_a_length() {
        let request = Request::get("/v1/preview/tok/submit")
            .header("accept", "text/html")
            .header("connection", "keep-alive")
            .body(Full::new(Bytes::new()))
            .unwrap();
        assert_eq!(
            guest_receives(request).await,
            (
                200,
                "GET /submit HTTP/1.0\r\naccept: text/html\r\nhost: 127.0.0.1:8080\r\n\r\n".into()
            )
        );
    }

    #[tokio::test]
    async fn a_preview_upgrade_is_relayed_without_reading_a_body() {
        let request = Request::get("/v1/preview/tok/submit")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-version", "13")
            .body(chunks(vec![b"not a body"]))
            .unwrap();
        assert_eq!(
            guest_receives(request).await,
            (
                200,
                "GET /submit HTTP/1.1\r\nconnection: Upgrade\r\nupgrade: websocket\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nsec-websocket-version: 13\r\nhost: 127.0.0.1:8080\r\n\r\n".into()
            )
        );
    }

    #[tokio::test]
    async fn a_preview_body_over_the_cap_is_refused_before_the_guest_sees_it() {
        let limit = super::PREVIEW_REQUEST_LIMIT;
        let whole = Request::post("/v1/preview/tok/submit")
            .body(Full::new(Bytes::from(vec![b'x'; limit + 1])))
            .unwrap();
        assert_eq!(guest_receives(whole).await, (413, String::new()));
        let half: &'static [u8] = vec![b'x'; limit / 2 + 1].leak();
        let streamed = Request::post("/v1/preview/tok/submit")
            .body(chunks(vec![half, half]))
            .unwrap();
        assert_eq!(guest_receives(streamed).await, (413, String::new()));
        let exact = Request::post("/v1/preview/tok/submit")
            .body(Full::new(Bytes::from(vec![b'x'; limit])))
            .unwrap();
        let (status, received) = guest_receives(exact).await;
        assert_eq!(status, 200);
        assert!(received.ends_with(&"x".repeat(limit)));
    }

    #[tokio::test]
    async fn a_guest_that_answers_before_reading_the_body_is_still_heard() {
        let (tunnel, mut guest) = UnixStream::pair().unwrap();
        tokio::spawn(async move {
            let mut head = [0u8; 64];
            guest.read_exact(&mut head).await.unwrap();
            guest
                .write_all(b"HTTP/1.0 401 Unauthorized\r\ncontent-length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let mut request = Request::post("/v1/preview/tok/submit")
            .body(Full::new(Bytes::from(vec![b'x'; 1024 * 1024])))
            .unwrap();
        let mut tunnel =
            super::forward_request(&mut request, || async { Ok(tunnel) }, "/submit", 8080)
                .await
                .unwrap();
        let (head, _) = super::read_head(&mut tunnel).await.unwrap();
        assert!(head.starts_with(b"HTTP/1.0 401 "));
    }

    #[tokio::test]
    async fn a_web_server_in_the_guest_reads_the_relayed_body() {
        use hyper_util::rt::TokioIo;
        let (tunnel, guest) = UnixStream::pair().unwrap();
        let server = tokio::spawn(async move {
            let echo = hyper::service::service_fn(|request: Request<Incoming>| async move {
                let body = request.into_body().collect().await?.to_bytes();
                Ok::<_, hyper::Error>(hyper::Response::new(Full::new(body)))
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(guest), echo)
                .await
        });
        let mut request = Request::post("/v1/preview/tok/submit")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(chunks(vec![b"name=a", b"&note=b"]))
            .unwrap();
        let mut tunnel =
            super::forward_request(&mut request, || async { Ok(tunnel) }, "/submit", 8080)
                .await
                .unwrap();
        let mut response = Vec::new();
        tunnel.read_to_end(&mut response).await.unwrap();
        server.await.unwrap().unwrap();
        assert!(
            String::from_utf8(response)
                .unwrap()
                .ends_with("\r\n\r\nname=a&note=b"),
        );
    }

    async fn connect(
        service: Arc<crate::service::Service>,
    ) -> (
        hyper::client::conn::http1::SendRequest<Full<Bytes>>,
        tokio::task::JoinHandle<hyper::Result<()>>,
    ) {
        use hyper_util::rt::TokioIo;
        let (server, client) = UnixStream::pair().unwrap();
        crate::listen::serve(
            server,
            Arc::new(super::Api {
                service,
                tokens: Arc::new(crate::tokens::Tokens::fixed(b"token")),
            }),
            super::Listener::Api,
            crate::listen::Limits::default(),
        );
        let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
            .await
            .unwrap();
        (sender, tokio::spawn(connection))
    }

    async fn reply(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
        request: Request<Full<Bytes>>,
    ) -> (u16, Option<String>, serde_json::Value) {
        let response = sender.send_request(request).await.unwrap();
        let status = response.status().as_u16();
        let retry = response
            .headers()
            .get(hyper::header::RETRY_AFTER)
            .map(|value| value.to_str().unwrap().to_string());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, retry, serde_json::from_slice(&body).unwrap())
    }

    fn sandbox_dirs(daemon: &crate::testing::Daemon) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(daemon.state_dir().join("sandboxes"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_exec_error_event_carries_the_reason_behind_its_code() {
        use crate::service::ApiError;
        use serde_json::json;
        let stopped = super::error_event(&ApiError::Sandbox(kumoba::Error::NotRunning));
        assert_eq!(
            (&stopped["type"], &stopped["error"], &stopped["reason"]),
            (&json!("error"), &json!("conflict"), &json!("not_started"))
        );
        let lost = super::error_event(&ApiError::Sandbox(kumoba::Error::OutcomeUnknown(
            "worker exited during execution".into(),
        )));
        assert_eq!(
            (&lost["error"], &lost["reason"]),
            (&json!("internal"), &json!("outcome_unknown"))
        );
        let guest = super::error_event(&ApiError::Sandbox(kumoba::Error::Guest("no".into())));
        assert_eq!(guest["error"], "guest_error");
        assert!(guest.get("reason").is_none(), "{guest}");
    }

    #[tokio::test]
    async fn a_failed_boot_quotes_the_worker_log_and_names_it_only_while_it_exists() {
        let daemon = crate::testing::Daemon::with_failing_worker(
            "kumoba-worker: the hypervisor refused",
            125,
        );
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime).await;
        let (mut sender, _connection) = connect(service).await;
        for (path, body) in [
            ("/v1/sandboxes", r#"{"image":"default","start":true}"#),
            ("/v1/run", r#"{"argv":["true"]}"#),
        ] {
            let (status, _, error) = reply(&mut sender, json_request("POST", path, body)).await;
            assert_eq!(status, 500, "{error}");
            assert_eq!(error["error"], "internal");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains("exit code 125"), "{message}");
            assert!(
                message.ends_with("\nkumoba-worker: the hypervisor refused"),
                "{message}"
            );
            assert!(!message.contains("worker.log"), "{message}");
        }
        assert!(sandbox_dirs(&daemon).is_empty());

        let (_, _, created) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        let id = created["id"].as_str().unwrap();
        let (status, _, error) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{id}/start"), ""),
        )
        .await;
        assert_eq!(status, 500, "{error}");
        assert_eq!(error["error"], "internal");
        let message = error["message"].as_str().unwrap();
        let log = daemon
            .state_dir()
            .join("sandboxes")
            .join(id)
            .join("worker.log");
        assert!(log.exists());
        assert!(message.contains("exit code 125"), "{message}");
        assert!(message.contains(&log.display().to_string()), "{message}");
        assert!(
            message.ends_with("\nkumoba-worker: the hypervisor refused"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn a_worker_that_dies_before_reading_its_config_still_explains_itself() {
        let daemon = crate::testing::Daemon::with_worker_dying_at_once("ld: library not loaded", 6);
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime).await;
        let (mut sender, _connection) = connect(service).await;
        let (status, _, error) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","start":true}"#,
            ),
        )
        .await;
        assert_eq!(status, 500, "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("exit code 6"), "{message}");
        assert!(message.ends_with("\nld: library not loaded"), "{message}");
    }

    async fn leaves_no_sandbox_when_the_client_disconnects_during_boot(
        path: &str,
        body: &'static str,
    ) {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, connection) = connect(service).await;
        let request = json_request("POST", path, body);
        let response = tokio::spawn(async move {
            let response = sender.send_request(request).await?;
            response.into_body().collect().await.map(|_| ())
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while runtime.list().await.unwrap().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{path} never created a sandbox"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            runtime.list().await.unwrap().len(),
            1,
            "the sandbox must still be booting when the client leaves"
        );
        response.abort();
        connection.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !runtime.list().await.unwrap().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the sandbox outlived the disconnected {path}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(runtime.capacity().running, 0);
        assert_eq!(runtime.capacity().memory_mib_in_use, 0);
    }

    #[tokio::test]
    async fn run_deletes_its_sandbox_when_the_client_disconnects_during_boot() {
        leaves_no_sandbox_when_the_client_disconnects_during_boot(
            "/v1/run",
            r#"{"argv":["true"],"network":{"mode":"blocked"}}"#,
        )
        .await;
    }

    #[tokio::test]
    async fn create_with_start_deletes_its_sandbox_when_the_client_disconnects_during_boot() {
        leaves_no_sandbox_when_the_client_disconnects_during_boot(
            "/v1/sandboxes",
            r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
        )
        .await;
    }

    fn bytes_request(method: &str, path: &str, body: Vec<u8>) -> Request<Full<Bytes>> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer token")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    }

    fn reforge(archive: &[u8], change: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        use sha2::Digest;
        let length =
            usize::try_from(u32::from_be_bytes(archive[20..24].try_into().unwrap())).unwrap();
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&archive[24..24 + length]).unwrap();
        change(&mut manifest["host"]);
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let mut forged = archive[..20].to_vec();
        forged.extend_from_slice(&u32::try_from(manifest.len()).unwrap().to_be_bytes());
        forged.extend_from_slice(&manifest);
        forged.extend_from_slice(&archive[24 + length..archive.len() - 32]);
        let digest = sha2::Sha256::digest(&forged);
        forged.extend_from_slice(&digest);
        forged
    }

    async fn export_bytes(service: &crate::service::Service, id: &str) -> (Vec<u8>, u64) {
        let (mut export, _operation, marker) = service.export(id).await.unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = export.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        (bytes, marker)
    }

    #[tokio::test]
    async fn an_import_keeps_the_clocks_and_refuses_forged_settings() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let created = service
            .create(
                serde_json::from_str(r#"{"image":"default","autoDeleteMinutes":1}"#).unwrap(),
                false,
            )
            .await
            .unwrap();
        let entry = service.entry(&created.meta.id).await.unwrap();
        let stopped = crate::service::now_ms() - 2 * 60_000;
        {
            let mut meta = entry.meta.lock().unwrap();
            meta.created_at_ms = stopped - 60_000;
            meta.started_at_ms = Some(stopped - 30_000);
            meta.stopped_at_ms = Some(stopped);
        }
        let (archive, marker) = export_bytes(&service, &created.meta.id).await;
        assert_eq!(marker, stopped);
        let imported = service.import(&archive[..], None).await.unwrap();
        assert_eq!(imported.meta.created_at_ms, stopped - 60_000);
        assert_eq!(imported.meta.stopped_at_ms, Some(stopped));
        let copy = service.entry(&imported.meta.id).await.unwrap();
        assert_eq!(
            crate::service::reap_action(
                kumoba::State::Stopped,
                &copy.meta(),
                copy.snapshot(),
                crate::service::now_ms()
            ),
            Some(crate::service::ReapAction::Delete)
        );

        let before = sandbox_dirs(&daemon);
        for (name, change) in [
            ("label key", serde_json::json!({"labels": {"a:b": "c"}})),
            ("image", serde_json::json!({"image": ""})),
            ("unknown field", serde_json::json!({"path": "/etc/passwd"})),
            (
                "network",
                serde_json::json!({"network": {"mode": "everything"}}),
            ),
        ] {
            let forged = reforge(&archive, |host| {
                for (key, value) in change.as_object().unwrap() {
                    host[key] = value.clone();
                }
            });
            let result = service.import(&forged[..], None).await;
            assert!(
                matches!(&result, Err(error) if error.status() == 400),
                "{name}: {:?}",
                result.err()
            );
            assert_eq!(sandbox_dirs(&daemon), before, "{name}");
        }
    }

    #[tokio::test]
    async fn a_sandbox_changed_after_its_export_is_not_deleted_by_the_move() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let created = service
            .create(
                serde_json::from_str(r#"{"image":"default"}"#).unwrap(),
                false,
            )
            .await
            .unwrap();
        let id = created.meta.id.clone();
        let (exporting, operation, marker) = service.export(&id).await.unwrap();
        assert_eq!(marker, 0);
        let busy = service.delete(&id).await;
        assert!(
            matches!(&busy, Err(error) if error.status() == 409),
            "{:?}",
            busy.err()
        );
        let busy = service.delete_unchanged(&id, marker).await;
        assert!(matches!(&busy, Err(error) if error.status() == 409));
        drop((exporting, operation));
        tokio::time::sleep(Duration::from_millis(100)).await;

        service
            .entry(&id)
            .await
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .stopped_at_ms = Some(crate::service::now_ms());
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, _, body) = reply(
            &mut sender,
            json_request(
                "DELETE",
                &format!("/v1/sandboxes/{id}?ifStoppedAtMs={marker}"),
                "",
            ),
        )
        .await;
        assert_eq!(status, 409, "{body}");
        assert!(service.entry(&id).await.is_ok());
        let current = crate::model::stop_marker(&service.entry(&id).await.unwrap().meta());
        let (status, _, _) = reply(
            &mut sender,
            json_request(
                "DELETE",
                &format!("/v1/sandboxes/{id}?ifStoppedAtMs={current}"),
                "",
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert!(service.entry(&id).await.is_err());
    }

    #[tokio::test]
    async fn a_refused_import_answers_its_error_while_the_body_is_still_coming() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        service.set_drain(crate::service::Drain::On { strict: false });
        let (mut sender, _connection) = connect(service).await;
        let large = vec![7u8; 8 * 1024 * 1024];
        let (status, _, body) = reply(
            &mut sender,
            bytes_request("POST", "/v1/sandboxes/import", large),
        )
        .await;
        assert_eq!((status, body["error"].as_str()), (409, Some("draining")));
    }

    #[tokio::test]
    async fn a_stopped_sandbox_moves_through_export_and_import_with_its_settings() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let created = service
            .create(
                serde_json::from_str(
                    r#"{"image":"default","labels":{"team":"a"},"autoStopMinutes":5,"autoDeleteMinutes":60,"network":{"mode":"allowlist","hosts":["pypi.org"]}}"#,
                )
                .unwrap(),
                false,
            )
            .await
            .unwrap();
        let (mut sender, _connection) = connect(service.clone()).await;
        let response = sender
            .send_request(bytes_request(
                "GET",
                &format!("/v1/sandboxes/{}/export", created.meta.id),
                Vec::new(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], super::ARCHIVE_TYPE);
        let declared: u64 = response.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let archive = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(archive.len() as u64, declared);

        let mut damaged = archive.to_vec();
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        let before = sandbox_dirs(&daemon);
        let (status, _, body) = reply(
            &mut sender,
            bytes_request("POST", "/v1/sandboxes/import", damaged),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("invalid_request"))
        );
        assert_eq!(sandbox_dirs(&daemon), before);
        let (mut sender, _connection) = connect(service.clone()).await;

        let (status, _, imported) = reply(
            &mut sender,
            bytes_request(
                "POST",
                "/v1/sandboxes/import?host=ignored",
                archive.to_vec(),
            ),
        )
        .await;
        assert_eq!(status, 200, "{imported}");
        assert_ne!(imported["id"], created.meta.id.as_str());
        assert_eq!(imported["state"], "stopped");
        assert_eq!(imported["labels"], serde_json::json!({"team": "a"}));
        assert_eq!(imported["autoStopMinutes"], 5);
        assert_eq!(imported["autoDeleteMinutes"], 60);
        assert_eq!(
            imported["network"],
            serde_json::json!({"mode": "allowlist", "hosts": ["pypi.org"]})
        );
        assert_eq!(imported["image"], "default");
        let page = service.events_page(None, 100).await.unwrap();
        assert!(page.events.iter().any(|event| {
            let event = serde_json::to_value(event).unwrap();
            event["sandboxId"] == imported["id"] && event["type"] == "created"
        }));

        service.set_drain(crate::service::Drain::On { strict: false });
        let (status, _, body) = reply(
            &mut sender,
            bytes_request("POST", "/v1/sandboxes/import", archive.to_vec()),
        )
        .await;
        assert_eq!((status, body["error"].as_str()), (409, Some("draining")));
    }

    #[tokio::test]
    async fn create_with_start_at_the_limit_is_refused_before_any_disk_is_copied() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime.clone()).await;
        let holder = service
            .create(
                serde_json::from_str(r#"{"image":"default"}"#).unwrap(),
                false,
            )
            .await
            .unwrap();
        let _slot = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .unwrap();
        std::fs::remove_file(daemon.image()).unwrap();
        let before = sandbox_dirs(&daemon);
        assert_eq!(before, std::slice::from_ref(&holder.meta.id));
        let (mut sender, _connection) = connect(service).await;
        for (path, body) in [
            (
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
            ),
            (
                "/v1/run",
                r#"{"argv":["true"],"network":{"mode":"blocked"}}"#,
            ),
        ] {
            let begun = std::time::Instant::now();
            let (status, retry, body) = reply(&mut sender, json_request("POST", path, body)).await;
            assert!(begun.elapsed() < Duration::from_secs(1), "{path}");
            assert_eq!(status, 429, "{path}: {body}");
            assert_eq!(body["error"], "capacity", "{path}");
            assert_eq!(retry.as_deref(), Some("5"), "{path}");
            assert_eq!(sandbox_dirs(&daemon), before, "{path} left a disk behind");
        }
        let (status, retry, body) = reply(
            &mut sender,
            json_request(
                "POST",
                &format!("/v1/sandboxes/{}/start", holder.meta.id),
                "",
            ),
        )
        .await;
        assert_eq!((status, retry.as_deref()), (429, Some("5")), "{body}");
        assert_eq!(body["error"], "capacity");
    }

    #[tokio::test]
    async fn a_memory_budget_refuses_a_create_that_would_overrun_it_before_any_disk_is_copied() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon
            .runtime_within(Duration::from_secs(60), 8, Some(16 * 1024 - 2 * 1024))
            .await;
        let service = daemon.service(runtime.clone()).await;
        let mut held = Vec::new();
        for memory_mib in [4096, 4096, 6144] {
            let mut config = kumoba::SandboxConfig::new(daemon.image());
            config.memory_mib = memory_mib;
            held.push(runtime.reserve(&config, Duration::ZERO).await.unwrap());
        }
        let (mut sender, _connection) = connect(service).await;
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(
            (
                capacity["running"].clone(),
                capacity["maxRunning"].clone(),
                capacity["memoryMibInUse"].clone(),
                capacity["memoryMibBudget"].clone()
            ),
            (3.into(), 8.into(), 14336.into(), 14336.into())
        );
        for (path, body) in [
            (
                "/v1/sandboxes",
                r#"{"image":"default","memoryMib":4096,"start":true,"network":{"mode":"blocked"}}"#,
            ),
            (
                "/v1/run",
                r#"{"argv":["true"],"memoryMib":4096,"network":{"mode":"blocked"}}"#,
            ),
        ] {
            let begun = std::time::Instant::now();
            let (status, retry, body) = reply(&mut sender, json_request("POST", path, body)).await;
            assert!(begun.elapsed() < Duration::from_secs(1), "{path}");
            assert_eq!(status, 429, "{path}: {body}");
            assert_eq!(body["error"], "capacity", "{path}");
            assert_eq!(retry.as_deref(), Some("5"), "{path}");
            assert!(
                sandbox_dirs(&daemon).is_empty(),
                "{path} left a disk behind"
            );
        }
        for body in [
            r#"{"image":"default","memoryMib":16384,"start":true,"waitMs":60000,"network":{"mode":"blocked"}}"#,
            r#"{"image":"default","memoryMib":16384}"#,
        ] {
            let begun = std::time::Instant::now();
            let (status, retry, body) =
                reply(&mut sender, json_request("POST", "/v1/sandboxes", body)).await;
            assert!(begun.elapsed() < Duration::from_secs(1));
            assert_eq!(
                (status, body["error"].as_str(), retry),
                (422, Some("exceeds_host_memory"), None),
                "{body}"
            );
            assert!(
                body["message"].as_str().unwrap().contains("14336 MiB"),
                "{body}"
            );
            assert!(sandbox_dirs(&daemon).is_empty(), "{body}");
        }
        drop(held);
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(capacity["memoryMibInUse"], 0);
    }

    #[tokio::test]
    async fn a_running_sandbox_holds_its_memory_until_it_stops() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon
            .runtime_within(Duration::from_secs(60), 4, Some(8192))
            .await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service).await;
        let create = |body: &'static str| json_request("POST", "/v1/sandboxes", body);
        let (status, _, first) = reply(
            &mut sender,
            create(
                r#"{"image":"default","memoryMib":4096,"start":true,"network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{first}");
        let first = first["id"].as_str().unwrap().to_string();
        assert_eq!(runtime.capacity().memory_mib_in_use, 4096);
        let (status, _, body) = reply(
            &mut sender,
            create(
                r#"{"image":"default","memoryMib":6144,"start":true,"network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (429, &"capacity".into()),
            "{body}"
        );
        let (status, _, large) = reply(
            &mut sender,
            create(r#"{"image":"default","memoryMib":6144,"network":{"mode":"blocked"}}"#),
        )
        .await;
        assert_eq!(status, 200, "{large}");
        let large = large["id"].as_str().unwrap().to_string();
        let start = |id: &str| json_request("POST", &format!("/v1/sandboxes/{id}/start"), "");
        let (status, _, body) = reply(&mut sender, start(&large)).await;
        assert_eq!(status, 429, "{body}");
        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{first}/stop"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        until("the stopped sandbox kept its memory", || {
            runtime.capacity().memory_mib_in_use == 0
        })
        .await;
        let (status, _, body) = reply(&mut sender, start(&large)).await;
        assert_eq!(status, 200, "{body}");
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(
            (
                capacity["running"].clone(),
                capacity["memoryMibInUse"].clone()
            ),
            (1.into(), 6144.into())
        );
        let (status, _, body) = reply(
            &mut sender,
            json_request("DELETE", &format!("/v1/sandboxes/{large}"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        until("the deleted sandbox kept its memory", || {
            runtime.capacity().memory_mib_in_use == 0
        })
        .await;
    }

    #[tokio::test]
    async fn a_create_short_of_disk_is_refused_before_any_copy() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.min_free_disk_bytes = u64::MAX >> 1;
            })
            .await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service).await;
        for (path, body) in [
            ("/v1/sandboxes", r#"{"image":"default"}"#),
            (
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
            ),
            (
                "/v1/run",
                r#"{"argv":["true"],"network":{"mode":"blocked"}}"#,
            ),
        ] {
            let begun = std::time::Instant::now();
            let (status, _, body) = reply(&mut sender, json_request("POST", path, body)).await;
            assert!(begun.elapsed() < Duration::from_secs(1), "{path}");
            assert_eq!(
                (status, body["error"].as_str()),
                (507, Some("disk_full")),
                "{path}: {body}"
            );
            assert!(
                body["message"].as_str().unwrap().contains("must stay free"),
                "{body}"
            );
            assert!(
                sandbox_dirs(&daemon).is_empty(),
                "{path} left a disk behind"
            );
        }
        assert_eq!(runtime.capacity().running, 0);
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        let disk = &capacity["disk"];
        assert!(disk["totalBytes"].as_u64().unwrap() > 0, "{capacity}");
        assert!(
            disk["freeBytes"].as_u64().unwrap() <= disk["totalBytes"].as_u64().unwrap(),
            "{capacity}"
        );
        assert_eq!(disk["minFreeBytes"], u64::MAX >> 1);
        assert_eq!(disk["stoppedSandboxBytes"], 0);
    }

    async fn pressured(
        daemon: &crate::testing::Daemon,
        older_than_ms: Option<u64>,
    ) -> (
        Arc<crate::service::Service>,
        Arc<std::sync::atomic::AtomicU64>,
    ) {
        let (runtime, budget) = daemon.runtime_with_disk_budget().await;
        let service = match older_than_ms {
            Some(age) => daemon.service_pruning_on_disk_pressure(runtime, age).await,
            None => daemon.service(runtime).await,
        };
        (service, budget)
    }

    fn fill_disk(daemon: &crate::testing::Daemon, budget: &std::sync::atomic::AtomicU64) {
        daemon.fill_disk(budget);
    }

    async fn create_blocked(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
    ) -> (u16, serde_json::Value) {
        let (status, _, body) = reply(
            sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        (status, body)
    }

    async fn disk_pressure_deletes(service: &crate::service::Service) -> Vec<String> {
        service
            .events_page(None, 1000)
            .await
            .unwrap()
            .events
            .into_iter()
            .filter(|event| {
                event.kind == crate::events::EventKind::Deleted
                    && event.reason
                        == Some(crate::events::Reason::Delete(
                            crate::events::DeleteReason::DiskPressure,
                        ))
            })
            .map(|event| event.sandbox_id)
            .collect()
    }

    #[tokio::test]
    async fn a_create_under_disk_pressure_deletes_the_oldest_stopped_sandboxes_it_needs() {
        let daemon = crate::testing::Daemon::with_guest();
        let (service, budget) = pressured(&daemon, Some(0)).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, _, running) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{running}");
        let running = running["id"].as_str().unwrap().to_string();
        let mut stopped = Vec::new();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            stopped.push(created["id"].as_str().unwrap().to_string());
        }
        fill_disk(&daemon, &budget);
        let (status, created) = create_blocked(&mut sender).await;
        assert_eq!(status, 200, "{created}");
        let created = created["id"].as_str().unwrap().to_string();
        assert_eq!(disk_pressure_deletes(&service).await, [stopped[0].clone()]);
        let mut kept = vec![running, stopped[1].clone(), stopped[2].clone(), created];
        kept.sort();
        assert_eq!(sandbox_dirs(&daemon), kept);

        budget.store(
            crate::testing::DISK_FLOOR,
            std::sync::atomic::Ordering::SeqCst,
        );
        let (status, body) = create_blocked(&mut sender).await;
        assert_eq!((status, body["error"].as_str()), (507, Some("disk_full")));
        assert_eq!(
            sandbox_dirs(&daemon),
            kept,
            "pruning could not make room, so it deleted nothing"
        );
        assert_eq!(disk_pressure_deletes(&service).await.len(), 1);
    }

    #[tokio::test]
    async fn a_create_under_disk_pressure_keeps_sandboxes_stopped_too_recently_or_with_pruning_off()
    {
        for older_than_ms in [Some(3_600_000), None] {
            let daemon = crate::testing::Daemon::new();
            let (service, budget) = pressured(&daemon, older_than_ms).await;
            let (mut sender, _connection) = connect(service.clone()).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            fill_disk(&daemon, &budget);
            let before = sandbox_dirs(&daemon);
            let (status, body) = create_blocked(&mut sender).await;
            assert_eq!(
                (status, body["error"].as_str()),
                (507, Some("disk_full")),
                "{older_than_ms:?}: {body}"
            );
            assert_eq!(sandbox_dirs(&daemon), before, "{older_than_ms:?}");
            assert!(disk_pressure_deletes(&service).await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_create_under_disk_pressure_stops_deleting_when_deletes_free_nothing() {
        let daemon = crate::testing::Daemon::new();
        let free = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX >> 1));
        let measured = free.clone();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.min_free_disk_bytes = crate::testing::DISK_FLOOR;
                config.disk_probe = kumoba::DiskProbe::new(move |_| {
                    Ok(kumoba::DiskSpace {
                        free_bytes: measured.load(std::sync::atomic::Ordering::SeqCst),
                        total_bytes: u64::MAX >> 1,
                    })
                });
            })
            .await;
        let service = daemon.service_pruning_on_disk_pressure(runtime, 0).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let mut stopped = Vec::new();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            stopped.push(created["id"].as_str().unwrap().to_string());
        }
        free.store(
            crate::testing::DISK_FLOOR - 1,
            std::sync::atomic::Ordering::SeqCst,
        );
        for _ in 0..4 {
            let (status, body) = create_blocked(&mut sender).await;
            assert_eq!((status, body["error"].as_str()), (507, Some("disk_full")));
        }
        assert_eq!(disk_pressure_deletes(&service).await, [stopped[0].clone()]);
        let mut kept = vec![stopped[1].clone(), stopped[2].clone()];
        kept.sort();
        assert_eq!(sandbox_dirs(&daemon), kept);
    }

    async fn fixed_free_disk(
        daemon: &crate::testing::Daemon,
    ) -> (
        Arc<crate::service::Service>,
        Arc<std::sync::atomic::AtomicU64>,
    ) {
        let free = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX >> 1));
        let measured = free.clone();
        let runtime = daemon
            .runtime_tuned(Duration::from_secs(60), |config| {
                config.min_free_disk_bytes = crate::testing::DISK_FLOOR;
                config.disk_probe = kumoba::DiskProbe::new(move |_| {
                    Ok(kumoba::DiskSpace {
                        free_bytes: measured.load(std::sync::atomic::Ordering::SeqCst),
                        total_bytes: u64::MAX >> 1,
                    })
                });
            })
            .await;
        (
            daemon.service_pruning_on_disk_pressure(runtime, 0).await,
            free,
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn space_freed_elsewhere_during_a_delete_does_not_keep_the_pruning_going() {
        let daemon = crate::testing::Daemon::new();
        let (service, free) = fixed_free_disk(&daemon).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let mut stopped = Vec::new();
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            stopped.push(created["id"].as_str().unwrap().to_string());
        }
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        let size = capacity["disk"]["stoppedSandboxBytes"].as_u64().unwrap() / 4;
        let ordering = std::sync::atomic::Ordering::SeqCst;
        free.store(crate::testing::DISK_FLOOR - 3 * size, ordering);
        let gate = service.delete_gate.write().await;
        let creating = {
            let service = service.clone();
            tokio::spawn(async move {
                service
                    .create(
                        serde_json::from_str(r#"{"image":"default","network":{"mode":"blocked"}}"#)
                            .unwrap(),
                        false,
                    )
                    .await
            })
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while sandbox_dirs(&daemon).contains(&stopped[0]) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "nothing was deleted"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        free.fetch_add(2 * size, ordering);
        drop(gate);
        assert!(matches!(
            creating.await.unwrap(),
            Err(crate::service::ApiError::Sandbox(
                kumoba::Error::DiskFull { .. }
            ))
        ));
        assert_eq!(
            disk_pressure_deletes(&service).await,
            [stopped[0].clone(), stopped[1].clone()]
        );
        let (status, body) = create_blocked(&mut sender).await;
        assert_eq!((status, body["error"].as_str()), (507, Some("disk_full")));
        assert_eq!(disk_pressure_deletes(&service).await.len(), 2);
        let mut kept = vec![stopped[2].clone(), stopped[3].clone()];
        kept.sort();
        assert_eq!(sandbox_dirs(&daemon), kept);
    }

    #[tokio::test]
    async fn a_create_under_disk_pressure_skips_busy_and_locked_sandboxes() {
        let daemon = crate::testing::Daemon::new();
        let (service, budget) = pressured(&daemon, Some(0)).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let mut stopped = Vec::new();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            stopped.push(created["id"].as_str().unwrap().to_string());
        }
        let exporting = service.export(&stopped[0]).await.unwrap();
        let locked = service.entry(&stopped[1]).await.unwrap();
        let held = locked.sandbox.lock().await;
        fill_disk(&daemon, &budget);
        let (status, created) = create_blocked(&mut sender).await;
        assert_eq!(status, 200, "{created}");
        assert_eq!(disk_pressure_deletes(&service).await, [stopped[2].clone()]);
        drop((held, exporting));
        let mut kept = vec![
            stopped[0].clone(),
            stopped[1].clone(),
            created["id"].as_str().unwrap().to_string(),
        ];
        kept.sort();
        assert_eq!(sandbox_dirs(&daemon), kept);
    }

    #[tokio::test]
    async fn a_moved_sandbox_counts_its_age_under_disk_pressure_from_its_arrival() {
        let daemon = crate::testing::Daemon::new();
        let (runtime, budget) = daemon.runtime_with_disk_budget().await;
        let service = daemon
            .service_pruning_on_disk_pressure(runtime, 3_600_000)
            .await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, created) = create_blocked(&mut sender).await;
        assert_eq!(status, 200, "{created}");
        let old = created["id"].as_str().unwrap().to_string();
        let stopped = crate::service::now_ms() - 2 * 3_600_000;
        {
            let entry = service.entry(&old).await.unwrap();
            let mut meta = entry.meta.lock().unwrap();
            meta.created_at_ms = stopped - 60_000;
            meta.started_at_ms = Some(stopped - 30_000);
            meta.stopped_at_ms = Some(stopped);
        }
        let (archive, _) = export_bytes(&service, &old).await;
        let moved = service.import(&archive[..], None).await.unwrap();
        assert_eq!(moved.meta.stopped_at_ms, Some(stopped));
        assert!(moved.meta.imported_at_ms.is_some());
        fill_disk(&daemon, &budget);
        let (status, created) = create_blocked(&mut sender).await;
        assert_eq!(status, 200, "{created}");
        assert_eq!(disk_pressure_deletes(&service).await, [old]);
        fill_disk(&daemon, &budget);
        let (status, body) = create_blocked(&mut sender).await;
        assert_eq!((status, body["error"].as_str()), (507, Some("disk_full")));
        assert!(sandbox_dirs(&daemon).contains(&moved.meta.id));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_creates_under_disk_pressure_delete_only_what_they_need() {
        let daemon = crate::testing::Daemon::new();
        let (service, budget) = pressured(&daemon, Some(0)).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let mut stopped = Vec::new();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (status, created) = create_blocked(&mut sender).await;
            assert_eq!(status, 200, "{created}");
            stopped.push(created["id"].as_str().unwrap().to_string());
        }
        std::fs::write(
            daemon
                .state_dir()
                .join("sandboxes")
                .join(&stopped[0])
                .join("padding"),
            vec![1u8; 4 << 20],
        )
        .unwrap();
        fill_disk(&daemon, &budget);
        let gate = service.copy_gate.write().await;
        let creates: Vec<_> = (0..2)
            .map(|_| {
                let service = service.clone();
                tokio::spawn(async move {
                    service
                        .create(
                            serde_json::from_str(
                                r#"{"image":"default","network":{"mode":"blocked"}}"#,
                            )
                            .unwrap(),
                            false,
                        )
                        .await
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(gate);
        for create in creates {
            create.await.unwrap().unwrap();
        }
        assert_eq!(disk_pressure_deletes(&service).await, [stopped[0].clone()]);
        assert_eq!(sandbox_dirs(&daemon).len(), 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_create_under_disk_pressure_that_lost_its_client_keeps_its_deletes_and_discards_the_sandbox()
     {
        let daemon = crate::testing::Daemon::new();
        let (service, budget) = pressured(&daemon, Some(0)).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, created) = create_blocked(&mut sender).await;
        assert_eq!(status, 200, "{created}");
        let old = created["id"].as_str().unwrap().to_string();
        fill_disk(&daemon, &budget);
        let gate = service.delete_gate.write().await;
        let (mut hanging, connection) = connect(service.clone()).await;
        let pending = tokio::spawn(async move {
            hanging
                .send_request(json_request(
                    "POST",
                    "/v1/sandboxes",
                    r#"{"image":"default","network":{"mode":"blocked"}}"#,
                ))
                .await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while sandbox_dirs(&daemon).contains(&old) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the disk was never deleted"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        pending.abort();
        connection.abort();
        let _ = pending.await;
        let _ = connection.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(gate);
        let kinds = |events: Vec<crate::events::Event>| -> Vec<(crate::events::EventKind, bool)> {
            events
                .into_iter()
                .map(|event| (event.kind, event.sandbox_id == old))
                .collect()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events = service.events_page(None, 1000).await.unwrap().events;
            let (_, _, listed) = reply(&mut sender, json_request("GET", "/v1/sandboxes", "")).await;
            if events.len() == 4 && listed["sandboxes"] == serde_json::json!([]) {
                use crate::events::EventKind::{Created, Deleted};
                assert_eq!(
                    kinds(events),
                    [
                        (Created, true),
                        (Deleted, true),
                        (Created, false),
                        (Deleted, false)
                    ]
                );
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the create was not discarded"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(disk_pressure_deletes(&service).await, [old]);
        assert!(sandbox_dirs(&daemon).is_empty());
    }

    #[tokio::test]
    async fn disk_reports_count_what_stopped_sandboxes_hold() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service).await;
        let stopped_bytes =
            |value: &serde_json::Value| value["disk"]["stoppedSandboxBytes"].as_u64().unwrap();
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(stopped_bytes(&capacity), 0);
        let (status, _, created) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        let held = stopped_bytes(&capacity);
        assert!(held > 0, "{capacity}");
        let (_, _, info) = reply(&mut sender, json_request("GET", "/v1/info", "")).await;
        assert_eq!(stopped_bytes(&info), held);
        assert!(info["disk"]["freeBytes"].as_u64().is_some(), "{info}");
        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{id}/start"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(stopped_bytes(&capacity), 0);
        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{id}/stop"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert!(stopped_bytes(&capacity) > 0, "{capacity}");
        let (status, _, _) = reply(
            &mut sender,
            json_request("DELETE", &format!("/v1/sandboxes/{id}"), ""),
        )
        .await;
        assert_eq!(status, 200);
        let (_, _, capacity) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(stopped_bytes(&capacity), 0);
    }

    #[tokio::test]
    async fn prune_stopped_deletes_old_stopped_sandboxes_oldest_first() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let mut stopped = Vec::new();
        for _ in 0..2 {
            let (_, _, created) = reply(
                &mut sender,
                json_request(
                    "POST",
                    "/v1/sandboxes",
                    r#"{"image":"default","network":{"mode":"blocked"}}"#,
                ),
            )
            .await;
            stopped.push(created["id"].as_str().unwrap().to_string());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (status, _, running) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{running}");
        let running = running["id"].as_str().unwrap().to_string();
        let ids = |body: &serde_json::Value| -> Vec<String> {
            body["sandboxes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|sandbox| sandbox["id"].as_str().unwrap().to_string())
                .collect()
        };
        let prune =
            |query: &str| json_request("POST", &format!("/v1/sandboxes/prune-stopped{query}"), "");
        let (status, _, body) = reply(&mut sender, prune("")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("invalid_request"))
        );
        let (status, _, body) = reply(&mut sender, prune("?olderThanMs=soon")).await;
        assert_eq!(status, 400, "{body}");
        let (_, _, recent) = reply(&mut sender, prune("?olderThanMs=3600000")).await;
        assert!(ids(&recent).is_empty(), "{recent}");
        let (status, _, dry) = reply(&mut sender, prune("?olderThanMs=0&dryRun=true")).await;
        assert_eq!(status, 200, "{dry}");
        assert_eq!(dry["dryRun"], true);
        assert_eq!(ids(&dry), stopped);
        assert!(dry["freedBytes"].as_u64().unwrap() > 0, "{dry}");
        assert_eq!(runtime.list().await.unwrap().len(), 3);
        let (status, _, body) = reply(&mut sender, prune("?olderThanMs=0&host=elsewhere")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("invalid_request")),
            "a host id that is not this host's: {body}"
        );
        assert_eq!(runtime.list().await.unwrap().len(), 3);
        let own = format!("?olderThanMs=0&dryRun=true&host={}", service.host_id());
        let (status, _, mine) = reply(&mut sender, prune(&own)).await;
        assert_eq!(status, 200, "{mine}");
        assert_eq!(ids(&mine), stopped);
        let (status, _, pruned) = reply(&mut sender, prune("?olderThanMs=0")).await;
        assert_eq!(status, 200, "{pruned}");
        assert_eq!(pruned["dryRun"], false);
        assert_eq!(ids(&pruned), stopped);
        assert_eq!(pruned["freedBytes"], dry["freedBytes"]);
        let left: Vec<String> = runtime
            .list()
            .await
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(left, std::slice::from_ref(&running));
        assert_eq!(sandbox_dirs(&daemon), [running]);
        let (_, _, again) = reply(&mut sender, prune("?olderThanMs=0")).await;
        assert!(ids(&again).is_empty(), "{again}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prune_finishes_after_its_client_hangs_up() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, _, created) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        assert_eq!(status, 200, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let gate = service.delete_gate.write().await;
        let (mut hanging, connection) = connect(service.clone()).await;
        let pending = tokio::spawn(async move {
            hanging
                .send_request(json_request(
                    "POST",
                    "/v1/sandboxes/prune-stopped?olderThanMs=0",
                    "",
                ))
                .await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !runtime.list().await.unwrap().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the disk was never deleted"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        pending.abort();
        connection.abort();
        let _ = pending.await;
        let _ = connection.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(gate);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (status, _, body) = reply(
                &mut sender,
                json_request("GET", &format!("/v1/sandboxes/{id}"), ""),
            )
            .await;
            if status == 404 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the pruned sandbox is still listed: {body}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(sandbox_dirs(&daemon).is_empty());
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_client_that_leaves_during_the_copy_frees_its_slot_at_once() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime.clone()).await;
        let copying = service.copy_gate.write().await;
        let (mut sender, connection) = connect(service.clone()).await;
        let request = json_request(
            "POST",
            "/v1/sandboxes",
            r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
        );
        let pending = tokio::spawn(async move { sender.send_request(request).await });
        until("the create never took a slot", || {
            runtime.capacity().running == 1
        })
        .await;
        pending.abort();
        connection.abort();
        until("the slot outlived the client during the copy", || {
            runtime.capacity().running == 0
        })
        .await;
        let retry = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .expect("a retry gets the slot while the copy still runs");
        drop(retry);
        drop(copying);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !runtime.list().await.unwrap().is_empty() || !sandbox_dirs(&daemon).is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the copy finished for a client that left and was kept"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(runtime.capacity().running, 0);
    }

    #[tokio::test]
    async fn a_client_that_leaves_while_waiting_leaves_the_queue_and_nothing_behind() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime.clone()).await;
        let slot = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .unwrap();
        let (mut sender, connection) = connect(service).await;
        let request = json_request(
            "POST",
            "/v1/sandboxes",
            r#"{"image":"default","start":true,"waitMs":60000,"network":{"mode":"blocked"}}"#,
        );
        let pending = tokio::spawn(async move { sender.send_request(request).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        pending.abort();
        connection.abort();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(slot);
        let next = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .expect("the freed slot went to a client that had left");
        drop(next);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(runtime.list().await.unwrap().is_empty());
        assert!(sandbox_dirs(&daemon).is_empty());
        assert_eq!(runtime.capacity().running, 0);
    }

    #[tokio::test]
    async fn a_create_with_start_stays_ephemeral_until_its_reply_is_delivered() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime().await;
        let service = daemon.service(runtime.clone()).await;
        let ephemeral_on_disk = |id: &str| {
            let meta: crate::model::Meta = serde_json::from_slice(
                &std::fs::read(daemon.meta_dir().join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            meta.ephemeral
        };
        let request = || serde_json::from_str(r#"{"image":"default","start":true}"#).unwrap();

        let id = service.create(request(), true).await.unwrap().meta.id;
        assert!(
            ephemeral_on_disk(&id),
            "a restart before the reply deletes it"
        );
        let (reply, response) = tokio::sync::oneshot::channel();
        super::deliver(
            &service,
            reply,
            super::json_response(200, serde_json::json!({})),
            &id,
            false,
        )
        .await;
        assert!(response.await.unwrap().is_ok());
        assert!(
            !ephemeral_on_disk(&id),
            "a delivered sandbox survives a restart"
        );
        assert!(!service.entry(&id).await.unwrap().meta().ephemeral);

        let lost = service.create(request(), true).await.unwrap().meta.id;
        let (reply, response) = tokio::sync::oneshot::channel();
        drop(response);
        super::deliver(
            &service,
            reply,
            super::json_response(200, serde_json::json!({})),
            &lost,
            false,
        )
        .await;
        assert!(service.entry(&lost).await.is_err());
        assert!(!daemon.meta_dir().join(format!("{lost}.json")).exists());
        assert_eq!(runtime.list().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_event_feed_resumes_from_its_cursor_and_keeps_it_when_caught_up() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service).await;
        let mut ids = Vec::new();
        for _ in 0..3 {
            let (status, _, body) = reply(
                &mut sender,
                json_request(
                    "POST",
                    "/v1/sandboxes",
                    r#"{"image":"default","labels":{"team":"a"}}"#,
                ),
            )
            .await;
            assert_eq!(status, 200, "{body}");
            ids.push(body["id"].as_str().unwrap().to_string());
        }
        let page = |cursor: Option<&str>| {
            let mut path = "/v1/events?limit=2".to_string();
            if let Some(cursor) = cursor {
                path.push_str(&format!("&cursor={cursor}"));
            }
            json_request("GET", &path, "")
        };
        let (status, _, first) = reply(&mut sender, page(None)).await;
        assert_eq!(status, 200, "{first}");
        assert_eq!(first["truncated"], true);
        let events = first["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["type"], "created");
        assert_eq!(events[0]["sandboxId"], ids[0].as_str());
        assert_eq!(events[0]["labels"], serde_json::json!({"team": "a"}));
        assert!(events[0]["atMs"].as_u64().unwrap() > 0);
        let cursor = first["nextCursor"].as_str().unwrap().to_string();
        let (_, _, second) = reply(&mut sender, page(Some(&cursor))).await;
        assert_eq!(second["events"].as_array().unwrap().len(), 1);
        assert_eq!(second["events"][0]["sandboxId"], ids[2].as_str());
        assert_eq!(second["truncated"], false);
        let caught_up = second["nextCursor"].as_str().unwrap().to_string();
        let (_, _, idle) = reply(&mut sender, page(Some(&caught_up))).await;
        assert_eq!(idle["events"], serde_json::json!([]));
        assert_eq!(idle["nextCursor"], caught_up.as_str());
        assert_eq!(
            (&idle["reset"], &idle["gap"]),
            (&serde_json::json!(false), &serde_json::json!(false))
        );
        let (_, _, foreign) = reply(&mut sender, page(Some("00ff:1:0"))).await;
        assert_eq!(foreign["reset"], true);
        assert_eq!(foreign["events"][0]["sandboxId"], ids[0].as_str());

        let (status, _, _) = reply(
            &mut sender,
            json_request("DELETE", &format!("/v1/sandboxes/{}", ids[1]), ""),
        )
        .await;
        assert_eq!(status, 200);
        let (_, _, after) = reply(&mut sender, page(Some(&caught_up))).await;
        assert_eq!(after["events"][0]["type"], "deleted");
        assert_eq!(after["events"][0]["sandboxId"], ids[1].as_str());

        for path in [
            "/v1/events?cursor=junk",
            "/v1/events?limit=-1",
            "/v1/events?since=1",
        ] {
            let (status, _, body) = reply(&mut sender, json_request("GET", path, "")).await;
            assert_eq!(status, 400, "{path}: {body}");
        }
        let (_, _, body) = reply(
            &mut sender,
            json_request("GET", "/v1/events?cursor=junk", ""),
        )
        .await;
        assert_eq!(
            (body["error"].as_str(), body["reason"].as_str()),
            (Some("invalid_request"), Some("invalid_cursor"))
        );
        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"nope"}"#),
        )
        .await;
        assert_eq!(
            (status, body["reason"].as_str()),
            (400, Some("unknown_image")),
            "{body}"
        );
        let message = body["message"].as_str().unwrap();
        assert!(
            message.contains("nope") && message.contains("default"),
            "{message}"
        );
        let (status, _, body) = reply(
            &mut sender,
            json_request("GET", "/v1/sandboxes/missing-one", ""),
        )
        .await;
        assert_eq!(
            (status, body["reason"].as_str(), body["message"].as_str()),
            (
                404,
                Some("sandbox_not_found"),
                Some("sandbox missing-one not found")
            )
        );
        let anonymous = Request::get("/v1/events")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let (status, _, body) = reply(&mut sender, anonymous).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (401, Some("unauthorized"))
        );
        assert!(body["message"].is_string(), "{body}");
    }

    #[tokio::test]
    async fn info_reports_the_host_its_images_limits_and_labels() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 3).await;
        let labels = std::collections::BTreeMap::from([("zone".to_string(), "a".to_string())]);
        let service = daemon
            .service_with(runtime, labels, crate::service::Drain::Off)
            .await;
        let (mut sender, _connection) = connect(service).await;
        let mut body = serde_json::Value::Null;
        for _ in 0..200 {
            let (status, _, reply) = reply(&mut sender, json_request("GET", "/v1/info", "")).await;
            assert_eq!(status, 200, "{reply}");
            body = reply;
            if !body["images"][0]["digest"].is_null() && body["images"][0]["baseReady"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let host_id = std::fs::read_to_string(daemon.meta_dir().with_file_name("host-id")).unwrap();
        assert_eq!(body["hostId"], host_id.trim());
        assert!(!host_id.contains('.'));
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["guestProtocolVersion"], kumoba_protocol::VERSION);
        assert_eq!(
            body["images"],
            serde_json::json!([{
                "name": "default",
                "kind": "linux",
                "digest": "sha256:789a49fcfe20dccddb0f9266345989ae51c3333847df3bc45400d1b04033a565",
                "baseReady": true
            }])
        );
        assert!(
            matches!(body["diskMode"].as_str(), Some("reflink" | "layer")),
            "{body}"
        );
        let bases = daemon.state_dir().join("bases");
        let shared = || {
            let mut files: Vec<(std::ffi::OsString, u64)> = std::fs::read_dir(&bases)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "raw"))
                .map(|entry| {
                    let inode = std::os::unix::fs::MetadataExt::ino(&entry.metadata().unwrap());
                    (entry.file_name(), inode)
                })
                .collect();
            files.sort();
            files
        };
        let before = shared();
        assert_eq!(before.len(), 1, "{before:?}");
        for _ in 0..3 {
            let (status, _, reply) = reply(&mut sender, json_request("GET", "/v1/info", "")).await;
            assert_eq!(status, 200);
            assert_eq!(reply["images"][0]["baseReady"], true);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(shared(), before);
        assert_eq!(body["platform"]["os"], std::env::consts::OS);
        assert_eq!(body["platform"]["arch"], std::env::consts::ARCH);
        assert!(body["platform"]["cpus"].as_u64().unwrap() > 0);
        assert!(body["platform"]["memoryMib"].as_u64().unwrap() > 0);
        assert!(body["platform"]["hypervisorAvailable"].is_boolean());
        assert_eq!(body["limits"]["maxRunning"], 3);
        assert_eq!(
            body["limits"].get("macosMaxRunning").is_some(),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            body["limits"]["defaults"],
            serde_json::json!({"cpu": crate::model::DEFAULT_CPU, "memoryMib": crate::model::DEFAULT_MEMORY_MIB})
        );
        assert_eq!(
            body["limits"]["max"],
            serde_json::json!({
                "cpu": kumoba::SANDBOX_VCPUS.end(),
                "memoryMib": kumoba::SANDBOX_MEMORY_MIB.end(),
            })
        );
        assert_eq!(body["labels"], serde_json::json!({"zone": "a"}));
    }

    #[tokio::test]
    async fn info_needs_the_token_and_takes_no_query() {
        let unauthorized = Request::get("/v1/info")
            .body(http_body_util::Empty::<Bytes>::new())
            .unwrap();
        assert_eq!(api_error(unauthorized).await.0, 401);
        let (status, body) = api_error(get("/v1/info?verbose=1")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("invalid_request"))
        );
    }

    #[tokio::test]
    async fn the_create_defaults_and_maximums_info_reports_are_the_ones_enforced() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let limits = service.info().limits;
        let defaults: crate::model::CreateRequest =
            serde_json::from_str(r#"{"image":"default"}"#).unwrap();
        assert_eq!(
            (defaults.cpu, defaults.memory_mib),
            (limits.defaults.cpu, limits.defaults.memory_mib)
        );
        let mut config = kumoba::SandboxConfig::new(daemon.image());
        config.vcpus = limits.max.cpu;
        config.memory_mib = limits.max.memory_mib;
        assert!(service.runtime.create(config.clone()).await.is_ok());
        for (cpu, memory_mib) in [
            (limits.max.cpu + 1, limits.max.memory_mib),
            (limits.max.cpu, limits.max.memory_mib + 1),
        ] {
            config.vcpus = cpu;
            config.memory_mib = memory_mib;
            assert!(matches!(
                service.runtime.create(config.clone()).await,
                Err(kumoba::Error::InvalidInput(_))
            ));
        }
    }

    #[tokio::test]
    async fn a_draining_host_refuses_new_sandboxes_with_its_own_code() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_booting_for(Duration::from_millis(300)).await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service).await;
        let (_, _, stopped) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        let id = stopped["id"].as_str().unwrap().to_string();
        let (_, _, other) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        let other = format!("/v1/sandboxes/{}", other["id"].as_str().unwrap());
        let (status, _, body) = reply(&mut sender, json_request("POST", "/v1/drain", "")).await;
        assert_eq!(
            (status, body),
            (200, serde_json::json!({"draining": true, "strict": false}))
        );
        let before = sandbox_dirs(&daemon);
        for (path, body) in [
            ("/v1/sandboxes", r#"{"image":"default"}"#),
            (
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"waitMs":60000}"#,
            ),
            ("/v1/run", r#"{"argv":["true"],"waitMs":60000}"#),
        ] {
            let begun = std::time::Instant::now();
            let (status, retry, reply) = reply(&mut sender, json_request("POST", path, body)).await;
            assert!(begun.elapsed() < Duration::from_secs(1), "{path} {body}");
            assert_eq!(status, 409, "{path} {body}: {reply}");
            assert_eq!(reply["error"], "draining", "{path} {body}");
            assert_eq!(retry, None);
            assert_eq!(sandbox_dirs(&daemon), before, "{path} {body} made a disk");
        }
        for path in ["/v1/capacity", "/v1/info"] {
            let (_, _, body) = reply(&mut sender, json_request("GET", path, "")).await;
            assert_eq!(
                (&body["draining"], &body["drainStrict"]),
                (&true.into(), &false.into()),
                "{path}"
            );
        }
        let exec = format!("/v1/sandboxes/{id}/exec");
        let (status, _, body) = reply(
            &mut sender,
            Request::post(exec.as_str())
                .header("authorization", "Bearer token")
                .body(Full::new(Bytes::from_static(br#"{"argv":["true"]}"#)))
                .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (409, Some("conflict")),
            "other conflicts keep their code"
        );
        let start = format!("/v1/sandboxes/{id}/start");
        let (status, _, body) = reply(&mut sender, json_request("POST", &start, "")).await;
        assert_ne!(
            body["error"], "draining",
            "a plain drain still starts stopped sandboxes"
        );
        assert_eq!(status, 500, "the test worker never boots: {body}");

        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", "/v1/drain?strict=true", ""),
        )
        .await;
        assert_eq!((status, body["strict"].as_bool()), (200, Some(true)));
        let other_start = format!("{other}/start");
        let (status, _, body) = reply(&mut sender, json_request("POST", &other_start, "")).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (409, Some("draining")),
            "{body}"
        );
        let (_, _, body) = reply(&mut sender, json_request("GET", &other, "")).await;
        assert_eq!(body["state"], "stopped");
        for path in ["/v1/capacity", "/v1/info"] {
            let (_, _, body) = reply(&mut sender, json_request("GET", path, "")).await;
            assert_eq!(body["drainStrict"], true, "{path}");
        }
        let (_, _, body) = reply(&mut sender, json_request("POST", "/v1/drain", "")).await;
        assert_eq!(
            body["strict"], false,
            "a drain without strict is a plain one"
        );
        let (_, _, body) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(
            (&body["draining"], &body["drainStrict"]),
            (&true.into(), &false.into())
        );

        let (status, _, body) = reply(&mut sender, json_request("DELETE", "/v1/drain", "")).await;
        assert_eq!(
            (status, body),
            (200, serde_json::json!({"draining": false}))
        );
        let (status, _, body) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        assert_eq!((status, body["state"].as_str()), (200, Some("stopped")));
        let (_, _, body) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(body["draining"], false);
    }

    #[tokio::test]
    async fn a_drain_answers_creates_already_waiting_for_a_slot() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime.clone()).await;
        let _slot = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .unwrap();
        let (mut waiter, _waiting) = connect(service.clone()).await;
        let waiting = tokio::spawn(async move {
            reply(
                &mut waiter,
                json_request(
                    "POST",
                    "/v1/sandboxes",
                    r#"{"image":"default","start":true,"waitMs":600000}"#,
                ),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished());
        let (mut sender, _connection) = connect(service).await;
        reply(&mut sender, json_request("POST", "/v1/drain", "")).await;
        let (status, _, body) = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the waiting create is answered once the drain begins")
            .unwrap();
        assert_eq!((status, body["error"].as_str()), (409, Some("draining")));
        assert!(sandbox_dirs(&daemon).is_empty());
    }

    #[tokio::test]
    async fn a_strict_drain_lets_an_admitted_create_with_start_boot() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_booting_for(Duration::from_millis(300)).await;
        let service = daemon.service(runtime.clone()).await;
        let copying = service.copy_gate.write().await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let pending = tokio::spawn(async move {
            reply(
                &mut sender,
                json_request(
                    "POST",
                    "/v1/sandboxes",
                    r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
                ),
            )
            .await
        });
        until("the create never took a slot", || {
            runtime.capacity().running == 1
        })
        .await;
        service.set_drain(crate::service::Drain::On { strict: true });
        drop(copying);
        let (status, _, body) = tokio::time::timeout(Duration::from_secs(10), pending)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(body["error"], "draining", "{body}");
        assert_eq!(
            status, 500,
            "the test worker never boots, so the boot itself fails: {body}"
        );
    }

    #[tokio::test]
    async fn drain_and_undrain_need_the_token() {
        for method in ["POST", "DELETE"] {
            let request = Request::builder()
                .method(method)
                .uri("/v1/drain")
                .body(http_body_util::Empty::<Bytes>::new())
                .unwrap();
            assert_eq!(api_error(request).await.0, 401, "{method}");
        }
    }

    #[tokio::test]
    async fn drain_takes_only_a_boolean_strict() {
        for query in ["?strict=yes", "?strict=", "?force=true"] {
            let (status, body) =
                api_error(json_request("POST", &format!("/v1/drain{query}"), "")).await;
            assert_eq!(
                (status, body["error"].as_str()),
                (400, Some("invalid_request")),
                "{query}"
            );
        }
    }

    #[tokio::test]
    async fn a_host_started_draining_refuses_creates_until_undrained() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon
            .service_with(
                daemon.runtime().await,
                std::collections::BTreeMap::new(),
                crate::service::Drain::On { strict: false },
            )
            .await;
        let (mut sender, _connection) = connect(service).await;
        let create = || json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#);
        let (status, _, body) = reply(&mut sender, create()).await;
        assert_eq!((status, body["error"].as_str()), (409, Some("draining")));
        reply(&mut sender, json_request("DELETE", "/v1/drain", "")).await;
        assert_eq!(reply(&mut sender, create()).await.0, 200);
    }

    async fn summary_of(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
        id: &str,
    ) -> serde_json::Value {
        let (status, _, body) = reply(
            sender,
            json_request("GET", &format!("/v1/sandboxes/{id}"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn idle_ids(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
        query: &str,
    ) -> Vec<String> {
        let (status, _, body) = reply(
            sender,
            json_request("GET", &format!("/v1/sandboxes?{query}"), ""),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        body["sandboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["id"].as_str().unwrap().to_string())
            .collect()
    }

    async fn stop_if_idle(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
        id: &str,
        query: &str,
    ) -> (u16, serde_json::Value) {
        let (status, _, body) = reply(
            sender,
            json_request("POST", &format!("/v1/sandboxes/{id}/stop?{query}"), ""),
        )
        .await;
        (status, body)
    }

    #[tokio::test]
    async fn a_conditional_stop_leaves_a_sandbox_with_an_open_operation_running() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let body = r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#;
        let (status, _, busy) =
            reply(&mut sender, json_request("POST", "/v1/sandboxes", body)).await;
        assert_eq!(status, 200, "{busy}");
        let busy = busy["id"].as_str().unwrap().to_string();
        assert!(idle_ids(&mut sender, "idle=true").await.contains(&busy));

        let (_, _, link) = reply(
            &mut sender,
            json_request(
                "POST",
                &format!("/v1/sandboxes/{busy}/preview"),
                r#"{"port":8080,"ttlSeconds":600}"#,
            ),
        )
        .await;
        let (mut viewer, viewing) = connect(service.clone()).await;
        let response = viewer
            .send_request(
                Request::get(link["path"].as_str().unwrap())
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut stream = response.into_body();
        let _ = stream.frame().await;

        let (status, refused) = stop_if_idle(&mut sender, &busy, "ifIdleForMs=0").await;
        assert_eq!(
            (status, refused["error"].as_str()),
            (409, Some("not_idle")),
            "{refused}"
        );
        let still = summary_of(&mut sender, &busy).await;
        assert_eq!(
            (&still["state"], &still["activeOperations"]),
            (&"started".into(), &1.into())
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), stream.frame())
                .await
                .is_err(),
            "the refused stop closed the open preview"
        );

        drop(stream);
        drop(viewer);
        viewing.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while summary_of(&mut sender, &busy).await["activeOperations"] != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the tunnel never closed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, recent) = stop_if_idle(&mut sender, &busy, "ifIdleForMs=60000").await;
        assert_eq!(
            (status, recent["error"].as_str()),
            (409, Some("not_idle")),
            "{recent}"
        );
        let (status, stopped) = stop_if_idle(&mut sender, &busy, "ifIdleForMs=0").await;
        assert_eq!(
            (status, &stopped["state"]),
            (200, &"stopped".into()),
            "{stopped}"
        );
        let (status, again) = stop_if_idle(&mut sender, &busy, "ifIdleForMs=0").await;
        assert_eq!(
            (status, &again["state"]),
            (200, &"stopped".into()),
            "{again}"
        );
        let (status, invalid) = stop_if_idle(&mut sender, &busy, "ifIdleForMs=-1").await;
        assert_eq!(
            (status, invalid["error"].as_str()),
            (400, Some("invalid_request"))
        );
    }

    #[tokio::test]
    async fn an_exec_begun_after_an_idle_listing_survives_a_conditional_stop() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let body = r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#;
        let (_, _, created) = reply(&mut sender, json_request("POST", "/v1/sandboxes", body)).await;
        let id = created["id"].as_str().unwrap().to_string();
        assert!(idle_ids(&mut sender, "idle=true").await.contains(&id));

        let (mut runner, running) = connect(service.clone()).await;
        let response = runner
            .send_request(json_request(
                "POST",
                &format!("/v1/sandboxes/{id}/exec"),
                r#"{"argv":["sleep","600"]}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut output = response.into_body();
        let first = output.frame().await.unwrap().unwrap().into_data().unwrap();
        assert!(
            String::from_utf8_lossy(&first).contains("stdout"),
            "{first:?}"
        );

        let (status, refused) = stop_if_idle(&mut sender, &id, "ifIdleForMs=0").await;
        assert_eq!(
            (status, refused["error"].as_str()),
            (409, Some("not_idle")),
            "{refused}"
        );
        let still = summary_of(&mut sender, &id).await;
        assert_eq!(
            (&still["state"], &still["activeOperations"]),
            (&"started".into(), &1.into())
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), output.frame())
                .await
                .is_err(),
            "the refused stop ended the exec"
        );

        drop(output);
        drop(runner);
        running.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while summary_of(&mut sender, &id).await["activeOperations"] != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the exec never ended"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, stopped) = stop_if_idle(&mut sender, &id, "ifIdleForMs=0").await;
        assert_eq!(
            (status, &stopped["state"]),
            (200, &"stopped".into()),
            "{stopped}"
        );
    }

    #[tokio::test]
    async fn a_conditional_stop_counts_an_operation_that_took_its_agent_before_the_stop() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let created = service
            .create(
                serde_json::from_str(r#"{"image":"default","network":{"mode":"blocked"}}"#)
                    .unwrap(),
                false,
            )
            .await
            .unwrap();
        let id = created.meta.id;
        service.start(&id).await.unwrap();
        let (operation, _agent, _) = service.running_agent(&id, None, false).await.unwrap();
        let refused = service.stop_if_idle(&id, 0).await.unwrap_err();
        assert_eq!((refused.status(), refused.code()), (409, "not_idle"));
        assert_eq!(service.summary(operation.entry()).unwrap().state, "started");
        drop(operation);
        let stopped = service.stop_if_idle(&id, 0).await.unwrap();
        assert_eq!(stopped.state, "stopped");
    }

    #[tokio::test]
    async fn an_open_preview_counts_as_an_operation_and_keeps_its_sandbox_out_of_idle() {
        let daemon = crate::testing::Daemon::with_guest();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let body = r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#;
        let (status, _, watched) =
            reply(&mut sender, json_request("POST", "/v1/sandboxes", body)).await;
        assert_eq!(status, 200, "{watched}");
        let watched = watched["id"].as_str().unwrap().to_string();
        let (_, _, quiet) = reply(&mut sender, json_request("POST", "/v1/sandboxes", body)).await;
        let quiet = quiet["id"].as_str().unwrap().to_string();
        let (_, _, stopped) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        let stopped = stopped["id"].as_str().unwrap().to_string();
        let fresh = summary_of(&mut sender, &watched).await;
        assert_eq!(
            (&fresh["activeOperations"], &fresh["openPreviews"]),
            (&0.into(), &0.into())
        );

        let (_, _, link) = reply(
            &mut sender,
            json_request(
                "POST",
                &format!("/v1/sandboxes/{watched}/preview"),
                r#"{"port":8080,"ttlSeconds":600}"#,
            ),
        )
        .await;
        let (mut viewer, viewing) = connect(service.clone()).await;
        let response = viewer
            .send_request(
                Request::get(link["path"].as_str().unwrap())
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut stream = response.into_body();
        let _ = stream.frame().await;

        let open = summary_of(&mut sender, &watched).await;
        assert_eq!(
            (&open["activeOperations"], &open["openPreviews"]),
            (&1.into(), &1.into())
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let idle = idle_ids(&mut sender, "idle=true&idleForMs=100").await;
        assert_eq!(
            idle,
            std::slice::from_ref(&quiet),
            "only the started sandbox nobody watches"
        );
        assert!(!idle_ids(&mut sender, "idle=true").await.contains(&watched));
        assert_eq!(
            idle_ids(&mut sender, "").await.len(),
            3,
            "without idle every sandbox is listed"
        );

        drop(stream);
        drop(viewer);
        viewing.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let closed = summary_of(&mut sender, &watched).await;
            if closed["activeOperations"] == 0 {
                assert_eq!(closed["openPreviews"], 0);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the tunnel never closed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !idle_ids(&mut sender, "idle=true&idleForMs=300")
                .await
                .contains(&watched)
        );
        tokio::time::sleep(Duration::from_millis(350)).await;
        let idle = idle_ids(&mut sender, "idle=true&idleForMs=300").await;
        assert!(idle.contains(&watched) && idle.contains(&quiet));
        assert!(!idle.contains(&stopped));

        for query in ["idle=yes", "idleForMs=10", "idle=true&idleForMs=-1"] {
            let (status, _, body) = reply(
                &mut sender,
                json_request("GET", &format!("/v1/sandboxes?{query}"), ""),
            )
            .await;
            assert_eq!(status, 400, "{query}: {body}");
        }
    }

    async fn scrape(
        sender: &mut hyper::client::conn::http1::SendRequest<Full<Bytes>>,
    ) -> std::collections::BTreeMap<String, f64> {
        let response = sender
            .send_request(json_request("GET", "/metrics", ""))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; version=0.0.4; charset=utf-8"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        crate::metrics::tests::check_format(&text);
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| {
                let (name, value) = line.rsplit_once(' ').unwrap();
                (name.to_string(), value.parse().unwrap())
            })
            .collect()
    }

    #[tokio::test]
    async fn metrics_count_lifecycle_refusals_and_boots_without_naming_a_sandbox() {
        let daemon = crate::testing::Daemon::with_guest();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime).await;
        let (mut sender, _connection) = connect(service.clone()).await;
        let unauthorized = sender
            .send_request(
                Request::get("/metrics")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), 401);
        let (mut sender, _connection) = connect(service.clone()).await;
        let (status, _, started) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"},"labels":{"team":"secret-team"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{started}");
        let started = started["id"].as_str().unwrap().to_string();
        let (_, _, waiting) = reply(
            &mut sender,
            json_request("POST", "/v1/sandboxes", r#"{"image":"default"}"#),
        )
        .await;
        let waiting = waiting["id"].as_str().unwrap().to_string();
        let (status, _, _) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{waiting}/start"), ""),
        )
        .await;
        assert_eq!(status, 429);
        let (status, _, _) = reply(
            &mut sender,
            json_request("POST", "/v1/run", r#"{"argv":["true"]}"#),
        )
        .await;
        assert_eq!(status, 429);

        let metrics = scrape(&mut sender).await;
        for (series, value) in [
            ("kumobad_sandboxes_created_total", 2.0),
            ("kumobad_sandboxes_started_total", 1.0),
            ("kumobad_sandboxes_stopped_total{reason=\"api\"}", 0.0),
            ("kumobad_sandboxes_stopped_total{reason=\"crash\"}", 0.0),
            ("kumobad_sandboxes_deleted_total", 0.0),
            ("kumobad_capacity_refusals_total", 2.0),
            ("kumobad_boot_failures_total", 0.0),
            ("kumobad_boot_seconds_count", 1.0),
            ("kumobad_boot_seconds_bucket{le=\"+Inf\"}", 1.0),
            ("kumobad_disk_copy_seconds_count", 2.0),
            ("kumobad_running", 1.0),
            ("kumobad_max_running", 1.0),
            ("kumobad_sandboxes{state=\"running\"}", 1.0),
            ("kumobad_sandboxes{state=\"stopped\"}", 1.0),
            ("kumobad_active_operations", 0.0),
            ("kumobad_open_previews", 0.0),
            ("kumobad_draining", 0.0),
        ] {
            assert_eq!(metrics.get(series), Some(&value), "{series}: {metrics:?}");
        }
        assert!(metrics["kumobad_disk_free_bytes"] > 0.0);
        assert!(metrics["kumobad_disk_total_bytes"] >= metrics["kumobad_disk_free_bytes"]);
        assert!(
            metrics.keys().all(|series| !series.contains(&started)
                && !series.contains(&waiting)
                && !series.contains("secret-team")),
            "{metrics:?}"
        );

        let (status, _, _) = reply(
            &mut sender,
            json_request("POST", &format!("/v1/sandboxes/{started}/stop"), ""),
        )
        .await;
        assert_eq!(status, 200);
        let (status, _, _) = reply(
            &mut sender,
            json_request("DELETE", &format!("/v1/sandboxes/{waiting}"), ""),
        )
        .await;
        assert_eq!(status, 200);
        service.set_drain(crate::service::Drain::On { strict: false });
        let metrics = scrape(&mut sender).await;
        for (series, value) in [
            ("kumobad_sandboxes_stopped_total{reason=\"api\"}", 1.0),
            ("kumobad_sandboxes_deleted_total", 1.0),
            ("kumobad_running", 0.0),
            ("kumobad_sandboxes{state=\"running\"}", 0.0),
            ("kumobad_sandboxes{state=\"stopped\"}", 1.0),
            ("kumobad_draining", 1.0),
        ] {
            assert_eq!(metrics.get(series), Some(&value), "{series}: {metrics:?}");
        }
    }

    #[tokio::test]
    async fn capacity_counts_the_slots_in_use_against_the_limit() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 3).await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service).await;
        let (status, _, body) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(status, 200);
        assert_eq!(
            (body["running"].clone(), body["maxRunning"].clone()),
            (0.into(), 3.into())
        );
        assert_eq!(
            body["maxRunningSource"],
            serde_json::json!({"mode": "fixed"})
        );
        let _slot = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .unwrap();
        let (_, _, body) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(body["running"], 1);
        assert_eq!(
            body.get("macosRunning").is_some(),
            cfg!(target_os = "macos")
        );
    }

    #[tokio::test]
    async fn capacity_says_how_an_auto_limit_was_derived() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 2).await;
        let source = crate::max_running::Source::Auto {
            host_memory_mib: 65536,
            memory_from: crate::max_running::CountedFrom::Host,
            reserved_mib: 2048,
            sandbox_mib: 8192,
            host_cpus: 4,
            cpus_from: crate::max_running::CountedFrom::Cgroup,
            sandbox_cpus: 2,
        };
        let service = daemon.service_limited_by(runtime, source).await;
        let (mut sender, _connection) = connect(service).await;
        let (status, _, body) = reply(&mut sender, json_request("GET", "/v1/capacity", "")).await;
        assert_eq!(status, 200);
        assert_eq!(body["maxRunning"], 2);
        assert_eq!(
            body["maxRunningSource"],
            serde_json::json!({
                "mode": "auto",
                "hostMemoryMib": 65536,
                "memoryFrom": "host",
                "reservedMib": 2048,
                "sandboxMib": 8192,
                "hostCpus": 4,
                "cpusFrom": "cgroup",
                "sandboxCpus": 2,
            })
        );
    }

    #[tokio::test]
    async fn a_create_takes_and_ignores_fleet_placement() {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let (mut sender, _connection) = connect(service).await;
        let (status, _, body) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","placement":{"zone":"a","weights":{"gpu":2}}}"#,
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.get("placement").is_none(), "{body}");
        for (path, request) in [
            (
                "/v1/sandboxes",
                r#"{"image":"default","placement":"zone=a"}"#,
            ),
            ("/v1/sandboxes", r#"{"image":"default","placment":{}}"#),
            ("/v1/run", r#"{"argv":["true"],"placement":["a"]}"#),
        ] {
            let (status, _, body) = reply(&mut sender, json_request("POST", path, request)).await;
            assert_eq!(status, 400, "{request}: {body}");
        }
        let run: crate::model::RunRequest =
            serde_json::from_str(r#"{"argv":["true"],"placement":{"zone":"a"}}"#).unwrap();
        assert_eq!(run.split().0.placement["zone"], "a");
    }

    #[tokio::test]
    async fn create_with_start_waits_for_a_slot_when_asked() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_with(Duration::from_secs(60), 1).await;
        let service = daemon.service(runtime.clone()).await;
        let slot = runtime
            .reserve(&kumoba::SandboxConfig::new(daemon.image()), Duration::ZERO)
            .await
            .unwrap();
        let (mut sender, _connection) = connect(service).await;
        let request = json_request(
            "POST",
            "/v1/sandboxes",
            r#"{"image":"default","start":true,"waitMs":10000,"network":{"mode":"blocked"}}"#,
        );
        let waiting = tokio::spawn(async move { sender.send_request(request).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished());
        assert!(
            sandbox_dirs(&daemon).is_empty(),
            "nothing is copied while waiting"
        );
        drop(slot);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while runtime.list().await.unwrap().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the waiting create never got the freed slot"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(runtime.capacity().running, 1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "the boot asked for a second slot instead of using the one it waited for"
        );
        assert_eq!(runtime.capacity().running, 1);
        waiting.abort();
    }

    #[tokio::test]
    async fn create_refuses_a_wait_without_start_or_over_the_cap() {
        for body in [
            r#"{"image":"default","waitMs":1000}"#,
            r#"{"image":"default","start":true,"waitMs":600001}"#,
            r#"{"argv":["true"],"waitMs":600001}"#,
        ] {
            let path = if body.contains("argv") {
                "/v1/run"
            } else {
                "/v1/sandboxes"
            };
            let (status, body) = api_error(json_request("POST", path, body)).await;
            assert_eq!(status, 400, "{body}");
            assert!(
                body["message"].as_str().unwrap().contains("waitMs"),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn a_create_with_start_that_fails_to_boot_leaves_no_sandbox() {
        let daemon = crate::testing::Daemon::new();
        let runtime = daemon.runtime_booting_for(Duration::from_millis(300)).await;
        let service = daemon.service(runtime.clone()).await;
        let (mut sender, _connection) = connect(service).await;
        let (status, _, body) = reply(
            &mut sender,
            json_request(
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","start":true,"network":{"mode":"blocked"}}"#,
            ),
        )
        .await;
        assert_eq!(status, 500, "{body}");
        assert!(runtime.list().await.unwrap().is_empty());
        assert!(sandbox_dirs(&daemon).is_empty());
        assert_eq!(runtime.capacity().running, 0);
    }

    async fn api_error<B>(request: Request<B>) -> (u16, serde_json::Value)
    where
        B: hyper::body::Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        use hyper_util::rt::TokioIo;
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let (server, client) = UnixStream::pair().unwrap();
        crate::listen::serve(
            server,
            Arc::new(super::Api {
                service,
                tokens: Arc::new(crate::tokens::Tokens::fixed(b"token")),
            }),
            super::Listener::Api,
            crate::listen::Limits::default(),
        );
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
            .await
            .unwrap();
        tokio::spawn(connection);
        let response = sender.send_request(request).await.unwrap();
        let status = response.status().as_u16();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }

    fn json_request(method: &str, path: &str, body: &'static str) -> Request<Full<Bytes>> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer token")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    }

    fn get(path: &str) -> Request<http_body_util::Empty<Bytes>> {
        Request::get(path)
            .header("authorization", "Bearer token")
            .body(http_body_util::Empty::new())
            .unwrap()
    }

    #[tokio::test]
    async fn create_run_and_update_refuse_a_label_key_a_filter_cannot_match() {
        for (method, path, body) in [
            (
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","labels":{"task:id":"1"}}"#,
            ),
            (
                "POST",
                "/v1/sandboxes",
                r#"{"image":"default","labels":{"":"1"}}"#,
            ),
            (
                "POST",
                "/v1/run",
                r#"{"argv":["true"],"labels":{"task:id":"1"}}"#,
            ),
            (
                "PATCH",
                "/v1/sandboxes/missing",
                r#"{"labels":{"task:id":"1"}}"#,
            ),
        ] {
            let (status, reply) = api_error(json_request(method, path, body)).await;
            assert_eq!(status, 400, "{method} {path} {body}: {reply}");
            assert_eq!(reply["error"], "invalid_request", "{method} {path}");
            assert!(
                reply["message"]
                    .as_str()
                    .unwrap()
                    .contains("must not be empty or contain `:`"),
                "{reply}"
            );
        }
    }

    #[tokio::test]
    async fn list_refuses_query_parameters_it_does_not_take() {
        let (status, body) = api_error(get("/v1/sandboxes?labels=task:x")).await;
        assert_eq!(status, 400);
        assert_eq!(body["error"], "invalid_request");
        assert_eq!(
            body["message"],
            "unknown query parameter labels: this route takes label, limit, idle, idleForMs"
        );
    }

    #[tokio::test]
    async fn list_refuses_a_limit_that_is_not_a_whole_number() {
        for limit in ["abc", "-1", "1.5", ""] {
            let (status, body) = api_error(get(&format!("/v1/sandboxes?limit={limit}"))).await;
            assert_eq!(status, 400, "limit={limit}");
            assert_eq!(body["error"], "invalid_request", "limit={limit}");
        }
    }

    #[tokio::test]
    async fn list_takes_the_parameters_it_declares() {
        let (status, body) = api_error(get("/v1/sandboxes?label=task:x&limit=0")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["sandboxes"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn a_route_without_query_parameters_refuses_any() {
        let (status, body) = api_error(get("/v1/images?verbose=1")).await;
        assert_eq!(status, 400);
        assert_eq!(
            body["message"],
            "unknown query parameter verbose: this route takes none"
        );
    }

    #[tokio::test]
    async fn a_misspelled_file_parameter_is_refused_before_the_sandbox_is_looked_up() {
        let (status, body) =
            api_error(get("/v1/sandboxes/missing/files?path=/etc/hosts&usr=root")).await;
        assert_eq!(status, 400);
        assert_eq!(
            body["message"],
            "unknown query parameter usr: this route takes path, user"
        );
    }

    #[tokio::test]
    async fn a_bad_preview_token_is_forbidden_not_internal() {
        let request = Request::get("/v1/preview/not-a-token/")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let (status, body) = api_error(request).await;
        assert_eq!(status, 403);
        assert_eq!(body["error"], "forbidden");
    }

    #[test]
    fn gateway_statuses_have_their_own_codes() {
        for (status, code) in [
            (403, "forbidden"),
            (502, "bad_gateway"),
            (504, "gateway_timeout"),
            (500, "internal"),
        ] {
            assert_eq!(
                crate::service::ApiError::Status(status, String::new()).code(),
                code
            );
        }
    }

    #[tokio::test]
    async fn a_request_body_over_the_limit_is_request_too_large() {
        let request = Request::post("/v1/sandboxes")
            .header("authorization", "Bearer token")
            .body(Full::new(Bytes::from(vec![b' '; super::JSON_LIMIT + 1])))
            .unwrap();
        let (status, body) = api_error(request).await;
        assert_eq!(status, 413);
        assert_eq!(body["error"], "request_too_large");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_body_that_never_arrives_is_request_timeout() {
        let (_open, receiver) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(1);
        let request = Request::post("/v1/sandboxes")
            .header("authorization", "Bearer token")
            .body(StreamBody::new(
                tokio_stream::wrappers::ReceiverStream::new(receiver),
            ))
            .unwrap();
        let (status, body) = api_error(request).await;
        assert_eq!(status, 408);
        assert_eq!(body["error"], "request_timeout");
    }

    #[test]
    fn the_desktop_link_prefers_the_stream_viewer_only_when_it_runs() {
        use super::{STREAM_VIEW, VNC_VIEW, desktop_view};
        use crate::model::DesktopViewer::{Stream, Vnc};
        use serde_json::{Value, json};
        let both = json!({"view": true, "novnc": true});
        assert_eq!(desktop_view(Stream, &both), STREAM_VIEW);
        assert_eq!(desktop_view(Vnc, &both), VNC_VIEW);
        assert_eq!(desktop_view(Stream, &json!({"novnc": true})), VNC_VIEW);
        assert_eq!(desktop_view(Stream, &json!({"view": false})), VNC_VIEW);
        assert_eq!(desktop_view(Stream, &Value::Null), VNC_VIEW);
    }

    #[test]
    fn only_a_stream_view_whose_engine_took_the_watch_token_offers_a_watch_link() {
        use super::{STREAM_VIEW, VNC_VIEW, offers_watch};
        use serde_json::{Value, json};
        let watching = json!({"view": true, "novnc": true, "watch": true});
        assert!(offers_watch(STREAM_VIEW, &watching));
        assert!(!offers_watch(VNC_VIEW, &watching));
        assert!(!offers_watch(
            STREAM_VIEW,
            &json!({"view": true, "novnc": true})
        ));
        assert!(!offers_watch(
            STREAM_VIEW,
            &json!({"view": true, "watch": false})
        ));
        assert!(!offers_watch(
            STREAM_VIEW,
            &json!({"view": true, "watch": "yes"})
        ));
        assert!(!offers_watch(STREAM_VIEW, &Value::Null));
    }

    #[test]
    fn the_view_token_replaces_whatever_token_the_browser_sent() {
        use super::with_view_token;
        assert_eq!(with_view_token(None, "ours"), "token=ours");
        assert_eq!(with_view_token(Some(""), "ours"), "token=ours");
        assert_eq!(
            with_view_token(Some("token=guess&view=1&token=again&&x"), "ours"),
            "view=1&x&token=ours"
        );
        assert_eq!(
            with_view_token(Some("mytoken=keep"), "ours"),
            "mytoken=keep&token=ours"
        );
    }

    async fn link_body(link: super::DesktopLink<'_>) -> (serde_json::Value, Arc<super::Service>) {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let response = super::desktop_link(&service, "s1", link);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (serde_json::from_slice(&bytes).unwrap(), service)
    }

    fn claims_of(service: &super::Service, path: &str) -> crate::preview::PreviewClaims {
        let token = path
            .trim_start_matches("/v1/preview/")
            .split('/')
            .next()
            .unwrap();
        service
            .preview_key
            .verify(token, crate::service::now_ms())
            .unwrap()
    }

    #[tokio::test]
    async fn the_desktop_link_carries_a_watch_link_only_when_one_was_offered() {
        use super::{DesktopLink, STREAM_VIEW, VNC_VIEW};
        use crate::preview::Access;
        use serde_json::json;
        let processes = json!({"view": true});
        let link = |view, host_view, watch| DesktopLink {
            view,
            host_view,
            watch,
            ttl_seconds: 60,
            processes: &processes,
        };
        for host_view in [false, true] {
            let (body, service) = link_body(link(STREAM_VIEW, host_view, true)).await;
            let control = claims_of(&service, body["path"].as_str().unwrap());
            let watch = claims_of(&service, body["watchPath"].as_str().unwrap());
            assert_eq!(control.access, Access::Control);
            assert_eq!(watch.access, Access::Watch);
            assert_eq!(
                (watch.port, watch.host_view, watch.exp_ms),
                (control.port, host_view, control.exp_ms)
            );
            assert!(control.view && watch.view);
            assert_ne!(body["watchPath"], body["path"]);
            assert!(body.get("watchUrl").is_some());
        }
        for (view, watch) in [(STREAM_VIEW, false), (VNC_VIEW, true)] {
            let (body, service) = link_body(link(view, false, watch)).await;
            assert!(body.get("watchUrl").is_none() && body.get("watchPath").is_none());
            let control = claims_of(&service, body["path"].as_str().unwrap());
            assert_eq!(control.access, Access::Control);
            assert_eq!(control.view, view == STREAM_VIEW);
        }
    }

    #[tokio::test]
    async fn a_watch_link_opens_nothing_but_a_live_view() {
        use crate::preview::{Access, PreviewClaims};
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        for port in [3000, 6090] {
            let token = service.preview_key.sign(&PreviewClaims {
                sandbox_id: "s1".into(),
                port,
                exp_ms: crate::service::now_ms() + 60_000,
                host_view: false,
                view: false,
                access: Access::Watch,
            });
            let (server, client) = UnixStream::pair().unwrap();
            crate::listen::serve(
                server,
                Arc::new(super::Api {
                    service: service.clone(),
                    tokens: Arc::new(crate::tokens::Tokens::fixed(b"token")),
                }),
                super::Listener::Browser,
                crate::listen::Limits::default(),
            );
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(client))
                    .await
                    .unwrap();
            tokio::spawn(connection);
            let request = Request::builder()
                .uri(format!("/v1/preview/{token}/"))
                .header("host", "127.0.0.1:7789")
                .body(Full::new(Bytes::new()))
                .unwrap();
            let response = sender.send_request(request).await.unwrap();
            assert_eq!(response.status(), 403, "port {port}");
        }
    }

    fn claim(
        port: u16,
        host_view: bool,
        view: bool,
        access: crate::preview::Access,
    ) -> crate::preview::PreviewClaims {
        crate::preview::PreviewClaims {
            sandbox_id: "s1".into(),
            port,
            exp_ms: 1,
            host_view,
            view,
            access,
        }
    }

    #[test]
    fn each_link_reaches_the_engine_with_its_own_token_and_exposed_apps_keep_theirs() {
        use super::forwarded_target;
        use crate::preview::{Access, PreviewKey};
        let key = PreviewKey::from_bytes(&[7; 32]);
        let tokens = key.view_tokens("s1");
        let query = Some("token=app&x=1");
        let sent =
            |claims, guest_stream| forwarded_target(&key, &claims, guest_stream, "stream", query);
        let control = format!("/stream?x=1&token={}", tokens.control);
        let watch = format!("/stream?x=1&token={}", tokens.watch);
        assert_eq!(
            sent(claim(6090, false, false, Access::Control), true),
            control
        );
        assert_eq!(
            sent(claim(6090, false, false, Access::Control), false),
            "/stream?token=app&x=1"
        );
        assert_eq!(
            sent(claim(3000, false, false, Access::Control), false),
            "/stream?token=app&x=1"
        );
        assert_eq!(
            forwarded_target(
                &key,
                &claim(3000, false, false, Access::Control),
                false,
                "",
                None
            ),
            "/"
        );
        assert_eq!(
            sent(claim(6090, false, false, Access::Watch), true),
            "/stream?token=app&x=1"
        );
        for (host_view, view) in [(false, true), (true, false), (true, true)] {
            for guest_stream in [false, true] {
                assert_eq!(
                    sent(claim(6090, host_view, view, Access::Control), guest_stream),
                    control
                );
                assert_eq!(
                    sent(claim(6090, host_view, view, Access::Watch), guest_stream),
                    watch
                );
            }
        }
    }

    #[test]
    fn a_watch_link_asks_the_engine_only_for_its_page_and_stream() {
        use super::watch_may_ask;
        use crate::preview::Access;
        use hyper::Method;
        let view = claim(6090, false, true, Access::Watch);
        let host = claim(6090, true, false, Access::Watch);
        for rest in ["", "index.html", "viewer.js", "view.js", "stream"] {
            assert!(watch_may_ask(&view, &Method::GET, rest), "{rest}");
            assert!(watch_may_ask(&host, &Method::GET, rest), "{rest}");
            assert!(!watch_may_ask(&view, &Method::POST, rest), "{rest}");
            assert!(!watch_may_ask(&view, &Method::HEAD, rest), "{rest}");
        }
        for rest in [
            "admin",
            "stream/",
            "./stream",
            "index.html/x",
            "vnc.html",
            "api/state",
        ] {
            assert!(!watch_may_ask(&view, &Method::GET, rest), "{rest}");
        }
        assert!(!watch_may_ask(
            &claim(6090, false, false, Access::Watch),
            &Method::GET,
            ""
        ));
    }

    struct Relayed {
        status: u16,
        headers: hyper::HeaderMap,
    }

    async fn through_proxy(
        socket: &std::path::Path,
        claims: &crate::preview::PreviewClaims,
        method: &str,
        forwarded: &str,
        upgrade: bool,
    ) -> Result<Relayed, u16> {
        let mut builder = Request::builder().method(method).uri("/v1/preview/tok/x");
        if upgrade {
            builder = builder
                .header("upgrade", "websocket")
                .header("connection", "upgrade")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                .header("sec-websocket-version", "13");
        }
        let mut request = builder.body(Full::new(Bytes::from_static(b"x"))).unwrap();
        let connect = || async { Ok(UnixStream::connect(socket).await?) };
        let tunnel = super::forward_request(&mut request, connect, forwarded, claims.port)
            .await
            .unwrap();
        super::relay_response(tunnel, &mut request, "tok", "/x", true, claims.access, ())
            .await
            .map(|response| Relayed {
                status: response.status().as_u16(),
                headers: response.headers().clone(),
            })
            .map_err(|error| error.status())
    }

    async fn relayed_stream(
        socket: &std::path::Path,
        claims: &crate::preview::PreviewClaims,
        forwarded: &str,
    ) -> Result<u16, u16> {
        through_proxy(socket, claims, "GET", forwarded, true)
            .await
            .map(|relayed| relayed.status)
    }

    fn guest_app(socket: &std::path::Path, head: &'static str) {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::UnixListener::from_std(listener).unwrap();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = super::read_head(&mut conn).await;
                    let _ = conn.write_all(head.as_bytes()).await;
                });
            }
        });
    }

    #[tokio::test]
    async fn a_watch_link_gets_an_answer_only_when_the_engine_says_it_granted_watching() {
        use super::forwarded_target;
        use crate::preview::{Access, PreviewKey};
        let dir = tempfile::tempdir().unwrap();
        let key = PreviewKey::from_bytes(&[7; 32]);
        let tokens = key.view_tokens("s1");
        let (tokened, open) = (
            dir.path().join("tokened.sock"),
            dir.path().join("open.sock"),
        );
        engine(&tokened, Some(&tokens));
        engine(&open, None);
        let watch = claim(6090, false, true, Access::Watch);
        let control = claim(6090, false, true, Access::Control);
        let exposed = claim(6090, false, false, Access::Control);
        let to = |claims, rest| forwarded_target(&key, claims, true, rest, Some("token=guess"));
        let stream = |claims| to(claims, "stream");
        assert_eq!(
            relayed_stream(&tokened, &watch, &stream(&watch)).await,
            Ok(101)
        );
        assert_eq!(
            relayed_stream(&tokened, &control, &stream(&control)).await,
            Ok(101)
        );
        assert_eq!(
            relayed_stream(&tokened, &exposed, &stream(&exposed)).await,
            Ok(101)
        );
        assert_eq!(
            relayed_stream(&open, &watch, &stream(&watch)).await,
            Err(409)
        );
        assert_eq!(
            relayed_stream(&open, &control, &stream(&control)).await,
            Ok(101)
        );
        assert_eq!(
            relayed_stream(&tokened, &watch, &stream(&control)).await,
            Err(409)
        );
        for rest in ["", "viewer.js", "view.js"] {
            let page = through_proxy(&tokened, &watch, "GET", &to(&watch, rest), false)
                .await
                .unwrap();
            assert_eq!(page.status, 200, "{rest}");
            assert!(page.headers.get("x-kumoba-access").is_none());
            assert_eq!(
                through_proxy(&open, &watch, "GET", &to(&watch, rest), false)
                    .await
                    .err(),
                Some(409)
            );
        }
        let streamed = through_proxy(&tokened, &watch, "GET", &stream(&watch), true)
            .await
            .unwrap();
        assert!(streamed.headers.get("x-kumoba-access").is_none());
    }

    #[test]
    fn the_helper_gets_the_control_token_then_the_watch_token_on_stdin() {
        let tokens = crate::preview::PreviewKey::from_bytes(&[7; 32]).view_tokens("s1");
        let (name, value, input) = super::helper_tokens(&tokens);
        assert_eq!((name, value), ("KUMOBA_DESKTOP_VIEW_TOKENS", "stdin"));
        assert_eq!(input, format!("{}\n{}\n", tokens.control, tokens.watch));
    }

    #[tokio::test]
    async fn a_watch_link_reaches_no_other_app_on_the_live_view_port() {
        use crate::preview::Access;
        let dir = tempfile::tempdir().unwrap();
        let watch = claim(6090, false, true, Access::Watch);
        let plain = dir.path().join("plain.sock");
        guest_app(&plain, "HTTP/1.0 200 OK\r\ncontent-length: 2\r\n\r\nhi");
        let upgraded = dir.path().join("upgraded.sock");
        guest_app(
            &upgraded,
            "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n",
        );
        for method in ["GET", "POST"] {
            assert_eq!(
                through_proxy(&plain, &watch, method, "/admin", false)
                    .await
                    .err(),
                Some(409)
            );
        }
        assert_eq!(relayed_stream(&upgraded, &watch, "/stream").await, Err(409));
        let exposed = claim(6090, false, false, Access::Control);
        assert_eq!(
            through_proxy(&plain, &exposed, "POST", "/admin", false)
                .await
                .ok()
                .map(|r| r.status),
            Some(200)
        );
    }

    fn engine(socket: &std::path::Path, tokens: Option<&crate::preview::ViewTokens>) {
        let config = kumoba_view::Config {
            listen: format!("unix:{}", socket.display()),
            screen: Some("/dev/null".into()),
            token: tokens.map(|tokens| tokens.control.clone()),
            watch_token: tokens.map(|tokens| tokens.watch.clone()),
            ..kumoba_view::Config::default()
        };
        std::thread::spawn(move || kumoba_view::serve(&config));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(socket).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the engine did not listen"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    async fn stream_status(socket: &std::path::Path, query: &str) -> String {
        let mut engine = UnixStream::connect(socket).await.unwrap();
        engine
            .write_all(
                format!("GET /stream?{query} HTTP/1.1\r\nhost: 127.0.0.1:6090\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let (head, _) = super::read_head(&mut engine).await.unwrap();
        String::from_utf8_lossy(&head)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn the_engine_takes_the_daemon_tokens_and_only_a_tokened_engine_passes_the_probe() {
        use super::{grants_watching, with_view_token};
        let dir = tempfile::tempdir().unwrap();
        let tokens = crate::preview::PreviewKey::from_bytes(&[7; 32]).view_tokens("s1");
        let (tokened, open) = (
            dir.path().join("tokened.sock"),
            dir.path().join("open.sock"),
        );
        engine(&tokened, Some(&tokens));
        engine(&open, None);
        let watch = tokens.watch.clone();
        let probe = |socket: std::path::PathBuf| {
            let watch = watch.clone();
            async move { grants_watching(UnixStream::connect(socket).await.unwrap(), &watch).await }
        };
        assert!(probe(tokened.clone()).await);
        assert!(!probe(open.clone()).await);
        let older = dir.path().join("older.sock");
        guest_app(&older, "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
        assert!(!probe(older).await);
        for token in [&tokens.watch, &tokens.control] {
            let query = with_view_token(Some("token=guess&view=1"), token);
            assert_eq!(stream_status(&tokened, &query).await, "400");
        }
        assert_eq!(stream_status(&tokened, "token=guess").await, "403");
        assert_eq!(stream_status(&tokened, "").await, "403");
    }

    async fn serve_once(response: hyper::Response<super::Body>) -> Served {
        use http_body_util::Empty;
        use hyper_util::rt::TokioIo;
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let response = std::sync::Mutex::new(Some(response));
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |_request| {
                let response = response.lock().unwrap().take().unwrap();
                async move { Ok::<_, Infallible>(response) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(server_io), service)
                .await;
        });
        let (mut request_sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(client_io))
                .await
                .unwrap();
        tokio::spawn(connection);
        request_sender
            .send_request(Request::get("/").body(Empty::<Bytes>::new()).unwrap())
            .await
    }

    async fn fetch_download(
        size: u64,
        sent: &[&'static [u8]],
    ) -> (Option<String>, Result<usize, String>) {
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        for chunk in sent {
            sender.send(Bytes::from_static(chunk)).await.unwrap();
        }
        let response = serve_once(super::sized_stream_response(size, receiver))
            .await
            .unwrap();
        let declared = response
            .headers()
            .get("x-file-size")
            .map(|value| value.to_str().unwrap().to_string());
        drop(sender);
        let body = response
            .into_body()
            .collect()
            .await
            .map(|collected| collected.to_bytes().len())
            .map_err(|error| error.to_string());
        (declared, body)
    }

    #[tokio::test]
    async fn a_download_cut_short_fails_at_the_client() {
        let (declared, body) = fetch_download(10, &[b"abc"]).await;
        assert_eq!(declared.as_deref(), Some("10"));
        assert!(body.is_err(), "{body:?}");
    }

    #[tokio::test]
    async fn a_complete_download_ends_cleanly() {
        let (declared, body) = fetch_download(10, &[b"abcd", b"efghij"]).await;
        assert_eq!(declared.as_deref(), Some("10"));
        assert_eq!(body, Ok(10));
        let (declared, body) = fetch_download(0, &[b""]).await;
        assert_eq!(declared.as_deref(), Some("0"));
        assert_eq!(body, Ok(0));
    }

    #[test]
    fn reads_the_declared_body_length() {
        use super::declared_length;
        assert_eq!(
            declared_length("HTTP/1.0 200 OK\r\nContent-Type: text/html\r\nContent-Length: 42\r\n"),
            Some(42)
        );
        assert_eq!(
            declared_length("HTTP/1.0 200 OK\r\ncontent-length:7"),
            Some(7)
        );
        assert_eq!(
            declared_length("HTTP/1.0 200 OK\r\nContent-Type: text/html"),
            None
        );
    }

    #[test]
    fn preview_redirects_stay_inside_their_preview() {
        use super::preview_location;
        let at = |location: &str| preview_location("tok", "/app/page?x=1", location);
        assert_eq!(
            at("/login?next=1").as_deref(),
            Some("/v1/preview/tok/login?next=1")
        );
        assert_eq!(at("step2").as_deref(), Some("/v1/preview/tok/app/step2"));
        assert_eq!(at("../up#top").as_deref(), Some("/v1/preview/tok/up#top"));
        for hostile in [
            "https://evil.example/",
            "//evil.example/",
            "/\\evil.example",
            "/\t/evil.example",
            "javascript:alert(1)",
            "http://guest.invalid:81/",
            "http://user@guest.invalid/",
            "data:text/html,hi",
        ] {
            assert_eq!(at(hostile), None, "{hostile}");
        }
    }
}
