use crate::bits::BitReader;
use crate::blocks::{self, Canvas, Layout, Predictor, Tables};
use crate::dct::QUALITIES;
use crate::stream::Reader;
use crate::{
    BAND, FLAG_KEY, MAX_MOVES, Move, RUN_INLINE, Rect, TAG_ABOVE, TAG_DIFF, TAG_LUMA, TAG_RGB,
    TAG_RUN, TAG_SKIP, apply_moves, cache_slot, fits, inside,
};
#[cfg(verus_keep_ghost)]
use crate::{MAX_HEIGHT, MAX_WIDTH, a_row_fits_the_frame, within};
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    OutOfBounds,
    Invalid,
}

pub struct Decoder {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    scratch: Vec<u32>,
    moves: Vec<Move>,
}

const OPAQUE: u32 = 0xff00_0000;

#[inline]
fn to_canvas(rgb: u32) -> u32 {
    Canvas::pack(rgb)
}

#[inline]
fn from_canvas(pixel: u32) -> u32 {
    Canvas::unpack(pixel)
}

impl Decoder {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        if !fits(width, height) {
            return None;
        }
        assert(width * height <= MAX_WIDTH * MAX_HEIGHT) by (nonlinear_arith)
            requires
                width <= MAX_WIDTH,
                height <= MAX_HEIGHT,
        ;
        Some(Self { width, height, pixels: vec![OPAQUE; width * height], scratch: Vec::new(), moves: Vec::new() })
    }

    pub closed spec fn spec_width(self) -> int {
        self.width as int
    }

    pub closed spec fn spec_height(self) -> int {
        self.height as int
    }

    pub fn width(&self) -> (r: usize)
        ensures
            r == self.spec_width(),
    {
        self.width
    }

    pub fn height(&self) -> (r: usize)
        ensures
            r == self.spec_height(),
    {
        self.height
    }

    pub fn pixels(&self) -> &[u32] {
        self.pixels.as_slice()
    }

    pub fn decode(&mut self, data: &[u8]) -> (r: Result<Rect, DecodeError>)
        ensures
            r matches Ok(dirty) ==> within(dirty, old(self).spec_width(), old(self).spec_height()),
    {
        if !fits(self.width, self.height) {
            return Err(DecodeError::Invalid);
        }
        assert(self.width * self.height <= MAX_WIDTH * MAX_HEIGHT) by (nonlinear_arith)
            requires
                self.width <= MAX_WIDTH,
                self.height <= MAX_HEIGHT,
        ;
        if self.pixels.len() != self.width * self.height {
            return Err(DecodeError::Invalid);
        }
        decode_frame(self.width, self.height, &mut self.pixels, &mut self.scratch, &mut self.moves, data)
    }
}

