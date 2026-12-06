//! A CSV source as one thing: its bytes, its separator, what a walk through
//! them found, and moving from record to record anywhere in them.

use std::fmt;
use std::io;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use memchr::memchr_iter;

use crate::dialect::Separator;
use crate::index::{RecordIndex, WalkEnd};
use crate::records::{RecordRange, Records};
use crate::scan::records_start;
use crate::source::{ByteSource, read_full};
use crate::walk::{WalkProgress, WalkStop, shrank, walk};

/// Bytes read at a time to count the lines before a byte, into a buffer on
/// the stack.
const PIECE: usize = 4096;

/// How far apart a walker's marks are, and the multiples its guesses start
/// from, unless [`CsvWalker::with_stride`] says otherwise: 64 KiB. A smaller
/// stride makes jumps read less and marks take more memory: see
/// [`CsvWalker`]'s costs.
pub const DEFAULT_STRIDE: u64 = 64 * 1024;

/// The records of a CSV or TSV source of any size, reached at once: exactly
/// where a walk through the bytes has been, by a guess beyond.
///
/// A record is named by its first byte, so the first record is at 0 and each
/// other one where the one before ends. The methods that move take any byte,
/// and answer for the record holding it.
///
/// Where a record starts hangs on the quotes of everything before it, so only
/// a walk from the start knows for sure: [`walk`](Self::walk) goes through
/// the bytes record by record, keeping a mark every [`stride`](Self::stride)
/// bytes with the records and lines before it, and counting them all at the
/// end. Before it gets somewhere, moving there takes the first line start
/// after a multiple of the stride for a record start (a line longer than the
/// stride is cut at its multiples), so a jump into the middle of a huge
/// source reads a few strides (see Costs below). Such records say they are
/// guessed ([`RecordRange::guessed`]): one may be a part of a record whose
/// quoted cell holds line breaks, or a record cut short. Once the walk has
/// passed, every record is exact. Stepping either way agrees, guessed or not:
/// the step back from a record and then forward lands on it again.
///
/// The walk starts no thread and catches no panic: the caller runs it where
/// it likes (on a thread of its own for a large source) and wraps it if it
/// reports panics. Moving from record to record goes on beside it, from any
/// thread: a walker is [`Send`] and [`Sync`] when its source is.
///
/// Records split as RFC 4180 says, a quote left open for more than
/// [`STRAY_QUOTE`](crate::scan::STRAY_QUOTE) bytes ending its record at its
/// line: see [`RecordScanner`](crate::scan::RecordScanner). A UTF-8
/// byte-order mark before the first record is part of its bytes, its cells
/// starting past it.
///
/// Bytes added to the source keep everything found; when they shrink or are
/// written anew, [`reset`](Self::reset) the walker.
///
/// ```
/// use std::sync::atomic::AtomicBool;
///
/// use csvwalker::{CsvWalker, Separator};
///
/// let bytes = b"id,note\n1,\"two\nlines\"\n2,plain\n";
/// // A stride of 12 bytes, so that a source this small has guesses.
/// let walker = CsvWalker::new(&bytes[..], Separator::COMMA).with_stride(12);
/// // Before any walk, the line inside the quotes passes for a record of
/// // its own.
/// assert_eq!(walker.start_of(18)?, 15);
/// assert!(walker.range(15)?.guessed);
/// // Once walked, records are exact and numbered.
/// walker.walk(&AtomicBool::new(false), |_| {})?;
/// assert_eq!(walker.start_of(18)?, 8);
/// assert!(!walker.range(8)?.guessed);
/// assert_eq!(walker.number(8)?, Some(1));
/// assert_eq!(walker.walk_end().map(|end| end.records), Some(3));
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Costs
///
/// At worst, a stride being the walker's [`stride`](Self::stride)
/// ([`DEFAULT_STRIDE`] unless set):
///
/// - **Reading.** A step within one of the last four intervals read reads
///   nothing more ([`range`](Self::range) reads a record's last two bytes, to
///   tell its line end). A step into an interval the walk has passed reads
///   that interval: a stride at most. Where the walk hasn't been, a jump
///   reads the interval it lands in (a stride and a line), the lines across
///   the two multiples it guesses from, and up to
///   [`STRAY_QUOTE`](crate::scan::STRAY_QUOTE) and 4 KiB past the interval to
///   tell whether a quote open across its end is stray: about a stride and
///   `STRAY_QUOTE` in lines of tens of bytes, and six strides and
///   `STRAY_QUOTE` at worst, in lines as long as the stride or longer. The
///   walk reads every byte once, a megabyte at a time.
/// - **Memory.** A mark takes 24 bytes, one for each stride walked, and the
///   list of them up to as much again while it grows: about 4 MB for 10 GB at
///   the default stride, 8 MB at most. The record starts of the last four
///   intervals read are kept, 8 bytes a start, an interval holding at most
///   two strides of records: up to 8 MiB at the default stride for a source
///   of empty lines, a few kilobytes for records of tens of bytes. A jump
///   holds the bytes of its interval while it reads them, two strides,
///   `STRAY_QUOTE` and 4 KiB at most, and a walk a megabyte of the source.
pub struct CsvWalker<S> {
    source: S,
    separator: Separator,
    index: RecordIndex,
    records: Records,
}

