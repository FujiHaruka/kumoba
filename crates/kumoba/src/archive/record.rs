use vstd::prelude::*;

verus! {

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    Last,
    Data { end: u64, data: u64 },
    MalformedLast,
    TooLittleData,
    BeyondDisk,
    Overlapping,
    TooMuchData,
}

pub(crate) open spec fn verdict_spec(disk_bytes: u64, data_bytes: u64, next: u64, data: u64, offset: u64, length: u64) -> Record {
    if length == 0 {
        if offset != disk_bytes {
            Record::MalformedLast
        } else if data != data_bytes {
            Record::TooLittleData
        } else {
            Record::Last
        }
    } else if offset + length > disk_bytes {
        Record::BeyondDisk
    } else if offset < next {
        Record::Overlapping
    } else if data + length > data_bytes {
        Record::TooMuchData
    } else {
        Record::Data { end: (offset + length) as u64, data: (data + length) as u64 }
    }
}

pub(crate) open spec fn total(runs: Seq<(u64, u64)>) -> int
    decreases runs.len(),
{
    if runs.len() == 0 {
        0
    } else {
        total(runs.drop_last()) + runs.last().1 - runs.last().0
    }
}

pub(crate) open spec fn laid_out(runs: Seq<(u64, u64)>, disk_bytes: u64, next: u64, data: u64) -> bool {
    &&& forall|i: int| 0 <= i < runs.len() ==> #[trigger] runs[i].0 < runs[i].1 <= disk_bytes
    &&& forall|i: int, j: int| 0 <= i < j < runs.len() ==> #[trigger] runs[i].1 <= #[trigger] runs[j].0
    &&& forall|i: int| 0 <= i < runs.len() ==> #[trigger] runs[i].1 <= next
    &&& data == total(runs)
}

pub(crate) proof fn an_archive_writes_inside_the_disk_without_overlap(
    runs: Seq<(u64, u64)>,
    disk_bytes: u64,
    data_bytes: u64,
    next: u64,
    data: u64,
    offset: u64,
    length: u64,
)
    requires
        laid_out(runs, disk_bytes, next, data),
    ensures
        laid_out(Seq::empty(), disk_bytes, 0, 0),
        match verdict_spec(disk_bytes, data_bytes, next, data, offset, length) {
            Record::Data { end, data: sum } => laid_out(runs.push((offset, end)), disk_bytes, end, sum)
                && sum <= data_bytes,
            Record::Last => offset == disk_bytes && total(runs) == data_bytes,
            _ => true,
        },
{
    if let Record::Data { end, data: sum } = verdict_spec(disk_bytes, data_bytes, next, data, offset, length) {
        assert(runs.push((offset, end)).drop_last() =~= runs);
    }
}

pub(crate) fn verdict(disk_bytes: u64, data_bytes: u64, next: u64, data: u64, offset: u64, length: u64) -> (r: Record)
    ensures
        r == verdict_spec(disk_bytes, data_bytes, next, data, offset, length),
{
    if length == 0 {
        return if offset != disk_bytes {
            Record::MalformedLast
        } else if data != data_bytes {
            Record::TooLittleData
        } else {
            Record::Last
        };
    }
    let end = match offset.checked_add(length) {
        Some(end) if end <= disk_bytes => end,
        _ => return Record::BeyondDisk,
    };
    if offset < next {
        return Record::Overlapping;
    }
    match data.checked_add(length) {
        Some(data) if data <= data_bytes => Record::Data { end, data },
        _ => Record::TooMuchData,
    }
}

}
