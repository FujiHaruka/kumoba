use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    #[default]
    Open,
    Allowlist,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkSpec {
    #[serde(default)]
    #[schemars(
        description = "open reaches the public internet, allowlist only the listed hosts, blocked nothing"
    )]
    pub mode: NetworkMode,
    #[serde(default)]
    #[schemars(
        description = "What an allowlist permits: host names, *.example.com for subdomains, IP addresses and CIDR ranges, each on ports 80 and 443 or on the one given as :port"
    )]
    pub hosts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateRequest {
    #[schemars(description = "Image to boot, one of the names `images` lists")]
    pub image: String,
    #[serde(default)]
    #[schemars(
        description = "Free-form key=value labels to find the sandbox by later; a key is not empty and has no `:`",
        extend("propertyNames" = {"pattern": "^[^:]+$"})
    )]
    pub labels: BTreeMap<String, String>,
    #[serde(default = "default_cpu")]
    #[schemars(description = "Virtual CPUs")]
    pub cpu: u8,
    #[serde(default = "default_memory")]
    #[schemars(description = "Memory in MiB")]
    pub memory_mib: u32,
    #[serde(default)]
    #[schemars(description = "Stop after this many idle minutes; 0 never stops")]
    pub auto_stop_minutes: u32,
    #[serde(default)]
    #[schemars(description = "Delete this many minutes after stopping")]
    pub auto_delete_minutes: Option<u32>,
    #[serde(default)]
    #[schemars(description = "Outbound network policy")]
    pub network: NetworkSpec,
    #[serde(default)]
    #[schemars(
        description = "Also boot it; at the running limit this fails with capacity before any disk is copied"
    )]
    pub start: bool,
    #[serde(default)]
    #[schemars(
        description = "With start, wait up to this many milliseconds for a running slot (at most 600000)",
        range(max = 600_000)
    )]
    pub wait_ms: u64,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    #[schemars(
        description = "Where a kumobad fleet should place the sandbox, such as {\"zone\": \"a\"}; a single kumobad accepts and ignores it"
    )]
    pub placement: serde_json::Map<String, serde_json::Value>,
}

pub const MAX_WAIT_MS: u64 = 600_000;

pub const DEFAULT_CPU: u8 = 2;
pub const DEFAULT_MEMORY_MIB: u32 = 4096;

fn default_cpu() -> u8 {
    DEFAULT_CPU
}

fn default_memory() -> u32 {
    DEFAULT_MEMORY_MIB
}

fn default_image() -> String {
    "default".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateRequest {
    #[serde(default)]
    #[schemars(
        description = "Replace the labels; a key is not empty and has no `:`",
        extend("propertyNames" = {"pattern": "^[^:]+$"})
    )]
    pub labels: Option<BTreeMap<String, String>>,
    #[serde(default)]
    #[schemars(
        description = "Replace the network policy; on a started sandbox it applies at once and closes open connections it no longer allows"
    )]
    pub network: Option<NetworkSpec>,
    #[serde(default)]
    #[schemars(
        description = "With network, remove in the same step every secret the new policy no longer reaches; the answer lists them in droppedSecrets"
    )]
    pub drop_unreachable_secrets: bool,
    #[serde(default)]
    #[schemars(description = "Stop after this many idle minutes; 0 never stops")]
    pub auto_stop_minutes: Option<u32>,
    #[serde(default)]
    #[schemars(description = "Delete this many minutes after stopping; null keeps it")]
    pub auto_delete_minutes: Option<Option<u32>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Updated {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped_secrets: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub id: String,
    pub image: String,
    pub labels: BTreeMap<String, String>,
    pub cpu: u8,
    pub memory_mib: u32,
    pub auto_stop_minutes: u32,
    pub auto_delete_minutes: Option<u32>,
    pub network: NetworkSpec,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_changed_at_ms: Option<u64>,
}

impl Meta {
    pub fn running(&self) -> bool {
        self.started_at_ms.is_some() && self.stopped_at_ms.is_none()
    }
}

pub const MAX_IMAGE_NAME: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Archived {
    pub image: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_stop_minutes: u32,
    #[serde(default)]
    pub auto_delete_minutes: Option<u32>,
    #[serde(default)]
    pub network: NetworkSpec,
    #[serde(default)]
    pub created_at_ms: Option<u64>,
    #[serde(default)]
    pub started_at_ms: Option<u64>,
    #[serde(default)]
    pub stopped_at_ms: Option<u64>,
}

