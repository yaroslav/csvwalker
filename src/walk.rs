//! The walk through the bytes, record by record from the first, that finds
//! where each starts for sure and counts records and lines on the way.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use memchr::memchr_iter;

use crate::dialect::Separator;
use crate::index::{Mark, RecordIndex, Resume, WalkEnd};
use crate::scan::{RecordScanner, Scan, records_start};
use crate::source::ByteSource;

/// Bytes read at a time.
const PIECE: usize = 1 << 20;

/// How far a walk has gone, as [`CsvWalker::walk`](crate::CsvWalker::walk)
/// says on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WalkProgress {
    /// How far the walk has gone in the bytes it walks: every record start
    /// before this byte is known in them. The last report's is their length.
    pub upto: u64,
    /// The length of the bytes the walk goes through: the source's when the
    /// walk started.
    pub len: u64,
}

/// Why [`CsvWalker::walk`](crate::CsvWalker::walk) stopped, when nothing
/// failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WalkStop {
    /// It reached the end of the bytes, and kept what it found.
    Ended,
    /// It was told to stop, and kept what it found.
    Cancelled,
    /// What it found was of no use, and it kept none of it: the walker was
    /// reset (the bytes shrank or were written anew), or another walk got
    /// further.
    Overtaken,
}

/// Walks `source` record by record, from where `index` got to the end of its
/// bytes (records split by `separator`), keeping a mark at every multiple of
/// the index's stride and the records and lines counted.
///
/// It reads a megabyte at a time ([`ByteSource::read_bulk`]), and says how
/// far it has gone through `progress`: after the first megabyte; after each
/// later one, once the index's report interval (30 ms unless
/// [`RecordIndex::with_report_interval`] says otherwise) has passed since the
/// last report; and always at the end. What still holds once bytes are added
/// after those walked is [`RecordIndex::upto`], which stops at a last record
/// left open: use that for it.
///
/// It stops soon after `cancel` is set, keeping what it found. It fails when
/// a read fails, or with [`io::ErrorKind::UnexpectedEof`] when the bytes ran
/// out before the length it started with; what was found before stays. It
/// catches no panic: one from the source unwinds through it, and what was
/// found before stays then too. A caller that reports panics wraps the call.
///
/// Once the index is reset (the bytes shrank or were written anew), the walk
/// under way is of bytes that are no more: it says nothing more, neither how
/// far it got nor why it failed (its reads may fail for the bytes gone), and
/// keeps nothing: it ends [`WalkStop::Overtaken`]. A walk started after the
/// reset goes through the bytes as they are.
///
/// The source, the index and the separator belong together: the index is that
/// source's, every walk of it splits records by the same separator, and a
/// [`Records`](crate::records::Records) reading it was made with that
/// separator too. Nothing checks it: mixed, the marks kept are wrong. One
/// walk per index at a time: of two at once, the one behind keeps nothing of
/// what it finds and ends overtaken, so the end of the bytes may go untold.
///
/// # Errors
///
/// The source's own, while the walk is still of the index's bytes.
pub(crate) fn walk<S: ByteSource + ?Sized>(
    source: &S,
    index: &RecordIndex,
    separator: Separator,
    cancel: &AtomicBool,
    mut progress: impl FnMut(WalkProgress),
) -> io::Result<WalkStop> {
    let resume = index.resume();
    // Told only while the bytes are still the ones the walk goes through.
    let generation = resume.generation;
    let mut tell = |told| {
        if index.generation() == generation {
            progress(told);
        }
    };
    match walk_records(source, index, resume, separator, cancel, &mut tell) {
        Err(_) if index.generation() != generation => Ok(WalkStop::Overtaken),
        outcome => outcome,
    }
}

