use imago::{
    DynStorage, Storage, StorageOpenOptions, SyncFormatAccess, file::File as ImagoFile,
    qcow2::Qcow2,
};
use kumoba::{DiskMode, Runtime, RuntimeConfig, SandboxConfig};
use std::{
    os::unix::fs::{FileExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const MIB: u64 = 1 << 20;
const IMAGE_SIZE: u64 = 64 * MIB;

struct Host {
    _root: tempfile::TempDir,
    state: PathBuf,
    image: PathBuf,
}

fn host() -> Host {
    let root = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let image = base.join("image.raw");
    let file = std::fs::File::create(&image).unwrap();
    file.set_len(IMAGE_SIZE).unwrap();
    file.write_all_at(b"image start", 0).unwrap();
    file.write_all_at(b"image middle", IMAGE_SIZE / 2).unwrap();
    Host {
        state: base.join("state"),
        image,
        _root: root,
    }
}

async fn open_runtime(host: &Host, mode: Option<DiskMode>) -> Runtime {
    let mut config = RuntimeConfig::new(
        "/usr/bin/false",
        "/usr/bin/false",
        "/usr/bin/false",
        &host.state,
    );
    config.disk_mode = mode;
    config.boot_timeout = Duration::from_secs(5);
    Runtime::open(config).await.unwrap()
}

fn sandbox_dir(host: &Host, id: kumoba::SandboxId) -> PathBuf {
    host.state.join("sandboxes").join(id.to_string())
}

fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn manifest(directory: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).unwrap()).unwrap()
}

fn guest_write(directory: &Path, offset: u64, bytes: &'static [u8]) {
    let layer = directory.join("root.qcow2");
    std::thread::spawn(move || write_layer(&layer, offset, bytes))
        .join()
        .unwrap();
}

fn write_layer(layer: &Path, offset: u64, bytes: &[u8]) {
    let file = ImagoFile::open_sync(
        StorageOpenOptions::new()
            .write(true)
            .filename(layer.to_str().unwrap()),
    )
    .unwrap();
    let mut qcow2 = Qcow2::<Box<dyn DynStorage>, Arc<imago::FormatAccess<_>>>::open_image_sync(
        Box::new(file),
        true,
    )
    .unwrap();
    qcow2.open_implicit_dependencies_sync().unwrap();
    let disk = SyncFormatAccess::new(qcow2).unwrap();
    disk.write(bytes, offset).unwrap();
    disk.flush().unwrap();
}

#[tokio::test]
async fn layer_sandboxes_share_one_base_and_keep_only_their_writes() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    assert_eq!(runtime.disk_mode(), DiskMode::Layer);
    assert_eq!(runtime.base_ready(&host.image), Some(false));
    let mut first = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let mut second = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    assert_eq!(runtime.base_ready(&host.image), Some(true));
    let one = sandbox_dir(&host, first.id());
    let two = sandbox_dir(&host, second.id());
    for directory in [&one, &two] {
        assert_eq!(
            names(directory),
            ["base.raw", "disk.lock", "manifest.json", "root.qcow2"]
        );
        assert_eq!(manifest(directory)["disk"], "layer");
        assert_eq!(manifest(directory)["version"], 3);
        let layer = std::fs::metadata(directory.join("root.qcow2")).unwrap();
        assert!(
            layer.blocks() * 512 < 4 * MIB,
            "{} bytes",
            layer.blocks() * 512
        );
    }
    let base_one = std::fs::metadata(one.join("base.raw")).unwrap();
    let base_two = std::fs::metadata(two.join("base.raw")).unwrap();
    assert_eq!(base_one.ino(), base_two.ino());
    assert_eq!(base_one.nlink(), 3);
    assert_eq!(base_one.permissions().mode() & 0o777, 0o400);
    assert_ne!(
        base_one.ino(),
        std::fs::metadata(&host.image).unwrap().ino()
    );
    assert_eq!(names(&host.state.join("bases")).len(), 3);

    guest_write(&one, 4096, b"first sandbox");
    first.delete().await.unwrap();
    assert!(!one.exists());
    assert_eq!(std::fs::metadata(two.join("base.raw")).unwrap().nlink(), 2);
    let mut contents = vec![0u8; 13];
    std::fs::File::open(two.join("base.raw"))
        .unwrap()
        .read_exact_at(&mut contents, 4096)
        .unwrap();
    assert_eq!(contents, [0u8; 13]);
    second.delete().await.unwrap();
}

#[tokio::test]
async fn snapshots_of_layer_sandboxes_are_flat_and_restore_without_a_copy() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    let mut sandbox = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let directory = sandbox_dir(&host, sandbox.id());
    guest_write(&directory, IMAGE_SIZE / 2 + 6, b"written by the guest");
    let snapshot = sandbox.snapshot().await.unwrap();
    let flat = snapshot.path().join("root.raw");
    let file = std::fs::File::open(&flat).unwrap();
    assert_eq!(file.metadata().unwrap().len(), IMAGE_SIZE);
    let mut middle = vec![0u8; 26];
    file.read_exact_at(&mut middle, IMAGE_SIZE / 2).unwrap();
    assert_eq!(&middle, b"image written by the guest");
    let mut start = vec![0u8; 11];
    file.read_exact_at(&mut start, 0).unwrap();
    assert_eq!(&start, b"image start");

    let mut restored = runtime.restore(&snapshot).await.unwrap();
    let restored_dir = sandbox_dir(&host, restored.id());
    assert_eq!(
        std::fs::metadata(restored_dir.join("base.raw"))
            .unwrap()
            .ino(),
        std::fs::metadata(&flat).unwrap().ino()
    );
    runtime.delete_snapshot(&snapshot).await.unwrap();
    let mut kept = vec![0u8; 26];
    std::fs::File::open(restored_dir.join("base.raw"))
        .unwrap()
        .read_exact_at(&mut kept, IMAGE_SIZE / 2)
        .unwrap();
    assert_eq!(&kept, b"image written by the guest");
    restored.delete().await.unwrap();
    sandbox.delete().await.unwrap();
}

