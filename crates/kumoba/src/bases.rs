use crate::{Error, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(crate) type CopyFn<'a> = &'a mut dyn FnMut(&Path, &Path) -> Result<u64>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl Stamp {
    fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            ino: meta.ino(),
            len: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    source: PathBuf,
    stamp: Stamp,
    #[serde(default)]
    sha256: Option<String>,
}

pub(crate) struct Bases {
    dir: PathBuf,
}

impl Bases {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn key(source: &Path, stamp: &Stamp) -> Result<String> {
        let identity = serde_json::to_vec(&(source, stamp))?;
        Ok(Sha256::digest(identity)
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    fn file(&self, key: &str, extension: &str) -> PathBuf {
        self.dir.join(format!("{key}.{extension}"))
    }

    fn lock(&self, key: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.file(key, "lock"))?)
    }

    pub(crate) fn ready(&self, source: &Path) -> bool {
        Stamp::of(source)
            .ok()
            .and_then(|stamp| Self::key(source, &stamp).ok())
            .is_some_and(|key| self.file(&key, "raw").is_file())
    }

    pub(crate) fn with_base<T>(
        &self,
        source: &Path,
        copy: CopyFn<'_>,
        place: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let stamp = Stamp::of(source)?;
        let key = Self::key(source, &stamp)?;
        let lock = self.lock(&key)?;
        let base = self.file(&key, "raw");
        loop {
            lock.lock_shared()?;
            if base.is_file() {
                break;
            }
            FileExt::unlock(&lock)?;
            lock.lock_exclusive()?;
            if !base.is_file() {
                self.build(source, &stamp, &base, copy)?;
                self.forget_older(source, &key);
            }
            FileExt::unlock(&lock)?;
        }
        let placed = place(&base);
        drop(lock);
        placed
    }

    fn build(&self, source: &Path, stamp: &Stamp, base: &Path, copy: CopyFn<'_>) -> Result<()> {
        let staging = tempfile::Builder::new()
            .prefix(".creating-")
            .tempdir_in(&self.dir)?;
        let target = staging.path().join("base.raw");
        copy(source, &target)?;
        if Stamp::of(source)? != *stamp {
            return Err(Error::InvalidInput(format!(
                "{} changed while kumoba was copying it; try again",
                source.display()
            )));
        }
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o400))?;
        File::open(&target)?.sync_all()?;
        self.write_record(
            base,
            &Record {
                source: source.to_path_buf(),
                stamp: stamp.clone(),
                sha256: None,
            },
        )?;
        std::fs::rename(&target, base)?;
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn write_record(&self, base: &Path, record: &Record) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(&mut file, record)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(base.with_extension("json"))
            .map_err(|error| error.error)?;
        Ok(())
    }

    fn read_record(path: &Path) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    pub(crate) fn verify(&self, base: &Path, digest: &str) -> Result<()> {
        let path = base.with_extension("json");
        let mut record = Self::read_record(&path).ok_or(Error::Integrity)?;
        if record.sha256.as_deref() == Some(digest) {
            return Ok(());
        }
        if crate::runtime::hash_file(base)? != digest {
            return Err(Error::Integrity);
        }
        record.sha256 = Some(digest.to_string());
        self.write_record(base, &record)
    }

    fn remove(&self, key: &str) -> std::io::Result<()> {
        let mut result = Ok(());
        for extension in ["raw", "json", "lock"] {
            match std::fs::remove_file(self.file(key, extension)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => result = Err(error),
                _ => {}
            }
        }
        result
    }

    fn forget_older(&self, source: &Path, current: &str) {
        for (key, record) in self.records() {
            if key != current
                && record.source == source
                && let Ok(lock) = self.lock(&key)
                && lock.try_lock_exclusive().is_ok()
            {
                let _ = self.remove(&key);
            }
        }
    }

    fn records(&self) -> Vec<(String, Record)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                let key = path
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".json")?
                    .to_string();
                Some((key, Self::read_record(&path)?))
            })
            .collect()
    }

    pub(crate) fn collect(&self) -> Result<()> {
        let mut first = None;
        let mut note = |result: std::io::Result<()>| {
            if let Err(error) = result {
                first.get_or_insert(error);
            }
        };
        let entries = std::fs::read_dir(&self.dir)?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with('.') && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                note(std::fs::remove_dir_all(entry.path()));
                continue;
            }
            if let Some(key) = name.strip_suffix(".lock") {
                if !self.file(key, "raw").exists() {
                    note(self.remove(key));
                }
                continue;
            }
            let Some(key) = name.strip_suffix(".raw") else {
                continue;
            };
            let current = Self::read_record(&self.file(key, "json")).is_some_and(|record| {
                Stamp::of(&record.source).is_ok_and(|stamp| stamp == record.stamp)
            });
            if !current {
                note(self.remove(key));
            }
        }
        for (key, _) in self.records() {
            if !self.file(&key, "raw").exists() {
                note(self.remove(&key));
            }
        }
        note(File::open(&self.dir).and_then(|dir| dir.sync_all()));
        first.map_or(Ok(()), |error| Err(error.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COPIES: AtomicUsize = AtomicUsize::new(0);

    fn counting_copy(source: &Path, target: &Path) -> Result<u64> {
        COPIES.fetch_add(1, Ordering::SeqCst);
        crate::disk_copy::copy_disk(source, target, &mut || Ok(()))
    }

    fn store() -> (tempfile::TempDir, Bases, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("bases")).unwrap();
        let image = root.join("image.raw");
        std::fs::write(&image, b"version one").unwrap();
        (dir, Bases::new(root.join("bases")), image)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn one_copy_serves_every_sandbox_until_the_image_changes() {
        let (_dir, bases, image) = store();
        let before = COPIES.load(Ordering::SeqCst);
        assert!(!bases.ready(&image));
        let first = bases
            .with_base(&image, &mut counting_copy, |base| Ok(base.to_path_buf()))
            .unwrap();
        let second = bases
            .with_base(&image, &mut counting_copy, |base| Ok(base.to_path_buf()))
            .unwrap();
        assert_eq!(first, second);
        assert!(bases.ready(&image));
        assert_eq!(std::fs::read(&first).unwrap(), b"version one");
        assert_eq!(
            std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o400
        );
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(
            bases.ready(&image),
            "a chmod changes nothing the base copied"
        );
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o644)).unwrap();
        let linked = first.with_file_name("sandbox-link");
        std::fs::hard_link(&first, &linked).unwrap();

        std::fs::write(image.with_extension("next"), b"version two").unwrap();
        std::fs::rename(image.with_extension("next"), &image).unwrap();
        assert!(!bases.ready(&image));
        let third = bases
            .with_base(&image, &mut counting_copy, |base| Ok(base.to_path_buf()))
            .unwrap();
        assert_ne!(third, first);
        assert_eq!(std::fs::read(&third).unwrap(), b"version two");
        assert!(!first.exists(), "the older base is dropped from the store");
        assert_eq!(std::fs::read(&linked).unwrap(), b"version one");
        assert!(COPIES.load(Ordering::SeqCst) >= before + 2);
    }

    #[test]
    fn a_failed_copy_leaves_no_base() {
        let (_dir, bases, image) = store();
        fn failing(_: &Path, target: &Path) -> Result<u64> {
            std::fs::write(target, b"partial")?;
            Err(std::io::Error::from_raw_os_error(libc::EIO).into())
        }
        assert!(bases.with_base(&image, &mut failing, |_| Ok(())).is_err());
        assert!(!bases.ready(&image));
        assert!(
            names(&bases.dir).iter().all(|name| name.ends_with(".lock")),
            "{:?}",
            names(&bases.dir)
        );
    }

    #[test]
    fn collect_drops_bases_of_changed_or_missing_images_and_stale_staging() {
        let (_dir, bases, image) = store();
        bases
            .with_base(&image, &mut counting_copy, |_| Ok(()))
            .unwrap();
        let other = image.with_file_name("other.raw");
        std::fs::write(&other, b"other").unwrap();
        bases
            .with_base(&other, &mut counting_copy, |_| Ok(()))
            .unwrap();
        std::fs::create_dir(bases.dir.join(".creating-stale")).unwrap();
        std::fs::write(bases.dir.join("orphan.raw"), b"no record").unwrap();
        std::fs::remove_file(&other).unwrap();
        bases.collect().unwrap();
        assert!(bases.ready(&image));
        let left = names(&bases.dir);
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left.iter().all(|name| name.starts_with(&left[0][..32])));
    }

    #[test]
    fn verify_hashes_once_and_rejects_a_wrong_digest() {
        let (_dir, bases, image) = store();
        let base = bases
            .with_base(&image, &mut counting_copy, |base| Ok(base.to_path_buf()))
            .unwrap();
        let digest = crate::runtime::hash_file(&base).unwrap();
        assert!(matches!(
            bases.verify(&base, &"0".repeat(64)),
            Err(Error::Integrity)
        ));
        bases.verify(&base, &digest).unwrap();
        let record = Bases::read_record(&base.with_extension("json")).unwrap();
        assert_eq!(record.sha256.as_deref(), Some(digest.as_str()));
        bases.verify(&base, &digest).unwrap();
    }
}