/// [`walk`]'s work from `resume`.
fn walk_records<S: ByteSource + ?Sized>(
    source: &S,
    index: &RecordIndex,
    resume: Resume,
    separator: Separator,
    cancel: &AtomicBool,
    tell: &mut impl FnMut(WalkProgress),
) -> io::Result<WalkStop> {
    let len = source.len();
    if resume.ended.is_some_and(|e| e.len == len) {
        tell(WalkProgress { upto: len, len });
        return Ok(WalkStop::Ended);
    }
    if resume.at.start > len {
        return Err(shrank());
    }
    let mut walker = Walker {
        source,
        len,
        stride: index.stride(),
        start: resume.at.start,
        records: resume.at.records,
        start_lines: Some(resume.at.lines),
        scan_start: resume.at.start,
        scanner: RecordScanner::new(separator),
        pos: resume.at.start,
        counted: resume.at.start,
        lines: resume.at.lines,
        buf: Vec::new(),
        buf_start: resume.at.start,
        next_k: resume.next_k,
        found: Vec::new(),
    };
    let mut first_k = resume.next_k;
    let mut reported: Option<Instant> = None;
    loop {
        if walker.pos == walker.buf_end() {
            let at = walker.record();
            if !index.publish(
                resume.generation,
                len,
                first_k,
                &walker.found,
                at,
                None,
            ) {
                // A reset came, or another walk got further: what was found
                // is of no use.
                return Ok(WalkStop::Overtaken);
            }
            walker.found.clear();
            first_k = walker.next_k;
            if walker.pos >= len {
                break;
            }
            if reported
                .is_none_or(|at| at.elapsed() >= index.report_interval())
                && !walker.buf.is_empty()
            {
                tell(WalkProgress {
                    upto: at.start,
                    len,
                });
                reported = Some(Instant::now());
            }
            if cancel.load(Ordering::Relaxed) {
                return Ok(WalkStop::Cancelled);
            }
            walker.read_on()?;
            continue;
        }
        walker.step()?;
    }
    let (at, ended) = walker.end();
    if !index.publish(resume.generation, len, first_k, &[], at, Some(ended)) {
        return Ok(WalkStop::Overtaken);
    }
    tell(WalkProgress { upto: len, len });
    Ok(WalkStop::Ended)
}

/// A walk under way.
struct Walker<'a, S: ?Sized> {
    source: &'a S,
    /// The length of the bytes walked.
    len: u64,
    stride: u64,
    /// Where the record being walked starts, and the records before it.
    start: u64,
    records: u64,
    /// The line ends before `start`, once counted.
    start_lines: Option<u64>,
    /// Where the scanner started on that record: past a byte-order mark for
    /// the first.
    scan_start: u64,
    scanner: RecordScanner,
    /// The next byte to feed the scanner.
    pos: u64,
    /// Line ends are counted up to here, never past `pos`: `lines` of them
    /// before it. They are counted when a count is needed (for a mark, for
    /// where the walk got, before the bytes are read past), all those since
    /// the last count at once.
    counted: u64,
    lines: u64,
    /// Bytes read, from `buf_start` on.
    buf: Vec<u8>,
    buf_start: u64,
    /// The next multiple of the stride to mark.
    next_k: u64,
    /// Marks found since the walk last kept what it found.
    found: Vec<Mark>,
}

