use crate::{Error, Result};
use std::{
    collections::HashMap,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

pub fn disk_space(path: &Path) -> io::Result<DiskSpace> {
    let path =
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = widen(stats.f_frsize);
    Ok(DiskSpace {
        free_bytes: widen(stats.f_bavail).saturating_mul(unit),
        total_bytes: widen(stats.f_blocks).saturating_mul(unit),
    })
}

fn widen(value: impl Into<u64>) -> u64 {
    value.into()
}

pub(crate) fn directory_bytes(directory: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            total = total.saturating_add(directory_bytes(&entry.path())?);
        } else if metadata.is_file() && metadata.nlink() == 1 {
            total = total.saturating_add(metadata.blocks().saturating_mul(512));
        }
    }
    Ok(total)
}

struct Pending {
    bytes: u64,
    directory: Option<PathBuf>,
}

impl Pending {
    fn remaining(&self) -> u64 {
        let written = self
            .directory
            .as_deref()
            .and_then(|directory| directory_bytes(directory).ok())
            .unwrap_or(0);
        self.bytes.saturating_sub(written)
    }
}

pub(crate) struct DiskGuard {
    directory: PathBuf,
    min_free_bytes: u64,
    pending: Mutex<(u64, HashMap<u64, Pending>)>,
    measure: crate::DiskProbe,
}

#[must_use = "a disk claim counts its bytes as taken until it is dropped"]
pub struct DiskClaim {
    guard: Arc<DiskGuard>,
    id: u64,
}

impl DiskClaim {
    pub fn grow(&self, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let mut pending = self.guard.pending();
        self.guard.check(&pending.1, bytes, 0)?;
        if let Some(own) = pending.1.get_mut(&self.id) {
            own.bytes = own.bytes.saturating_add(bytes);
        }
        Ok(())
    }

    pub fn writing_into(&self, directory: &Path) {
        if let Some(pending) = self.guard.pending().1.get_mut(&self.id) {
            pending.directory = Some(directory.to_path_buf());
        }
    }
}

impl std::fmt::Debug for DiskClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskClaim").field("id", &self.id).finish()
    }
}

impl Drop for DiskClaim {
    fn drop(&mut self) {
        self.guard.pending().1.remove(&self.id);
    }
}

