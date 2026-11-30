use crate::{Error, Result};
use std::{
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
        let metadata = entry?.metadata()?;
        if metadata.is_file() {
            total = total.saturating_add(metadata.blocks().saturating_mul(512));
        }
    }
    Ok(total)
}

pub(crate) struct DiskGuard {
    directory: PathBuf,
    min_free_bytes: u64,
    pending: Mutex<u64>,
    measure: fn(&Path) -> io::Result<DiskSpace>,
}

pub(crate) struct DiskClaim {
    guard: Arc<DiskGuard>,
    bytes: u64,
}

impl Drop for DiskClaim {
    fn drop(&mut self) {
        let mut pending = self
            .guard
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *pending -= self.bytes;
    }
}

impl DiskGuard {
    pub fn new(directory: PathBuf, min_free_bytes: u64) -> Arc<Self> {
        Self::measured_by(directory, min_free_bytes, disk_space)
    }

    pub fn measured_by(
        directory: PathBuf,
        min_free_bytes: u64,
        measure: fn(&Path) -> io::Result<DiskSpace>,
    ) -> Arc<Self> {
        Arc::new(Self {
            directory,
            min_free_bytes,
            pending: Mutex::new(0),
            measure,
        })
    }

    pub fn min_free_bytes(&self) -> u64 {
        self.min_free_bytes
    }

    pub fn space(&self) -> io::Result<DiskSpace> {
        (self.measure)(&self.directory)
    }

    pub fn claim(self: &Arc<Self>, bytes: u64) -> Result<DiskClaim> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let free_bytes = self.space()?.free_bytes.saturating_sub(*pending);
        if free_bytes < bytes.saturating_add(self.min_free_bytes) {
            return Err(Error::DiskFull {
                needed_bytes: bytes,
                free_bytes,
                min_free_bytes: self.min_free_bytes,
            });
        }
        *pending += bytes;
        Ok(DiskClaim {
            guard: self.clone(),
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn ten_gib_free(_: &Path) -> io::Result<DiskSpace> {
        Ok(DiskSpace {
            free_bytes: 10 * GIB,
            total_bytes: 100 * GIB,
        })
    }

    #[test]
    fn a_claim_needs_its_bytes_plus_the_minimum_free() {
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 2 * GIB, ten_gib_free);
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
    fn a_minimum_alone_refuses_even_a_free_copy() {
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 11 * GIB, ten_gib_free);
        assert!(guard.claim(0).is_err());
        let guard = DiskGuard::measured_by(PathBuf::from("/"), 0, ten_gib_free);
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
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        let bytes = directory_bytes(dir.path()).unwrap();
        assert!(bytes >= 1 << 20, "{bytes}");
        assert!(bytes < 64 << 20, "{bytes}");
    }
}