impl<S: ByteSource + ?Sized> Walker<'_, S> {
    fn buf_end(&self) -> u64 {
        self.buf_start + self.buf.len() as u64
    }

    /// The line ends before `at`, which lies within the bytes read, at or
    /// past where they are counted to.
    fn lines_before(&mut self, at: u64) -> u64 {
        let from = (self.counted - self.buf_start) as usize;
        let to = (at - self.buf_start) as usize;
        self.lines += line_ends(&self.buf[from..to]);
        self.counted = at;
        self.lines
    }

    /// The record being walked: where it starts, and the records and line
    /// ends before it.
    fn record(&mut self) -> Mark {
        let lines = match self.start_lines {
            Some(lines) => lines,
            None => {
                let lines = self.lines_before(self.start);
                self.start_lines = Some(lines);
                lines
            }
        };
        Mark {
            start: self.start,
            records: self.records,
            lines,
        }
    }

    /// Reads the bytes after those read, having counted the line ends in
    /// these.
    fn read_on(&mut self) -> io::Result<()> {
        self.record();
        self.lines_before(self.buf_end());
        self.read_from(self.pos)?;
        if self.pos == 0 {
            // The first record's scan starts past a byte-order mark: a quote
            // right after it opens a quoted cell.
            self.pos = records_start(&self.buf) as u64;
            self.scan_start = self.pos;
        }
        Ok(())
    }

    /// Reads a piece of bytes, from `at` on, as bulk reads go.
    fn read_from(&mut self, at: u64) -> io::Result<()> {
        let want = usize::try_from(self.len - at)
            .map_or(PIECE, |left| left.min(PIECE));
        self.buf.resize(want, 0);
        let mut filled = 0;
        while filled < want {
            match self
                .source
                .read_bulk(at + filled as u64, &mut self.buf[filled..])?
            {
                0 => return Err(shrank()),
                n => filled += n,
            }
        }
        self.buf_start = at;
        Ok(())
    }

    /// Feeds the scanner the bytes read from `pos` on, up to the next record
    /// end.
    fn step(&mut self) -> io::Result<()> {
        let piece = &self.buf[(self.pos - self.buf_start) as usize..];
        match self.scanner.feed(piece) {
            Scan::Ends(i) => {
                self.pos += i as u64;
                self.record_ends(self.pos);
            }
            Scan::More => match self.scanner.stray_end() {
                Some(stray) => {
                    // The quote was stray: its record ends with the line
                    // where it opened, and the bytes after are scanned again
                    // as records of their own.
                    let end = self.scan_start + stray;
                    self.scanner.finish();
                    self.go_back_to(end)?;
                    self.record_ends(end);
                }
                None => self.pos = self.buf_end(),
            },
        }
        Ok(())
    }

    /// Moves the next byte to feed back to `at`, where a stray quote's record
    /// ends.
    fn go_back_to(&mut self, at: u64) -> io::Result<()> {
        if at < self.buf_start {
            // The record ends before the bytes at hand, within a quote's
            // bound of them: read again from there, taking back the line ends
            // counted past it.
            let counted = self.counted;
            self.read_from(at)?;
            self.lines -= line_ends(&self.buf[..(counted - at) as usize]);
            self.counted = at;
        }
        self.pos = at;
        Ok(())
    }

    /// The record walked ends at `end`, where the next starts: marks the
    /// multiples up to it.
    fn record_ends(&mut self, end: u64) {
        self.start = end;
        self.records += 1;
        self.start_lines = None;
        self.scan_start = end;
        if self.next_k.saturating_mul(self.stride) <= end {
            let mark = self.record();
            while self.next_k.saturating_mul(self.stride) <= end {
                self.found.push(mark);
                self.next_k += 1;
            }
        }
    }

    /// At the end of the bytes: the record walked, and what the walk counted.
    fn end(&mut self) -> (Mark, WalkEnd) {
        let at = self.record();
        // A last record that ran to the end without a terminator is one more,
        // and its last byte is in the piece read last.
        let open = self.start < self.len;
        let unended_line =
            open && self.buf.last().is_some_and(|&b| b != b'\n');
        let lines = self.lines_before(self.len) + u64::from(unended_line);
        let ended = WalkEnd {
            len: self.len,
            records: self.records + u64::from(open),
            lines,
            open: open.then_some(self.start),
        };
        (at, ended)
    }
}

/// The line ends in `bytes`.
fn line_ends(bytes: &[u8]) -> u64 {
    memchr_iter(b'\n', bytes).count() as u64
}

/// The error for bytes that ran out before the length the walk started with.
pub(crate) fn shrank() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the file got shorter while it was read",
    )
}