impl Archived {
    pub fn of(meta: &Meta) -> Self {
        Self {
            image: meta.image.clone(),
            labels: meta.labels.clone(),
            auto_stop_minutes: meta.auto_stop_minutes,
            auto_delete_minutes: meta.auto_delete_minutes,
            network: meta.network.clone(),
            created_at_ms: Some(meta.created_at_ms),
            started_at_ms: meta.started_at_ms,
            stopped_at_ms: meta.stopped_at_ms,
        }
    }
}

pub fn stop_marker(meta: &Meta) -> u64 {
    meta.stopped_at_ms.unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    #[serde(flatten)]
    pub meta: Meta,
    pub state: &'static str,
    pub last_activity_at_ms: u64,
    pub active_operations: usize,
    pub open_previews: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecRequest {
    #[schemars(description = "Program and arguments, run without a shell")]
    pub argv: Vec<String>,
    #[serde(default)]
    #[schemars(description = "Working directory inside the guest")]
    pub cwd: Option<String>,
    #[serde(default)]
    #[schemars(description = "Extra environment variables")]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_timeout")]
    #[schemars(description = "Kill the command after this many milliseconds")]
    pub timeout_ms: u64,
    #[serde(default)]
    #[schemars(description = "Guest user to run as")]
    pub user: Option<String>,
}

fn default_timeout() -> u64 {
    600_000
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRequest {
    #[serde(default = "default_image")]
    #[schemars(description = "Image to boot, one of the names `images` lists")]
    pub image: String,
    #[schemars(description = "Program and arguments, run without a shell")]
    pub argv: Vec<String>,
    #[serde(default)]
    #[schemars(description = "Working directory inside the guest")]
    pub cwd: Option<String>,
    #[serde(default)]
    #[schemars(description = "Extra environment variables")]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_timeout")]
    #[schemars(description = "Kill the command after this many milliseconds")]
    pub timeout_ms: u64,
    #[serde(default)]
    #[schemars(description = "Guest user to run as")]
    pub user: Option<String>,
    #[serde(default = "default_cpu")]
    #[schemars(description = "Virtual CPUs")]
    pub cpu: u8,
    #[serde(default = "default_memory")]
    #[schemars(description = "Memory in MiB")]
    pub memory_mib: u32,
    #[serde(default)]
    #[schemars(description = "Outbound network policy")]
    pub network: NetworkSpec,
    #[serde(default)]
    #[schemars(
        description = "Free-form key=value labels for the temporary sandbox; a key is not empty and has no `:`",
        extend("propertyNames" = {"pattern": "^[^:]+$"})
    )]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    #[schemars(
        description = "Wait up to this many milliseconds for a running slot (at most 600000)",
        range(max = 600_000)
    )]
    pub wait_ms: u64,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    #[schemars(
        description = "Where a kumobad fleet should place the sandbox, such as {\"zone\": \"a\"}; a single kumobad accepts and ignores it"
    )]
    pub placement: serde_json::Map<String, serde_json::Value>,
}

