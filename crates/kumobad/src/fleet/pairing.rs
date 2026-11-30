use super::{hosts::Credentials, upstream::Target};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub const PREFIX: &str = "kfp1.";
const DEFAULT_NAME: &str = "kumobad-fleet";
const REPLY_LIMIT: usize = 64 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Code {
    pub url: String,
    pub preview_url: Option<String>,
    pub fingerprint: String,
    pub pairing_token: String,
}

pub fn is_code(text: &str) -> bool {
    text.trim().starts_with(PREFIX)
}

pub fn decode(text: &str) -> Result<Code, String> {
    let invalid = || {
        "that is not a pairing code: copy the whole kfp1.… line `kumobad host init` or `kumobad host pair-code` printed".to_string()
    };
    let encoded = text.trim().strip_prefix(PREFIX).ok_or_else(invalid)?;
    let json = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    let code: Code = serde_json::from_slice(&json).map_err(|_| invalid())?;
    super::upstream::parse_fingerprint(&code.fingerprint).map_err(|_| invalid())?;
    if !code.url.starts_with("https://") {
        return Err(format!(
            "the pairing code names {}, but pairing needs an https:// URL",
            code.url
        ));
    }
    Ok(code)
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[derive(Debug)]
pub struct Paired {
    pub host_id: String,
    pub credentials: Credentials,
    pub not_after_ms: u64,
}

impl Paired {
    pub fn describe(&self) -> String {
        let parsed = self.credentials.cert_pem.as_deref().and_then(|pem| {
            let (_, pem) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).ok()?;
            let certificate = pem.parse_x509().ok()?;
            let name = certificate
                .subject()
                .iter_common_name()
                .next()
                .and_then(|name| name.as_str().ok())
                .unwrap_or("")
                .to_string();
            Some((name, certificate.raw_serial_as_string()))
        });
        match parsed {
            Some((name, serial)) => {
                format!("client certificate CN={name} serial {serial}")
            }
            None => "a client certificate".into(),
        }
    }
}

fn refusal(status: u16, reply: &Value) -> String {
    let message = reply["message"].as_str().unwrap_or("");
    match (status, reply["error"].as_str()) {
        (403, _) if message.contains("pair-code") => {
            format!("the host refused the pairing code: {message}")
        }
        (403, _) => format!(
            "the host refused the pairing code: {message}. A code works once and for about an hour; run `kumobad host pair-code` on the host for a new one"
        ),
        (404, _) => {
            "the host is not set up for pairing: run `kumobad host init` on it first".into()
        }
        (429, _) => format!("the host refused more pairing attempts for now: {message}"),
        (400, _) => format!("the host could not use the pairing request: {message}"),
        (_, code) => format!(
            "the host answered the pairing request with {status} {}: {message}",
            code.unwrap_or("")
        ),
    }
}

pub async fn pair(code: &Code, url: &str, name: Option<&str>) -> Result<Paired, String> {
    pair_within(code, url, name, REPLY_TIMEOUT).await
}

pub async fn pair_within(
    code: &Code,
    url: &str,
    name: Option<&str>,
    timeout: Duration,
) -> Result<Paired, String> {
    if !url.starts_with("https://") {
        return Err(format!(
            "{url}: pairing needs an https:// URL, since the code's fingerprint is checked only over TLS"
        ));
    }
    let name = name.unwrap_or(DEFAULT_NAME);
    if !valid_name(name) {
        return Err(format!(
            "--name {name:?}: use 1 to 64 letters, digits, `.`, `_` or `-`"
        ));
    }
    let key = rcgen::KeyPair::generate().map_err(|error| error.to_string())?;
    let mut params =
        rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|error| error.to_string())?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let csr = params
        .serialize_request(&key)
        .and_then(|request| request.pem())
        .map_err(|error| error.to_string())?;
    let pinned = Credentials {
        fingerprint: Some(code.fingerprint.clone()),
        ..Credentials::default()
    };
    let target = Target::new(url, &pinned, false)?;
    let mut sender = target
        .connect::<Full<Bytes>>()
        .await
        .map_err(|why| format!("cannot reach {url}: {why}"))?;
    let body = json!({"pairingToken": code.pairing_token, "csr": csr, "name": name});
    let request = Request::post("/v1/pair")
        .header("host", target.authority())
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|error| error.to_string())?;
    let exchange = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|error| format!("the pairing request to {url} failed: {error}"))?;
        let status = response.status().as_u16();
        let bytes = Limited::new(response.into_body(), REPLY_LIMIT)
            .collect()
            .await
            .map_err(|error| {
                format!("the pairing reply from {url} broke off or is too large: {error}")
            })?
            .to_bytes();
        Ok::<_, String>((status, bytes))
    };
    let (status, bytes) = tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| {
            format!(
                "{url} did not finish answering the pairing request within {} s",
                timeout.as_secs_f32()
            )
        })??;
    let reply: Value = serde_json::from_slice(&bytes)
        .map_err(|_| format!("{url} sent an unreadable pairing reply (HTTP {status})"))?;
    if status != 200 {
        return Err(refusal(status, &reply));
    }
    let field = |name: &str| {
        reply[name]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("the pairing reply from {url} has no {name}"))
    };
    Ok(Paired {
        host_id: field("hostId")?,
        not_after_ms: reply["notAfterMs"].as_u64().unwrap_or(0),
        credentials: Credentials {
            token: field("token")?,
            ca_pem: None,
            fingerprint: Some(code.fingerprint.clone()),
            cert_pem: Some(field("certificate")?),
            key_pem: Some(key.serialize_pem()),
        },
    })
}

#[cfg(test)]
pub fn encode(code: &Value) -> String {
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(code.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_kfp1_and_base64url_json_with_an_https_url_and_a_fingerprint() {
        let good = json!({
            "url": "https://10.0.0.5:7788", "previewUrl": null,
            "fingerprint": "ab".repeat(32), "pairingToken": "t".repeat(43)
        });
        let code = decode(&encode(&good)).unwrap();
        assert_eq!(code.url, "https://10.0.0.5:7788");
        assert_eq!(code.preview_url, None);
        assert!(is_code(&format!("  {}", encode(&good))));
        for bad in [
            "kfp1.not base64".to_string(),
            "kfp2.e30".to_string(),
            encode(&json!({"url": "https://x"})),
            encode(&json!({
                "url": "https://x:1", "previewUrl": null, "fingerprint": "zz", "pairingToken": "t"
            })),
        ] {
            assert!(
                decode(&bad).unwrap_err().contains("not a pairing code"),
                "{bad}"
            );
        }
        let plain = encode(&json!({
            "url": "http://10.0.0.5:7788", "previewUrl": null,
            "fingerprint": "ab".repeat(32), "pairingToken": "t"
        }));
        assert!(decode(&plain).unwrap_err().contains("https://"));
    }

    #[test]
    fn refusals_say_what_to_do_next() {
        let reply = json!({"error": "forbidden", "message": "pairing token is invalid"});
        assert!(refusal(403, &reply).contains("kumobad host pair-code"));
        assert!(refusal(404, &json!({})).contains("kumobad host init"));
        assert!(!valid_name("bad name"));
        assert!(valid_name("fleet-1.prod_a"));
        assert!(!valid_name(&"a".repeat(65)));
    }
}
