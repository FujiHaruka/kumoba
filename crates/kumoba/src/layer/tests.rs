use super::*;
use imago::{
    DynStorage, Storage, StorageOpenOptions, SyncFormatAccess, file::File as ImagoFile,
    qcow2::Qcow2,
};
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    sync::Arc,
};

const MIB: u64 = 1 << 20;
const MIB_BYTES: usize = 1 << 20;
type Disk = SyncFormatAccess<Box<dyn DynStorage>>;

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    layer: PathBuf,
}

fn pattern(offset: u64, length: usize) -> Vec<u8> {
    (offset..)
        .take(length)
        .map(|byte| u8::try_from(byte % 251).unwrap() ^ 0x5a)
        .collect()
}

fn fixture(size: u64) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join(BASE_FILE);
    let file = File::create(&base).unwrap();
    file.set_len(size).unwrap();
    for offset in [0, size / 2, size.saturating_sub(4096)] {
        let length = usize::try_from(4096.min(size - offset)).unwrap();
        file.write_all_at(&pattern(offset, length), offset).unwrap();
    }
    drop(file);
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o400)).unwrap();
    let layer = dir.path().join(LAYER_FILE);
    create(&layer, size).unwrap();
    Fixture {
        _dir: dir,
        base,
        layer,
    }
}

fn open(layer: &Path, writable: bool) -> Disk {
    let file = ImagoFile::open_sync(
        StorageOpenOptions::new()
            .write(writable)
            .filename(layer.to_str().unwrap()),
    )
    .unwrap();
    let mut qcow2 = Qcow2::<Box<dyn DynStorage>, Arc<imago::FormatAccess<_>>>::open_image_sync(
        Box::new(file),
        writable,
    )
    .unwrap();
    qcow2.open_implicit_dependencies_sync().unwrap();
    SyncFormatAccess::new(qcow2).unwrap()
}

fn read(disk: &Disk, offset: u64, length: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; length];
    disk.read(&mut buffer[..], offset).unwrap();
    buffer
}

fn whole(disk: &Disk, size: u64) -> Vec<u8> {
    let mut contents = Vec::new();
    let mut offset = 0;
    while offset < size {
        let length = MIB.min(size - offset);
        contents.extend(read(disk, offset, usize::try_from(length).unwrap()));
        offset += length;
    }
    contents
}

fn damaged(error: &impl ToString) -> bool {
    error.to_string().contains("sandbox disk layer is damaged")
}

fn copy(source: &Path, target: &Path) -> crate::Result<u64> {
    crate::disk_copy::copy_disk(source, target, &mut || Ok(()))
}

#[test]
fn a_new_layer_reads_through_and_keeps_writes_to_itself() {
    let fixture = fixture(256 * MIB);
    let base = std::fs::read(&fixture.base).unwrap();
    let disk = open(&fixture.layer, true);
    assert_eq!(read(&disk, 128 * MIB, 4096), pattern(128 * MIB, 4096));
    disk.write(&[7u8; 4096][..], 128 * MIB).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let disk = open(&fixture.layer, false);
    assert_eq!(read(&disk, 128 * MIB, 4096), vec![7u8; 4096]);
    assert_eq!(read(&disk, 0, 4096), pattern(0, 4096));
    assert_eq!(std::fs::read(&fixture.base).unwrap(), base);
    let allocated = std::fs::metadata(&fixture.layer).unwrap().len();
    assert!(allocated < 2 * MIB, "layer holds {allocated} bytes");
}

#[test]
fn guest_writes_never_move_the_metadata() {
    let size = 1536 * MIB + 3 * CLUSTER + 512;
    let fixture = fixture(size);
    let disk = open(&fixture.layer, true);
    let mut offset = 0;
    while offset < size {
        let length = 4096.min(size - offset);
        disk.write(
            &pattern(offset, usize::try_from(length).unwrap())[..],
            offset,
        )
        .unwrap();
        offset += 97 * MIB;
    }
    disk.write(&[9u8; 512][..], size - 512).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let file = File::open(&fixture.layer).unwrap();
    assert_eq!(
        Layout::read(&file).unwrap(),
        Layout::for_size(size).unwrap()
    );
    assert_eq!(
        repair(&fixture.layer, &fixture.base).unwrap(),
        Repair::default()
    );
}