fn decode_frame(
    width: usize,
    height: usize,
    pixels: &mut Vec<u32>,
    scratch: &mut Vec<u32>,
    moves: &mut Vec<Move>,
    data: &[u8],
) -> (r: Result<Rect, DecodeError>)
    requires
        1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
        old(pixels)@.len() == width * height,
    ensures
        final(pixels)@.len() == old(pixels)@.len(),
        r matches Ok(dirty) ==> within(dirty, width as int, height as int),
    {
        let ghost total = pixels@.len();
        assert(width * height <= MAX_WIDTH * MAX_HEIGHT) by (nonlinear_arith)
            requires
                width <= MAX_WIDTH,
                height <= MAX_HEIGHT,
        ;
        let mut reader = Reader::new(data);
        let flags = reader.byte().ok_or(DecodeError::Truncated)?;
        let mut dirty = Rect { x: 0, y: 0, width: 0, height: 0 };
        if flags & FLAG_KEY != 0 {
            let mut index = 0;
            while index < pixels.len()
                invariant
                    pixels@.len() == total,
                    total == old(pixels)@.len(),
                    total == width * height,
                decreases total - index,
            {
                pixels[index] = OPAQUE;
                index += 1;
            }
            dirty = Rect { x: 0, y: 0, width, height };
        }
        let count = reader.varint().ok_or(DecodeError::Truncated)?;
        if count > MAX_MOVES {
            return Err(DecodeError::Invalid);
        }
        moves.clear();
        let mut moved = 0usize;
        let mut index = 0;
        while index < count
            invariant
                reader.wf(),
                pixels@.len() == total,
                total == old(pixels)@.len(),
                total == width * height,
                1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
                width * height <= MAX_WIDTH * MAX_HEIGHT,
                moved <= width * height,
                within(dirty, width as int, height as int),
            decreases count - index,
        {
            let x = reader.varint().ok_or(DecodeError::Truncated)?;
            let y = reader.varint().ok_or(DecodeError::Truncated)?;
            let w = reader.varint().ok_or(DecodeError::Truncated)?;
            let h = reader.varint().ok_or(DecodeError::Truncated)?;
            let dx = reader.signed().ok_or(DecodeError::Truncated)?;
            let dy = reader.signed().ok_or(DecodeError::Truncated)?;
            let step = Move { x, y, width: w, height: h, dx, dy };
            if !step.readable(width, height) {
                return Err(DecodeError::OutOfBounds);
            }
            assert(w * h <= width * height) by (nonlinear_arith)
                requires
                    w <= width,
                    h <= height,
            ;
            moved += w * h;
            if moved > width * height {
                return Err(DecodeError::Invalid);
            }
            moves.push(step);
            dirty = dirty.union(Rect { x, y, width: w, height: h });
            index += 1;
        }
        apply_moves(pixels.as_mut_slice(), scratch, width, moves.as_slice());
        let length = reader.varint().ok_or(DecodeError::Truncated)?;
        if length > 0 {
            let coded = reader.take(length).ok_or(DecodeError::Truncated)?;
            let mut bits = BitReader::new(coded);
            let quality = bits.get(4).ok_or(DecodeError::Truncated)? as usize;
            if quality >= QUALITIES {
                return Err(DecodeError::Invalid);
            }
            let tables = Tables::new(quality);
            let mut predictor = Predictor::default();
            let cells = blocks::cells(width, height);
            let mut next = 0usize;
            loop
                invariant
                    pixels@.len() == total,
                    total == old(pixels)@.len(),
                    total == width * height,
                    1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
                    width * height <= MAX_WIDTH * MAX_HEIGHT,
                    cells == blocks::blocks_across(width as int) * blocks::blocks_across(height as int),
                    next <= cells,
                    within(dirty, width as int, height as int),
                decreases cells - next,
            {
                let gap = bits.unsigned().ok_or(DecodeError::Truncated)? as usize;
                if gap == 0 {
                    break ;
                }
                let index = next.checked_add(gap - 1).ok_or(DecodeError::Invalid)?;
                if index >= cells {
                    return Err(DecodeError::OutOfBounds);
                }
                next = index + 1;
                let at = blocks::place(index, width, height);
                if bits.get(1).ok_or(DecodeError::Truncated)? == 1 {
                    blocks::decode_exact::<Canvas>(&mut bits, pixels.as_mut_slice(), width, at).ok_or(
                        DecodeError::Invalid,
                    )?;
                } else {
                    blocks::decode_lossy::<Canvas>(
                        &mut bits,
                        &tables,
                        &mut predictor,
                        pixels.as_mut_slice(),
                        width,
                        at,
                    ).ok_or(DecodeError::Invalid)?;
                }
                proof {
                    assert(at.y + at.height <= height) by (nonlinear_arith)
                        requires
                            (at.y + at.height) * width <= width * height,
                            width >= 1,
                    ;
                }
                dirty = dirty.union(Rect { x: at.x, y: at.y, width: at.width, height: at.height });
            }
        }
        while !reader.done()
            invariant
                width * height <= MAX_WIDTH * MAX_HEIGHT,
                reader.wf(),
                pixels@.len() == total,
                total == old(pixels)@.len(),
                total == width * height,
                1 <= width <= MAX_WIDTH && 1 <= height <= MAX_HEIGHT,
                within(dirty, width as int, height as int),
            decreases reader.unread().len(),
        {
            let y = reader.varint().ok_or(DecodeError::Truncated)?;
            let h = reader.varint().ok_or(DecodeError::Truncated)?;
            let x = reader.varint().ok_or(DecodeError::Truncated)?;
            let w = reader.varint().ok_or(DecodeError::Truncated)?;
            let length = reader.varint().ok_or(DecodeError::Truncated)?;
            if h > BAND || !inside(x, w, width) || !inside(y, h, height) {
                return Err(DecodeError::OutOfBounds);
            }
            let tokens = reader.take(length).ok_or(DecodeError::Truncated)?;
            let rect = Rect { x, y, width: w, height: h };
            proof {
                assert((y + h) * width <= width * height) by (nonlinear_arith)
                    requires
                        y + h <= height,
                ;
            }
            decode_band(pixels.as_mut_slice(), width, rect, tokens)?;
            dirty = dirty.union(rect);
        }
        Ok(dirty)
    }

