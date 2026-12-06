//! Where records start, as far as a walk through the bytes has found them: a
//! mark at every multiple of a stride, and where the walk got to.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

/// A record start the walk found: the first at or after a multiple of the
/// stride, with the records and the line ends before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    /// Where the record starts; the end of the bytes when they end with the
    /// terminator of the record running across the multiple, so that no
    /// record starts after it yet.
    pub start: u64,
    /// The records before it.
    pub records: u64,
    /// The line ends (LF) before it.
    pub lines: u64,
}

impl Mark {
    /// The first record: at the start of the bytes, nothing before it.
    const FIRST: Mark = Mark {
        start: 0,
        records: 0,
        lines: 0,
    };
}

/// Where a walk reached the end of the bytes, and what it counted there:
/// [`CsvWalker::walk_end`](crate::CsvWalker::walk_end).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WalkEnd {
    /// The length of the bytes the walk went through.
    pub len: u64,
    /// The records in them, the last included.
    pub records: u64,
    /// Their lines: the line ends, and one more for a last line without its
    /// line end.
    pub lines: u64,
    /// Where the last record starts when nothing ended it but the end of the
    /// bytes (no terminator, or a quote still open): bytes added after may
    /// lengthen it, or end it earlier, should its quote turn out stray.
    /// `None` when the bytes end with a terminator.
    pub open: Option<u64>,
}

/// Where records start, as far as a walk through the bytes has found them
/// ([`walk`]). Record boundaries hang on the quotes of everything before
/// them, so only a walk from the start knows them for sure; [`Records`]
/// guesses past where it got.
///
/// The index marks every multiple of its stride the walk has passed with the
/// first record start at or after it ([`Mark`]): 24 bytes a stride. Marks are
/// only ever set by record ends that more bytes can't move, so the bytes
/// growing leaves them all as they are; a shrink or a rewrite needs a
/// [`reset`](Self::reset).
///
/// [`walk`]: crate::walk::walk
/// [`Records`]: crate::records::Records
pub(crate) struct RecordIndex {
    stride: u64,
    /// How often a walk says how far it got, at most, past its first
    /// megabyte.
    report_interval: Duration,
    walked: RwLock<Walked>,
}

/// How often a walk says how far it got, at most, unless the index says
/// otherwise: each report may wake a viewer.
const REPORT_INTERVAL: Duration = Duration::from_millis(30);

/// What the walk has found.
#[derive(Debug)]
pub(crate) struct Walked {
    /// `marks[k]`: the first record start at or after `k · stride`, for each
    /// multiple up to the last record start the walk is sure of; never empty.
    pub(crate) marks: Vec<Mark>,
    /// Where the walk goes on from: the start of the record it was in, which
    /// may run on past the end of the bytes it went through.
    pub(crate) at: Mark,
    /// Where it reached the end of the bytes, if it did.
    pub(crate) ended: Option<WalkEnd>,
    /// Moved on by a reset, so nothing found before it is kept.
    pub(crate) generation: u64,
}

impl Walked {
    fn new(generation: u64) -> Walked {
        Walked {
            marks: vec![Mark::FIRST],
            at: Mark::FIRST,
            ended: None,
            generation,
        }
    }

    /// The walk's end, when it reached the end of bytes `len` long.
    pub(crate) fn ended_at(&self, len: u64) -> Option<WalkEnd> {
        self.ended.filter(|e| e.len == len)
    }
}

impl RecordIndex {
    /// An index with nothing walked yet, marking every `stride` bytes (0
    /// taken as 1).
    #[must_use]
    pub fn new(stride: u64) -> RecordIndex {
        RecordIndex {
            stride: stride.max(1),
            report_interval: REPORT_INTERVAL,
            walked: RwLock::new(Walked::new(0)),
        }
    }

    /// Lets a walk say how far it got at most once per `every` (30 ms unless
    /// changed), besides its report after the first megabyte and its last;
    /// with zero it reports after every megabyte (tests that follow each
    /// report use that).
    #[must_use]
    pub fn with_report_interval(mut self, every: Duration) -> Self {
        self.report_interval = every;
        self
    }

