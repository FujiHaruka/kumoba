use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub fn bytes_needed(sources: &[PathBuf], target_dir: &Path, clones: bool) -> io::Result<u64> {
    let target_device = std::fs::metadata(target_dir)?.dev();
    let mut total = 0u64;
    for source in sources {
        let metadata = std::fs::metadata(source)?;
        let bytes = if clones && metadata.dev() == target_device {
            0
        } else if cfg!(target_os = "linux") {
            metadata.len().min(metadata.blocks().saturating_mul(512))
        } else {
            metadata.len()
        };
        total = total.saturating_add(bytes);
    }
    Ok(total)
}

pub type CopyHook = fn(&Path, &Path, &mut dyn FnMut() -> crate::Result<()>) -> crate::Result<u64>;

pub fn clones_in(directory: &Path) -> Option<bool> {
    let probe = tempfile::Builder::new()
        .prefix(".clone-probe-")
        .tempdir_in(directory)
        .ok()?;
    let source = probe.path().join("source");
    let target = probe.path().join("target");
    std::fs::write(&source, [0u8; 4096]).ok()?;
    Some(clone_file(&source, &target))
}

#[cfg(target_os = "linux")]
fn clone_file(source: &Path, target: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    let (Ok(input), Ok(output)) = (File::open(source), File::create(target)) else {
        return false;
    };
    unsafe { libc::ioctl(output.as_raw_fd(), linux::FICLONE as _, input.as_raw_fd()) == 0 }
}

#[cfg(target_os = "macos")]
fn clone_file(source: &Path, target: &Path) -> bool {
    let path = |path: &Path| std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok();
    let (Some(source), Some(target)) = (path(source), path(target)) else {
        return false;
    };
    unsafe { libc::clonefile(source.as_ptr(), target.as_ptr(), 0) == 0 }
}

pub fn copy_disk(
    source: &Path,
    target: &Path,
    before_full_copy: &mut dyn FnMut() -> crate::Result<()>,
) -> crate::Result<u64> {
    let length = File::open(source)?.metadata()?.len();
    if clone_file(source, target) {
        return Ok(length);
    }
    before_full_copy()?;
    Ok(full_copy(source, target)?)
}

fn full_copy(source: &Path, target: &Path) -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        linux::copy_disk(source, target)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = File::open(source)?;
        std::fs::copy(source, target)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::unix::io::AsRawFd;

    pub(super) const FICLONE: libc::c_ulong = 0x4004_9409;

    pub fn copy_disk(source: &Path, target: &Path) -> io::Result<u64> {
        let input = File::open(source)?;
        let length = input.metadata()?.len();
        let output = File::create(target)?;
        copy_extents(&input, &output, length)?;
        output.set_len(length)?;
        output.sync_all()?;
        Ok(length)
    }

    fn file_offset(offset: u64) -> io::Result<libc::off_t> {
        libc::off_t::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "disk offset exceeds off_t"))
    }

    fn seek(file: &File, offset: u64, whence: libc::c_int) -> io::Result<Option<u64>> {
        let position = unsafe { libc::lseek(file.as_raw_fd(), file_offset(offset)?, whence) };
        if let Ok(position) = u64::try_from(position) {
            return Ok(Some(position));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENXIO) {
            return Ok(None);
        }
        Err(error)
    }

    fn copy_extents(input: &File, output: &File, length: u64) -> io::Result<()> {
        let mut offset = 0;
        while offset < length {
            let Some(data_start) = seek(input, offset, libc::SEEK_DATA)? else {
                break;
            };
            let data_end = seek(input, data_start, libc::SEEK_HOLE)?.unwrap_or(length);
            let mut cursor = data_start;
            while cursor < data_end {
                let mut from = file_offset(cursor)?;
                let mut to = from;
                let copied = unsafe {
                    libc::copy_file_range(
                        input.as_raw_fd(),
                        &raw mut from,
                        output.as_raw_fd(),
                        &raw mut to,
                        usize::try_from(data_end - cursor).unwrap_or(usize::MAX),
                        0,
                    )
                };
                let copied = match u64::try_from(copied) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "disk image shrank while copying",
                        ));
                    }
                    Ok(copied) => copied,
                    Err(_) => return Err(io::Error::last_os_error()),
                };
                cursor += copied;
            }
            offset = data_end;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom, Write};

    #[test]
    fn a_copy_needs_what_the_image_holds_unless_it_is_cloned() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.raw");
        std::fs::write(&image, vec![1u8; 4 << 20]).unwrap();
        let sparse = dir.path().join("sparse.raw");
        File::create(&sparse).unwrap().set_len(1 << 30).unwrap();
        let both = [image.clone(), sparse.clone()];
        let full = bytes_needed(&both, dir.path(), false).unwrap();
        if cfg!(target_os = "linux") {
            assert!((4 << 20..8 << 20).contains(&full), "{full}");
        } else {
            assert_eq!(full, (4 << 20) + (1 << 30));
        }
        assert_eq!(bytes_needed(&both, dir.path(), true).unwrap(), 0);
        assert!(bytes_needed(&[dir.path().join("missing")], dir.path(), false).is_err());
    }

    #[test]
    fn the_clone_probe_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let clones = clones_in(dir.path());
        if cfg!(target_os = "macos") {
            assert_eq!(clones, Some(true), "APFS clones files");
        }
        assert!(clones.is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(clones_in(&dir.path().join("missing")), None);
    }

    #[test]
    fn a_copy_asks_before_it_falls_back_to_a_full_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.raw");
        std::fs::write(&source, vec![3u8; 1 << 20]).unwrap();
        let mut asked = 0;
        let copied = copy_disk(&source, &dir.path().join("first.raw"), &mut || {
            asked += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(copied, 1 << 20);
        assert_eq!(asked == 0, clones_in(dir.path()) == Some(true));
        let refused = copy_disk(&source, &dir.path().join("second.raw"), &mut || {
            Err(crate::Error::DiskFull {
                needed_bytes: 1 << 20,
                free_bytes: 0,
                min_free_bytes: 0,
            })
        });
        if clones_in(dir.path()) == Some(true) {
            assert_eq!(refused.unwrap(), 1 << 20);
        } else {
            assert!(matches!(refused, Err(crate::Error::DiskFull { .. })));
        }
    }

    #[test]
    fn preserves_holes_and_data() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.raw");
        let target = dir.path().join("target.raw");
        let mut file = File::create(&source).unwrap();
        file.seek(SeekFrom::Start(1 << 20)).unwrap();
        file.write_all(b"middle").unwrap();
        file.seek(SeekFrom::Start(64 << 20)).unwrap();
        file.write_all(b"tail").unwrap();
        file.set_len(256 << 20).unwrap();
        drop(file);

        assert_eq!(full_copy(&source, &target).unwrap(), 256 << 20);
        let copied = std::fs::read(&target).unwrap();
        assert_eq!(copied.len(), 256 << 20);
        assert_eq!(&copied[(1 << 20)..(1 << 20) + 6], b"middle");
        assert_eq!(&copied[(64 << 20)..(64 << 20) + 4], b"tail");
        assert!(copied[..1 << 20].iter().all(|byte| *byte == 0));
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let blocks = std::fs::metadata(&target).unwrap().blocks();
            assert!(
                blocks * 512 < 8 << 20,
                "copy is not sparse: {blocks} blocks"
            );
        }
    }
}
