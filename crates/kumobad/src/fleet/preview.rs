use super::{Fleet, upstream};
use crate::{
    http::Body,
    service::{ApiError, ApiResult},
};
use hyper::{Request, Response, body::Incoming};
use serde_json::Value;
use std::sync::Arc;

const PREFIX: &str = "/v1/preview/";

fn not_found() -> ApiError {
    ApiError::Status(404, "preview not found".into())
}

pub fn host_path(host_id: &str, path: &str) -> Option<String> {
    path.strip_prefix(PREFIX)
        .map(|rest| format!("{PREFIX}{host_id}/{rest}"))
}

impl Fleet {
    pub fn relink(&self, host_id: &str, value: &mut Value) {
        for (url, path) in [("url", "path"), ("watchUrl", "watchPath")] {
            let Some(rewritten) = value[path]
                .as_str()
                .and_then(|path| host_path(host_id, path))
            else {
                continue;
            };
            value[url] = self.public_link(&rewritten).into();
            value[path] = rewritten.into();
        }
    }
}

pub async fn forward(
    fleet: &Arc<Fleet>,
    mut request: Request<Incoming>,
) -> ApiResult<Response<Body>> {
    let rest = request
        .uri()
        .path()
        .strip_prefix(PREFIX)
        .ok_or_else(not_found)?;
    let (host_id, token_and_path) = rest.split_once('/').ok_or_else(not_found)?;
    let host_id = host_id.to_string();
    let target = format!(
        "{PREFIX}{token_and_path}{}",
        request
            .uri()
            .query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default()
    );
    let host = fleet.registry.host(&host_id).ok_or_else(not_found)?;
    let upstream = host.upstream.as_ref().map_err(|_| not_found())?;
    if host.status().identity_refused.is_some() {
        return Err(not_found());
    }
    let preview = upstream.preview.as_ref().ok_or_else(|| {
        ApiError::Status(
            502,
            format!("host {host_id} has no preview URL in this fleet"),
        )
    })?;
    *request.uri_mut() = target
        .parse()
        .map_err(|_| ApiError::bad_request("invalid preview path"))?;
    let headers = request.headers_mut();
    headers.remove(hyper::header::AUTHORIZATION);
    headers.remove(hyper::header::TRANSFER_ENCODING);
    headers.insert(
        hyper::header::HOST,
        hyper::header::HeaderValue::from_str(preview.authority())
            .map_err(|error| ApiError::Status(500, error.to_string()))?,
    );
    let client = hyper::upgrade::on(&mut request);
    let mut sender = preview
        .connect()
        .await
        .map_err(|why| upstream::unavailable(&host_id, &why))?;
    let mut response = sender
        .send_request(request)
        .await
        .map_err(|error| upstream::unavailable(&host_id, &error.to_string()))?;
    if let Some(location) = response
        .headers()
        .get(hyper::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| host_path(&host_id, location))
        .and_then(|location| hyper::header::HeaderValue::from_str(&location).ok())
    {
        response
            .headers_mut()
            .insert(hyper::header::LOCATION, location);
    }
    Ok(upstream::splice(response, client))
}

#[cfg(test)]
mod tests {
    use super::host_path;

    #[test]
    fn preview_paths_gain_the_host_after_the_prefix() {
        assert_eq!(
            host_path("h1", "/v1/preview/tok/app/?q=1").as_deref(),
            Some("/v1/preview/h1/tok/app/?q=1")
        );
        assert_eq!(host_path("h1", "/elsewhere"), None);
        assert_eq!(host_path("h1", "https://evil.example/v1/preview/x"), None);
    }
}