#[test]
fn flatten_produces_the_disk_the_guest_sees() {
    let size = 64 * MIB + 3 * CLUSTER + 512;
    let fixture = fixture(size);
    let mut disk = open(&fixture.layer, true);
    disk.write(&[1u8; 3 * 4096][..], CLUSTER - 4096).unwrap();
    disk.write(&[2u8; 512][..], size - 512).unwrap();
    disk.write(&[3u8; 4096][..], 8 * MIB).unwrap();
    disk.write_zeroes(0, CLUSTER).unwrap();
    disk.discard_to_zero(size / 2, CLUSTER).unwrap();
    disk.discard_to_any(8 * MIB, CLUSTER).unwrap();
    disk.flush().unwrap();
    let expected = whole(&disk, size);
    drop(disk);
    let target = fixture.layer.with_file_name("flat.raw");
    flatten(&fixture.layer, &fixture.base, &target, copy).unwrap();
    let flat = std::fs::read(&target).unwrap();
    assert_eq!(flat.len() as u64, size);
    assert!(
        flat == expected,
        "flattened disk differs from the guest view"
    );
}

#[test]
fn flatten_of_an_untouched_layer_is_the_base() {
    let fixture = fixture(3 * CLUSTER + 100);
    let target = fixture.layer.with_file_name("flat.raw");
    flatten(&fixture.layer, &fixture.base, &target, copy).unwrap();
    assert_eq!(
        std::fs::read(&target).unwrap(),
        std::fs::read(&fixture.base).unwrap()
    );
}

#[test]
fn a_base_that_looks_like_qcow2_is_read_as_raw() {
    let fixture = fixture(4 * MIB);
    let secret = fixture.base.with_file_name("secret");
    std::fs::write(&secret, b"host file the guest must not see").unwrap();
    let mut header = Layout::for_size(4 * MIB).unwrap().header().unwrap();
    header.truncate(usize::try_from(BACKING_NAME_OFFSET).unwrap());
    header[16..20].copy_from_slice(&6u32.to_be_bytes());
    header[112..120].copy_from_slice(b"qcow2\0\0\0");
    header.extend_from_slice(b"secret");
    std::fs::set_permissions(&fixture.base, std::fs::Permissions::from_mode(0o600)).unwrap();
    File::options()
        .write(true)
        .open(&fixture.base)
        .unwrap()
        .write_all_at(&header, 0)
        .unwrap();
    let disk = open(&fixture.layer, false);
    assert_eq!(read(&disk, 0, header.len()), header);
    assert_eq!(read(&disk, 2 * MIB, 4096), pattern(2 * MIB, 4096));
}

#[test]
fn repair_changes_nothing_after_a_clean_close() {
    let fixture = fixture(64 * MIB);
    let mut disk = open(&fixture.layer, true);
    disk.write(&pattern(0, MIB_BYTES)[..], 3 * MIB).unwrap();
    disk.write_zeroes(10 * MIB, CLUSTER).unwrap();
    disk.discard_to_zero(20 * MIB, CLUSTER).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let before = std::fs::read(&fixture.layer).unwrap();
    assert_eq!(
        repair(&fixture.layer, &fixture.base).unwrap(),
        Repair::default()
    );
    assert!(std::fs::read(&fixture.layer).unwrap() == before);
}

#[test]
fn tiny_images_get_a_layer() {
    let fixture = fixture(4);
    let disk = open(&fixture.layer, true);
    assert_eq!(read(&disk, 0, 4), pattern(0, 4));
    drop(disk);
    assert_eq!(
        repair(&fixture.layer, &fixture.base).unwrap(),
        Repair::default()
    );
    assert!(create(&fixture.layer.with_file_name("empty.qcow2"), 0).is_err());
}

fn refcount_entry(layout: &Layout, cluster: u64) -> u64 {
    layout.refblock(cluster / REFBLOCK_ENTRIES) * CLUSTER + (cluster % REFBLOCK_ENTRIES) * 2
}

