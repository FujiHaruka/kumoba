use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
use vstd::std_specs::bits::{
    axiom_u32_leading_zeros, axiom_u64_leading_zeros, u32_leading_zeros, u64_leading_zeros,
};

verus! {

pub(crate) open spec fn bits_of(value: u64, count: nat) -> Seq<bool>
    decreases count,
{
    if count == 0 {
        Seq::empty()
    } else {
        bits_of(value >> 1, (count - 1) as nat).push(value & 1 == 1)
    }
}

pub(crate) open spec fn byte_bits(bytes: Seq<u8>) -> Seq<bool>
    decreases bytes.len(),
{
    if bytes.len() == 0 {
        Seq::empty()
    } else {
        byte_bits(bytes.drop_last()) + bits_of(bytes.last() as u64, 8)
    }
}

pub(crate) open spec fn width(code: u64) -> nat {
    (64 - u64_leading_zeros(code)) as nat
}

pub(crate) open spec fn unsigned_bits(value: u32) -> Seq<bool> {
    let code = (value + 1) as u64;
    bits_of(0, (width(code) - 1) as nat) + bits_of(code, width(code))
}

pub(crate) open spec fn mapped_spec(value: i32) -> u32 {
    if value > 0 {
        (2 * value - 1) as u32
    } else if value == i32::MIN {
        u32::MAX
    } else {
        (-2 * value) as u32
    }
}

pub(crate) open spec fn unmapped_spec(mapped: u32) -> Option<i32> {
    if mapped % 2 == 1 {
        if (mapped + 1) / 2 <= i32::MAX {
            Some(((mapped + 1) / 2) as i32)
        } else {
            None
        }
    } else {
        Some((-(mapped / 2)) as i32)
    }
}

pub(crate) open spec fn signed_bits(value: i32) -> Seq<bool> {
    unsigned_bits(mapped_spec(value))
}

pub(crate) open spec fn rice_high(value: i32, shift: u32) -> u32 {
    if shift < 32 {
        mapped_spec(value) >> shift
    } else {
        0
    }
}

pub(crate) open spec fn rice_bits(value: i32, shift: u32) -> Seq<bool> {
    unsigned_bits(rice_high(value, shift)) + bits_of(mapped_spec(value) as u64, shift as nat)
}

pub(crate) open spec fn rice_read(value: i32, shift: u32) -> Option<i32> {
    if shift < 32 && value != i32::MIN {
        Some(value)
    } else {
        None
    }
}

pub(crate) proof fn a_mapped_number_reads_back(value: i32)
    ensures
        unmapped_spec(mapped_spec(value)) == (if value == i32::MIN {
            None
        } else {
            Some(value)
        }),
{
}

proof fn bits_len(value: u64, count: nat)
    ensures
        bits_of(value, count).len() == count,
    decreases count,
{
    if count > 0 {
        bits_len(value >> 1, (count - 1) as nat);
    }
}

proof fn byte_bits_len(bytes: Seq<u8>)
    ensures
        byte_bits(bytes).len() == 8 * bytes.len(),
    decreases bytes.len(),
{
    if bytes.len() > 0 {
        byte_bits_len(bytes.drop_last());
        bits_len(bytes.last() as u64, 8);
    }
}

proof fn byte_bits_push(bytes: Seq<u8>, byte: u8)
    ensures
        byte_bits(bytes.push(byte)) == byte_bits(bytes) + bits_of(byte as u64, 8),
{
    assert(bytes.push(byte).drop_last() =~= bytes);
}

proof fn byte_bits_front(bytes: Seq<u8>)
    requires
        bytes.len() > 0,
    ensures
        byte_bits(bytes) == bits_of(bytes[0] as u64, 8) + byte_bits(bytes.drop_first()),
    decreases bytes.len(),
{
    if bytes.len() == 1 {
        assert(bytes.drop_last() =~= Seq::<u8>::empty());
        assert(bytes.drop_first() =~= Seq::<u8>::empty());
        assert(byte_bits(bytes) =~= bits_of(bytes[0] as u64, 8) + byte_bits(bytes.drop_first()));
    } else {
        let head = bytes.drop_last();
        byte_bits_front(head);
        assert(head.drop_first() =~= bytes.drop_first().drop_last());
        assert(bytes.drop_first().last() == bytes.last());
        assert(byte_bits(bytes) =~= bits_of(bytes[0] as u64, 8) + byte_bits(bytes.drop_first()));
    }
}

proof fn bits_zero(count: nat)
    ensures
        forall|i: int| 0 <= i < count ==> !#[trigger] bits_of(0, count)[i],
        bits_of(0, count).len() == count,
    decreases count,
{
    bits_len(0, count);
    if count > 0 {
        assert(0u64 >> 1 == 0u64) by (bit_vector);
        assert(0u64 & 1 == 0u64) by (bit_vector);
        bits_zero((count - 1) as nat);
    }
}

proof fn bits_zero_join(a: nat, b: nat)
    ensures
        bits_of(0, a) + bits_of(0, b) == bits_of(0, a + b),
{
    bits_zero(a);
    bits_zero(b);
    bits_zero(a + b);
    assert(bits_of(0, a) + bits_of(0, b) =~= bits_of(0, a + b));
}

proof fn bits_split(value: u64, count: nat, k: nat)
    requires
        k <= count,
        k < 64,
    ensures
        bits_of(value, count) == bits_of(value >> (k as u64), (count - k) as nat) + bits_of(value, k),
    decreases k,
{
    if k == 0 {
        assert(value >> 0u64 == value) by (bit_vector);
        assert(bits_of(value, count) =~= bits_of(value, count) + bits_of(value, 0));
    } else {
        let less = (k - 1) as u64;
        bits_split(value >> 1, (count - 1) as nat, less as nat);
        assert((value >> 1u64) >> less == value >> add(less, 1)) by (bit_vector)
            requires
                less < 63,
        ;
        assert(bits_of(value, count) =~= bits_of(value >> (k as u64), (count - k) as nat) + bits_of(value, k));
    }
}

pub(crate) open spec fn same_low(a: u64, b: u64, count: nat) -> bool {
    count == 0 || a << ((64 - count) as u64) == b << ((64 - count) as u64)
}

proof fn bits_low(a: u64, b: u64, count: nat)
    requires
        count <= 64,
        same_low(a, b, count),
    ensures
        bits_of(a, count) == bits_of(b, count),
    decreases count,
{
    if count > 0 {
        let s = (64 - count) as u64;
        assert(a << s == b << s ==> a & 1 == b & 1 && (s == 63 || (a >> 1) << add(s, 1) == (b >> 1) << add(
            s,
            1,
        ))) by (bit_vector)
            requires
                s < 64,
        ;
        bits_low(a >> 1, b >> 1, (count - 1) as nat);
    }
}

proof fn bits_inj(a: u64, b: u64, count: nat)
    requires
        count <= 64,
        bits_of(a, count) == bits_of(b, count),
    ensures
        same_low(a, b, count),
    decreases count,
{
    if count > 0 {
        let s = (64 - count) as u64;
        assert(bits_of(a, count).last() == (a & 1 == 1));
        assert(bits_of(b, count).last() == (b & 1 == 1));
        assert(bits_of(a, count).drop_last() =~= bits_of(a >> 1, (count - 1) as nat));
        assert(bits_of(b, count).drop_last() =~= bits_of(b >> 1, (count - 1) as nat));
        bits_inj(a >> 1, b >> 1, (count - 1) as nat);
        assert(count == 1 || add(s, 1) == (64 - (count - 1)) as u64);
        assert(((a & 1 == 1) == (b & 1 == 1)) && (s == 63 || (a >> 1) << add(s, 1) == (b >> 1) << add(s, 1))
            ==> a << s == b << s) by (bit_vector)
            requires
                s < 64,
        ;
    }
}

pub(crate) proof fn a_bit_field_reads_back_as_written(
    read: u32,
    written: u32,
    count: nat,
    rest: Seq<bool>,
    remaining: Seq<bool>,
)
    requires
        count <= 32,
        (read as u64) >> (count as u64) == 0,
        (written as u64) >> (count as u64) == 0,
        remaining == bits_of(written as u64, count) + rest,
        bits_of(read as u64, count) == remaining.take(count as int),
    ensures
        count <= remaining.len(),
        read == written,
        remaining.skip(count as int) == rest,
{
    bits_len(written as u64, count);
    assert(remaining.take(count as int) =~= bits_of(written as u64, count));
    assert(remaining.skip(count as int) =~= rest);
    bits_inj(read as u64, written as u64, count);
    let c = count as u64;
    let (a, b) = (read as u64, written as u64);
    assert(c <= 32 && a >> c == 0 && b >> c == 0 && (c == 0 || a << sub(64, c) == b << sub(64, c)) ==> a == b)
        by (bit_vector);
}

proof fn bits_concat(a: u64, b: u64, h: nat, c: nat)
    requires
        c < 64,
        h + c <= 64,
        b >> (c as u64) == 0,
    ensures
        bits_of((a << (c as u64)) | b, h + c) == bits_of(a, h) + bits_of(b, c),
{
    let x = (a << (c as u64)) | b;
    bits_split(x, h + c, c);
    let cc = c as u64;
    let hh = h as u64;
    assert(hh + cc <= 64 && b >> cc == 0 && cc < 64 ==> (hh == 0 || ((((a << cc) | b) >> cc) << sub(64, hh)) == a
        << sub(64, hh))) by (bit_vector);
    bits_low(x >> cc, a, h);
    assert(b >> cc == 0 && cc < 64 ==> (cc == 0 || (((a << cc) | b) << sub(64, cc)) == b << sub(64, cc)))
        by (bit_vector);
    bits_low(x, b, c);
}

proof fn bits_top(value: u64, count: nat)
    requires
        1 <= count <= 64,
        (value >> ((count - 1) as u64)) & 1 == 1,
    ensures
        bits_of(value, count) == seq![true] + bits_of(value, (count - 1) as nat),
{
    let k = (count - 1) as nat;
    bits_split(value, count, k);
    let top = value >> (k as u64);
    assert(bits_of(top, 1) =~= seq![true]) by {
        assert(bits_of(top, 1) =~= bits_of(top >> 1, 0).push(top & 1 == 1));
    }
}

proof fn width_of(code: u64, top: nat)
    requires
        top < 64,
        (code >> (top as u64)) & 1 == 1,
        top == 63 || code >> ((top + 1) as u64) == 0,
    ensures
        width(code) == top + 1,
{
    axiom_u64_leading_zeros(code);
    let zeros = u64_leading_zeros(code);
    let t = top as u64;
    if code == 0 {
        assert((0u64 >> t) & 1 == 0) by (bit_vector);
    } else {
        let z = zeros as u64;
        assert(z < 64);
        assert(t < 64 && (code >> t) & 1 == 1 && (t == 63 || code >> add(t, 1) == 0) && z < 64 && (code >> sub(
            63,
            z,
        )) & 1 != 0 && (z == 0 || code >> sub(64, z) == 0) ==> t == sub(63, z)) by (bit_vector);
    }
}

proof fn unsigned_shape(value: u32)
    ensures
        ({
            let code = (value + 1) as u64;
            let w = width(code);
            let s = unsigned_bits(value);
            &&& 1 <= w <= 33
            &&& s.len() == 2 * w - 1
            &&& forall|i: int| 0 <= i < w - 1 ==> !#[trigger] s[i]
            &&& s[w - 1]
            &&& s.subrange(w as int, (2 * w - 1) as int) == bits_of(code, (w - 1) as nat)
            &&& (w == 33 ==> code == 0x1_0000_0000)
            &&& (code >> ((w - 1) as u64)) & 1 == 1
            &&& (w < 64 ==> code >> (w as u64) == 0)
        }),
{
    let code = (value + 1) as u64;
    axiom_u64_leading_zeros(code);
    let zeros = u64_leading_zeros(code);
    let z = zeros as u64;
    assert(code >= 1 && code <= 0x1_0000_0000 && z <= 64 && (z == 64 <==> code == 0) && (z < 64 ==> (code >> sub(
        63,
        z,
    )) & 1 != 0) && code >> sub(64, z) == 0 ==> 31 <= z && z <= 63 && (code >> sub(63, z)) & 1 == 1 && (z == 31
        ==> code == 0x1_0000_0000)) by (bit_vector);
    let w = width(code);
    assert(w == 64 - zeros);
    bits_zero((w - 1) as nat);
    bits_len(code, w);
    bits_top(code, w);
    bits_len(code, (w - 1) as nat);
    let s = unsigned_bits(value);
    assert(s.subrange(w as int, (2 * w - 1) as int) =~= bits_of(code, (w - 1) as nat));
}

proof fn unsigned_prefix_free(a: u32, b: u32, x: Seq<bool>, y: Seq<bool>)
    requires
        unsigned_bits(a) + x == unsigned_bits(b) + y,
    ensures
        a == b,
        x == y,
{
    unsigned_shape(a);
    unsigned_shape(b);
    let s = unsigned_bits(a) + x;
    let (ca, cb) = ((a + 1) as u64, (b + 1) as u64);
    let (wa, wb) = (width(ca), width(cb));
    if wa < wb {
        assert(s[wa - 1] == unsigned_bits(a)[wa - 1]);
        assert(s[wa - 1] == unsigned_bits(b)[wa - 1]);
    } else if wb < wa {
        assert(s[wb - 1] == unsigned_bits(b)[wb - 1]);
        assert(s[wb - 1] == unsigned_bits(a)[wb - 1]);
    }
    assert(wa == wb);
    assert(unsigned_bits(a) =~= s.take((2 * wa - 1) as int));
    assert(unsigned_bits(b) =~= s.take((2 * wa - 1) as int));
    let w = wa;
    assert(bits_of(ca, (w - 1) as nat) == bits_of(cb, (w - 1) as nat)) by {
        assert(unsigned_bits(a).subrange(w as int, (2 * w - 1) as int) == unsigned_bits(b).subrange(
            w as int,
            (2 * w - 1) as int,
        ));
    }
    bits_inj(ca, cb, (w - 1) as nat);
    let k = (w - 1) as u64;
    assert(k < 33 && (ca >> k) & 1 == 1 && (cb >> k) & 1 == 1 && ca >> add(k, 1) == 0 && cb >> add(k, 1) == 0 && (
    k == 0 || ca << sub(64, k) == cb << sub(64, k)) ==> ca == cb) by (bit_vector);
    assert(x =~= s.skip((2 * w - 1) as int));
    assert(y =~= s.skip((2 * w - 1) as int));
}

proof fn no_code_in_zeros(start: Seq<bool>, zeros: nat, after: Seq<bool>)
    requires
        start == bits_of(0, zeros) + after,
        after.len() == 0 || zeros >= 33,
    ensures
        forall|v: u32, rest: Seq<bool>| start != #[trigger] (unsigned_bits(v) + rest),
{
    bits_zero(zeros);
    assert forall|v: u32, rest: Seq<bool>| start != #[trigger] (unsigned_bits(v) + rest) by {
        if start == unsigned_bits(v) + rest {
            unsigned_shape(v);
            let w = width((v + 1) as u64);
            assert(start[w - 1] == unsigned_bits(v)[w - 1]);
            assert(start[w - 1] == bits_of(0, zeros)[w - 1]);
        }
    }
}

