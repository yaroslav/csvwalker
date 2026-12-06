//! Moving from record to record anywhere in the bytes: exactly where the walk
//! has been, by a guess beyond, reading an interval of bytes at a time.
//!
//! The bytes are cut into intervals, one for each multiple of the index's
//! stride. Interval `k` starts at its base: the walk's mark of `k · stride`
//! when it has one, else a guess, the first line start at or after the
//! multiple (or a cut in a line too long to handle whole), taken to lie
//! outside quotes. Its records start at the base and at every record end a
//! scan from there finds before the next interval's base. A record running
//! across a guessed base is cut there.
//!
//! So the record before or after any byte is a pure function of the bytes and
//! of what the walk found so far, and stepping either way agrees: the step
//! back from a record and then forward lands on it again. A scan reads one
//! interval, and a few intervals' record starts are kept, so stepping through
//! an interval reads it once.

mod interval;
mod plan;
mod window;

use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};

use self::interval::Interval;
use self::plan::{Facts, facts, guess_plan};
use crate::dialect::Separator;
use crate::index::RecordIndex;
use crate::source::ByteSource;

/// How many intervals' record starts are kept: the one being stepped through
/// and a few around, for steps back and forth across their ends.
const KEPT: usize = 4;

/// Where a record lies in the bytes, as
/// [`CsvWalker::range`](crate::CsvWalker::range) says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecordRange {
    /// Its first byte, which is its id.
    pub start: u64,
    /// Where its text ends, before its line end (LF, or CRLF).
    pub content_end: u64,
    /// Where it ends, after its line end: the next record starts here.
    pub end: u64,
    /// Whether its start or its end is a guess: the walk hasn't been there
    /// yet. It may then be a fragment of a record, or a record cut short.
    pub guessed: bool,
}

/// Moves from record to record in a source, exactly where the walk recorded
/// in a [`RecordIndex`] has been, by a guess beyond (see the module's text).
/// It keeps the record starts of the last few intervals it scanned, so keep
/// one `Records` for one source and index.
///
/// The source, the index and the separator belong together: every call takes
/// the same source and the same index, and the index is the one walked
/// through that source ([`walk`](crate::walk::walk)) with the separator this
/// `Records` was made with. Nothing checks it: mixed, they give record starts
/// that are wrong.
pub(crate) struct Records {
    separator: Separator,
    /// Where a guess cuts a line too long to handle whole: at multiples of
    /// this.
    seg: u64,
    kept: Mutex<Kept>,
}

/// The intervals kept, and a clock telling which was used last.
struct Kept {
    intervals: Vec<Interval>,
    clock: u64,
}

impl Records {
    /// Records split by `separator`, guessing with line starts where the walk
    /// hasn't been, a line longer than `seg` bytes cut at its multiples (0 is
    /// taken as 1): the index's stride, so a long line is cut at the
    /// multiples the marks are taken at.
    #[must_use]
    pub fn new(separator: Separator, seg: u64) -> Records {
        Records {
            separator,
            seg: seg.max(1),
            kept: Mutex::new(Kept {
                intervals: Vec::with_capacity(KEPT),
                clock: 0,
            }),
        }
    }