impl RunRequest {
    pub fn split(self) -> (CreateRequest, ExecRequest) {
        (
            CreateRequest {
                image: self.image,
                labels: self.labels,
                cpu: self.cpu,
                memory_mib: self.memory_mib,
                auto_stop_minutes: 0,
                auto_delete_minutes: None,
                network: self.network,
                start: true,
                wait_ms: self.wait_ms,
                placement: self.placement,
            },
            ExecRequest {
                argv: self.argv,
                cwd: self.cwd,
                env: self.env,
                timeout_ms: self.timeout_ms,
                user: self.user,
            },
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretSpec {
    #[schemars(description = "Name to refer to the secret by")]
    pub name: String,
    #[schemars(description = "Secret value; never enters the guest")]
    pub value: String,
    #[schemars(description = "HTTPS hosts the value is injected into")]
    pub hosts: Vec<String>,
    #[schemars(description = "Guest environment variables that hold a placeholder")]
    pub env_vars: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretsRequest {
    #[schemars(description = "The full set of secrets for this sandbox, as a JSON array")]
    pub secrets: Vec<SecretSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteSecretsRequest {
    #[schemars(description = "Secret names to remove from every sandbox")]
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewRequest {
    #[schemars(description = "Port inside the guest")]
    pub port: u16,
    #[schemars(description = "Seconds the link stays valid, up to 3600")]
    pub ttl_seconds: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShellRequest {
    #[serde(default)]
    #[schemars(description = "Program and arguments; empty starts the user's login shell")]
    pub argv: Vec<String>,
    #[serde(default)]
    #[schemars(description = "Working directory inside the guest (default /workspace)")]
    pub cwd: Option<String>,
    #[serde(default)]
    #[schemars(description = "Extra environment variables")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    #[schemars(description = "Guest user to log in as")]
    pub user: Option<String>,
    #[serde(default = "default_rows")]
    #[schemars(description = "Terminal height in rows; the CLI fills it in")]
    pub rows: u16,
    #[serde(default = "default_cols")]
    #[schemars(description = "Terminal width in columns; the CLI fills it in")]
    pub cols: u16,
}

fn default_rows() -> u16 {
    24
}

fn default_cols() -> u16 {
    80
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopRequest {
    #[serde(default = "default_link_ttl")]
    #[schemars(description = "Seconds the live view link stays valid, up to 3600")]
    pub ttl_seconds: u32,
    #[serde(default)]
    #[schemars(description = "Guest user that owns the desktop session")]
    pub user: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Live view to link to: stream is kumoba's own viewer, vnc is noVNC. An image without the stream viewer gets vnc"
    )]
    pub viewer: DesktopViewer,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DesktopViewer {
    #[default]
    Stream,
    Vnc,
}

fn default_link_ttl() -> u32 {
    3600
}

pub fn labels_match(labels: &BTreeMap<String, String>, filter: &[(String, String)]) -> bool {
    filter
        .iter()
        .all(|(key, value)| labels.get(key).is_some_and(|actual| actual == value))
}

pub fn check_label_keys(labels: &BTreeMap<String, String>) -> Result<(), String> {
    match labels
        .keys()
        .find(|key| key.is_empty() || key.contains(':'))
    {
        Some(key) => Err(format!(
            "label key {key:?} is not valid: a key must not be empty or contain `:`"
        )),
        None => Ok(()),
    }
}

pub fn label_filter<'a>(
    values: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<(String, String)>, String> {
    values
        .into_iter()
        .map(|value| match value.split_once(':') {
            Some((key, rest)) if !key.is_empty() => Ok((key.to_string(), rest.to_string())),
            _ => Err(format!("label filter must be key:value, got {value:?}")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_filter_is_key_colon_value() {
        let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
        assert_eq!(
            label_filter(["task:fix-tests", "k:", "url:http://x:1"]),
            Ok(vec![
                pair("task", "fix-tests"),
                pair("k", ""),
                pair("url", "http://x:1")
            ])
        );
        assert_eq!(label_filter([]), Ok(vec![]));
        for malformed in ["task=fix-tests", "", ":v", "task"] {
            let error = label_filter(["team:a", malformed]).unwrap_err();
            assert!(error.contains("key:value"), "{malformed}: {error}");
            assert!(error.contains(malformed), "{malformed}: {error}");
        }
    }

    #[test]
    fn a_label_key_is_not_empty_and_has_no_colon() {
        let labels = |key: &str| {
            BTreeMap::from([
                ("team".to_string(), "a".to_string()),
                (key.to_string(), "v".to_string()),
            ])
        };
        for valid in ["task", "app.kubernetes.io/name", "a=b", "x y"] {
            assert_eq!(check_label_keys(&labels(valid)), Ok(()), "{valid}");
        }
        for invalid in ["", ":", "task:id", ":task"] {
            let error = check_label_keys(&labels(invalid)).unwrap_err();
            assert!(
                error.contains(&format!("{invalid:?}")),
                "{invalid}: {error}"
            );
        }
    }

    #[test]
    fn label_filter_requires_every_pair() {
        let labels = BTreeMap::from([("org".into(), "a".into()), ("session".into(), "s".into())]);
        assert!(labels_match(&labels, &[("org".into(), "a".into())]));
        assert!(!labels_match(
            &labels,
            &[("org".into(), "a".into()), ("session".into(), "x".into())]
        ));
        assert!(labels_match(&labels, &[]));
    }

    #[test]
    fn create_defaults_to_open_network_and_no_auto_delete() {
        let request: CreateRequest = serde_json::from_str(r#"{"image":"default"}"#).unwrap();
        assert_eq!(request.network.mode, NetworkMode::Open);
        assert_eq!(request.auto_delete_minutes, None);
        assert_eq!(request.cpu, 2);
    }

    #[test]
    fn run_defaults_to_the_default_image() {
        let request: RunRequest = serde_json::from_str(r#"{"argv":["true"]}"#).unwrap();
        let (create, exec) = request.split();
        assert_eq!(create.image, "default");
        assert_eq!(exec.argv, ["true"]);
        assert_eq!(exec.timeout_ms, 600_000);
    }
}