proof fn code_after_zeros(start: Seq<bool>, zeros: nat, after: Seq<bool>)
    requires
        zeros <= 32,
        start == bits_of(0, zeros) + seq![true] + after,
    ensures
        forall|v: u32, tail: Seq<bool>|
            start == #[trigger] (unsigned_bits(v) + tail) ==> width((v + 1) as u64) == zeros + 1 && after == bits_of(
                (v + 1) as u64,
                zeros,
            ) + tail && after.len() >= zeros,
{
    bits_zero(zeros);
    assert forall|v: u32, tail: Seq<bool>| start == #[trigger] (unsigned_bits(v) + tail) implies width(
        (v + 1) as u64,
    ) == zeros + 1 && after == bits_of((v + 1) as u64, zeros) + tail && after.len() >= zeros by {
        unsigned_shape(v);
        bits_len((v + 1) as u64, zeros);
        let w = width((v + 1) as u64);
        if w - 1 < zeros {
            assert(start[w - 1] == unsigned_bits(v)[w - 1]);
            assert(start[w - 1] == bits_of(0, zeros)[w - 1]);
        } else if w - 1 > zeros {
            assert(start[zeros as int] == unsigned_bits(v)[zeros as int]);
        }
        assert(after =~= start.skip((zeros + 1) as int));
        assert(unsigned_bits(v).skip(w as int) =~= bits_of((v + 1) as u64, zeros));
        assert(start.skip((zeros + 1) as int) =~= unsigned_bits(v).skip(w as int) + tail);
    }
}

