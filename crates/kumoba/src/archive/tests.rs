use super::*;
use crate::{DiskMode, Runtime, RuntimeConfig, SandboxConfig};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const MIB: u64 = 1 << 20;
const SIZE: u64 = 64 * MIB;

fn at(offset: u64) -> usize {
    usize::try_from(offset).unwrap()
}

struct Host {
    root: tempfile::TempDir,
    image: std::path::PathBuf,
}

fn host() -> Host {
    let root = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let image = root.path().join("image.raw");
    let file = File::create(&image).unwrap();
    file.set_len(SIZE).unwrap();
    file.write_all_at(b"start of the image", 0).unwrap();
    file.write_all_at(&vec![0x5a; at(3 * MIB)], 20 * MIB)
        .unwrap();
    file.write_all_at(b"end", SIZE - 3).unwrap();
    Host { root, image }
}

async fn runtime(host: &Host, name: &str, mode: DiskMode) -> Runtime {
    let mut config = RuntimeConfig::new(
        "/usr/bin/false",
        "/usr/bin/false",
        "/usr/bin/false",
        host.root.path().join(name),
    );
    config.disk_mode = Some(mode);
    Runtime::open(config).await.unwrap()
}

async fn collect(mut export: crate::Export) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(chunk) = export.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    bytes
}

fn host_meta() -> serde_json::Map<String, serde_json::Value> {
    serde_json::json!({"labels": {"team": "a"}})
        .as_object()
        .unwrap()
        .clone()
}

async fn guest_disk(sandbox: &mut crate::Sandbox) -> Vec<u8> {
    let snapshot = sandbox.snapshot().await.unwrap();
    std::fs::read(snapshot.path().join("root.raw")).unwrap()
}

