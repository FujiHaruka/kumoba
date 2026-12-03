use vstd::prelude::*;

verus! {

pub(crate) const MAX_VARINT: usize = 0x0fff_ffff;

pub(crate) open spec fn varint_bytes(value: nat) -> Seq<u8>
    decreases value,
{
    if value < 0x80 {
        seq![value as u8]
    } else {
        seq![(value % 0x80 + 0x80) as u8] + varint_bytes(value / 0x80)
    }
}

pub(crate) open spec fn read_varint(bytes: Seq<u8>, shift: nat) -> Option<(nat, nat)>
    decreases bytes.len(),
{
    if bytes.len() == 0 || shift > 21 {
        None
    } else if bytes[0] < 0x80 {
        Some((bytes[0] as nat, 1))
    } else {
        match read_varint(bytes.drop_first(), shift + 7) {
            Some((high, length)) => Some((((bytes[0] - 0x80) + 0x80 * high) as nat, length + 1)),
            None => None,
        }
    }
}

pub(crate) open spec fn zigzag(value: int) -> nat {
    if value >= 0 {
        (2 * value) as nat
    } else {
        (-2 * value - 1) as nat
    }
}

pub(crate) open spec fn unzigzag(raw: nat) -> int {
    if raw % 2 == 0 {
        (raw / 2) as int
    } else {
        -((raw / 2) as int) - 1
    }
}

spec fn room(shift: nat) -> nat {
    if shift == 0 {
        0x1000_0000
    } else if shift == 7 {
        0x20_0000
    } else if shift == 14 {
        0x4000
    } else if shift == 21 {
        0x80
    } else {
        1
    }
}

proof fn varint_reads_back_from(value: nat, rest: Seq<u8>, shift: nat)
    requires
        shift == 0 || shift == 7 || shift == 14 || shift == 21,
        value < room(shift),
    ensures
        read_varint(varint_bytes(value) + rest, shift) == Some((value, varint_bytes(value).len())),
        shift + 7 * varint_bytes(value).len() <= 28,
    decreases value,
{
    let bytes = varint_bytes(value) + rest;
    if value >= 0x80 {
        let high = value / 0x80;
        varint_reads_back_from(high, rest, shift + 7);
        assert(bytes.drop_first() =~= varint_bytes(high) + rest);
    }
}

proof fn a_varint_read_stays_in_room(bytes: Seq<u8>, shift: nat)
    requires
        shift == 0 || shift == 7 || shift == 14 || shift == 21 || shift == 28,
    ensures
        read_varint(bytes, shift) matches Some((value, length)) ==> value < room(shift) && 1 <= length <= bytes.len(),
    decreases bytes.len(),
{
    if bytes.len() > 0 && shift <= 21 && bytes[0] >= 0x80 {
        a_varint_read_stays_in_room(bytes.drop_first(), shift + 7);
    }
}

pub(crate) proof fn a_varint_reads_back_as_written(value: nat, rest: Seq<u8>)
    ensures
        value <= MAX_VARINT ==> read_varint(varint_bytes(value) + rest, 0) == Some((value, varint_bytes(value).len())),
        value > MAX_VARINT ==> read_varint(varint_bytes(value) + rest, 0) is None,
{
    if value <= MAX_VARINT {
        varint_reads_back_from(value, rest, 0);
    } else {
        a_long_varint_is_refused(value, rest, 0);
    }
}

proof fn a_long_varint_is_refused(value: nat, rest: Seq<u8>, shift: nat)
    requires
        shift == 0 || shift == 7 || shift == 14 || shift == 21 || shift == 28,
        value >= room(shift) || shift == 28,
    ensures
        read_varint(varint_bytes(value) + rest, shift) is None,
    decreases value,
{
    let bytes = varint_bytes(value) + rest;
    if shift <= 21 {
        let high = value / 0x80;
        assert(value >= 0x80);
        a_long_varint_is_refused(high, rest, shift + 7);
        assert(bytes.drop_first() =~= varint_bytes(high) + rest);
    }
}

pub(crate) proof fn a_signed_number_reads_back_as_written(value: int)
    ensures
        unzigzag(zigzag(value)) == value,
        -0x0800_0000 <= value < 0x0800_0000 ==> zigzag(value) <= MAX_VARINT,
{
}

pub(crate) fn put_varint(out: &mut Vec<u8>, value: usize)
    ensures
        final(out)@ == old(out)@ + varint_bytes(value as nat),
{
    let ghost original = value;
    let mut value = value;
    while value >= 0x80
        invariant
            out@ + varint_bytes(value as nat) == old(out)@ + varint_bytes(original as nat),
        decreases value,
    {
        assert((#[verifier::truncate] (value as u8) & 0x7f) | 0x80 == (value % 0x80 + 0x80) as u8) by (bit_vector);
        assert(value >> 7 == value / 0x80) by (bit_vector);
        let ghost before = out@;
        out.push((value as u8 & 0x7f) | 0x80);
        assert(varint_bytes(value as nat) == seq![(value as nat % 0x80 + 0x80) as u8] + varint_bytes(value as nat / 0x80));
        assert(out@ + varint_bytes(value as nat / 0x80) =~= before + varint_bytes(value as nat));
        value >>= 7;
    }
    let ghost before = out@;
    out.push(value as u8);
    assert(out@ =~= before + varint_bytes(value as nat));
}

pub(crate) fn put_signed(out: &mut Vec<u8>, value: i32)
    ensures
        final(out)@ == old(out)@ + varint_bytes(zigzag(value as int)),
{
    let raw = ((value << 1) ^ (value >> 31)) as u32;
    proof {
        assert(value >= 0 ==> raw == mul(value as u32, 2)) by (bit_vector)
            requires
                raw == ((value << 1) ^ (value >> 31)) as u32,
        ;
        assert(value < 0 ==> raw == add(mul((!value) as u32, 2), 1)) by (bit_vector)
            requires
                raw == ((value << 1) ^ (value >> 31)) as u32,
        ;
        assert(value < 0 ==> (!value) as int == -value - 1) by (bit_vector);
    }
    put_varint(out, raw as usize);
}

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) closed spec fn unread(&self) -> Seq<u8> {
        if self.at <= self.data@.len() {
            self.data@.subrange(self.at as int, self.data@.len() as int)
        } else {
            Seq::empty()
        }
    }

    pub(crate) closed spec fn source(&self) -> Seq<u8> {
        self.data@
    }

    pub(crate) closed spec fn wf(&self) -> bool {
        self.at <= self.data@.len()
    }

    pub(crate) fn new(data: &'a [u8]) -> (r: Self)
        ensures
            r.wf(),
            r.unread() == data@,
            r.source() == data@,
    {
        let r = Self { data, at: 0 };
        assert(r.unread() =~= data@);
        r
    }

    #[inline]
    pub(crate) fn byte(&mut self) -> (r: Option<u8>)
        ensures
            final(self).source() == old(self).source(),
            old(self).wf() ==> final(self).wf(),
            old(self).unread().len() == 0 ==> r is None && final(self).unread() == old(self).unread(),
            old(self).unread().len() > 0 ==> r == Some(old(self).unread()[0]) && final(self).unread()
                == old(self).unread().drop_first(),
    {
        if self.at >= self.data.len() {
            return None;
        }
        let value = self.data[self.at];
        self.at += 1;
        assert(self.unread() =~= old(self).unread().drop_first());
        Some(value)
    }

    pub(crate) fn varint(&mut self) -> (r: Option<usize>)
        ensures
            final(self).source() == old(self).source(),
            old(self).wf() ==> final(self).wf(),
            match read_varint(old(self).unread(), 0) {
                Some((value, length)) => value <= MAX_VARINT && r == Some(value as usize) && 1 <= length && length <= old(self).unread().len() && final(self).unread() == old(self).unread().skip(length as int),
                None => r is None,
            },
    {
        let ghost start = self.unread();
        proof {
            a_varint_read_stays_in_room(start, 0);
        }
        let ghost mut scale: nat = 1;
        let ghost mut count: nat = 0;
        let mut value = 0u32;
        let mut shift = 0u32;
        loop
            invariant
                self.source() == old(self).source(),
                old(self).wf() ==> self.wf(),
                start == old(self).unread(),
                read_varint(start, 0) matches Some((v, _)) ==> v <= MAX_VARINT,
                shift == 7 * count,
                count <= 4,
                (shift == 0 && scale == 1) || (shift == 7 && scale == 0x80) || (shift == 14 && scale == 0x4000) || (
                shift == 21 && scale == 0x20_0000) || (shift == 28 && scale == 0x1000_0000),
                value < scale,
                count <= start.len(),
                self.unread() == start.skip(count as int),
                read_varint(start, 0) == match read_varint(self.unread(), shift as nat) {
                    Some((high, length)) => Some(((value + scale * high) as nat, length + count)),
                    None => None,
                },
            decreases 4 - count,
        {
            let ghost here = self.unread();
            assert(here.len() == 0 ==> read_varint(here, shift as nat) is None);
            let byte = self.byte()?;
            if shift > 21 {
                return None;
            }
            let ghost before = value;
            proof {
                let factor = scale as u32;
                assert(byte & 0x7f == byte % 0x80) by (bit_vector);
                assert(before < factor ==> before | (((byte & 0x7f) as u32) << shift) == add(
                    before,
                    mul((byte & 0x7f) as u32, factor),
                )) by (bit_vector)
                    requires
                        (shift == 0 && factor == 1) || (shift == 7 && factor == 0x80) || (shift == 14 && factor
                            == 0x4000) || (shift == 21 && factor == 0x20_0000),
                ;
                assert((byte & 0x80 == 0) == (byte < 0x80)) by (bit_vector);
            }
            value |= u32::from(byte & 0x7f) << shift;
            assert(value == before + (byte % 0x80) * scale);
            if byte & 0x80 == 0 {
                assert(self.unread() =~= start.skip((count + 1) as int));
                assert(read_varint(here, shift as nat) == Some((byte as nat, 1nat)));
                assert(read_varint(start, 0) == Some(((before + scale * byte) as nat, count + 1)));
                return Some(value as usize);
            }
            proof {
                let high_read = read_varint(here.drop_first(), (shift + 7) as nat);
                if let Some((high, length)) = high_read {
                    assert(scale * (byte - 0x80 + 0x80 * high) == scale * (byte - 0x80) + (scale * 0x80) * high)
                        by (nonlinear_arith);
                }
                assert(self.unread() =~= start.skip((count + 1) as int));
                scale = scale * 0x80;
                count = count + 1;
            }
            shift += 7;
        }
    }

    pub(crate) fn signed(&mut self) -> (r: Option<i32>)
        ensures
            final(self).source() == old(self).source(),
            old(self).wf() ==> final(self).wf(),
            match read_varint(old(self).unread(), 0) {
                Some((raw, length)) => r == Some(unzigzag(raw) as i32) && final(self).unread() == old(self).unread().skip(length as int),
                None => r is None,
            },
    {
        let raw = self.varint()? as u32;
        let r = ((raw >> 1) as i32) ^ -((raw & 1) as i32);
        proof {
            let neg = (-((raw & 1) as i32)) as i32;
            assert(raw & 1 == 0 ==> ((raw >> 1) as i32) ^ neg == (raw / 2) as i32) by (bit_vector)
                requires
                    raw & 1 == 0 ==> neg == 0,
            ;
            assert(raw & 1 == 1 ==> ((raw >> 1) as i32) ^ neg == !((raw / 2) as i32)) by (bit_vector)
                requires
                    raw & 1 == 1 ==> neg == -1,
            ;
            assert((raw & 1 == 0) == (raw % 2 == 0)) by (bit_vector);
            assert(raw & 1 == 0 || raw & 1 == 1) by (bit_vector);
            let half = (raw / 2) as i32;
            assert(!half as int == -half - 1) by (bit_vector);
        }
        Some(r)
    }

    pub(crate) fn take(&mut self, count: usize) -> (r: Option<&'a [u8]>)
        ensures
            final(self).source() == old(self).source(),
            old(self).wf() ==> final(self).wf(),
            old(self).wf() && count <= old(self).unread().len() ==> r is Some && r->0@ == old(self).unread().take(count as int)
                && final(self).unread() == old(self).unread().skip(count as int),
            count > old(self).unread().len() ==> r is None,
    {
        let end = self.at.checked_add(count)?;
        if end > self.data.len() {
            return None;
        }
        let slice = &self.data[self.at..end];
        self.at = end;
        assert(slice@ =~= old(self).unread().take(count as int));
        assert(self.unread() =~= old(self).unread().skip(count as int));
        Some(slice)
    }

    pub(crate) fn done(&self) -> (r: bool)
        ensures
            r ==> self.unread().len() == 0,
    {
        self.at == self.data.len()
    }
}

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_round_trip() {
        let mut out = Vec::new();
        for value in [0usize, 1, 127, 128, 300, 70_000, 4_000_000, (1 << 28) - 1] {
            put_varint(&mut out, value);
        }
        for value in [0i32, 1, -1, 63, -64, 4096, -4096] {
            put_signed(&mut out, value);
        }
        let mut reader = Reader::new(&out);
        for value in [0usize, 1, 127, 128, 300, 70_000, 4_000_000, (1 << 28) - 1] {
            assert_eq!(reader.varint(), Some(value));
        }
        for value in [0i32, 1, -1, 63, -64, 4096, -4096] {
            assert_eq!(reader.signed(), Some(value));
        }
        assert!(reader.done());
    }

    #[test]
    fn a_number_longer_than_four_bytes_is_refused() {
        assert_eq!(Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x01]).varint(), None);
        assert_eq!(
            Reader::new(&[0xff, 0xff, 0xff, 0x7f]).varint(),
            Some((1 << 28) - 1)
        );
        assert_eq!(Reader::new(&[0x80]).varint(), None);
    }

    #[test]
    fn a_number_past_the_reader_limit_is_refused_rather_than_misread() {
        let mut out = Vec::new();
        put_varint(&mut out, MAX_VARINT + 1);
        assert_eq!(Reader::new(&out).varint(), None);
    }
}