proof fn code_reads_back(start: Seq<bool>, zeros: nat, after: Seq<bool>, rest: u64, tail: Seq<bool>)
    requires
        zeros <= 32,
        start == bits_of(0, zeros) + seq![true] + after,
        after == bits_of(rest, zeros) + tail,
        rest >> (zeros as u64) == 0,
    ensures
        ({
            let code = (1u64 << (zeros as u64)) | rest;
            &&& code >= 1
            &&& code - 1 > u32::MAX ==> forall|v: u32, other: Seq<bool>|
                start != #[trigger] (unsigned_bits(v) + other)
            &&& code - 1 <= u32::MAX ==> forall|v: u32, other: Seq<bool>|
                start == #[trigger] (unsigned_bits(v) + other) <==> (v == (code - 1) as u32 && other == tail)
        }),
{
    let z = zeros as u64;
    let code = (1u64 << z) | rest;
    assert(z <= 32 && rest >> z == 0 ==> ((1u64 << z) | rest) >= 1 && (((1u64 << z) | rest) >> z) & 1 == 1 && ((
    1u64 << z) | rest) >> add(z, 1) == 0 && (z == 0 || ((1u64 << z) | rest) << sub(64, z) == rest << sub(64, z))
        && (((1u64 << z) | rest) <= 0x1_0000_0000 || (z == 32 && rest >= 1))) by (bit_vector);
    width_of(code, zeros);
    bits_low(code, rest, zeros);
    bits_top(code, zeros + 1);
    bits_zero(zeros);
    code_after_zeros(start, zeros, after);
    if code - 1 > u32::MAX {
        assert forall|v: u32, other: Seq<bool>| start != #[trigger] (unsigned_bits(v) + other) by {
            if start == unsigned_bits(v) + other {
                unsigned_shape(v);
                let mine = (v + 1) as u64;
                bits_len(mine, 32);
                bits_len(code, 32);
                assert(bits_of(mine, 32) =~= after.take(32));
                assert(bits_of(code, 32) =~= after.take(32));
                bits_inj(mine, code, 32);
                assert(mine == 0x1_0000_0000 && (code >> 32u64) & 1 == 1 && code >> 33u64 == 0 && mine << 32u64
                    == code << 32u64 ==> code == 0x1_0000_0000) by (bit_vector);
            }
        }
    } else {
        let value = (code - 1) as u32;
        assert((value + 1) as u64 == code);
        assert(unsigned_bits(value) =~= bits_of(0, zeros) + seq![true] + bits_of(code, zeros));
        assert(start =~= unsigned_bits(value) + tail);
        assert forall|v: u32, other: Seq<bool>|
            start == #[trigger] (unsigned_bits(v) + other) <==> (v == value && other == tail) by {
            if start == unsigned_bits(v) + other {
                unsigned_prefix_free(value, v, tail, other);
            }
        }
    }
}

