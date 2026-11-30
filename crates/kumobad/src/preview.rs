use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::path::Path;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    #[default]
    Control,
    Watch,
}

impl Access {
    fn is_control(&self) -> bool {
        *self == Self::Control
    }

    fn domain(self) -> &'static [u8] {
        match self {
            Self::Control => b"",
            Self::Watch => b"kumoba watch link\0",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewClaims {
    pub sandbox_id: String,
    pub port: u16,
    pub exp_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_view: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub view: bool,
    #[serde(default, skip_serializing_if = "Access::is_control")]
    pub access: Access,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewTokens {
    pub control: String,
    pub watch: String,
}

impl ViewTokens {
    pub fn for_access(&self, access: Access) -> &str {
        match access {
            Access::Control => &self.control,
            Access::Watch => &self.watch,
        }
    }
}

pub struct PreviewKey(Vec<u8>);

impl PreviewKey {
    pub fn load_or_create(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) if bytes.len() == 32 => return Ok(Self(bytes)),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut key = vec![0u8; 32];
        getrandom(&mut key)?;
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        std::io::Write::write_all(&mut file, &key)?;
        std::fs::set_permissions(
            file.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(Self(key))
    }

    #[cfg(test)]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    fn mac(&self, access: Access, payload: &str) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(&self.0).expect("HMAC accepts any key length");
        mac.update(access.domain());
        mac.update(payload.as_bytes());
        mac
    }

    pub fn sign(&self, claims: &PreviewClaims) -> String {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).expect("claims serialize"));
        let signature =
            URL_SAFE_NO_PAD.encode(self.mac(claims.access, &payload).finalize().into_bytes());
        format!("{payload}.{signature}")
    }

    pub fn verify(&self, token: &str, now_ms: u64) -> Option<PreviewClaims> {
        let (payload, signature) = token.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        let access = [Access::Control, Access::Watch]
            .into_iter()
            .find(|access| self.mac(*access, payload).verify_slice(&signature).is_ok())?;
        let claims: PreviewClaims =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        (claims.access == access && claims.exp_ms > now_ms).then_some(claims)
    }

    pub fn view_tokens(&self, sandbox_id: &str) -> ViewTokens {
        let derive = |purpose: &str| {
            let mut mac = HmacSha256::new_from_slice(&self.0).expect("HMAC accepts any key length");
            mac.update(b"kumoba view token\0");
            mac.update(purpose.as_bytes());
            mac.update(b"\0");
            mac.update(sandbox_id.as_bytes());
            mac.finalize()
                .into_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        ViewTokens {
            control: derive("control"),
            watch: derive("watch"),
        }
    }
}

pub(crate) fn getrandom(buffer: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(exp_ms: u64) -> PreviewClaims {
        PreviewClaims {
            sandbox_id: "s1".into(),
            port: 6081,
            exp_ms,
            host_view: false,
            view: false,
            access: Access::Control,
        }
    }

    #[test]
    fn signed_token_round_trips_until_expiry() {
        let key = PreviewKey::from_bytes(&[7; 32]);
        let token = key.sign(&claims(2_000));
        assert_eq!(key.verify(&token, 1_000), Some(claims(2_000)));
        assert_eq!(key.verify(&token, 2_000), None);
    }

    #[test]
    fn tampered_or_foreign_tokens_are_rejected() {
        let key = PreviewKey::from_bytes(&[7; 32]);
        let token = key.sign(&claims(2_000));
        let (payload, signature) = token.split_once('.').unwrap();
        let forged = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&PreviewClaims {
                port: 22,
                ..claims(2_000)
            })
            .unwrap(),
        );
        assert_eq!(key.verify(&format!("{forged}.{signature}"), 1_000), None);
        assert_eq!(PreviewKey::from_bytes(&[8; 32]).verify(&token, 1_000), None);
        assert_eq!(key.verify(payload, 1_000), None);
    }

    #[test]
    fn a_live_view_token_says_so_and_older_tokens_stay_guest_ports() {
        let key = PreviewKey::from_bytes(&[7; 32]);
        let live = PreviewClaims {
            host_view: true,
            ..claims(2_000)
        };
        assert_eq!(key.verify(&key.sign(&live), 1_000), Some(live));
        let older = URL_SAFE_NO_PAD.encode(r#"{"sandboxId":"s1","port":6081,"expMs":2000}"#);
        let signature =
            URL_SAFE_NO_PAD.encode(key.mac(Access::Control, &older).finalize().into_bytes());
        assert_eq!(
            key.verify(&format!("{older}.{signature}"), 1_000),
            Some(claims(2_000))
        );
    }

    fn edited(token: &str, edit: impl Fn(&mut serde_json::Value)) -> String {
        let (payload, signature) = token.split_once('.').unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
        edit(&mut value);
        format!(
            "{}.{signature}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap())
        )
    }

    #[test]
    fn a_watch_link_keeps_its_access_and_cannot_be_edited_into_control() {
        let key = PreviewKey::from_bytes(&[7; 32]);
        let watch = PreviewClaims {
            access: Access::Watch,
            ..claims(2_000)
        };
        let token = key.sign(&watch);
        assert_eq!(key.verify(&token, 1_000), Some(watch));
        let control = edited(&token, |value| {
            value.as_object_mut().unwrap().remove("access");
        });
        assert_eq!(key.verify(&control, 1_000), None);
        let spelled = edited(&token, |value| value["access"] = "control".into());
        assert_eq!(key.verify(&spelled, 1_000), None);
        let upgraded = edited(&key.sign(&claims(2_000)), |value| {
            value["access"] = "watch".into();
        });
        assert_eq!(key.verify(&upgraded, 1_000), None);
        let crossed = |claims: &PreviewClaims, domain: Access| {
            let payload =
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).expect("claims serialize"));
            let signature =
                URL_SAFE_NO_PAD.encode(key.mac(domain, &payload).finalize().into_bytes());
            format!("{payload}.{signature}")
        };
        assert_eq!(
            key.verify(&crossed(&claims(2_000), Access::Watch), 1_000),
            None
        );
        let watch_claims = key.verify(&token, 1_000).unwrap();
        assert_eq!(
            key.verify(&crossed(&watch_claims, Access::Control), 1_000),
            None
        );
        let (payload, signature) = token.split_once('.').unwrap();
        let legacy = key.mac(Access::Control, payload);
        assert!(
            legacy
                .verify_slice(&URL_SAFE_NO_PAD.decode(signature).unwrap())
                .is_err(),
            "a daemon that knows no watch links would read this one as control"
        );
    }

    #[test]
    fn view_tokens_differ_by_sandbox_and_access_and_suit_the_engine() {
        let key = PreviewKey::from_bytes(&[7; 32]);
        let one = key.view_tokens("s1");
        assert_eq!(one, key.view_tokens("s1"));
        assert_ne!(one.control, one.watch);
        assert_ne!(one, key.view_tokens("s2"));
        assert_ne!(one, PreviewKey::from_bytes(&[8; 32]).view_tokens("s1"));
        for token in [&one.control, &one.watch] {
            assert_eq!(token.len(), 64);
            assert!(token.chars().all(|character| character.is_ascii_hexdigit()));
        }
        assert_eq!(one.for_access(Access::Watch), one.watch);
        assert_eq!(one.for_access(Access::Control), one.control);
    }
}