fn mark_unclean(directory: &Path) {
    let mut manifest = manifest(directory);
    manifest["clean"] = serde_json::json!(false);
    std::fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn an_unclean_layer_is_repaired_before_boot_and_a_damaged_one_fails_closed() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    let sandbox = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let id = sandbox.id();
    drop(sandbox);
    let directory = sandbox_dir(&host, id);
    let layer = directory.join("root.qcow2");
    let length = std::fs::metadata(&layer).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&layer)
        .unwrap()
        .set_len(length + 64 * 65536)
        .unwrap();
    mark_unclean(&directory);
    let mut sandbox = runtime.get(id).await.unwrap();
    let error = sandbox.start().await.unwrap_err().to_string();
    assert!(!error.contains("damaged"), "{error}");
    assert_eq!(std::fs::metadata(&layer).unwrap().len(), length);
    std::fs::remove_file(directory.join("worker.log")).unwrap();

    std::fs::OpenOptions::new()
        .write(true)
        .open(&layer)
        .unwrap()
        .write_all_at(b"not a layer", 0)
        .unwrap();
    mark_unclean(&directory);
    drop(sandbox);
    let mut sandbox = runtime.get(id).await.unwrap();
    let error = sandbox.start().await.unwrap_err().to_string();
    assert!(error.contains("damaged"), "{error}");
    assert!(names(&directory).iter().all(|name| name != "worker.log"));
    sandbox.delete().await.unwrap();
}

#[tokio::test]
async fn copy_mode_keeps_full_copies_and_no_bases() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Copy)).await;
    assert_eq!(runtime.base_ready(&host.image), None);
    runtime.prepare_base(&host.image, 0).await.unwrap();
    let mut sandbox = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let directory = sandbox_dir(&host, sandbox.id());
    assert_eq!(
        names(&directory),
        ["disk.lock", "manifest.json", "root.raw"]
    );
    assert_eq!(manifest(&directory)["disk"], "raw");
    assert_eq!(manifest(&directory)["version"], 2);
    assert!(names(&host.state.join("bases")).is_empty());
    sandbox.delete().await.unwrap();
}

#[tokio::test]
async fn a_prepared_base_makes_the_first_create_free_of_copies() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    runtime.prepare_base(&host.image, 0).await.unwrap();
    assert_eq!(runtime.base_ready(&host.image), Some(true));
    let bases = names(&host.state.join("bases"));
    let mut sandbox = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    assert_eq!(names(&host.state.join("bases")), bases);
    sandbox.delete().await.unwrap();
    drop(sandbox);
    drop(runtime);
    std::fs::write(&host.image, b"replaced in place").unwrap();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    assert_eq!(runtime.base_ready(&host.image), Some(false));
    assert!(names(&host.state.join("bases")).is_empty());
}

#[tokio::test]
async fn a_full_disk_does_not_stop_the_runtime_from_opening() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let host = host();
    drop(open_runtime(&host, None).await);
    let bases = host.state.join("bases");
    std::fs::write(bases.join("orphan.raw"), b"left behind").unwrap();
    std::fs::set_permissions(&bases, std::fs::Permissions::from_mode(0o500)).unwrap();
    let runtime = open_runtime(&host, None).await;
    assert!(runtime.collect_bases().is_err());
    assert!(matches!(
        runtime.disk_mode(),
        DiskMode::Layer | DiskMode::Copy
    ));
    drop(runtime);
    let copy = open_runtime(&host, Some(DiskMode::Copy)).await;
    assert_eq!(copy.disk_mode(), DiskMode::Copy);
    drop(copy);
    std::fs::set_permissions(&bases, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = open_runtime(&host, None).await;
    runtime.collect_bases().unwrap();
    assert!(!bases.join("orphan.raw").exists());
}

#[tokio::test]
async fn a_layer_keeps_its_base_when_the_image_is_rewritten_in_place() {
    let host = host();
    let runtime = open_runtime(&host, Some(DiskMode::Layer)).await;
    let mut first = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let one = sandbox_dir(&host, first.id());
    let read_at = |path: &Path, offset: u64, length: usize| {
        let mut bytes = vec![0u8; length];
        std::fs::File::open(path)
            .unwrap()
            .read_exact_at(&mut bytes, offset)
            .unwrap();
        bytes
    };
    std::fs::OpenOptions::new()
        .write(true)
        .open(&host.image)
        .unwrap()
        .write_all_at(b"image again", 0)
        .unwrap();
    let mut second = runtime
        .create(SandboxConfig::new(&host.image))
        .await
        .unwrap();
    let two = sandbox_dir(&host, second.id());
    runtime.collect_bases().unwrap();
    let kept = std::fs::metadata(one.join("base.raw")).unwrap();
    assert_ne!(
        kept.ino(),
        std::fs::metadata(two.join("base.raw")).unwrap().ino()
    );
    assert_eq!(
        kept.nlink(),
        1,
        "only the older sandbox still holds its base"
    );
    assert_eq!(read_at(&one.join("base.raw"), 0, 11), b"image start");
    assert_eq!(read_at(&two.join("base.raw"), 0, 11), b"image again");
    assert_eq!(
        read_at(&one.join("base.raw"), IMAGE_SIZE / 2, 12),
        b"image middle"
    );
    assert_eq!(names(&host.state.join("bases")).len(), 3);
    first.delete().await.unwrap();
    assert_eq!(read_at(&two.join("base.raw"), 0, 11), b"image again");
    second.delete().await.unwrap();
}
