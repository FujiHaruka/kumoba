use crate::macos_compact::{data_runs, punch};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::FileExt,
    path::Path,
};

const CHUNK: usize = 64 << 20;
const BLOCK: usize = 4096;

pub fn unpack_main(args: Vec<String>) -> io::Result<()> {
    let [target] = args.as_slice() else {
        return Err(io::Error::other(
            "usage: kumoba-worker unpack-image <file> < raw-image",
        ));
    };
    unpack(&mut io::stdin().lock(), Path::new(target), CHUNK).map(|_| ())
}

pub fn sparsify_main(args: Vec<String>) -> io::Result<()> {
    let [target] = args.as_slice() else {
        return Err(io::Error::other(
            "usage: kumoba-worker sparsify-image <file>",
        ));
    };
    sparsify(Path::new(target))
}

fn sparsify(target: &Path) -> io::Result<()> {
    let file = OpenOptions::new().read(true).write(true).open(target)?;
    file.sync_all()?;
    punch_zeros(&file, 0, file.metadata()?.len())?;
    file.sync_all()
}

fn unpack(input: &mut impl Read, target: &Path, chunk: usize) -> io::Result<u64> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)?;
    let mut buffer = vec![0; chunk];
    let mut length = 0u64;
    loop {
        let filled = fill(input, &mut buffer)?;
        if filled == 0 {
            break;
        }
        let end_of_file = file.metadata()?.len();
        write_data(&file, &buffer[..filled], length)?;
        let end = length + filled as u64;
        file.sync_data()?;
        punch_zeros(&file, end_of_file.min(length), end)?;
        length = end;
    }
    file.set_len(length)?;
    file.sync_all()?;
    punch_zeros(&file, 0, length)?;
    file.sync_all()?;
    Ok(length)
}

fn fill(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn zero(block: &[u8]) -> bool {
    block.iter().all(|&byte| byte == 0)
}

fn write_data(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    let mut start = None;
    for (index, block) in bytes.chunks(BLOCK).enumerate() {
        let at = index * BLOCK;
        match (zero(block), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                file.write_all_at(&bytes[from..at], offset + from as u64)?;
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        file.write_all_at(&bytes[from..], offset + from as u64)?;
    }
    Ok(())
}

fn punch_zeros(file: &File, start: u64, end: u64) -> io::Result<()> {
    let mut buffer = vec![0; CHUNK];
    for (run_start, run_end) in data_runs(file, start, end)? {
        let mut hole: Option<u64> = None;
        let mut offset = run_start;
        while offset < run_end {
            let length = usize::try_from(run_end - offset)
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            file.read_exact_at(&mut buffer[..length], offset)?;
            for (index, block) in buffer[..length].chunks(BLOCK).enumerate() {
                let at = offset + (index * BLOCK) as u64;
                if block.len() == BLOCK && zero(block) {
                    hole.get_or_insert(at);
                } else if let Some(from) = hole.take() {
                    punch(file, from, at - from)?;
                }
            }
            offset += length as u64;
        }
        if let Some(from) = hole {
            punch(file, from, run_end - from)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

    const MIB: usize = 1 << 20;

    fn image() -> Vec<u8> {
        let mut bytes = vec![0u8; 96 * MIB + 1234];
        for block in (0..256)
            .chain((2048..2560).step_by(3))
            .chain([12_000, 24_000])
        {
            let at = block * BLOCK;
            bytes[at..at + BLOCK].fill(u8::try_from(block % 251).unwrap() + 1);
        }
        bytes[96 * MIB + 7] = 9;
        bytes
    }

    #[test]
    fn unpacking_keeps_every_byte_and_allocates_only_the_data() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("default.raw");
        let bytes = image();
        let length = unpack(&mut &bytes[..], &target, 4 * MIB).unwrap();
        assert_eq!(length, bytes.len() as u64);
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        let data = bytes.chunks(BLOCK).filter(|block| !zero(block)).count();
        let allocated = std::fs::metadata(&target).unwrap().blocks() * 512;
        assert!(
            allocated <= (data * BLOCK) as u64 + MIB as u64,
            "{allocated} bytes allocated for {data} blocks of data"
        );
    }

    #[test]
    fn unpacking_over_an_old_file_replaces_it() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("default.raw");
        std::fs::write(&target, vec![7u8; 8 * MIB]).unwrap();
        let bytes = vec![0u8; 2 * MIB];
        unpack(&mut &bytes[..], &target, MIB).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&target).unwrap().blocks(), 0);
    }

    #[test]
    fn sparsifying_an_unpacked_image_keeps_its_bytes_and_frees_its_zeros() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("default.raw");
        let bytes = image();
        std::fs::write(&target, &bytes).unwrap();
        let before = std::fs::metadata(&target).unwrap();
        sparsify(&target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        let data = bytes.chunks(BLOCK).filter(|block| !zero(block)).count();
        let after = std::fs::metadata(&target).unwrap();
        assert!(after.blocks() * 512 <= (data * BLOCK) as u64 + MIB as u64);
        assert!(after.blocks() < before.blocks());
        let modified = after.modified().unwrap();
        sparsify(&target).unwrap();
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            modified
        );
    }

    #[test]
    fn a_clone_made_before_sparsifying_keeps_its_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("default.raw");
        let clone = directory.path().join("root.raw");
        let bytes = image();
        std::fs::write(&target, &bytes).unwrap();
        let path = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::clonefile(path(&target).as_ptr(), path(&clone).as_ptr(), 0) },
            0
        );
        sparsify(&target).unwrap();
        let mut written = bytes.clone();
        written[5 * MIB] = 3;
        OpenOptions::new()
            .write(true)
            .open(&clone)
            .unwrap()
            .write_all_at(&[3], 5 * MIB as u64)
            .unwrap();
        assert_eq!(std::fs::read(&clone).unwrap(), written);
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
    }

    #[test]
    fn an_empty_stream_leaves_an_empty_file() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("probe");
        assert_eq!(unpack(&mut io::empty(), &target, MIB).unwrap(), 0);
        assert_eq!(std::fs::metadata(&target).unwrap().len(), 0);
    }
}