fn mapped(value: i32) -> (r: u32)
    ensures
        r == mapped_spec(value),
{
    let wide = value as i64;
    let magnitude = (if wide < 0 {
        -wide
    } else {
        wide
    }) as u32;
    if value > 0 {
        magnitude * 2 - 1
    } else {
        magnitude.saturating_mul(2)
    }
}

fn unmapped(mapped: u32) -> (r: Option<i32>)
    ensures
        r == unmapped_spec(mapped),
{
    assert(mapped & 1 == mapped % 2) by (bit_vector);
    let magnitude = mapped / 2 + (mapped & 1);
    if magnitude > i32::MAX as u32 {
        return None;
    }
    let magnitude = magnitude as i32;
    Some(
        if mapped & 1 == 1 {
            magnitude
        } else {
            -magnitude
        },
    )
}

pub(crate) struct BitWriter {
    out: Vec<u8>,
    hold: u64,
    held: u32,
}

#[allow(clippy::derivable_impls)]
impl Default for BitWriter {
    fn default() -> Self {
        Self { out: Vec::new(), hold: 0, held: 0 }
    }
}

impl BitWriter {
    #[verifier::type_invariant]
    spec fn holds_less_than_a_byte(self) -> bool {
        self.held < 8
    }

    pub(crate) closed spec fn written(self) -> Seq<bool> {
        byte_bits(self.out@) + bits_of(self.hold, self.held as nat)
    }