impl DiskGuard {
    pub fn measured_by(
        directory: PathBuf,
        min_free_bytes: u64,
        measure: crate::DiskProbe,
    ) -> Arc<Self> {
        Arc::new(Self {
            directory,
            min_free_bytes,
            pending: Mutex::new((0, HashMap::new())),
            measure,
        })
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, (u64, HashMap<u64, Pending>)> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn min_free_bytes(&self) -> u64 {
        self.min_free_bytes
    }

    pub fn space(&self) -> io::Result<DiskSpace> {
        self.measure.measure(&self.directory)
    }

    fn check(&self, pending: &HashMap<u64, Pending>, bytes: u64, spare: u64) -> Result<()> {
        let space = match self.space() {
            Ok(space) => space,
            Err(_) if self.min_free_bytes == 0 => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let still_to_write = pending
            .values()
            .map(Pending::remaining)
            .fold(0, u64::saturating_add);
        let free_bytes = space.free_bytes.saturating_sub(still_to_write);
        let min_free_bytes = self.min_free_bytes.saturating_add(spare);
        if free_bytes < bytes.saturating_add(min_free_bytes) {
            return Err(Error::DiskFull {
                needed_bytes: bytes,
                free_bytes,
                min_free_bytes,
            });
        }
        Ok(())
    }

    pub fn claim(self: &Arc<Self>, bytes: u64) -> Result<DiskClaim> {
        self.claim_leaving(bytes, 0)
    }

    pub fn claim_leaving(self: &Arc<Self>, bytes: u64, spare: u64) -> Result<DiskClaim> {
        let mut pending = self.pending();
        self.check(&pending.1, bytes, spare)?;
        let id = pending.0;
        pending.0 += 1;
        pending.1.insert(
            id,
            Pending {
                bytes,
                directory: None,
            },
        );
        Ok(DiskClaim {
            guard: self.clone(),
            id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DiskProbe;

    const GIB: u64 = 1 << 30;

    fn ten_gib_free(_: &Path) -> io::Result<DiskSpace> {
        Ok(DiskSpace {
            free_bytes: 10 * GIB,
            total_bytes: 100 * GIB,
        })
    }

    #[test]
    fn a_claim_needs_its_bytes_plus_the_minimum_free() {
        let guard =
            DiskGuard::measured_by(PathBuf::from("/"), 2 * GIB, DiskProbe::new(ten_gib_free));
        let first = guard.claim(5 * GIB).unwrap();
        assert!(matches!(
            guard.claim(4 * GIB),
            Err(Error::DiskFull {
                needed_bytes,
                free_bytes,
                min_free_bytes,
            }) if (needed_bytes, free_bytes, min_free_bytes) == (4 * GIB, 5 * GIB, 2 * GIB)
        ));
        let second = guard.claim(3 * GIB).unwrap();
        assert!(guard.claim(1).is_err());
        drop((first, second));
        assert!(guard.claim(8 * GIB).is_ok());
        assert!(guard.claim(8 * GIB + 1).is_err());
    }

    #[test]
    fn a_claim_that_leaves_spare_room_counts_only_its_own_bytes() {
        let guard =
            DiskGuard::measured_by(PathBuf::from("/"), 2 * GIB, DiskProbe::new(ten_gib_free));
        assert!(matches!(
            guard.claim_leaving(6 * GIB, 3 * GIB),
            Err(Error::DiskFull { min_free_bytes, .. }) if min_free_bytes == 5 * GIB
        ));
        let warming = guard.claim_leaving(5 * GIB, 3 * GIB).unwrap();
        assert!(guard.claim(3 * GIB).is_ok());
        assert!(guard.claim(3 * GIB + 1).is_err());
        drop(warming);
    }

    #[test]
    fn a_copy_in_progress_counts_only_what_it_has_still_to_write() {
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 0, DiskProbe::new(ten_gib_free));
        let first = guard.claim(6 * GIB).unwrap();
        assert!(guard.claim(4 * GIB + (4 << 20)).is_err());
        let staging = tempfile::tempdir().unwrap();
        std::fs::write(staging.path().join("root.raw"), vec![1u8; 8 << 20]).unwrap();
        first.writing_into(staging.path());
        let second = guard.claim(4 * GIB + (4 << 20)).unwrap();
        drop(first);
        assert!(guard.claim(6 * GIB - (8 << 20)).is_ok());
        drop(second);
        let gone = guard.claim(10 * GIB).unwrap();
        gone.writing_into(&staging.path().join("missing"));
        assert!(guard.claim(1).is_err());
    }

    fn boundless(_: &Path) -> io::Result<DiskSpace> {
        Ok(DiskSpace {
            free_bytes: u64::MAX,
            total_bytes: u64::MAX,
        })
    }

    #[test]
    fn pending_writes_past_the_largest_count_leave_no_room() {
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 0, DiskProbe::new(boundless));
        let staging = tempfile::tempdir().unwrap();
        std::fs::write(staging.path().join("root.raw"), vec![1u8; 8 << 20]).unwrap();
        let first = guard.claim(1 << 63).unwrap();
        first.writing_into(staging.path());
        let written = directory_bytes(staging.path()).unwrap();
        let second = guard.claim(u64::MAX - ((1 << 63) - written)).unwrap();
        std::fs::remove_file(staging.path().join("root.raw")).unwrap();
        assert!(matches!(
            guard.claim(1),
            Err(Error::DiskFull { free_bytes: 0, .. })
        ));
        drop((first, second));
    }

    fn unreadable(_: &Path) -> io::Result<DiskSpace> {
        Err(io::Error::from_raw_os_error(libc::EIO))
    }

    #[test]
    fn an_unreadable_disk_blocks_creates_only_when_a_minimum_is_set() {
        let open = DiskGuard::measured_by(PathBuf::from("/"), 0, DiskProbe::new(unreadable));
        let claim = open.claim(10 * GIB).unwrap();
        assert!(claim.grow(GIB).is_ok());
        let guarded = DiskGuard::measured_by(PathBuf::from("/"), 1, DiskProbe::new(unreadable));
        assert!(matches!(guarded.claim(0), Err(Error::Io(_))));
    }

    #[test]
    fn a_claim_grows_only_while_the_disk_has_room() {
        let guard = DiskGuard::measured_by(PathBuf::from("/"), GIB, DiskProbe::new(ten_gib_free));
        let claim = guard.claim(0).unwrap();
        assert!(claim.grow(9 * GIB).is_ok());
        assert!(matches!(claim.grow(1), Err(Error::DiskFull { .. })));
        assert!(guard.claim(1).is_err());
        drop(claim);
        assert!(guard.claim(9 * GIB).is_ok());
    }

    #[test]
    fn a_minimum_alone_refuses_even_a_free_copy() {
        let guard =
            DiskGuard::measured_by(PathBuf::from("/"), 11 * GIB, DiskProbe::new(ten_gib_free));
        assert!(guard.claim(0).is_err());
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 0, DiskProbe::new(ten_gib_free));
        assert!(guard.claim(0).is_ok());
        assert!(guard.claim(10 * GIB).is_ok());
    }

    #[test]
    fn this_host_reports_its_disk() {
        let dir = tempfile::tempdir().unwrap();
        let space = disk_space(dir.path()).unwrap();
        assert!(space.total_bytes > 0);
        assert!(space.free_bytes <= space.total_bytes);
        assert!(disk_space(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_directory_counts_the_blocks_its_files_hold() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data"), vec![7u8; 1 << 20]).unwrap();
        let sparse = std::fs::File::create(dir.path().join("sparse")).unwrap();
        sparse.set_len(1 << 30).unwrap();
        std::fs::create_dir_all(dir.path().join("nested/deeper")).unwrap();
        std::fs::write(dir.path().join("nested/deeper/more"), vec![7u8; 2 << 20]).unwrap();
        std::os::unix::fs::symlink("/", dir.path().join("link")).unwrap();
        let bytes = directory_bytes(dir.path()).unwrap();
        assert!(bytes >= 3 << 20, "{bytes}");
        assert!(bytes < 64 << 20, "{bytes}");
        let shared = tempfile::tempdir().unwrap();
        std::fs::write(shared.path().join("base"), vec![7u8; 8 << 20]).unwrap();
        std::fs::hard_link(shared.path().join("base"), dir.path().join("base.raw")).unwrap();
        assert_eq!(directory_bytes(dir.path()).unwrap(), bytes);
    }
}
