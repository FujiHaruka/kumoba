#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod bits;
mod blocks;
mod dct;
mod decode;
mod encode;
#[cfg(test)]
mod frames;
mod motion;
mod stream;

use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
use stream::{MAX_VARINT, zigzag};

pub use decode::{DecodeError, Decoder};
pub use encode::{Budget, Encoder, FrameStats};

verus! {

pub const BLOCK: usize = 16;
pub const BAND: usize = 64;
pub const MAX_WIDTH: usize = 4096;
pub const MAX_HEIGHT: usize = 4096;

#[allow(clippy::manual_range_contains)]
pub fn fits(width: usize, height: usize) -> (r: bool)
    ensures
        r == (1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT),
{
    1 <= width && width <= MAX_WIDTH && 1 <= height && height <= MAX_HEIGHT
}

const MAX_MOVES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Move {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub dx: i32,
    pub dy: i32,
}

spec fn readable_spec(step: Move, width: usize, height: usize) -> bool {
    &&& step.width > 0 && step.height > 0
    &&& step.x + step.width <= width && step.y + step.height <= height
    &&& step.x - step.dx >= 0 && step.y - step.dy >= 0
    &&& step.x - step.dx + step.width <= width && step.y - step.dy + step.height <= height
}

spec fn area(moves: Seq<Move>) -> int
    decreases moves.len(),
{
    if moves.len() == 0 {
        0
    } else {
        area(moves.drop_last()) + moves.last().width * moves.last().height
    }
}

pub(crate) fn inside(start: usize, length: usize, limit: usize) -> (r: bool)
    ensures
        r == (length > 0 && start + length <= limit),
{
    length > 0 && match start.checked_add(length) {
        Some(end) => end <= limit,
        None => false,
    }
}

impl Move {
    pub(crate) fn readable(&self, width: usize, height: usize) -> (r: bool)
        ensures
            r == (1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT && readable_spec(*self, width, height)),
    {
        if !fits(width, height) || !inside(self.x, self.width, width) || !inside(self.y, self.height, height) {
            return false;
        }
        let from_x = self.x as i64 - i64::from(self.dx);
        let from_y = self.y as i64 - i64::from(self.dy);
        !(from_x < 0 || from_y < 0 || from_x + self.width as i64 > width as i64 || from_y + self.height as i64
            > height as i64)
    }
}

pub(crate) fn readable_moves(moves: &[Move], width: usize, height: usize) -> (r: bool)
    ensures
        r ==> 1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT && moves@.len() <= MAX_MOVES && area(moves@) <= width * height && forall|i: int|
            0 <= i < moves@.len() ==> readable_spec(#[trigger] moves@[i], width, height),
{
    if !fits(width, height) || moves.len() > MAX_MOVES {
        return false;
    }
    let mut moved = 0usize;
    let mut index = 0;
    assert(width * height <= MAX_WIDTH * MAX_HEIGHT) by (nonlinear_arith)
        requires
            width <= MAX_WIDTH,
            height <= MAX_HEIGHT,
    ;
    while index < moves.len()
        invariant
            1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
            width * height <= MAX_WIDTH * MAX_HEIGHT,
            index <= moves@.len(),
            moved == area(moves@.take(index as int)),
            moved <= width * height,
            forall|i: int| 0 <= i < index ==> readable_spec(#[trigger] moves@[i], width, height),
        decreases moves@.len() - index,
    {
        let step = moves[index];
        if !step.readable(width, height) {
            return false;
        }
        assert(moves@.take(index + 1).drop_last() =~= moves@.take(index as int));
        assert(step.width * step.height <= width * height) by (nonlinear_arith)
            requires
                step.width <= width,
                step.height <= height,
        ;
        moved += step.width * step.height;
        if moved > width * height {
            return false;
        }
        index += 1;
    }
    assert(moves@.take(index as int) =~= moves@);
    true
}

pub(crate) proof fn a_readable_move_fits_the_number_codes(step: Move, width: usize, height: usize)
    requires
        1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
        readable_spec(step, width, height),
    ensures
        step.x <= MAX_VARINT && step.y <= MAX_VARINT && step.width <= MAX_VARINT && step.height <= MAX_VARINT,
        zigzag(step.dx as int) <= MAX_VARINT && zigzag(step.dy as int) <= MAX_VARINT,
{
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

pub open spec fn covers(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x && inner.x + inner.width <= outer.x + outer.width && outer.y <= inner.y && inner.y
        + inner.height <= outer.y + outer.height
}

pub open spec fn within(rect: Rect, width: int, height: int) -> bool {
    rect.x + rect.width <= width && rect.y + rect.height <= height
}

pub open spec fn smaller(a: int, b: int) -> int {
    if a <= b {
        a
    } else {
        b
    }
}

pub open spec fn larger(a: int, b: int) -> int {
    if a >= b {
        a
    } else {
        b
    }
}

impl Rect {
    pub open spec fn empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn union(self, other: Rect) -> (r: Rect)
        ensures
            self.empty() ==> r == other,
            !self.empty() && other.empty() ==> r == self,
            !self.empty() && !other.empty() && self.x + self.width <= usize::MAX && self.y + self.height
                <= usize::MAX && other.x + other.width <= usize::MAX && other.y + other.height <= usize::MAX ==> {
                &&& covers(r, self) && covers(r, other)
                &&& r.x == smaller(self.x as int, other.x as int)
                &&& r.y == smaller(self.y as int, other.y as int)
                &&& r.x + r.width == larger(self.x + self.width, other.x + other.width)
                &&& r.y + r.height == larger(self.y + self.height, other.y + other.height)
            },
            forall|width: int, height: int|
                within(self, width, height) && within(other, width, height) ==> #[trigger] within(r, width, height),
    {
        if self.width == 0 || self.height == 0 {
            return other;
        }
        if other.width == 0 || other.height == 0 {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.x.saturating_add(self.width).max(other.x.saturating_add(other.width));
        let bottom = self.y.saturating_add(self.height).max(other.y.saturating_add(other.height));
        Rect { x, y, width: right - x, height: bottom - y }
    }
}

pub(crate) fn band_fits(rect: Rect, width: usize, height: usize) -> (r: bool)
    ensures
        r == (rect.height <= BAND && rect.width > 0 && rect.height > 0 && rect.x + rect.width <= width && rect.y
            + rect.height <= height),
{
    rect.height <= BAND && inside(rect.x, rect.width, width) && inside(rect.y, rect.height, height)
}

pub(crate) proof fn a_readable_band_fits_the_number_codes(rect: Rect, width: usize, height: usize)
    requires
        1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
        rect.height <= BAND && rect.x + rect.width <= width && rect.y + rect.height <= height,
    ensures
        rect.x <= MAX_VARINT && rect.y <= MAX_VARINT && rect.width <= MAX_VARINT && rect.height <= MAX_VARINT,
{
}

const TAG_INDEX: u8 = 0x00;
const TAG_DIFF: u8 = 0x40;
const TAG_LUMA: u8 = 0x80;
const TAG_RUN: u8 = 0xc0;
const TAG_ABOVE: u8 = 0xd0;
const TAG_SKIP: u8 = 0xe0;
const TAG_RGB: u8 = 0xf0;
const RUN_INLINE: usize = 15;

const FLAG_KEY: u8 = 1;

pub(crate) proof fn a_row_fits_the_frame(y: int, x: int, length: int, width: int, height: int)
    requires
        0 <= y < height,
        0 <= x,
        0 <= length,
        x + length <= width,
    ensures
        0 <= y * width + x,
        y * width + x + length <= (y + 1) * width,
        (y + 1) * width <= height * width,
{
    assert(y * width + width == (y + 1) * width) by (nonlinear_arith);
    assert((y + 1) * width <= height * width) by (nonlinear_arith)
        requires
            y + 1 <= height,
            0 <= width,
    ;
    assert(0 <= y * width) by (nonlinear_arith)
        requires
            0 <= y,
            0 <= width,
    ;
}

#[inline]
pub(crate) fn cache_slot(pixel: u32) -> (r: usize)
    ensures
        r < 64,
{
    let slot = pixel.wrapping_mul(0x9e37_79b1) >> 26;
    assert(pixel.wrapping_mul(0x9e37_79b1) >> 26 < 64) by (bit_vector);
    slot as usize
}

pub(crate) fn apply_moves(pixels: &mut [u32], scratch: &mut Vec<u32>, width: usize, moves: &[Move])
    ensures
        final(pixels)@.len() == old(pixels)@.len(),
{
    if moves.is_empty() || width == 0 {
        return;
    }
    let height = pixels.len() / width;
    let ghost total = pixels@.len();
    assert(total <= usize::MAX);
    scratch.clear();
    scratch.extend_from_slice(pixels);
    let mut index = 0;
    while index < moves.len()
        invariant
            width > 0,
            height == total / (width as nat),
            total <= usize::MAX,
            pixels@.len() == total,
            scratch@.len() == total,
        decreases moves@.len() - index,
    {
        let step = moves[index];
        index += 1;
        if !step.readable(width, height) {
            continue;
        }
        let mut row = 0;
        while row < step.height
            invariant
                width > 0,
                1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
                height == total / (width as nat),
                total <= usize::MAX,
                readable_spec(step, width, height),
                pixels@.len() == total,
                scratch@.len() == total,
            decreases step.height - row,
        {
            proof {
                assert(height * width <= total) by (nonlinear_arith)
                    requires
                        height == total / (width as nat),
                        width > 0,
                ;
                a_row_fits_the_frame((step.y + row) as int, step.x as int, step.width as int, width as int, height as int);
                a_row_fits_the_frame((step.y - step.dy + row) as int, (step.x - step.dx) as int, step.width as int, width as int, height as int);
            }
            let to = (step.y + row) * width + step.x;
            let from_y = (step.y + row).wrapping_add_signed(-(step.dy as isize));
            let from_x = step.x.wrapping_add_signed(-(step.dx as isize));
            let from = from_y * width + from_x;
            pixels[to..to + step.width].copy_from_slice(&scratch[from..from + step.width]);
            row += 1;
        }
    }
}

}

const LANES: usize = 16;

#[inline]
pub(crate) fn common_prefix(left: &[u32], right: &[u32]) -> usize {
    let limit = left.len().min(right.len());
    let (left, right) = (&left[..limit], &right[..limit]);
    let mut at = 0;
    for (a, b) in left
        .as_chunks::<LANES>()
        .0
        .iter()
        .zip(right.as_chunks::<LANES>().0)
    {
        if a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) != 0 {
            break;
        }
        at += LANES;
    }
    while at < limit && left[at] == right[at] {
        at += 1;
    }
    at
}

#[inline]
pub(crate) fn same(left: &[u32], right: &[u32]) -> bool {
    left.len() == right.len() && common_prefix(left, right) == left.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_takes_every_size_up_to_the_limit_and_nothing_empty() {
        assert!(fits(1, 1));
        assert!(fits(MAX_WIDTH, MAX_HEIGHT));
        assert!(!fits(MAX_WIDTH + 1, 1));
        assert!(!fits(1, MAX_HEIGHT + 1));
        assert!(!fits(0, 10));
        assert!(!fits(10, 0));
        assert!(Decoder::new(MAX_WIDTH, 1).is_some());
        assert!(Decoder::new(MAX_WIDTH + 1, 1).is_none());
        assert!(Encoder::new(MAX_WIDTH, 1).is_some());
        assert!(Encoder::new(1, MAX_HEIGHT + 1).is_none());
    }

    #[test]
    fn a_union_covers_both_rects_and_never_overflows() {
        let a = Rect {
            x: 10,
            y: 20,
            width: 5,
            height: 5,
        };
        let b = Rect {
            x: 2,
            y: 30,
            width: 4,
            height: 1,
        };
        let expected = Rect {
            x: 2,
            y: 20,
            width: 13,
            height: 11,
        };
        assert_eq!(a.union(b), expected);
        assert_eq!(b.union(a), expected);
        assert_eq!(a.union(Rect { width: 0, ..b }), a);
        let edge = Rect {
            x: usize::MAX - 1,
            y: usize::MAX,
            width: 3,
            height: 1,
        };
        let joined = a.union(edge);
        assert_eq!((joined.x, joined.y), (10, 20));
        assert_eq!(joined.x + joined.width, usize::MAX);
    }

    #[test]
    fn a_band_fits_only_inside_the_frame_and_one_band_tall() {
        let band = Rect {
            x: 4,
            y: 8,
            width: 60,
            height: BAND,
        };
        assert!(band_fits(band, 64, 72));
        assert!(!band_fits(band, 63, 72));
        assert!(!band_fits(band, 64, 71));
        assert!(!band_fits(
            Rect {
                height: BAND + 1,
                ..band
            },
            64,
            200
        ));
        assert!(!band_fits(Rect { width: 0, ..band }, 64, 72));
    }

    #[test]
    fn the_encoder_keeps_only_moves_the_decoder_accepts() {
        let step = Move {
            x: 0,
            y: 16,
            width: 32,
            height: 16,
            dx: 0,
            dy: 16,
        };
        assert!(readable_moves(&[step], 64, 64));
        assert!(!readable_moves(&[Move { dy: 17, ..step }], 64, 64));
        assert!(!readable_moves(&[Move { width: 65, ..step }], 64, 64));
        assert!(!readable_moves(&[step; MAX_MOVES + 1], 4096, 4096));
        assert!(!readable_moves(&[step; 9], 64, 64));
        assert!(!readable_moves(&[step], MAX_WIDTH + 1, 64));
    }

    #[test]
    fn common_prefix_finds_the_first_difference_at_any_position() {
        let left: Vec<u32> = (0..53).collect();
        assert_eq!(common_prefix(&left, &left), 53);
        for at in 0..53 {
            let mut right = left.clone();
            right[at] ^= 0x0100;
            assert_eq!(common_prefix(&left, &right), at);
            assert!(!same(&left, &right));
        }
    }

    #[test]
    fn common_prefix_stops_at_the_shorter_slice() {
        let left: Vec<u32> = (0..40).collect();
        assert_eq!(common_prefix(&left, &left[..17]), 17);
        assert_eq!(common_prefix(&left[..0], &left), 0);
        assert!(!same(&left, &left[..39]));
        assert!(same(&left[3..35], &left[3..35]));
    }
}