    pub(crate) fn clear(&mut self)
        ensures
            final(self).written() == Seq::<bool>::empty(),
    {
        proof {
            use_type_invariant(&*self);
        }
        self.out.clear();
        self.hold = 0;
        self.held = 0;
        assert(self.written() =~= Seq::<bool>::empty());
    }

    #[inline]
    fn push(&mut self, value: u32, count: u32)
        requires
            count <= 32,
        ensures
            final(self).written() == old(self).written() + bits_of(value as u64, count as nat),
    {
        proof {
            use_type_invariant(&*self);
        }
        if count == 0 {
            assert(old(self).written() =~= old(self).written() + bits_of(value as u64, 0));
            return;
        }
        assert(count <= 32 ==> 1u64 << count >= 1) by (bit_vector);
        let masked = u64::from(value) & ((1u64 << count) - 1);
        proof {
            let c = count as u64;
            assert(1 <= c <= 32 ==> (value as u64 & sub(1u64 << c, 1)) >> c == 0 && (value as u64 & sub(
                1u64 << c,
                1,
            )) << sub(64, c) == (value as u64) << sub(64, c)) by (bit_vector);
            bits_low(masked, value as u64, count as nat);
            bits_concat(self.hold, masked, self.held as nat, count as nat);
        }
        let hold = (self.hold << count) | masked;
        let mut held = self.held + count;
        let ghost goal = old(self).written() + bits_of(value as u64, count as nat);
        assert(byte_bits(self.out@) + bits_of(hold, held as nat) =~= goal);
        while held >= 8
            invariant
                held < 40,
                byte_bits(self.out@) + bits_of(hold, held as nat) == goal,
            decreases held,
        {
            held -= 8;
            let byte = (hold >> held) as u8;
            proof {
                let h = held as u64;
                bits_split(hold, (held + 8) as nat, held as nat);
                assert(h < 40 ==> (((hold >> h) as u8) as u64) << 56u64 == (hold >> h) << 56u64) by (bit_vector);
                bits_low(byte as u64, hold >> h, 8);
                byte_bits_push(self.out@, byte);
            }
            self.out.push(byte);
            assert(byte_bits(self.out@) + bits_of(hold, held as nat) =~= goal);
        }
        self.hold = hold;
        self.held = held;
    }

    #[inline]
    pub(crate) fn put(&mut self, value: u32, count: u32)
        ensures
            final(self).written() == old(self).written() + bits_of(value as u64, count as nat),
    {
        let mut count = count;
        let ghost total = count as nat;
        proof {
            if total > 32 {
                bits_split(value as u64, total, 32);
                assert((value as u64) >> 32u64 == 0) by (bit_vector);
            }
        }
        while count > 32
            invariant
                total >= count,
                total > 32 ==> count >= 32,
                total <= 32 ==> count == total,
                self.written() == old(self).written() + bits_of(0, (total - count) as nat),
                total > 32 ==> bits_of(value as u64, total) == bits_of(0, (total - 32) as nat) + bits_of(
                    value as u64,
                    32,
                ),
            decreases count,
        {
            let pad = if count - 32 > 32 {
                32
            } else {
                count - 32
            };
            self.push(0, pad);
            proof {
                bits_zero_join((total - count) as nat, pad as nat);
            }
            count -= pad;
        }
        proof {
            if total > 32 {
                bits_zero_join((total - 32) as nat, 0);
            } else {
                bits_zero(0);
                assert(bits_of(0, 0) =~= Seq::<bool>::empty());
            }
        }
        let ghost middle = self.written();
        self.push(value, count);
        assert(self.written() =~= old(self).written() + bits_of(value as u64, total));
    }

    #[inline]
    pub(crate) fn unsigned(&mut self, value: u32)
        ensures
            final(self).written() == old(self).written() + unsigned_bits(value),
    {
        let code = u64::from(value) + 1;
        let bits = 64 - code.leading_zeros();
        proof {
            unsigned_shape(value);
        }
        self.put(0, bits - 1);
        self.put((code >> 16) as u32, bits.saturating_sub(16));
        self.put(code as u32 & 0xffff, bits.min(16));
        proof {
            let w = bits as nat;
            if w > 16 {
                bits_split(code, w, 16);
                assert(code <= 0x1_0000_0000 ==> ((code >> 16u64) as u32) as u64 == code >> 16u64) by (bit_vector);
                assert(((code as u32 & 0xffff) as u64) << 48u64 == code << 48u64) by (bit_vector);
                bits_low((code as u32 & 0xffff) as u64, code, 16);
            } else {
                let s = (64 - bits) as u64;
                assert(48 <= s < 64 ==> ((code as u32 & 0xffff) as u64) << s == code << s) by (bit_vector);
                bits_low((code as u32 & 0xffff) as u64, code, w);
                assert(bits_of(((code >> 16) as u32) as u64, 0) =~= Seq::<bool>::empty());
            }
            assert(final(self).written() =~= old(self).written() + unsigned_bits(value));
        };
    }

