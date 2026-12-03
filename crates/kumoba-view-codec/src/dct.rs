use vstd::prelude::*;

verus! {

const CONST_BITS: i32 = 13;
const PASS_BITS: i32 = 2;

const C0_298: i32 = 2446;
const C0_390: i32 = 3196;
const C0_541: i32 = 4433;
const C0_765: i32 = 6270;
const C0_899: i32 = 7373;
const C1_175: i32 = 9633;
const C1_501: i32 = 12299;
const C1_847: i32 = 15137;
const C1_961: i32 = 16069;
const C2_053: i32 = 16819;
const C2_562: i32 = 20995;
const C3_072: i32 = 25172;

pub(crate) const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

pub(crate) const QUALITIES: usize = 12;
const SCALE: [i32; QUALITIES] = [6, 8, 11, 16, 22, 32, 45, 64, 90, 128, 180, 256];

pub(crate) fn zigzag_at(index: usize) -> (r: usize)
    requires
        index < 64,
    ensures
        r < 64,
{
    assert(forall|i: int| 0 <= i < 64 ==> #[trigger] ZIGZAG[i] < 64);
    usize::from(ZIGZAG[index])
}

#[allow(clippy::manual_range_contains)]
#[inline]
fn descale(value: i32, bits: i32) -> i32 {
    if bits < 1 || bits > 31 {
        return value;
    }
    value.wrapping_add(1 << (bits - 1)) >> bits
}

pub(crate) fn steps(quality: usize, chroma: bool) -> [i32; 64] {
    assert(forall|i: int| 0 <= i < QUALITIES ==> 0 < #[trigger] SCALE[i] <= 256);
    let scale = SCALE[quality.min(QUALITIES - 1)];
    let mut table = [1i32; 64];
    let mut v = 0;
    while v < 8
        invariant
            0 < scale <= 256,
        decreases 8 - v,
    {
        let mut u = 0;
        while u < 8
            invariant
                0 < scale <= 256,
                v < 8,
            decreases 8 - u,
        {
            let (u32_, v32) = (u as i32, v as i32);
            assert(0 <= u32_ * v32 <= 49) by (nonlinear_arith)
                requires
                    0 <= u32_ < 8,
                    0 <= v32 < 8,
            ;
            let base = if chroma {
                14 + 8 * (u32_ + v32) + u32_ * v32
            } else {
                10 + 5 * (u32_ + v32) + u32_ * v32
            };
            assert(0 <= base * scale <= 175 * 256) by (nonlinear_arith)
                requires
                    0 <= base <= 175,
                    0 < scale <= 256,
            ;
            table[v * 8 + u] = (base * scale / 32).max(1);
            u += 1;
        }
        v += 1;
    }
    table
}

fn cell(line: usize, step: usize, stride: usize, index: usize) -> (r: usize)
    requires
        line < 8,
        index < 8,
        (step == 1 && stride == 8) || (step == 8 && stride == 1),
    ensures
        r == line * step + index * stride,
        r < 64,
{
    line * step + index * stride
}

pub(crate) open spec fn bounded(data: [i32; 64], limit: int) -> bool {
    forall|i: int| 0 <= i < 64 ==> -limit <= #[trigger] data[i] <= limit
}

proof fn shift_bound(value: i32)
    requires
        -0x8000 <= value <= 0x7fff,
    ensures
        -0x1000_0000 <= value << 13 <= 0x0fff_e000,
{
    assert(-0x8000 <= value <= 0x7fff ==> -0x1000_0000 <= value << 13 <= 0x0fff_e000) by (bit_vector);
}

#[inline]
fn inverse_even(d0: i32, d2: i32, d4: i32, d6: i32) -> (r: (i32, i32, i32, i32))
    requires
        -16383 <= d0 <= 16383,
        -16383 <= d2 <= 16383,
        -16383 <= d4 <= 16383,
        -16383 <= d6 <= 16383,
    ensures
        -520_000_000 <= r.0 <= 520_000_000,
        -520_000_000 <= r.1 <= 520_000_000,
        -520_000_000 <= r.2 <= 520_000_000,
        -520_000_000 <= r.3 <= 520_000_000,
{
    let (z2, z3) = (d2, d6);
    let z1 = (z2 + z3) * C0_541;
    let t2 = z1 - z3 * C1_847;
    let t3 = z1 + z2 * C0_765;
    let (z2, z3) = (d0, d4);
    proof {
        shift_bound((z2 + z3) as i32);
        shift_bound((z2 - z3) as i32);
    }
    let t0 = (z2 + z3) << CONST_BITS;
    let t1 = (z2 - z3) << CONST_BITS;
    (t0 + t3, t0 - t3, t1 + t2, t1 - t2)
}

#[inline]
fn inverse_odd(d7: i32, d5: i32, d3: i32, d1: i32) -> (r: (i32, i32, i32, i32))
    requires
        -16383 <= d7 <= 16383,
        -16383 <= d5 <= 16383,
        -16383 <= d3 <= 16383,
        -16383 <= d1 <= 16383,
    ensures
        -490_000_000 <= r.0 <= 490_000_000,
        -490_000_000 <= r.1 <= 490_000_000,
        -490_000_000 <= r.2 <= 490_000_000,
        -490_000_000 <= r.3 <= 490_000_000,
{
    let (t0, t1, t2, t3) = (d7, d5, d3, d1);
    let (z1, z2, z3, z4) = (t0 + t3, t1 + t2, t0 + t2, t1 + t3);
    let z5 = (z3 + z4) * C1_175;
    let (t0, t1, t2, t3) = (t0 * C0_298, t1 * C2_053, t2 * C3_072, t3 * C1_501);
    let (z1, z2) = (-z1 * C0_899, -z2 * C2_562);
    let (z3, z4) = (-z3 * C1_961 + z5, -z4 * C0_390 + z5);
    (t0 + z1 + z3, t1 + z2 + z4, t2 + z2 + z3, t3 + z1 + z4)
}

fn inverse_pass(data: &mut [i32; 64], stride: usize, step: usize, first: bool)
    requires
        (step == 1 && stride == 8) || (step == 8 && stride == 1),
        bounded(*old(data), if first {
            2047
        } else {
            16383
        }),
{
    let ghost limit: int = if first {
        2047
    } else {
        16383
    };
    let shift = if first {
        CONST_BITS - PASS_BITS
    } else {
        CONST_BITS + PASS_BITS + 3
    };
    let mut line = 0;
    while line < 8
        invariant
            (step == 1 && stride == 8) || (step == 8 && stride == 1),
            limit == 2047 || limit == 16383,
            forall|l: int, i: int|
                line <= l < 8 && 0 <= i < 8 ==> -limit <= #[trigger] data[l * step + i * stride] <= limit,
        decreases 8 - line,
    {
        let (t10, t13, t11, t12) = inverse_even(
            data[cell(line, step, stride, 0)],
            data[cell(line, step, stride, 2)],
            data[cell(line, step, stride, 4)],
            data[cell(line, step, stride, 6)],
        );
        let (t0, t1, t2, t3) = inverse_odd(
            data[cell(line, step, stride, 7)],
            data[cell(line, step, stride, 5)],
            data[cell(line, step, stride, 3)],
            data[cell(line, step, stride, 1)],
        );
        let ghost before = *data;
        data[cell(line, step, stride, 0)] = descale(t10 + t3, shift);
        data[cell(line, step, stride, 7)] = descale(t10 - t3, shift);
        data[cell(line, step, stride, 1)] = descale(t11 + t2, shift);
        data[cell(line, step, stride, 6)] = descale(t11 - t2, shift);
        data[cell(line, step, stride, 2)] = descale(t12 + t1, shift);
        data[cell(line, step, stride, 5)] = descale(t12 - t1, shift);
        data[cell(line, step, stride, 3)] = descale(t13 + t0, shift);
        data[cell(line, step, stride, 4)] = descale(t13 - t0, shift);
        proof {
            assert forall|l: int, i: int| line + 1 <= l < 8 && 0 <= i < 8 implies -limit <= #[trigger] data[l
                * step + i * stride] <= limit by {
                assert(data[l * step + i * stride] == before[l * step + i * stride]);
            }
        }
        line += 1;
    }
}

pub(crate) fn inverse(data: &mut [i32; 64])
    requires
        bounded(*old(data), 2047),
{
    inverse_pass(data, 8, 1, true);
    let mut index = 0;
    while index < 64
        invariant
            forall|i: int| 0 <= i < index ==> -16383 <= #[trigger] data[i] <= 16383,
        decreases 64 - index,
    {
        data[index] = data[index].clamp(-16383, 16383);
        index += 1;
    }
    inverse_pass(data, 1, 8, false);
}

}

fn forward_pass(data: &mut [i32; 64], stride: usize, step: usize, first: bool) {
    for line in 0..8 {
        let at = |index: usize| line * step + index * stride;
        let (d0, d1, d2, d3) = (data[at(0)], data[at(1)], data[at(2)], data[at(3)]);
        let (d4, d5, d6, d7) = (data[at(4)], data[at(5)], data[at(6)], data[at(7)]);
        let (t0, t7, t1, t6) = (d0 + d7, d0 - d7, d1 + d6, d1 - d6);
        let (t2, t5, t3, t4) = (d2 + d5, d2 - d5, d3 + d4, d3 - d4);
        let (t10, t13, t11, t12) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
        let even = if first {
            CONST_BITS - PASS_BITS
        } else {
            CONST_BITS + PASS_BITS
        };
        if first {
            data[at(0)] = (t10 + t11) << PASS_BITS;
            data[at(4)] = (t10 - t11) << PASS_BITS;
        } else {
            data[at(0)] = descale(t10 + t11, PASS_BITS);
            data[at(4)] = descale(t10 - t11, PASS_BITS);
        }
        let z1 = (t12 + t13) * C0_541;
        data[at(2)] = descale(z1 + t13 * C0_765, even);
        data[at(6)] = descale(z1 - t12 * C1_847, even);
        let (z1, z2, z3, z4) = (t4 + t7, t5 + t6, t4 + t6, t5 + t7);
        let z5 = (z3 + z4) * C1_175;
        let (t4, t5, t6, t7) = (t4 * C0_298, t5 * C2_053, t6 * C3_072, t7 * C1_501);
        let (z1, z2) = (-z1 * C0_899, -z2 * C2_562);
        let (z3, z4) = (-z3 * C1_961 + z5, -z4 * C0_390 + z5);
        data[at(7)] = descale(t4 + z1 + z3, even);
        data[at(5)] = descale(t5 + z2 + z4, even);
        data[at(3)] = descale(t6 + z2 + z3, even);
        data[at(1)] = descale(t7 + z1 + z4, even);
    }
}

pub(crate) fn forward(data: &mut [i32; 64]) {
    forward_pass(data, 1, 8, true);
    forward_pass(data, 8, 1, false);
}

#[inline]
pub(crate) fn quantise(value: i32, step: i32, coarse: bool) -> i32 {
    let divisor = step * 8;
    let rounding = if coarse { divisor / 3 } else { divisor / 2 };
    let magnitude = (value.abs() + rounding) / divisor;
    if value < 0 { -magnitude } else { magnitude }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: &mut u32) -> i32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 24) as i32 - 128
    }

    #[test]
    fn the_transform_inverts_itself() {
        let mut seed = 7;
        for round in 0..200 {
            let mut block = [0i32; 64];
            for (index, value) in block.iter_mut().enumerate() {
                *value = match round % 4 {
                    0 => noise(&mut seed),
                    1 => (index as i32 % 8) * 30 - 105,
                    2 => 100,
                    _ => noise(&mut seed) / 8 + (index as i32 / 8) * 20 - 70,
                };
            }
            let original = block;
            forward(&mut block);
            for value in &mut block {
                *value = quantise(*value, 1, false);
            }
            inverse(&mut block);
            for (after, before) in block.iter().zip(&original) {
                assert!(
                    (after - before).abs() <= 2,
                    "{after} vs {before} in round {round}"
                );
            }
        }
    }

    #[test]
    fn a_flat_block_has_only_a_dc_term() {
        let mut block = [37i32; 64];
        forward(&mut block);
        assert_eq!(block[0], 37 * 64);
        assert!(block[1..].iter().all(|value| *value == 0));
    }

    #[test]
    fn coarser_qualities_use_larger_steps() {
        for chroma in [false, true] {
            for quality in 1..QUALITIES {
                let (fine, coarse) = (steps(quality - 1, chroma), steps(quality, chroma));
                assert!(coarse.iter().zip(&fine).all(|(a, b)| a >= b));
            }
        }
    }
}