    /// The start of the record after the one holding byte `id`; `None` at the
    /// last.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn next<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        id: u64,
    ) -> io::Result<Option<u64>> {
        let len = s.len();
        if id >= len {
            return Ok(None);
        }
        self.with_interval(s, ix, id, |iv| {
            let (next, _) = iv.after(id);
            (next < len).then_some(next)
        })
    }

    /// The start of the record before byte `id`: the last one starting before
    /// it; `None` at the start.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn prev<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        id: u64,
    ) -> io::Result<Option<u64>> {
        let id = id.min(s.len());
        if id == 0 {
            return Ok(None);
        }
        self.with_interval(s, ix, id - 1, |iv| {
            Some(iv.starts[iv.at_or_before(id - 1)])
        })
    }

    /// The start of the record holding `byte` (the last record for a byte
    /// past the end; 0 for empty bytes).
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn start_of<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        byte: u64,
    ) -> io::Result<u64> {
        let len = s.len();
        if len == 0 {
            return Ok(0);
        }
        let byte = byte.min(len - 1);
        self.with_interval(s, ix, byte, |iv| iv.starts[iv.at_or_before(byte)])
    }

    /// Where the record starting at `id` lies: up to the next record's start.
    /// Nothing (an empty range at `id`) past the end of the bytes.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn range<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        id: u64,
    ) -> io::Result<RecordRange> {
        if id >= s.len() {
            return Ok(RecordRange {
                start: id,
                content_end: id,
                end: id,
                guessed: false,
            });
        }
        let (end, guessed) = self.with_interval(s, ix, id, |iv| {
            let (end, last) = iv.after(id);
            (end, iv.base_records.is_none() || (last && iv.cut))
        })?;
        Ok(RecordRange {
            start: id,
            content_end: end - terminator(s, id, end)?,
            end,
            guessed,
        })
    }

    /// The start of the last record; `None` for empty bytes.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn last<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
    ) -> io::Result<Option<u64>> {
        self.prev(s, ix, s.len())
    }

    /// How many records come before the one holding byte `id`, when the walk
    /// has found where its interval starts; `None` where the records are
    /// guessed.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn number<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        id: u64,
    ) -> io::Result<Option<u64>> {
        let len = s.len();
        if len == 0 {
            return Ok(None);
        }
        let id = id.min(len - 1);
        self.with_interval(s, ix, id, |iv| {
            iv.base_records
                .map(|before| before + iv.at_or_before(id) as u64)
        })
    }

    /// Where record `n` starts, counting from 0, when the walk has found it;
    /// `None` past the last record, or past where the walk's records are
    /// known.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn nth<S: ByteSource + ?Sized>(
        &self,
        s: &S,
        ix: &RecordIndex,
        n: u64,
    ) -> io::Result<Option<u64>> {
        let len = s.len();
        let base = {
            let walked = ix.read();
            if walked.ended_at(len).is_some_and(|e| n >= e.records) {
                return Ok(None);
            }
            let k = walked.marks.partition_point(|m| m.records <= n) - 1;
            walked.marks[k].start
        };
        if base >= len {
            return Ok(None);
        }
        self.with_interval(s, ix, base, |iv| {
            let i = n.checked_sub(iv.base_records?)?;
            iv.starts.get(usize::try_from(i).ok()?).copied()
        })
    }

    /// Runs `f` on the interval holding `byte` (within the bytes): kept, or
    /// scanned now.
    fn with_interval<S: ByteSource + ?Sized, R>(
        &self,
        s: &S,
        ix: &RecordIndex,
        byte: u64,
        f: impl FnOnce(&Interval) -> R,
    ) -> io::Result<R> {
        let len = s.len();
        let (known, facts) = facts(ix, byte, len);
        {
            let mut kept = self.kept();
            kept.clock += 1;
            let clock = kept.clock;
            if let Some(iv) = kept
                .intervals
                .iter_mut()
                .find(|iv| iv.contains(byte) && iv.holds_now(&known, len))
            {
                iv.used = clock;
                return Ok(f(iv));
            }
        }
        let plan = match facts {
            Facts::Planned(plan) => plan,
            Facts::Past(last, mark) => {
                guess_plan(s, ix.stride(), self.seg, byte, last, mark)?
            }
        };
        let interval =
            Interval::scan(s, self.separator, plan, known.generation, len)?;
        let mut kept = self.kept();
        kept.clock += 1;
        let clock = kept.clock;
        let slot = if kept.intervals.len() < KEPT {
            kept.intervals.push(interval);
            kept.intervals.len() - 1
        } else {
            let slot = (0..KEPT)
                .min_by_key(|&i| {
                    let iv = &kept.intervals[i];
                    (iv.holds_now(&known, len), iv.used)
                })
                .unwrap_or(0);
            kept.intervals[slot] = interval;
            slot
        };
        kept.intervals[slot].used = clock;
        Ok(f(&kept.intervals[slot]))
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The length of the line end that bytes `start..end` of `s` end with: 2 for
/// CRLF, 1 for LF.
fn terminator<S: ByteSource + ?Sized>(
    s: &S,
    start: u64,
    end: u64,
) -> io::Result<u64> {
    let from = end.saturating_sub(2).max(start);
    let mut last = [0; 2];
    let last = &mut last[..(end - from) as usize];
    let mut filled = 0;
    while filled < last.len() {
        match s.read_at(from + filled as u64, &mut last[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(match &last[..filled] {
        [b'\r', b'\n'] => 2,
        [.., b'\n'] => 1,
        _ => 0,
    })
}
