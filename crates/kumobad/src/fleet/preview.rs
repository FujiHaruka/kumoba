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

fn viewer_path(host_id: &str, link: &str) -> Option<String> {
    let (path, query) = match link.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (link, None),
    };
    let mut rewritten = host_path(host_id, path)?;
    if let Some(query) = query {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| {
                let value = match (key.as_ref(), value.strip_prefix(&PREFIX[1..])) {
                    ("path", Some(rest)) => format!("{}{host_id}/{rest}", &PREFIX[1..]),
                    _ => value.into_owned(),
                };
                (key.into_owned(), value)
            })
            .collect();
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &pairs {
            serializer.append_pair(key, value);
        }
        rewritten.push('?');
        rewritten.push_str(&serializer.finish());
    }
    Some(rewritten)
}

pub fn relinked(host_id: &str, value: &Value, base: Option<&str>) -> Value {
    let mut value = value.clone();
    for (url, path) in [("url", "path"), ("watchUrl", "watchPath")] {
        let Some(rewritten) = value[path]
            .as_str()
            .and_then(|path| viewer_path(host_id, path))
        else {
            continue;
        };
        value[url] = base.map(|base| format!("{base}{rewritten}")).into();
        value[path] = rewritten.into();
    }
    value
}

impl Fleet {
    pub fn relink(&self, host_id: &str, value: &mut Value) {
        let base = self.public_link("");
        *value = relinked(host_id, value, base.as_deref());
    }
}

pub async fn forward(
    fleet: &Arc<Fleet>,
    mut request: Request<Incoming>,
    browse: bool,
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
    let (head, allowed) = crate::http::preview_head(response.status().as_u16(), browse);
    let mut headers = head
        .body(())
        .map_err(|error| ApiError::Status(502, error.to_string()))?
        .into_parts()
        .0
        .headers;
    for (name, value) in response.headers() {
        if name == hyper::header::LOCATION {
            if let Some(location) = allowed
                .contains(&"location")
                .then(|| value.to_str().ok())
                .flatten()
                .and_then(|location| host_path(&host_id, location))
                .and_then(|location| hyper::header::HeaderValue::from_str(&location).ok())
            {
                headers.insert(hyper::header::LOCATION, location);
            }
        } else if name == hyper::header::CONTENT_LENGTH || allowed.contains(&name.as_str()) {
            headers.insert(name.clone(), value.clone());
        }
    }
    *response.headers_mut() = headers;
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