    #[inline]
    pub(crate) fn signed(&mut self, value: i32)
        ensures
            final(self).written() == old(self).written() + signed_bits(value),
    {
        self.unsigned(mapped(value));
    }

    #[inline]
    pub(crate) fn rice(&mut self, value: i32, shift: u32)
        ensures
            final(self).written() == old(self).written() + rice_bits(value, shift),
    {
        let mapped = mapped(value);
        let high = if shift < 32 {
            mapped >> shift
        } else {
            0
        };
        self.unsigned(high);
        self.put(mapped, shift);
        assert(final(self).written() =~= old(self).written() + rice_bits(value, shift));
    }

    pub(crate) fn bytes(&self) -> usize {
        self.out.len()
    }

    pub(crate) closed spec fn padding(self) -> nat {
        if self.held == 0 {
            0
        } else {
            (8 - self.held) as nat
        }
    }

    pub(crate) fn finish(&mut self) -> (r: &[u8])
        ensures
            byte_bits(r@) == old(self).written() + bits_of(0, old(self).padding()),
    {
        proof {
            use_type_invariant(&*self);
            bits_len(self.hold, self.held as nat);
            byte_bits_len(self.out@);
        }
        if self.held > 0 {
            let pad = 8 - self.held;
            self.put(0, pad);
        }
        proof {
            use_type_invariant(&*self);
            bits_len(self.hold, self.held as nat);
            byte_bits_len(self.out@);
            bits_zero(old(self).padding());
            bits_len(old(self).hold, old(self).held as nat);
            byte_bits_len(old(self).out@);
            assert(self.written().len() == old(self).written().len() + old(self).padding());
            assert(self.held == 0);
            assert(byte_bits(self.out@) =~= old(self).written() + bits_of(0, old(self).padding()));
        }
        &self.out
    }
}

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    at: usize,
    hold: u64,
    held: u32,
}

impl<'a> BitReader<'a> {
    #[verifier::type_invariant]
    spec fn holds_less_than_a_byte(self) -> bool {
        self.held < 8 && self.at <= self.data@.len()
    }

    pub(crate) closed spec fn remaining(self) -> Seq<bool> {
        bits_of(self.hold, self.held as nat) + byte_bits(self.data@.subrange(self.at as int, self.data@.len() as int))
    }