fn sandboxes(runtime_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(runtime_dir.join("sandboxes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_raw_sandbox_moves_to_another_host_with_its_disk_and_settings() {
    let host = host();
    let source = runtime(&host, "a", DiskMode::Copy).await;
    let mut config = SandboxConfig::new(&host.image);
    config.vcpus = 2;
    config.memory_mib = 1024;
    let mut sandbox = source.create(config).await.unwrap();
    let export = sandbox.export(host_meta()).await.unwrap();
    assert_eq!(export.info().disk_bytes, SIZE);
    assert!(export.info().data_bytes < 8 * MIB);
    assert_eq!(export.info().host, host_meta());
    let length = export.len();
    let bytes = collect(export).await;
    assert_eq!(bytes.len() as u64, length);
    assert!(bytes.len() < at(8 * MIB), "{} bytes", bytes.len());

    let target = runtime(&host, "b", DiskMode::Layer).await;
    let importing = target.read_archive(&bytes[..]).await.unwrap();
    assert_eq!(importing.info().vcpus, 2);
    assert_eq!(importing.info().host, host_meta());
    let mut imported = importing
        .finish(SandboxConfig::new("unused"))
        .await
        .unwrap();
    assert_eq!(imported.config().vcpus, 2);
    assert_eq!(imported.config().memory_mib, 1024);
    let directory = host
        .root
        .path()
        .join("b/sandboxes")
        .join(imported.id().to_string());
    let disk = std::fs::metadata(directory.join("root.raw")).unwrap();
    assert_eq!(disk.permissions().mode() & 0o777, 0o600);
    assert!(disk.blocks() * 512 < 16 * MIB, "import is not sparse");
    assert_eq!(
        guest_disk(&mut imported).await,
        std::fs::read(&host.image).unwrap()
    );
    let again = target.get(imported.id()).await;
    assert!(matches!(again, Err(Error::InUse)));
}

fn layer_write(directory: &Path, offset: u64, bytes: &'static [u8]) {
    let layer = directory.join(crate::layer::LAYER_FILE);
    std::thread::spawn(move || {
        use imago::{DynStorage, Storage, StorageOpenOptions, SyncFormatAccess, qcow2::Qcow2};
        let file = imago::file::File::open_sync(
            StorageOpenOptions::new()
                .write(true)
                .filename(layer.to_str().unwrap()),
        )
        .unwrap();
        let mut qcow2 =
            Qcow2::<Box<dyn DynStorage>, std::sync::Arc<imago::FormatAccess<_>>>::open_image_sync(
                Box::new(file),
                true,
            )
            .unwrap();
        qcow2.open_implicit_dependencies_sync().unwrap();
        let mut disk = SyncFormatAccess::new(qcow2).unwrap();
        disk.write(bytes, offset).unwrap();
        disk.discard_to_zero(20 * MIB, 64 * 1024).unwrap();
        disk.flush().unwrap();
    })
    .join()
    .unwrap();
}

#[tokio::test]
async fn a_layer_sandbox_exports_the_disk_its_guest_sees() {
    let host = host();
    let source = runtime(&host, "a", DiskMode::Layer).await;
    let mut sandbox = source
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let directory = host
        .root
        .path()
        .join("a/sandboxes")
        .join(sandbox.id().to_string());
    layer_write(&directory, 40 * MIB + 5, b"written by the guest");
    let expected = guest_disk(&mut sandbox).await;
    let bytes = collect(sandbox.export(host_meta()).await.unwrap()).await;
    let target = runtime(&host, "b", DiskMode::Copy).await;
    let mut imported = target
        .read_archive(&bytes[..])
        .await
        .unwrap()
        .finish(SandboxConfig::new("unused"))
        .await
        .unwrap();
    assert!(guest_disk(&mut imported).await == expected);
    assert_eq!(&expected[at(40 * MIB + 5)..][..20], b"written by the guest");
    assert!(
        expected[at(20 * MIB)..][..65536]
            .iter()
            .all(|byte| *byte == 0)
    );
}

struct Forge {
    info: serde_json::Value,
    records: Vec<(u64, Vec<u8>)>,
    end: Option<(u64, u64)>,
    format: u32,
    magic: Vec<u8>,
}

impl Forge {
    fn new() -> Self {
        Self {
            info: serde_json::json!({
                "guestProtocol": kumoba_protocol::VERSION,
                "architecture": std::env::consts::ARCH,
                "diskBytes": 4 * MIB,
                "dataBytes": 6,
                "vcpus": 1,
                "memoryMib": 512,
            }),
            records: vec![(MIB, b"inside".to_vec())],
            end: None,
            format: FORMAT,
            magic: MAGIC.to_vec(),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let manifest = serde_json::to_vec(&self.info).unwrap();
        let mut bytes = self.magic.clone();
        bytes.extend_from_slice(&self.format.to_be_bytes());
        bytes.extend_from_slice(&u32::try_from(manifest.len()).unwrap().to_be_bytes());
        bytes.extend_from_slice(&manifest);
        for (offset, data) in &self.records {
            bytes.extend_from_slice(&offset.to_be_bytes());
            bytes.extend_from_slice(&(data.len() as u64).to_be_bytes());
            bytes.extend_from_slice(data);
        }
        let (offset, length) = self
            .end
            .unwrap_or((self.info["diskBytes"].as_u64().unwrap(), 0));
        bytes.extend_from_slice(&offset.to_be_bytes());
        bytes.extend_from_slice(&length.to_be_bytes());
        let digest = Sha256::digest(&bytes);
        bytes.extend_from_slice(&digest);
        bytes
    }
}

async fn import(target: &Runtime, bytes: &[u8]) -> Result<crate::Sandbox> {
    target
        .read_archive(bytes)
        .await?
        .finish(SandboxConfig::new("unused"))
        .await
}

#[tokio::test]
async fn a_forged_archive_imports_only_when_it_is_well_formed() {
    let host = host();
    let target = runtime(&host, "b", DiskMode::Copy).await;
    let runtime_dir = host.root.path().join("b");
    let mut sandbox = import(&target, &Forge::new().bytes()).await.unwrap();
    let disk = guest_disk(&mut sandbox).await;
    assert_eq!(disk.len() as u64, 4 * MIB);
    assert_eq!(&disk[at(MIB)..][..6], b"inside");
    sandbox.delete().await.unwrap();
    let before = sandboxes(&runtime_dir);

    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut forge = Forge::new();
    forge.magic = b"kumoba-snapshot\0".to_vec();
    cases.push(("magic", forge.bytes()));
    let mut forge = Forge::new();
    forge.format = 2;
    cases.push(("format", forge.bytes()));
    for (field, value) in [
        (
            "guestProtocol",
            serde_json::json!(kumoba_protocol::VERSION + 1),
        ),
        ("architecture", serde_json::json!("sparc")),
        ("diskBytes", serde_json::json!(0)),
        ("diskBytes", serde_json::json!(MAX_DISK_BYTES + 1)),
        ("diskBytes", serde_json::json!(4 * MIB + 100)),
        ("dataBytes", serde_json::json!(5 * MIB)),
        ("dataBytes", serde_json::json!(5)),
        ("dataBytes", serde_json::json!(7)),
        ("vcpus", serde_json::json!(0)),
        ("memoryMib", serde_json::json!(1)),
        ("path", serde_json::json!("/etc/passwd")),
    ] {
        let mut forge = Forge::new();
        forge.info[field] = value;
        cases.push((field, forge.bytes()));
    }
    let mut forge = Forge::new();
    forge.info["host"] = serde_json::json!({"note": "x".repeat(70 * 1024)});
    cases.push(("manifest size", forge.bytes()));
    let mut forge = Forge::new();
    forge.records = vec![(4 * MIB - 3, b"inside".to_vec())];
    cases.push(("beyond the disk", forge.bytes()));
    let mut forge = Forge::new();
    forge.records = vec![(u64::MAX - 2, b"inside".to_vec())];
    cases.push(("offset overflow", forge.bytes()));
    let mut forge = Forge::new();
    forge.records = vec![(MIB, b"ins".to_vec()), (MIB + 1, b"ide".to_vec())];
    cases.push(("overlap", forge.bytes()));
    let mut forge = Forge::new();
    forge.end = Some((MIB, 0));
    cases.push(("end offset", forge.bytes()));
    let good = Forge::new().bytes();
    let mut flipped = good.clone();
    let inside = flipped
        .windows(6)
        .position(|window| window == b"inside")
        .unwrap();
    flipped[inside] ^= 1;
    cases.push(("checksum", flipped));
    cases.push(("truncated", good[..good.len() - 1].to_vec()));
    cases.push(("short header", good[..10].to_vec()));
    let mut trailing = good.clone();
    trailing.push(0);
    cases.push(("trailing bytes", trailing));
    for (name, bytes) in cases {
        let error = import(&target, &bytes).await;
        assert!(
            matches!(error, Err(Error::InvalidInput(_))),
            "{name}: {:?}",
            error.err()
        );
        assert_eq!(sandboxes(&runtime_dir), before, "{name} left files behind");
    }
}

#[tokio::test]
async fn an_import_that_does_not_fit_on_disk_is_refused_before_writing() {
    let host = host();
    let mut config = RuntimeConfig::new(
        "/usr/bin/false",
        "/usr/bin/false",
        "/usr/bin/false",
        host.root.path().join("b"),
    );
    config.disk_mode = Some(DiskMode::Copy);
    config.min_free_disk_bytes = u64::MAX >> 1;
    let target = Runtime::open(config).await.unwrap();
    let result = import(&target, &Forge::new().bytes()).await;
    assert!(
        matches!(result, Err(Error::DiskFull { .. })),
        "{:?}",
        result.err()
    );
    assert!(sandboxes(&host.root.path().join("b")).is_empty());
}

#[tokio::test]
async fn settings_too_large_to_export_are_refused_before_any_byte() {
    let host = host();
    let source = runtime(&host, "a", DiskMode::Copy).await;
    let mut sandbox = source
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let mut large = serde_json::Map::new();
    large.insert("note".into(), serde_json::json!("x".repeat(70 * 1024)));
    assert!(matches!(
        sandbox.export(large).await,
        Err(Error::InvalidInput(_))
    ));
    assert!(sandbox.export(host_meta()).await.is_ok());
}