impl<S: ByteSource> CsvWalker<S> {
    /// The records of `source`, their cells separated by `separator`; nothing
    /// walked yet.
    #[must_use]
    pub fn new(source: S, separator: Separator) -> Self {
        CsvWalker {
            source,
            separator,
            index: RecordIndex::new(DEFAULT_STRIDE),
            records: Records::new(separator, DEFAULT_STRIDE),
        }
    }

    /// Marks record starts every `bytes` bytes (0 taken as 1) instead of
    /// every [`DEFAULT_STRIDE`], and guesses at the same multiples: a smaller
    /// stride makes jumps read less and marks take more memory. Anything
    /// walked before is forgotten: call it first.
    #[must_use]
    pub fn with_stride(mut self, bytes: u64) -> Self {
        let every = self.index.report_interval();
        self.index = RecordIndex::new(bytes).with_report_interval(every);
        self.records = Records::new(self.separator, self.index.stride());
        self
    }

    /// Lets a walk say how far it got at most once per `every` (30 ms unless
    /// changed), besides its report after the first megabyte and its last;
    /// with zero it reports after every megabyte.
    #[must_use]
    pub fn with_report_interval(mut self, every: Duration) -> Self {
        self.index = self.index.with_report_interval(every);
        self
    }

    /// The bytes the records are read from.
    #[must_use]
    pub fn source(&self) -> &S {
        &self.source
    }

