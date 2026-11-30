use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) const BASE_FILE: &str = "base.raw";
pub(crate) const LAYER_FILE: &str = "root.qcow2";

const CLUSTER_BITS: u32 = 16;
const CLUSTER: u64 = 1 << CLUSTER_BITS;
const ENTRY_BYTES: u64 = 8;
const L2_ENTRIES: u64 = CLUSTER / ENTRY_BYTES;
const REFCOUNT_ORDER: u32 = 4;
const REFCOUNT_BYTES: u64 = 2;
const REFBLOCK_ENTRIES: u64 = CLUSTER / REFCOUNT_BYTES;
const COPIED: u64 = 1 << 63;
const COMPRESSED: u64 = 1 << 62;
const ZERO: u64 = 1;
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const MAGIC: u32 = 0x5146_49fb;
const HEADER_LENGTH: u32 = 104;
const BACKING_FORMAT_EXTENSION: u32 = 0xe279_2aca;
const BACKING_NAME_OFFSET: u64 = 128;
const SPARE_DATA_FACTOR: u64 = 2;
const SPARE_CLUSTERS: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    size: u64,
    l1_entries: u64,
    l1_clusters: u64,
    reftable_clusters: u64,
    refblocks: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Repair {
    pub leaked: u64,
    pub missing: u64,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("sandbox disk layer is damaged: {}", message.into()),
    )
}

fn index(value: u64) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| invalid("layer is too large for this host"))
}

