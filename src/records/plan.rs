//! How to scan the interval holding a byte: what the walk's index says about
//! it, and where the walk hasn't been, the bases guessed from line starts.

use std::io;

use crate::index::{Mark, RecordIndex};
use crate::lines::line_start_after;
use crate::source::ByteSource;

/// What an interval's end came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// The walk's mark of the next multiple.
    Mark,
    /// The end of the bytes, which the walk reached.
    WalkEnd,
    /// A guess, or the end of the bytes the walk hasn't reached.
    Guess,
}

/// What the index knew when a step started.
#[derive(Clone, Copy, Debug)]
pub(super) struct Known {
    pub(super) generation: u64,
    /// The number of the last mark.
    last_mark: u64,
    /// Whether the walk reached the end of the bytes as long as they are now.
    ended: bool,
}

impl Known {
    /// Where interval `k`'s base and its end come from now: whether its base
    /// is the walk's mark, and what ends it. Past the last mark of a walk
    /// that reached the end there is no interval (the last record runs on to
    /// the end), and no interval was made from what this gives there: a
    /// guessed base and the walk's end.
    pub(super) fn describe(&self, k: u64) -> (bool, Next) {
        let next = if k < self.last_mark {
            Next::Mark
        } else if self.ended {
            Next::WalkEnd
        } else {
            Next::Guess
        };
        (k <= self.last_mark, next)
    }
}

/// How to scan the interval holding a byte.
#[derive(Clone, Copy, Debug)]
pub(super) struct Plan {
    pub(super) k: u64,
    pub(super) base: u64,
    pub(super) base_records: Option<u64>,
    pub(super) end: End,
}

/// Where an interval's scan stops.
#[derive(Clone, Copy, Debug)]
pub(super) enum End {
    /// The walk has passed it: the records starting before `boundary` are
    /// `expected` many, the base's included; then `then` starts there when
    /// the walk found it does, and the interval ends at `next_base`.
    Walked {
        boundary: u64,
        expected: u64,
        then: Option<u64>,
        next_base: u64,
        next: Next,
    },
    /// At a guessed base: the record running across it is cut there.
    Guess(u64),
    /// At the end of the bytes, which the walk hasn't reached.
    Bytes,
}

/// What the index says about the interval holding a byte.
pub(super) enum Facts {
    /// All the scan needs.
    Planned(Plan),
    /// The byte lies at or past the last mark, which the walk hasn't passed:
    /// the last mark's number and the mark.
    Past(u64, Mark),
}

/// What the index says about the interval holding `byte` of bytes `len` long,
/// with what it knows.
pub(super) fn facts(ix: &RecordIndex, byte: u64, len: u64) -> (Known, Facts) {
    let stride = ix.stride();
    let walked = ix.read();
    let last = walked.marks.len() - 1;
    let ended = walked.ended_at(len);
    let known = Known {
        generation: walked.generation,
        last_mark: last as u64,
        ended: ended.is_some(),
    };
    // The last mark at or before the byte: the first is at 0.
    let k = walked.marks.partition_point(|m| m.start <= byte) - 1;
    let mark = walked.marks[k];
    let plan = |end| Plan {
        k: k as u64,
        base: mark.start,
        base_records: Some(mark.records),
        end,
    };
    let facts = if k < last {
        let next = walked.marks[k + 1];
        Facts::Planned(plan(End::Walked {
            boundary: (k as u64 + 1) * stride,
            expected: next.records - mark.records,
            then: None,
            next_base: next.start,
            next: Next::Mark,
        }))
    } else if let Some(end) = ended {
        // The last record, if open, starts at `open`: the scan stops there.
        let before_open = end.records - u64::from(end.open.is_some());
        Facts::Planned(plan(End::Walked {
            boundary: end.open.unwrap_or(end.len),
            expected: before_open.saturating_sub(mark.records),
            then: end.open,
            next_base: end.len,
            next: Next::WalkEnd,
        }))
    } else {
        Facts::Past(last as u64, mark)
    };
    (known, facts)
}

/// The plan for the interval holding `byte`, at or past the last mark `last`
/// (which the walk hasn't passed): the largest `k` whose base is at or before
/// `byte`, looked for from `byte`'s own multiple down, with its end. Guessed
/// bases cut a line longer than `seg` bytes at its multiples.
pub(super) fn guess_plan<S: ByteSource + ?Sized>(
    s: &S,
    stride: u64,
    seg: u64,
    byte: u64,
    last: u64,
    mark: Mark,
) -> io::Result<Plan> {
    let guessed_end = |next: Option<u64>| next.map_or(End::Bytes, End::Guess);
    let mut k = byte / stride;
    if k <= last {
        return Ok(Plan {
            k: last,
            base: mark.start,
            base_records: Some(mark.records),
            end: guessed_end(guess(s, stride, seg, last + 1)?),
        });
    }
    let mut base = guess(s, stride, seg, k)?;
    // The base of interval `k + 1`, once found on the way down.
    let mut above = None;
    while base.is_none_or(|b| b > byte) {
        above = Some(base);
        k -= 1;
        if k == last {
            return Ok(Plan {
                k,
                base: mark.start,
                base_records: Some(mark.records),
                end: guessed_end(base),
            });
        }
        base = guess(s, stride, seg, k)?;
    }
    let next = match above {
        Some(next) => next,
        None => guess(s, stride, seg, k + 1)?,
    };
    Ok(Plan {
        k,
        base: base.unwrap_or_default(),
        base_records: None,
        end: guessed_end(next),
    })
}

/// The guessed base of interval `k` (1 or more): the first line start at or
/// after its multiple, a line longer than `seg` bytes cut at its multiples;
/// `None` when there is none.
fn guess<S: ByteSource + ?Sized>(
    s: &S,
    stride: u64,
    seg: u64,
    k: u64,
) -> io::Result<Option<u64>> {
    line_start_after(s, k.saturating_mul(stride) - 1, seg)
}
