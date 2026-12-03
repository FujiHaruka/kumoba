mod admission;
mod agent;
pub use agent::{Agent, ShellReceiver, ShellSender, Upload};
pub use kumoba_protocol::{ShellInput, ShellOutput};
mod config;
mod mounts;
pub use kumoba_protocol::HostMount;
pub use mounts::validate_host_mounts;
mod platform;
pub use platform::HostPlatform;
mod archive;
mod bases;
mod boot_failure;
pub use boot_failure::BootFailure;
mod desktop;
mod disk_copy;
mod disk_space;
pub use disk_space::{DiskClaim, DiskSpace, disk_space};
mod egress;
mod layer;
pub use egress::{
    AccessDecision, AccessRecord, EgressConfig, PrivateAllow, PrivatePorts, UpstreamProxy,
};
mod execution;
mod public_http;
mod runtime;
mod secret_https;
mod secret_stream;
mod secrets;
mod session;
mod snapshot_image;
pub use snapshot_image::{SnapshotImage, SnapshotImageInfo};

pub use archive::ArchiveInfo;
pub use config::{
    AccessSink, Command, DiskMode, DiskProbe, ExecOutput, ExecSummary, ExitSink, GuestPath,
    Network, RuntimeConfig, SANDBOX_MEMORY_MIB, SANDBOX_VCPUS, SandboxConfig, SandboxId, State,
    StopOutcome, Termination, VmExit,
};
pub use runtime::{
    Capacity, Importing, MACHINE_FILES, MAX_RUNNING_LIMIT, Reservation, Runtime, Snapshot,
};
pub use session::{Export, Sandbox, Tunnel};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid configuration: {0}")]
    InvalidInput(String),
    #[error("state directory or sandbox is already owned by another handle or process")]
    InUse,
    #[error("sandbox is not running")]
    NotRunning,
    #[error("sandbox has been deleted")]
    Deleted,
    #[error("running sandbox capacity exhausted")]
    Capacity,
    #[error(
        "the sandbox needs {memory_mib} MiB of memory, more than this host's memory budget of {budget_mib} MiB"
    )]
    ExceedsHostMemory { memory_mib: u64, budget_mib: u64 },
    #[error(
        "not enough free disk: the copy needs {} MiB, {} MiB are free and {} MiB must stay free",
        needed_bytes >> 20,
        free_bytes >> 20,
        min_free_bytes >> 20
    )]
    DiskFull {
        needed_bytes: u64,
        free_bytes: u64,
        min_free_bytes: u64,
    },
    #[error("sandbox has a pending disk operation")]
    Busy,
    #[error("boot failed: {0}")]
    Boot(String),
    #[error("boot failed: {0}")]
    BootFailed(BootFailure),
    #[error("guest operation failed: {0}")]
    Guest(String),
    #[error("guest connection failed; operation outcome may be unknown: {0}")]
    OutcomeUnknown(String),
    #[error("invalid guest protocol: {0}")]
    Protocol(String),
    #[error("snapshot requires a cleanly stopped sandbox")]
    NotClean,
    #[error("snapshot integrity check failed")]
    Integrity,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("background operation failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

pub use egress::{EgressEndpoint, HttpConnectPolicy, local_ipv4_addresses};

pub use secrets::{SecretBackup, SecretChange, SecretId, SecretMetadata, SecretStore, SecretValue};

#[cfg(test)]
mod secrets_vm_tests;

pub use desktop::{DesktopAction, DesktopConfig, DesktopInfo, DesktopScreenshot, MouseButton};