impl Layout {
    fn for_size(size: u64) -> io::Result<Self> {
        if size == 0 || size > (OFFSET_MASK & !(CLUSTER - 1)) / SPARE_DATA_FACTOR {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a disk layer cannot cover a {size}-byte image"),
            ));
        }
        let l1_entries = size.div_ceil(CLUSTER * L2_ENTRIES);
        let l1_clusters = (l1_entries * ENTRY_BYTES).div_ceil(CLUSTER);
        let data = size.div_ceil(CLUSTER) * SPARE_DATA_FACTOR + SPARE_CLUSTERS;
        let mut refblocks = 1;
        loop {
            let layout = Self {
                size,
                l1_entries,
                l1_clusters,
                reftable_clusters: (refblocks * ENTRY_BYTES).div_ceil(CLUSTER),
                refblocks,
            };
            if layout.covered_clusters() >= layout.metadata_clusters() + data {
                return Ok(layout);
            }
            refblocks += 1;
        }
    }

    fn reftable(&self) -> u64 {
        1
    }
    fn refblock(&self, index: u64) -> u64 {
        self.reftable() + self.reftable_clusters + index
    }
    fn l1(&self) -> u64 {
        self.refblock(self.refblocks)
    }
    fn l2(&self, index: u64) -> u64 {
        self.l1() + self.l1_clusters + index
    }
    fn metadata_clusters(&self) -> u64 {
        self.l2(self.l1_entries)
    }
    fn covered_clusters(&self) -> u64 {
        self.refblocks * REFBLOCK_ENTRIES
    }
    fn guest_clusters(&self) -> u64 {
        self.size.div_ceil(CLUSTER)
    }

    fn header(&self) -> io::Result<Vec<u8>> {
        let mut header = Vec::with_capacity(index(BACKING_NAME_OFFSET)? + BASE_FILE.len());
        let push32 =
            |header: &mut Vec<u8>, value: u32| header.extend_from_slice(&value.to_be_bytes());
        let push64 =
            |header: &mut Vec<u8>, value: u64| header.extend_from_slice(&value.to_be_bytes());
        let name = u32::try_from(BASE_FILE.len()).map_err(|_| invalid("base name"))?;
        let l1_entries = u32::try_from(self.l1_entries).map_err(|_| invalid("L1 table size"))?;
        let reftable_clusters =
            u32::try_from(self.reftable_clusters).map_err(|_| invalid("refcount table size"))?;
        push32(&mut header, MAGIC);
        push32(&mut header, 3);
        push64(&mut header, BACKING_NAME_OFFSET);
        push32(&mut header, name);
        push32(&mut header, CLUSTER_BITS);
        push64(&mut header, self.size);
        push32(&mut header, 0);
        push32(&mut header, l1_entries);
        push64(&mut header, self.l1() * CLUSTER);
        push64(&mut header, self.reftable() * CLUSTER);
        push32(&mut header, reftable_clusters);
        push32(&mut header, 0);
        push64(&mut header, 0);
        push64(&mut header, 0);
        push64(&mut header, 0);
        push64(&mut header, 0);
        push32(&mut header, REFCOUNT_ORDER);
        push32(&mut header, HEADER_LENGTH);
        push32(&mut header, BACKING_FORMAT_EXTENSION);
        push32(&mut header, 3);
        header.extend_from_slice(b"raw\0\0\0\0\0");
        push64(&mut header, 0);
        header.extend_from_slice(BASE_FILE.as_bytes());
        Ok(header)
    }

    fn reftable_bytes(&self) -> Vec<u8> {
        (0..self.refblocks)
            .flat_map(|index| (self.refblock(index) * CLUSTER).to_be_bytes())
            .collect()
    }

    fn l1_bytes(&self) -> Vec<u8> {
        (0..self.l1_entries)
            .flat_map(|index| ((self.l2(index) * CLUSTER) | COPIED).to_be_bytes())
            .collect()
    }

    fn read(file: &File) -> io::Result<Self> {
        let mut fixed = [0u8; 32];
        file.read_exact_at(&mut fixed, 0)
            .map_err(|_| invalid("header is truncated"))?;
        let size = u64::from_be_bytes(fixed[24..32].try_into().expect("eight bytes"));
        let layout = Self::for_size(size).map_err(|_| invalid("unexpected disk size"))?;
        let padded = |mut bytes: Vec<u8>, clusters: u64| -> io::Result<Vec<u8>> {
            bytes.resize(index(clusters * CLUSTER)?, 0);
            Ok(bytes)
        };
        for (offset, expected) in [
            (0, layout.header()?),
            (
                layout.reftable() * CLUSTER,
                padded(layout.reftable_bytes(), layout.reftable_clusters)?,
            ),
            (
                layout.l1() * CLUSTER,
                padded(layout.l1_bytes(), layout.l1_clusters)?,
            ),
        ] {
            let mut actual = vec![0u8; expected.len()];
            file.read_exact_at(&mut actual, offset)
                .map_err(|_| invalid("metadata is truncated"))?;
            if actual != expected {
                return Err(invalid("metadata is not the layout kumoba wrote"));
            }
        }
        Ok(layout)
    }

    fn l2_entries(&self, file: &File, table: u64) -> io::Result<Vec<u64>> {
        let mut bytes = vec![0u8; index(CLUSTER)?];
        let read = read_full_at(file, &mut bytes, self.l2(table) * CLUSTER)?;
        bytes[read..].fill(0);
        Ok(bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|entry| u64::from_be_bytes(*entry))
            .collect())
    }

    fn mappings(&self, file: &File) -> io::Result<Vec<(u64, Mapping)>> {
        let mut mappings = Vec::new();
        let mut referenced = vec![false; index(self.covered_clusters())?];
        for table in 0..self.l1_entries {
            for (slot, entry) in (0u64..).zip(self.l2_entries(file, table)?) {
                if entry == 0 {
                    continue;
                }
                let guest = table * L2_ENTRIES + slot;
                if guest >= self.guest_clusters() {
                    return Err(invalid("a mapping lies beyond the disk size"));
                }
                if entry & COMPRESSED != 0 {
                    return Err(invalid("compressed clusters are not supported"));
                }
                if entry & !(OFFSET_MASK | COPIED | ZERO) != 0 {
                    return Err(invalid("a mapping has reserved bits set"));
                }
                let offset = entry & OFFSET_MASK;
                if offset == 0 {
                    if entry & ZERO != 0 {
                        mappings.push((guest, Mapping::Zero));
                    }
                    continue;
                }
                if !offset.is_multiple_of(CLUSTER) {
                    return Err(invalid("a mapping is not cluster aligned"));
                }
                let host = offset / CLUSTER;
                if host < self.metadata_clusters() || host >= self.covered_clusters() {
                    return Err(invalid("a mapping points outside the data area"));
                }
                let seen = &mut referenced[index(host)?];
                if *seen {
                    return Err(invalid("two mappings share one cluster"));
                }
                *seen = true;
                mappings.push((
                    guest,
                    if entry & ZERO != 0 {
                        Mapping::ZeroAt(host)
                    } else {
                        Mapping::Data(host)
                    },
                ));
            }
        }
        Ok(mappings)
    }

    fn refcounts(&self, file: &File) -> io::Result<Vec<u16>> {
        let mut counts = Vec::with_capacity(index(self.covered_clusters())?);
        let mut bytes = vec![0u8; index(CLUSTER)?];
        for block in 0..self.refblocks {
            let read = read_full_at(file, &mut bytes, self.refblock(block) * CLUSTER)?;
            bytes[read..].fill(0);
            counts.extend(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|count| u16::from_be_bytes(*count)),
            );
        }
        Ok(counts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mapping {
    Data(u64),
    Zero,
    ZeroAt(u64),
}

fn read_full_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buffer.len() {
        let read = file.read_at(&mut buffer[done..], offset + done as u64)?;
        if read == 0 {
            break;
        }
        done += read;
    }
    Ok(done)
}