    pub(crate) fn new(data: &'a [u8]) -> (r: Self)
        ensures
            r.remaining() == byte_bits(data@),
    {
        let r = Self { data, at: 0, hold: 0, held: 0 };
        assert(data@.subrange(0, data@.len() as int) =~= data@);
        assert(r.remaining() =~= byte_bits(data@));
        r
    }

    #[inline]
    pub(crate) fn get(&mut self, count: u32) -> (r: Option<u32>)
        ensures
            count > 32 || old(self).remaining().len() < count ==> r is None,
            count <= 32 && count <= old(self).remaining().len() ==> (r matches Some(v) && bits_of(v as u64, count as nat)
                == old(self).remaining().take(count as int) && final(self).remaining() == old(self).remaining().skip(count as int) && (v as u64) >> (count as u64) == 0),
    {
        proof {
            use_type_invariant(&*self);
            let rest = self.data@.subrange(self.at as int, self.data@.len() as int);
            bits_len(self.hold, self.held as nat);
            byte_bits_len(rest);
        }
        if count > 32 {
            return None;
        }
        if count == 0 {
            assert(old(self).remaining().skip(0) =~= old(self).remaining());
            assert(bits_of(0, 0) =~= old(self).remaining().take(0));
            assert(0u64 >> 0u64 == 0) by (bit_vector);
            return Some(0);
        }
        let mut at = self.at;
        let mut hold = self.hold;
        let mut held = self.held;
        while held < count
            invariant
                count <= 32,
                at <= self.data@.len(),
                held < count + 8,
                self.data@ == old(self).data@,
                bits_of(hold, held as nat) + byte_bits(self.data@.subrange(at as int, self.data@.len() as int))
                    == old(self).remaining(),
                bits_of(hold, held as nat).len() == held,
                byte_bits(self.data@.subrange(at as int, self.data@.len() as int)).len() == 8 * (
                self.data@.len() - at),
            decreases self.data@.len() - at,
        {
            if at >= self.data.len() {
                return None;
            }
            let byte = self.data[at];
            proof {
                let rest = self.data@.subrange(at as int, self.data@.len() as int);
                byte_bits_front(rest);
                assert(rest.drop_first() =~= self.data@.subrange(at + 1, self.data@.len() as int));
                assert((byte as u64) >> 8u64 == 0) by (bit_vector);
                bits_concat(hold, byte as u64, held as nat, 8);
                bits_len((hold << 8) | byte as u64, (held + 8) as nat);
                byte_bits_len(rest.drop_first());
            }
            at += 1;
            hold = (hold << 8) | u64::from(byte);
            held += 8;
        }
        held -= count;
        assert(count <= 32 ==> 1u64 << count >= 1) by (bit_vector);
        let value = ((hold >> held) & ((1u64 << count) - 1)) as u32;
        proof {
            let h = held as u64;
            let c = count as u64;
            bits_split(hold, (held + count) as nat, held as nat);
            assert(1 <= c <= 32 && h < 64 ==> ((((hold >> h) & sub(1u64 << c, 1)) as u32) as u64) << sub(64, c)
                == (hold >> h) << sub(64, c) && (((((hold >> h) & sub(1u64 << c, 1)) as u32) as u64) >> c) == 0)
                by (bit_vector);
            bits_low(value as u64, hold >> h, count as nat);
            bits_len(hold >> h, count as nat);
            bits_len(hold, held as nat);
            let whole = old(self).remaining();
            let tail = byte_bits(self.data@.subrange(at as int, self.data@.len() as int));
            assert(whole.take(count as int) =~= bits_of(value as u64, count as nat));
            assert(whole.skip(count as int) =~= bits_of(hold, held as nat) + tail);
        }
        self.at = at;
        self.hold = hold;
        self.held = held;
        Some(value)
    }

    #[inline]
    pub(crate) fn unsigned(&mut self) -> (r: Option<u32>)
        ensures
            forall|v: u32, rest: Seq<bool>|
                old(self).remaining() == #[trigger] (unsigned_bits(v) + rest) ==> r == Some(v) && final(self).remaining() == rest,
    {
        let ghost start = self.remaining();
        let mut zeros = 0u32;
        loop
            invariant_except_break
                start == bits_of(0, zeros as nat) + self.remaining(),
            invariant
                zeros <= 32,
                start == old(self).remaining(),
            ensures
                zeros <= 32,
                start == bits_of(0, zeros as nat) + seq![true] + self.remaining(),
            decreases 33 - zeros,
        {
            let ghost here = self.remaining();
            let Some(bit) = self.get(1) else {
                proof {
                    no_code_in_zeros(start, zeros as nat, here);
                }
                return None;
            };
            proof {
                bits_len(bit as u64, 1);
                assert(here[0] == bits_of(bit as u64, 1)[0]);
                assert(bits_of(bit as u64, 1)[0] == (bit as u64 & 1 == 1));
                assert((bit as u64) >> 1u64 == 0 ==> (bit != 0) == (bit as u64 & 1 == 1)) by (bit_vector);
            }
            if bit != 0 {
                assert(start =~= bits_of(0, zeros as nat) + seq![true] + self.remaining());
                break;
            }
            proof {
                bits_zero(zeros as nat);
                bits_zero((zeros + 1) as nat);
                assert(bits_of(0, (zeros + 1) as nat) + self.remaining() =~= start);
            }
            zeros += 1;
            if zeros > 32 {
                proof {
                    no_code_in_zeros(start, zeros as nat, self.remaining());
                }
                return None;
            }
        }
        let ghost after = self.remaining();
        proof {
            code_after_zeros(start, zeros as nat, after);
        }
        let rest = if zeros > 16 {
            let high = self.get(zeros - 16)?;
            let low = self.get(16)?;
            proof {
                bits_concat(high as u64, low as u64, (zeros - 16) as nat, 16);
                assert(after =~= bits_of(((high as u64) << 16u64) | low as u64, zeros as nat) + self.remaining());
                let z = zeros as u64;
                assert(16 < z <= 32 && (high as u64) >> sub(z, 16) == 0 && (low as u64) >> 16 == 0 ==> (((
                high as u64) << 16u64) | low as u64) >> z == 0) by (bit_vector);
            }
            (u64::from(high) << 16) | u64::from(low)
        } else {
            let bits = self.get(zeros)?;
            assert(after =~= bits_of(bits as u64, zeros as nat) + self.remaining());
            u64::from(bits)
        };
        let ghost tail = self.remaining();
        proof {
            let z = zeros as u64;
            assert(z <= 32 && rest >> z == 0 ==> ((1u64 << z) | rest) >= 1) by (bit_vector);
        }
        let code = (1u64 << zeros) | rest;
        proof {
            code_reads_back(start, zeros as nat, after, rest, tail);
        }
        if code - 1 > u32::MAX as u64 {
            return None;
        }
        Some((code - 1) as u32)
    }

    #[inline]
    pub(crate) fn signed(&mut self) -> (r: Option<i32>)
        ensures
            forall|v: i32, rest: Seq<bool>|
                old(self).remaining() == #[trigger] (signed_bits(v) + rest) ==> r == rice_read(v, 0) && (r is Some
                    ==> final(self).remaining() == rest),
    {
        let ghost start = self.remaining();
        let mapped = self.unsigned()?;
        proof {
            assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (signed_bits(v) + rest) implies mapped
                == mapped_spec(v) && self.remaining() == rest by {
                assert(start == unsigned_bits(mapped_spec(v)) + rest);
            }
            assert forall|v: i32| mapped == #[trigger] mapped_spec(v) implies unmapped_spec(mapped) == rice_read(v, 0) by {
                a_mapped_number_reads_back(v);
            }
        }
        unmapped(mapped)
    }

    #[inline]
    pub(crate) fn rice(&mut self, shift: u32) -> (r: Option<i32>)
        ensures
            forall|v: i32, rest: Seq<bool>|
                old(self).remaining() == #[trigger] (rice_bits(v, shift) + rest) ==> r == rice_read(v, shift) && (r is Some
                    ==> final(self).remaining() == rest),
    {
        let ghost start = self.remaining();
        proof {
            assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (rice_bits(v, shift) + rest) implies start
                == #[trigger] (unsigned_bits(rice_high(v, shift)) + (bits_of(mapped_spec(v) as u64, shift as nat)
                + rest)) by {
                assert(rice_bits(v, shift) + rest =~= unsigned_bits(rice_high(v, shift)) + (bits_of(
                    mapped_spec(v) as u64,
                    shift as nat,
                ) + rest));
            }
        }
        let Some(high) = self.unsigned() else {
            proof {
                assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (rice_bits(v, shift) + rest) implies false by {
                    let other = bits_of(mapped_spec(v) as u64, shift as nat) + rest;
                    assert(start == unsigned_bits(rice_high(v, shift)) + other);
                }
            }
            return None;
        };
        let ghost middle = self.remaining();
        proof {
            assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (rice_bits(v, shift) + rest) implies high
                == rice_high(v, shift) && middle == bits_of(mapped_spec(v) as u64, shift as nat) + rest
                && middle.len() >= shift by {
                assert(start == unsigned_bits(rice_high(v, shift)) + (bits_of(mapped_spec(v) as u64, shift as nat)
                    + rest));
                bits_len(mapped_spec(v) as u64, shift as nat);
            }
        }
        let low = self.get(shift)?;
        if shift >= 32 || high.leading_zeros() < shift {
            proof {
                assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (rice_bits(v, shift) + rest) implies shift
                    >= 32 by {
                    axiom_u32_leading_zeros(high);
                    let zeros = u32_leading_zeros(high);
                    let m = mapped_spec(v);
                    let z = zeros as u32;
                    if shift < 32 {
                        assert(shift < 32 && z < shift && high == m >> shift && (z == 32 || (high >> sub(31, z)) & 1
                            != 0) && (z == 32 <==> high == 0) ==> false) by (bit_vector);
                    }
                }
            }
            return None;
        }
        let mapped = (high << shift) | low;
        proof {
            assert forall|v: i32, rest: Seq<bool>| start == #[trigger] (rice_bits(v, shift) + rest) implies mapped
                == mapped_spec(v) && self.remaining() == rest by {
                let m = mapped_spec(v);
                bits_len(m as u64, shift as nat);
                assert(bits_of(m as u64, shift as nat) =~= middle.take(shift as int));
                bits_inj(low as u64, m as u64, shift as nat);
                let s = shift as u64;
                assert(s < 32 && (low as u64) >> s == 0 && (s == 0 || (low as u64) << sub(64, s) == (m as u64)
                    << sub(64, s)) ==> ((m >> (s as u32)) << (s as u32)) | low == m) by (bit_vector);
                assert(self.remaining() =~= rest);
            }
            assert forall|v: i32| mapped == #[trigger] mapped_spec(v) implies unmapped_spec(mapped) == rice_read(v, shift) by {
                a_mapped_number_reads_back(v);
            }
        }
        unmapped(mapped)
    }
}

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        let mut writer = BitWriter::default();
        let unsigned = [
            0u32,
            1,
            2,
            3,
            7,
            8,
            255,
            256,
            65_535,
            65_536,
            1 << 20,
            u32::MAX - 1,
        ];
        let signed = [0i32, 1, -1, 2, -2, 127, -128, 30_000, -30_000];
        for value in unsigned {
            writer.unsigned(value);
        }
        for value in signed {
            writer.signed(value);
        }
        for shift in 0..6 {
            for value in signed {
                writer.rice(value, shift);
            }
        }
        writer.put(0b101, 3);
        let bytes = writer.finish().to_vec();
        let mut reader = BitReader::new(&bytes);
        for value in unsigned {
            assert_eq!(reader.unsigned(), Some(value));
        }
        for value in signed {
            assert_eq!(reader.signed(), Some(value));
        }
        for shift in 0..6 {
            for value in signed {
                assert_eq!(reader.rice(shift), Some(value));
            }
        }
        assert_eq!(reader.get(3), Some(0b101));
    }

    #[test]
    fn the_smallest_number_is_refused_by_the_reader_rather_than_misread() {
        let mut writer = BitWriter::default();
        writer.signed(i32::MIN);
        let bytes = writer.finish().to_vec();
        assert_eq!(BitReader::new(&bytes).signed(), None);
        for shift in [0, 3, 31] {
            let mut writer = BitWriter::default();
            writer.rice(i32::MIN, shift);
            let bytes = writer.finish().to_vec();
            assert_eq!(BitReader::new(&bytes).rice(shift), None);
        }
    }

    #[test]
    fn a_wide_field_is_written_as_leading_zeros_then_the_value() {
        let mut writer = BitWriter::default();
        writer.put(0b101, 40);
        let bytes = writer.finish().to_vec();
        let mut reader = BitReader::new(&bytes);
        assert_eq!(reader.get(33), None);
        assert_eq!(reader.get(8), Some(0));
        assert_eq!(reader.get(32), Some(0b101));
    }

    #[test]
    fn a_short_stream_ends_cleanly() {
        let mut reader = BitReader::new(&[0, 0]);
        assert_eq!(reader.unsigned(), None);
        let mut reader = BitReader::new(&[]);
        assert_eq!(reader.get(1), None);
    }
}