#[test]
fn repair_restores_lost_and_leaked_refcounts() {
    let size = 64 * MIB;
    let fixture = fixture(size);
    let disk = open(&fixture.layer, true);
    disk.write(&[4u8; 4096][..], 0).unwrap();
    disk.write(&[5u8; 4096][..], 32 * MIB).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let layout = Layout::for_size(size).unwrap();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fixture.layer)
        .unwrap();
    let used = layout.metadata_clusters();
    file.write_all_at(&0u16.to_be_bytes(), refcount_entry(&layout, used))
        .unwrap();
    file.write_all_at(&1u16.to_be_bytes(), refcount_entry(&layout, used + 40))
        .unwrap();
    file.set_len((used + 41) * CLUSTER).unwrap();
    drop(file);
    assert_eq!(
        repair(&fixture.layer, &fixture.base).unwrap(),
        Repair {
            leaked: 1,
            missing: 1
        }
    );
    assert_eq!(
        repair(&fixture.layer, &fixture.base).unwrap(),
        Repair::default()
    );
    assert_eq!(
        std::fs::metadata(&fixture.layer).unwrap().len(),
        (used + 2) * CLUSTER
    );
    let disk = open(&fixture.layer, true);
    for index in 1..6u8 {
        disk.write(&[index; 4096][..], u64::from(index) * MIB * 3)
            .unwrap();
    }
    disk.flush().unwrap();
    assert_eq!(read(&disk, 0, 4096), vec![4u8; 4096]);
    assert_eq!(read(&disk, 32 * MIB, 4096), vec![5u8; 4096]);
    for index in 1..6u8 {
        assert_eq!(
            read(&disk, u64::from(index) * MIB * 3, 4096),
            vec![index; 4096]
        );
    }
}

fn corrupt(fixture: &Fixture, offset: u64, bytes: &[u8]) -> Vec<u8> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fixture.layer)
        .unwrap();
    file.write_all_at(bytes, offset).unwrap();
    drop(file);
    std::fs::read(&fixture.layer).unwrap()
}

#[test]
fn an_unexpected_layout_fails_closed() {
    let size = 16 * MIB;
    let layout = Layout::for_size(size).unwrap();
    let l2 = layout.l2(0) * CLUSTER;
    let data = layout.metadata_clusters() * CLUSTER;
    let entry = |value: u64| value.to_be_bytes().to_vec();
    let cases: Vec<(&str, u64, Vec<u8>)> = vec![
        ("magic", 0, b"QFI\0".to_vec()),
        ("version", 4, 2u32.to_be_bytes().to_vec()),
        ("size", 24, (size + CLUSTER).to_be_bytes().to_vec()),
        ("dirty bit", 72, 1u64.to_be_bytes().to_vec()),
        ("backing name", BACKING_NAME_OFFSET, b"etc/shadow".to_vec()),
        ("backing format", 112, b"qcow2\0\0\0".to_vec()),
        (
            "reftable",
            layout.reftable() * CLUSTER,
            entry(CLUSTER * 900),
        ),
        ("l1", layout.l1() * CLUSTER, entry(data | COPIED)),
        (
            "l1 tail",
            layout.l1() * CLUSTER + layout.l1_entries * 8,
            entry(data | COPIED),
        ),
        (
            "reftable tail",
            layout.reftable() * CLUSTER + layout.refblocks * 8,
            entry(CLUSTER * 900),
        ),
        ("compressed", l2, entry(COMPRESSED | data)),
        ("reserved bits", l2, entry(data | 0x100)),
        ("unaligned", l2, entry((data + 512) | COPIED)),
        ("metadata", l2, entry((layout.l1() * CLUSTER) | COPIED)),
        (
            "beyond coverage",
            l2,
            entry((layout.covered_clusters() * CLUSTER) | COPIED),
        ),
        (
            "beyond size",
            l2 + (size / CLUSTER) * 8,
            entry(data | COPIED),
        ),
        (
            "shared cluster",
            l2,
            [entry(data | COPIED), entry(data | COPIED)].concat(),
        ),
    ];
    for (name, offset, bytes) in cases {
        let fixture = fixture(size);
        let before = corrupt(&fixture, offset, &bytes);
        let error = repair(&fixture.layer, &fixture.base).unwrap_err();
        assert!(damaged(&error), "{name}: {error}");
        assert_eq!(std::fs::read(&fixture.layer).unwrap(), before, "{name}");
        let target = fixture.layer.with_file_name("flat.raw");
        let error = flatten(&fixture.layer, &fixture.base, &target, copy).unwrap_err();
        assert!(damaged(&error), "{name}: {error}");
        assert!(!target.exists(), "{name}");
    }
}