fn write_refcounts(file: &File, layout: &Layout, counts: &[u16]) -> io::Result<()> {
    for (block, entries) in (0u64..).zip(counts.chunks(index(REFBLOCK_ENTRIES)?)) {
        let bytes: Vec<u8> = entries
            .iter()
            .flat_map(|count| count.to_be_bytes())
            .collect();
        file.write_all_at(&bytes, layout.refblock(block) * CLUSTER)?;
    }
    Ok(())
}

pub(crate) fn create(path: &Path, size: u64) -> io::Result<()> {
    let layout = Layout::for_size(size)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_len(layout.metadata_clusters() * CLUSTER)?;
    file.write_all_at(&layout.header()?, 0)?;
    file.write_all_at(&layout.reftable_bytes(), layout.reftable() * CLUSTER)?;
    file.write_all_at(&layout.l1_bytes(), layout.l1() * CLUSTER)?;
    let mut counts = vec![0u16; index(layout.covered_clusters())?];
    counts[..index(layout.metadata_clusters())?].fill(1);
    write_refcounts(&file, &layout, &counts)?;
    file.sync_all()
}

fn check_base(layout: &Layout, base: &Path) -> io::Result<()> {
    if std::fs::metadata(base)?.len() != layout.size {
        return Err(invalid("the base no longer matches the layer"));
    }
    Ok(())
}

pub(crate) fn repair(path: &Path, base: &Path) -> io::Result<Repair> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let layout = Layout::read(&file)?;
    check_base(&layout, base)?;
    let mut counts = vec![0u16; index(layout.covered_clusters())?];
    counts[..index(layout.metadata_clusters())?].fill(1);
    let mut last = layout.metadata_clusters();
    for (_, mapping) in layout.mappings(&file)? {
        if let Mapping::Data(host) | Mapping::ZeroAt(host) = mapping {
            counts[index(host)?] = 1;
            last = last.max(host + 1);
        }
    }
    let mut repair = Repair::default();
    for (found, wanted) in layout.refcounts(&file)?.iter().zip(&counts) {
        match (*found, *wanted) {
            (0, 1) => repair.missing += 1,
            (found, 0) if found != 0 => repair.leaked += 1,
            _ => {}
        }
    }
    write_refcounts(&file, &layout, &counts)?;
    file.set_len(last * CLUSTER)?;
    file.sync_all()?;
    Ok(repair)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Layer(u64),
    Base,
}

pub(crate) fn sources(layer: &Path, base: &Path) -> io::Result<Vec<(u64, u64, Source)>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(layer)?;
    let layout = Layout::read(&file)?;
    let mut mappings = layout.mappings(&file)?.into_iter().peekable();
    check_base(&layout, base)?;
    let mut runs: Vec<(u64, u64, Source)> = Vec::new();
    for guest in 0..layout.guest_clusters() {
        let offset = guest * CLUSTER;
        let length = CLUSTER.min(layout.size - offset);
        let source = match mappings.next_if(|(mapped, _)| *mapped == guest) {
            Some((_, Mapping::Data(host))) => Some(Source::Layer(host * CLUSTER)),
            Some((_, Mapping::Zero | Mapping::ZeroAt(_))) => None,
            None => Some(Source::Base),
        };
        let Some(source) = source else {
            continue;
        };
        if let Some((start, run, last)) = runs.last_mut()
            && *start + *run == offset
            && match (*last, source) {
                (Source::Base, Source::Base) => true,
                (Source::Layer(at), Source::Layer(next)) => at + *run == next,
                _ => false,
            }
        {
            *run += length;
            continue;
        }
        runs.push((offset, length, source));
    }
    Ok(runs)
}

pub(crate) fn flatten(
    layer: &Path,
    base: &Path,
    target: &Path,
    copy: impl FnOnce(&Path, &Path) -> crate::Result<u64>,
) -> crate::Result<()> {
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(layer)?;
    let layout = Layout::read(&source)?;
    let mappings = layout.mappings(&source)?;
    check_base(&layout, base)?;
    copy(base, target)?;
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600))?;
    let output = OpenOptions::new().write(true).open(target)?;
    let mut buffer = vec![0u8; index(CLUSTER)?];
    for (guest, mapping) in mappings {
        let offset = guest * CLUSTER;
        let length = index(CLUSTER.min(layout.size - offset))?;
        match mapping {
            Mapping::Data(host) => {
                if read_full_at(&source, &mut buffer[..length], host * CLUSTER)? < length {
                    return Err(invalid("a data cluster is truncated").into());
                }
            }
            Mapping::Zero | Mapping::ZeroAt(_) => buffer[..length].fill(0),
        }
        output.write_all_at(&buffer[..length], offset)?;
    }
    output.set_len(layout.size)?;
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