#[allow(clippy::manual_range_contains)]
fn decode_band(pixels: &mut [u32], width: usize, rect: Rect, tokens: &[u8]) -> (r: Result<(), DecodeError>)
    requires
        width >= 1,
        rect.x + rect.width <= width,
        (rect.y + rect.height) * width <= old(pixels)@.len(),
        old(pixels)@.len() <= usize::MAX,
    ensures
        final(pixels)@.len() == old(pixels)@.len(),
{
    let ghost total = pixels@.len();
    let mut reader = Reader::new(tokens);
    let mut cache = [0u32; 64];
    let mut prev = 0u32;
    let mut y = rect.y;
    proof {
        assert(rect.y + rect.height <= (rect.y + rect.height) * width) by (nonlinear_arith)
            requires
                width >= 1,
        ;
    }
    while y < rect.y + rect.height
        invariant
            width >= 1,
            rect.x + rect.width <= width,
            (rect.y + rect.height) * width <= total,
            total <= usize::MAX,
            rect.y + rect.height <= usize::MAX,
            rect.y <= y,
            pixels@.len() == total,
            total == old(pixels)@.len(),
            reader.wf(),
        decreases rect.y + rect.height - y,
    {
        proof {
            a_row_fits_the_frame(y as int, rect.x as int, rect.width as int, width as int, (rect.y + rect.height) as int);
        }
        let row = y * width + rect.x;
        let mut x = 0;
        while x < rect.width
            invariant
                width >= 1,
                rect.y <= y < rect.y + rect.height,
                rect.x + rect.width <= width,
                total <= usize::MAX,
                row == y * width + rect.x,
                row + rect.width <= total,
                x <= rect.width,
                pixels@.len() == total,
                total == old(pixels)@.len(),
                reader.wf(),
            decreases rect.width - x,
        {
            let tag = reader.byte().ok_or(DecodeError::Truncated)?;
            if TAG_RUN <= tag && tag < TAG_RGB {
                let mut length = usize::from(tag & 0x0f);
                if length == RUN_INLINE {
                    length = length.checked_add(reader.varint().ok_or(DecodeError::Truncated)?).ok_or(
                        DecodeError::Invalid,
                    )?;
                }
                if length == 0 || length > rect.width - x {
                    return Err(DecodeError::Invalid);
                }
                let kind = tag & 0xf0;
                if kind == TAG_ABOVE {
                    if y == rect.y {
                        return Err(DecodeError::Invalid);
                    }
                    assert(row >= width) by (nonlinear_arith)
                        requires
                            row == y * width + rect.x,
                            y >= 1,
                    ;
                    assert(row - width + x + length <= row) by (nonlinear_arith)
                        requires
                            row >= width,
                            x + length <= rect.width,
                            rect.width <= width,
                    ;
                    let above = row - width;
                    pixels.copy_within(above + x..above + x + length, row + x);
                } else if kind != TAG_SKIP {
                    let colour = to_canvas(prev);
                    let mut at = row + x;
                    while at < row + x + length
                        invariant
                            pixels@.len() == total,
                            row + x + length <= total,
                            total <= usize::MAX,
                        decreases row + x + length - at,
                    {
                        pixels[at] = colour;
                        at += 1;
                    }
                }
                x += length;
                prev = from_canvas(pixels[row + x - 1]);
                continue;
            }
            assert((tag >> 4) & 3 <= 3 && (tag >> 2) & 3 <= 3 && tag & 3 <= 3 && tag & 0x3f <= 0x3f) by (bit_vector);
            let pixel = if tag < TAG_DIFF {
                cache[usize::from(tag)]
            } else if tag < TAG_LUMA {
                let dr = i32::from((tag >> 4) & 3) - 2;
                let dg = i32::from((tag >> 2) & 3) - 2;
                let db = i32::from(tag & 3) - 2;
                shift(prev, dr, dg, db)
            } else if tag < TAG_RUN {
                let second = reader.byte().ok_or(DecodeError::Truncated)?;
                assert(second >> 4 <= 15 && second & 0x0f <= 15) by (bit_vector);
                let dg = i32::from(tag & 0x3f) - 32;
                let dr = dg + i32::from(second >> 4) - 8;
                let db = dg + i32::from(second & 0x0f) - 8;
                shift(prev, dr, dg, db)
            } else if tag == TAG_RGB {
                let rgb = reader.take(3).ok_or(DecodeError::Truncated)?;
                u32::from(rgb[0]) << 16 | u32::from(rgb[1]) << 8 | u32::from(rgb[2])
            } else {
                return Err(DecodeError::Invalid);
            };
            cache[cache_slot(pixel)] = pixel;
            pixels[row + x] = to_canvas(pixel);
            prev = pixel;
            x += 1;
        }
        y += 1;
    }
    if reader.done() {
        Ok(())
    } else {
        Err(DecodeError::Invalid)
    }
}

#[inline]
fn shift(prev: u32, dr: i32, dg: i32, db: i32) -> u32
    requires
        -64 <= dr <= 64,
        -64 <= dg <= 64,
        -64 <= db <= 64,
{
    assert((prev >> 16) & 0xff <= 255 && (prev >> 8) & 0xff <= 255 && prev & 0xff <= 255) by (bit_vector);
    let r = (((prev >> 16) & 0xff) as i32 + dr) as u32 & 0xff;
    let g = (((prev >> 8) & 0xff) as i32 + dg) as u32 & 0xff;
    let b = ((prev & 0xff) as i32 + db) as u32 & 0xff;
    r << 16 | g << 8 | b
}

}
