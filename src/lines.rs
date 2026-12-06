//! Where the line after a byte starts, as a guessed record start: a line
//! start, or a cut in a line too long to handle whole.
//!
//! A position `p` with `0 < p < len` is such a start if (a)
//! `byte[p-1] == b'\n'`, or (b) `p % seg == 0` and `[p-seg, p)` has no `\n`.
//! Rule (b) only looks back `seg` bytes, so finding the next start reads a
//! bounded number of bytes.

use std::io;
use std::ops::Range;

use memchr::{memchr, memrchr};

use crate::source::{ByteSource, read_full};

/// Bytes scanned at a time, forward or backward, into a buffer on the stack:
/// finding a start allocates nothing, and a short line costs one small read.
const PIECE: usize = 4096;

/// The smallest start greater than `id` in `s` (see the module's text), with
/// long lines cut at multiples of `seg` (0 is taken as 1); `None` at the end
/// of the bytes. Scans forward a small piece at a time, so short lines cost
/// one small read, and a line that runs across a multiple of `seg` a few more
/// (the newline before it rules the multiple out); at most about `2 * seg`
/// bytes are read in the worst case.
pub(crate) fn line_start_after<S: ByteSource + ?Sized>(
    s: &S,
    id: u64,
    seg: u64,
) -> io::Result<Option<u64>> {
    let seg = seg.max(1);
    let len = s.len();
    if id >= len {
        return Ok(None);
    }
    let mut buf = [0; PIECE];
    // First aligned offset strictly after `id`; its look-back window
    // `[a - seg, a)` starts at or before `id`.
    let mut a = (id / seg + 1) * seg;
    let mut scanned = id;
    // The part of `a`'s look-back window the forward scan doesn't read:
    // before `id` in the first window, nothing in later ones.
    let mut unscanned = a - seg..id;
    loop {
        if let Some(newline) =
            first_newline(s, scanned..a.min(len), &mut buf)?
        {
            let p = newline + 1;
            return Ok((p < len).then_some(p));
        }
        if a >= len {
            return Ok(None);
        }
        // `[id, a)` is newline-free; `a` is a start only if the rest of its
        // look-back window is too.
        if last_newline(s, unscanned, &mut buf)?.is_none() {
            return Ok(Some(a));
        }
        unscanned = a..a;
        scanned = a;
        a += seg;
    }
}

/// Where the first newline in `range` of `s` is, scanning forward through
/// `buf` a piece at a time; `None` when there is none (or the source ends
/// before the range does).
fn first_newline<S: ByteSource + ?Sized>(
    s: &S,
    range: Range<u64>,
    buf: &mut [u8],
) -> io::Result<Option<u64>> {
    let mut at = range.start;
    while at < range.end {
        let want = usize::try_from(range.end - at)
            .map_or(buf.len(), |left| left.min(buf.len()));
        let n = read_full(s, at, &mut buf[..want])?;
        if let Some(i) = memchr(b'\n', &buf[..n]) {
            return Ok(Some(at + i as u64));
        }
        if n < want {
            break;
        }
        at += n as u64;
    }
    Ok(None)
}

/// Where the last newline in `range` of `s` is, scanning back from its end
/// through `buf` a piece at a time, so a newline near the end costs one small
/// read; `None` when there is none.
fn last_newline<S: ByteSource + ?Sized>(
    s: &S,
    range: Range<u64>,
    buf: &mut [u8],
) -> io::Result<Option<u64>> {
    let mut hi = range.end;
    while hi > range.start {
        let lo = range.start.max(hi.saturating_sub(buf.len() as u64));
        let n = read_full(s, lo, &mut buf[..(hi - lo) as usize])?;
        if let Some(i) = memrchr(b'\n', &buf[..n]) {
            return Ok(Some(lo + i as u64));
        }
        hi = lo;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    //! The line starts found against the rule in the module's text, worked
    //! out byte by byte.

    use proptest::prelude::*;

    use super::{PIECE, line_start_after};

    /// Whether each position of `bytes` is a start by the module's rule, with
    /// segment `seg`.
    fn starts(bytes: &[u8], seg: usize) -> Vec<bool> {
        (0..bytes.len())
            .map(|p| {
                p > 0
                    && (bytes[p - 1] == b'\n'
                        || (p % seg == 0
                            && !bytes[p - seg..p].contains(&b'\n')))
            })
            .collect()
    }

    /// Up to `most` bytes, a newline about one in `one_in` of them.
    fn bytes(one_in: u32, most: usize) -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(
            prop_oneof![1 => Just(b'\n'), one_in - 1 => Just(b'x')],
            0..most,
        )
    }

    /// Bytes, a segment, and whether to try every byte (else only those
    /// around line ends, their distance from a piece read at a time, and
    /// multiples of the segment, and some between).
    fn case() -> impl Strategy<Value = (Vec<u8>, u64, bool)> {
        prop_oneof![
            // Short lines, long lines and none, against segments shorter than
            // the lines or not.
            3 => (
                prop::sample::select(vec![2u32, 8, 40, 1000])
                    .prop_flat_map(|one_in| bytes(one_in, 400)),
                1u64..96,
            )
                .prop_map(|(bytes, seg)| (bytes, seg, true)),
            // Lines longer than a segment about as long as a piece read at a
            // time, some ending right at a multiple of the segment or a piece
            // past one.
            1 => (
                4000u64..4300,
                0usize..14_000,
                prop::collection::vec(
                    (
                        0u64..4,
                        prop::sample::select(vec![0, PIECE as u64]),
                        0u64..5,
                    ),
                    0..5,
                ),
                prop::collection::vec(0usize..14_000, 0..4),
            )
                .prop_map(|(seg, len, spots, anywhere)| {
                    let mut bytes = vec![b'x'; len];
                    let near =
                        spots.into_iter().filter_map(|(k, edge, delta)| {
                            usize::try_from(
                                (k * seg + edge + delta).checked_sub(2)?,
                            )
                            .ok()
                        });
                    for at in near.chain(anywhere).filter(|&at| at < len) {
                        bytes[at] = b'\n';
                    }
                    (bytes, seg, false)
                }),
        ]
    }

    proptest! {
        #[test]
        fn the_start_after_a_byte_is_the_next_one_the_rule_makes(
            (bytes, seg, every) in case(),
        ) {
            let len = bytes.len() as u64;
            let piece = PIECE as u64;
            let ids: Vec<u64> = if every {
                (0..=len + 1).collect()
            } else {
                let line_ends = bytes
                    .iter()
                    .enumerate()
                    .filter(|&(_, &b)| b == b'\n')
                    .flat_map(|(i, _)| {
                        let i = i as u64;
                        [i.saturating_sub(piece), i, i + piece]
                            .map(|at| at.saturating_sub(2)..at + 3)
                    })
                    .flatten();
                let multiples = (0..=len / seg + 1)
                    .flat_map(|k| (k * seg).saturating_sub(2)..k * seg + 3);
                line_ends
                    .chain(multiples)
                    .chain((0..=len + 1).step_by(97))
                    .collect()
            };
            let starts = starts(&bytes, seg as usize);
            for id in ids {
                let expected =
                    (id.saturating_add(1)..len).find(|&p| starts[p as usize]);
                prop_assert_eq!(
                    line_start_after(&bytes[..], id, seg).unwrap(),
                    expected,
                    "after {}",
                    id
                );
            }
        }
    }
}