    /// Gives back the bytes the records are read from, letting go of
    /// everything walked.
    ///
    /// ```
    /// use csvwalker::{CsvWalker, Separator};
    ///
    /// let walker =
    ///     CsvWalker::new(b"id,name\n1,lamp\n".to_vec(), Separator::COMMA);
    /// assert_eq!(walker.next(0)?, Some(8));
    /// let mut bytes = walker.into_source();
    /// bytes.extend_from_slice(b"2,kettle\n");
    /// assert_eq!(CsvWalker::new(bytes, Separator::COMMA).last()?, Some(15));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn into_source(self) -> S {
        self.source
    }

    /// The byte between two cells.
    #[must_use]
    pub fn separator(&self) -> Separator {
        self.separator
    }

    /// How far apart the marks are, and the multiples records are guessed
    /// from.
    #[must_use]
    pub fn stride(&self) -> u64 {
        self.index.stride()
    }

    /// How often a walk says how far it got, at most, past its first
    /// megabyte.
    #[must_use]
    pub fn report_interval(&self) -> Duration {
        self.index.report_interval()
    }

    /// Walks the bytes record by record, from where the last walk got to
    /// their end, keeping what it finds as it goes: the walk blocks until
    /// then, or until `cancel` is set, and the next walk goes on from where
    /// it got. It reads every byte once, a megabyte at a time through
    /// [`ByteSource::read_bulk`], and holds that megabyte while it walks.
    ///
    /// It says how far it has gone through `progress`: after the first
    /// megabyte; after each later one, once the
    /// [report interval](Self::with_report_interval) has passed since the
    /// last report; and always at the end. A report's `upto` is how far it
    /// has gone in the bytes it walks; the last report's is their length.
    /// What still holds once bytes are added is
    /// [`walked_upto`](Self::walked_upto).
    ///
    /// One walk at a time: of two at once, the one behind keeps nothing of
    /// what it finds and ends [`WalkStop::Overtaken`], so the end of the
    /// bytes may go untold. A walk under way when the walker is
    /// [`reset`](Self::reset) says nothing more and keeps nothing: it ends
    /// overtaken whatever happens to it, a read failing included. It catches
    /// no panic: one from the source unwinds through it, and what was found
    /// before stays.
    ///
    /// # Errors
    ///
    /// When reading the source fails, or with
    /// [`io::ErrorKind::UnexpectedEof`] when it ran out before the length the
    /// walk started with; what was found before stays.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicBool, Ordering};
    ///
    /// use csvwalker::{CsvWalker, Separator, WalkStop};
    ///
    /// let rows: Vec<u8> = (0..200_000)
    ///     .flat_map(|n| format!("{n},x\n").into_bytes())
    ///     .collect();
    /// let walker = Arc::new(CsvWalker::new(rows, Separator::COMMA));
    /// let cancel = Arc::new(AtomicBool::new(false));
    /// let walking = std::thread::spawn({
    ///     let (walker, cancel) = (Arc::clone(&walker), Arc::clone(&cancel));
    ///     move || {
    ///         walker.walk(&cancel, |p| {
    ///             println!("{} of {} bytes", p.upto, p.len)
    ///         })
    ///     }
    /// });
    /// // Records are a step away meanwhile: guessed where the walk hasn't
    /// // been yet.
    /// let middle = walker.start_at_fraction(0.5)?.unwrap();
    /// println!("the middle record: {:?}", walker.range(middle)?);
    /// // Stop the walk: it may have ended already.
    /// cancel.store(true, Ordering::Relaxed);
    /// match walking.join().unwrap()? {
    ///     WalkStop::Ended => {
    ///         assert_eq!(walker.walk_end().unwrap().records, 200_000)
    ///     }
    ///     WalkStop::Cancelled => assert!(walker.unwalked() > 0),
    ///     stop => panic!("{stop:?}"),
    /// }
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn walk(
        &self,
        cancel: &AtomicBool,
        progress: impl FnMut(WalkProgress),
    ) -> io::Result<WalkStop> {
        walk(&self.source, &self.index, self.separator, cancel, progress)
    }

    /// The bytes the next walk would go through: none once a walk reached the
    /// end of the source as long as it is now.
    #[must_use]
    pub fn unwalked(&self) -> u64 {
        self.index.unwalked(self.source.len())
    }

    /// How far the walk got: every record start before this byte is known,
    /// and stays as it is when bytes are added. Once the walk reached the end
    /// of the bytes, their length; but when it left the last record open (no
    /// line end, or a quote still open), that record's start: more bytes may
    /// carry it on, or end it before the end of the bytes walked.
    #[must_use]
    pub fn walked_upto(&self) -> u64 {
        self.index.upto()
    }

    /// Where the last walk reached the end of the bytes, and what it counted:
    /// `None` until one did. Bytes added since are not in it: compare its
    /// length with the source's.
    #[must_use]
    pub fn walk_end(&self) -> Option<WalkEnd> {
        self.index.ended()
    }

    /// Moved on by every [`reset`](Self::reset), so a caller keeping what it
    /// read (rows in a cache, say) can tell it was read from bytes that are
    /// no more.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.index.generation()
    }

    /// Forgets everything walked, for bytes that shrank or were written anew:
    /// the next walk starts over, a walk under way keeps nothing, and records
    /// are guessed until walked again.
    pub fn reset(&self) {
        self.index.reset();
    }

    /// The start of the first record: 0, unless the source is empty.
    #[must_use]
    pub fn first(&self) -> Option<u64> {
        (!self.source.is_empty()).then_some(0)
    }

    /// The start of the record after the one holding byte `id`; `None` at the
    /// last.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn next(&self, id: u64) -> io::Result<Option<u64>> {
        self.records.next(&self.source, &self.index, id)
    }

    /// The start of the record before byte `id`: the last one starting before
    /// it; `None` at the start.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn prev(&self, id: u64) -> io::Result<Option<u64>> {
        self.records.prev(&self.source, &self.index, id)
    }

    /// The start of the record holding `byte` (the last record for a byte
    /// past the end; 0 for an empty source).
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn start_of(&self, byte: u64) -> io::Result<u64> {
        self.records.start_of(&self.source, &self.index, byte)
    }

    /// The start of the last record; `None` for an empty source.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn last(&self) -> io::Result<Option<u64>> {
        self.records.last(&self.source, &self.index)
    }

    /// The start of the record holding the byte `f` of the way through the
    /// bytes (`f` taken from 0 to 1, NaN as 0): where a scroll bar dragged to
    /// `f` lands. `None` for an empty source.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn start_at_fraction(&self, f: f64) -> io::Result<Option<u64>> {
        let len = self.source.len();
        if len == 0 {
            return Ok(None);
        }
        // `as` saturates and maps NaN to 0.
        let offset = (f.clamp(0.0, 1.0) * len as f64) as u64;
        self.start_of(offset).map(Some)
    }

    /// Where the record starting at `id` lies: up to the next record's start.
    /// Nothing (an empty range at `id`) past the end of the bytes.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn range(&self, id: u64) -> io::Result<RecordRange> {
        self.records.range(&self.source, &self.index, id)
    }

    /// Clears `out` and reads into it the record starting at `id`, its line
    /// end included, ready for [`fields`](crate::fields): a byte-order mark
    /// before the first record is left out, as it is no part of its first
    /// cell. Gives where it lies, as [`range`](Self::range) says, mark
    /// included. Nothing past the end of the bytes.
    ///
    /// The record is read whole, however long: one line of a file may hold
    /// all of it. To read a part of a record that may be huge, read its
    /// [`range`](Self::range) from the source.
    ///
    /// # Errors
    ///
    /// When reading the source fails, with [`io::ErrorKind::UnexpectedEof`]
    /// when it ran out before the record's end, or with
    /// [`io::ErrorKind::OutOfMemory`] when the record is more than memory can
    /// hold; `out` is empty then.
    pub fn read_record(
        &self,
        id: u64,
        out: &mut Vec<u8>,
    ) -> io::Result<RecordRange> {
        out.clear();
        let range = self.range(id)?;
        let too_long = || {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "the record is too long to hold",
            )
        };
        let len = usize::try_from(range.end - range.start)
            .map_err(|_| too_long())?;
        out.try_reserve_exact(len).map_err(|_| too_long())?;
        out.resize(len, 0);
        match read_full(&self.source, range.start, out) {
            Ok(read) if read == len => {}
            outcome => {
                out.clear();
                outcome?;
                return Err(shrank());
            }
        }
        if id == 0 {
            out.drain(..records_start(out));
        }
        Ok(range)
    }

    /// How many records come before the one holding byte `id`, once the walk
    /// has been there; `None` where the records are guessed.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn number(&self, id: u64) -> io::Result<Option<u64>> {
        self.records.number(&self.source, &self.index, id)
    }

    /// Where record `n` starts, counting from 0, once the walk has found it;
    /// `None` past the last record, or past where the walk's records are
    /// known.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn nth(&self, n: u64) -> io::Result<Option<u64>> {
        self.records.nth(&self.source, &self.index, n)
    }

    /// The line of the source `byte` lies on, counting from 1, once the walk
    /// has been there: one more than the line ends before it, those before
    /// the walk's mark of its stride counted by the walk, the rest read now
    /// (a stride at most). `None` where the walk hasn't been, and for a byte
    /// of a record running across a multiple of the stride that lies past the
    /// multiple: ask for a record's start.
    ///
    /// # Errors
    ///
    /// When reading the source fails.
    pub fn line_of(&self, byte: u64) -> io::Result<Option<u64>> {
        if byte > self.index.upto() {
            return Ok(None);
        }
        let Some(mark) = self.index.mark(byte / self.index.stride()) else {
            return Ok(None);
        };
        if mark.start > byte {
            return Ok(None);
        }
        let mut lines = mark.lines;
        let mut buf = [0; PIECE];
        let mut at = mark.start;
        while at < byte {
            let want = usize::try_from(byte - at)
                .map_or(PIECE, |left| left.min(PIECE));
            let n = self.source.read_at(at, &mut buf[..want])?;
            if n == 0 {
                return Ok(None);
            }
            lines += memchr_iter(b'\n', &buf[..n]).count() as u64;
            at += n as u64;
        }
        Ok(Some(lines + 1))
    }
}

/// Shows the source's length, not its bytes.
impl<S: ByteSource> fmt::Debug for CsvWalker<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsvWalker")
            .field("len", &self.source.len())
            .field("separator", &self.separator)
            .field("stride", &self.index.stride())
            .field("walked_upto", &self.index.upto())
            .field("generation", &self.index.generation())
            .finish_non_exhaustive()
    }
}