    /// How far apart the multiples marked are.
    #[must_use]
    pub fn stride(&self) -> u64 {
        self.stride
    }

    /// How often a walk says how far it got, at most, past its first
    /// megabyte.
    #[must_use]
    pub fn report_interval(&self) -> Duration {
        self.report_interval
    }

    /// The mark of the multiple `k · stride`, once the walk has found it: the
    /// first record start at or after it. The first mark, at 0, is always
    /// there.
    #[must_use]
    pub fn mark(&self, k: u64) -> Option<Mark> {
        let walked = self.read();
        usize::try_from(k)
            .ok()
            .and_then(|k| walked.marks.get(k))
            .copied()
    }

    /// How far the walk got: every record start before this byte is known,
    /// and stays as it is when bytes are added after the ones walked (marks
    /// sit only at record ends more bytes can't move). Once the walk reached
    /// the end of the bytes, their length; but when it left the last record
    /// open, that record's start: more bytes may carry it on, or turn a quote
    /// in it stray and end it before the end of the bytes walked.
    #[must_use]
    pub fn upto(&self) -> u64 {
        let walked = self.read();
        walked
            .ended
            .map_or(walked.at.start, |e| e.open.unwrap_or(e.len))
    }

    /// Moved on by every [`reset`](Self::reset): what was found before a
    /// reset is of no use after it.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.read().generation
    }

    /// Where the last walk reached the end of the bytes, and what it counted:
    /// `None` until one did. Bytes added since are not in it: compare its
    /// length with the store's.
    #[must_use]
    pub fn ended(&self) -> Option<WalkEnd> {
        self.read().ended
    }

    /// Forgets everything walked, for bytes that changed (shrank, or were
    /// written anew): the next walk starts over, and work under way from
    /// before is not kept.
    pub fn reset(&self) {
        let mut walked = self.write();
        *walked = Walked::new(walked.generation + 1);
    }

    /// Where a walk goes on from: the record it was in with what came before
    /// it, the next multiple to mark, its end if it reached one, and the
    /// generation it works under.
    pub(crate) fn resume(&self) -> Resume {
        let walked = self.read();
        Resume {
            at: walked.at,
            next_k: walked.marks.len() as u64,
            ended: walked.ended,
            generation: walked.generation,
        }
    }

    /// The bytes a walk would go through, of bytes `len` long.
    pub(crate) fn unwalked(&self, len: u64) -> u64 {
        let walked = self.read();
        if walked.ended_at(len).is_some() {
            0
        } else {
            len.saturating_sub(walked.at.start)
        }
    }

    /// Keeps what a walk through bytes `len` long found: the marks from
    /// multiple `first_k` on, where it is now and its end if it reached one.
    /// False, and nothing is kept, when the walk is stale: a reset came since
    /// it started, or another walk got further meanwhile (kept marks, got
    /// past where this one is, or reached the end of bytes as long).
    pub(crate) fn publish(
        &self,
        generation: u64,
        len: u64,
        first_k: u64,
        marks: &[Mark],
        at: Mark,
        ended: Option<WalkEnd>,
    ) -> bool {
        let mut walked = self.write();
        if walked.generation != generation
            || walked.marks.len() as u64 != first_k
            || at.start < walked.at.start
            || walked.ended.is_some_and(|e| e.len >= len)
        {
            return false;
        }
        walked.marks.extend_from_slice(marks);
        walked.at = at;
        walked.ended = ended;
        true
    }

    /// Reads what the walk found.
    pub(crate) fn read(&self) -> RwLockReadGuard<'_, Walked> {
        self.walked.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Walked> {
        self.walked.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where a walk goes on from: see [`RecordIndex::resume`].
pub(crate) struct Resume {
    pub(crate) at: Mark,
    pub(crate) next_k: u64,
    pub(crate) ended: Option<WalkEnd>,
    pub(crate) generation: u64,
}