#[test]
fn a_layer_whose_base_changed_size_is_not_flattened() {
    let fixture = fixture(4 * MIB);
    std::fs::set_permissions(&fixture.base, std::fs::Permissions::from_mode(0o600)).unwrap();
    File::options()
        .write(true)
        .open(&fixture.base)
        .unwrap()
        .set_len(8 * MIB)
        .unwrap();
    let target = fixture.layer.with_file_name("flat.raw");
    let error = flatten(&fixture.layer, &fixture.base, &target, copy).unwrap_err();
    assert!(damaged(&error), "{error}");
}

#[test]
fn qemu_img_accepts_the_layer() {
    let Ok(output) = std::process::Command::new("qemu-img")
        .arg("--version")
        .output()
    else {
        return;
    };
    assert!(output.status.success());
    let fixture = fixture(64 * MIB);
    let disk = open(&fixture.layer, true);
    disk.write(&[6u8; 8192][..], 5 * MIB).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let output = std::process::Command::new("qemu-img")
        .args(["check", "-f", "qcow2"])
        .arg(&fixture.layer)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

const TORTURE_DIR: &str = "KUMOBA_LAYER_TORTURE_DIR";
const TORTURE_SIZE: u64 = 1536 * MIB;
const TORTURE_FROM: u64 = 128 * MIB;

fn torture_offset(round: u64, write: u64) -> u64 {
    (write * 7919 + round * 131) * CLUSTER % (TORTURE_SIZE - TORTURE_FROM) + TORTURE_FROM
}

#[test]
fn torture_child() {
    let Some(dir) = std::env::var_os(TORTURE_DIR) else {
        return;
    };
    let layer = PathBuf::from(dir).join(LAYER_FILE);
    let mut disk = open(&layer, true);
    let round: u64 = std::env::var("KUMOBA_LAYER_TORTURE_ROUND")
        .unwrap()
        .parse()
        .unwrap();
    let flushed = (round % 8) * 16 * MIB;
    disk.write(&pattern(flushed, MIB_BYTES)[..], flushed)
        .unwrap();
    disk.flush().unwrap();
    println!("flushed");
    let mut discards = 0u64;
    let mut write = 0u64;
    loop {
        let offset = torture_offset(round, write);
        if write.is_multiple_of(5) {
            disk.write(&[0x33u8; 4096][..], offset + 8192).unwrap();
        } else {
            disk.write(&[0x22u8; 65536][..], offset).unwrap();
        }
        if write >= 2 && write.is_multiple_of(3) {
            disk.discard_to_any(torture_offset(round, write - 2), CLUSTER)
                .unwrap();
            discards += 1;
        }
        if write.is_multiple_of(32) {
            disk.flush().unwrap();
        }
        if write == 96 {
            println!("unflushed {discards}");
        }
        write += 1;
    }
}

struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn killed_writers_never_corrupt_a_repaired_layer() {
    let fixture = fixture(TORTURE_SIZE);
    let dir = fixture.layer.parent().unwrap().to_path_buf();
    let exe = std::env::current_exe().unwrap();
    let rounds: u64 =
        std::env::var("KUMOBA_LAYER_TORTURE_ROUNDS").map_or(8, |rounds| rounds.parse().unwrap());
    for round in 0..rounds {
        let mut child = Child(
            std::process::Command::new(&exe)
                .args(["--exact", "layer::tests::torture_child", "--nocapture"])
                .env(TORTURE_DIR, &dir)
                .env("KUMOBA_LAYER_TORTURE_ROUND", round.to_string())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
        let mut seen = Vec::new();
        let discards = loop {
            match lines.next() {
                Some(line) => {
                    let line = line.unwrap();
                    if let Some(count) = line.split("unflushed ").nth(1) {
                        break count.trim().parse::<u64>().unwrap();
                    }
                    seen.push(line);
                }
                None => panic!("writer died in round {round}: {seen:?}"),
            }
        };
        assert!(discards > 0);
        std::thread::sleep(std::time::Duration::from_millis(round % 8 * 3));
        drop(child);
        repair(&fixture.layer, &fixture.base).unwrap();
        let disk = open(&fixture.layer, false);
        for earlier in 0..=round.min(7) {
            let offset = earlier * 16 * MIB;
            assert_eq!(
                read(&disk, offset, MIB_BYTES),
                pattern(offset, MIB_BYTES),
                "flushed data lost in round {round}"
            );
        }
        assert_eq!(read(&disk, 120 * MIB, 4096), vec![0u8; 4096]);
    }
}
