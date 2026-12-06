//! The record starts of one interval: scanned as its plan says, and kept
//! while what they were made from still holds.

use std::io;

use super::plan::{End, Known, Next, Plan};
use super::window::Window;
use crate::dialect::Separator;
use crate::scan::{RecordScanner, Scan, records_start};
use crate::source::ByteSource;

/// Bytes read at a time past a guessed base, to tell whether a quote opened
/// before it is stray.
const READ_ON: u64 = 4096;

/// The record starts of one interval.
pub(super) struct Interval {
    /// Which multiple of the stride, `k · stride`, it is the interval of.
    k: u64,
    /// Its first record start.
    base: u64,
    /// The records before `base`, when the walk found it.
    pub(super) base_records: Option<u64>,
    /// Where its last record ends: the next interval's base, or the end of
    /// the bytes.
    next_base: u64,
    /// Its record starts, `base` first, all before `next_base`.
    pub(super) starts: Vec<u64>,
    /// Whether its last record runs on past a guessed `next_base`, cut there.
    pub(super) cut: bool,
    /// What it was made from, to tell whether it still holds.
    stamp: Stamp,
    /// When it was last used, by the clock of the intervals kept.
    pub(super) used: u64,
}

/// What an interval was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    generation: u64,
    /// Whether its base is the walk's mark.
    walked_base: bool,
    next: Next,
    /// The length of the bytes, when the interval ends at their end: the scan
    /// read to it, or the walk's end ends the interval.
    len: Option<u64>,
}

impl Interval {
    /// Whether the interval was made from what is known now about bytes `len`
    /// long.
    pub(super) fn holds_now(&self, known: &Known, len: u64) -> bool {
        self.stamp.generation == known.generation
            && known.describe(self.k)
                == (self.stamp.walked_base, self.stamp.next)
            && self.stamp.len.is_none_or(|l| l == len)
    }

    pub(super) fn contains(&self, byte: u64) -> bool {
        self.base <= byte && byte < self.next_base
    }

    /// The place among its starts of the last start at or before `byte`,
    /// which it contains.
    pub(super) fn at_or_before(&self, byte: u64) -> usize {
        self.starts.partition_point(|&s| s <= byte) - 1
    }

    /// The first start after `byte`, which it contains: its next base when
    /// none is left.
    pub(super) fn after(&self, byte: u64) -> (u64, bool) {
        let i = self.starts.partition_point(|&s| s <= byte);
        match self.starts.get(i) {
            Some(&start) => (start, false),
            None => (self.next_base, true),
        }
    }

    /// Scans the interval `plan` describes for its record starts, split by
    /// `separator`, in the index's `generation` of bytes `len` long.
    pub(super) fn scan<S: ByteSource + ?Sized>(
        s: &S,
        separator: Separator,
        plan: Plan,
        generation: u64,
        len: u64,
    ) -> io::Result<Interval> {
        let (boundary, next_base, next) = match plan.end {
            End::Walked {
                boundary,
                next_base,
                next,
                ..
            } => (boundary, next_base, next),
            End::Guess(nb) => (nb, nb, Next::Guess),
            End::Bytes => (len, len, Next::Guess),
        };
        let mut window = Window::new(plan.base);
        // The first record's scan starts past a byte-order mark: read all of
        // one.
        let mark_len = if plan.base == 0 { 3 } else { 0 };
        window.read_to(s, boundary.max(mark_len))?;
        let mut saw_end = matches!(plan.end, End::Bytes);
        let mut starts = vec![plan.base];
        let mut cut = false;
        let mut from = plan.base;
        loop {
            let mut scanner = RecordScanner::new(separator);
            let scan_start = if from == 0 {
                records_start(window.slice(0, 3)) as u64
            } else {
                from
            };
            let mut at = scan_start;
            let mut ended = None;
            while at < boundary.min(window.end()) {
                match scanner.feed(window.slice(at, boundary)) {
                    Scan::Ends(i) => {
                        ended = Some(at + i as u64);
                        break;
                    }
                    Scan::More => match scanner.stray_end() {
                        Some(stray) => {
                            ended = Some(scan_start + stray);
                            break;
                        }
                        None => at = boundary.min(window.end()),
                    },
                }
            }
            if let Some(end) = ended {
                if end < boundary {
                    starts.push(end);
                    from = end;
                    continue;
                }
                // It ends right at the boundary: no record runs across.
                break;
            }
            if at < boundary {
                // The bytes ran out before the boundary: they shrank while
                // read.
                saw_end = true;
                break;
            }
            // The record runs on across the boundary, unless a quote opened
            // in it before the boundary turns out stray and ends it at that
            // quote's line.
            let stray = match plan.end {
                End::Walked { expected, .. }
                    if (starts.len() as u64) < expected =>
                {
                    scanner
                        .pending_stray_end()
                        .map(|end| scan_start + end)
                        .filter(|&end| end < boundary)
                }
                End::Walked { .. } | End::Bytes => None,
                End::Guess(nb) => read_on(
                    s,
                    &mut window,
                    &mut scanner,
                    scan_start,
                    nb,
                    &mut saw_end,
                )?,
            };
            match stray {
                Some(end) => {
                    starts.push(end);
                    from = end;
                }
                None => {
                    cut = matches!(plan.end, End::Guess(_));
                    break;
                }
            }
        }
        if let End::Walked {
            then: Some(then), ..
        } = plan.end
            && starts.last().is_some_and(|&last| last < then)
        {
            starts.push(then);
        }
        Ok(Interval {
            k: plan.k,
            base: plan.base,
            base_records: plan.base_records,
            next_base,
            starts,
            cut,
            stamp: Stamp {
                generation,
                walked_base: plan.base_records.is_some(),
                next,
                // An interval ended by the walk's end holds only for bytes as
                // long as they were: more bytes may carry its last record on,
                // and a later walk end at the same mark would describe it
                // alike.
                len: (saw_end || next == Next::WalkEnd).then_some(len),
            },
            used: 0,
        })
    }
}

/// With the scan at the guessed base `nb` inside a record that a quote opened
/// before it may yet end before it (the quote turning out stray), reads on
/// until the quote is decided: where the record ends, when it does so before
/// `nb`.
fn read_on<S: ByteSource + ?Sized>(
    s: &S,
    window: &mut Window,
    scanner: &mut RecordScanner,
    scan_start: u64,
    nb: u64,
    saw_end: &mut bool,
) -> io::Result<Option<u64>> {
    let before_nb = |scanner: &RecordScanner| {
        scanner
            .pending_stray_end()
            .is_some_and(|end| scan_start + end < nb)
    };
    if !before_nb(scanner) {
        return Ok(None);
    }
    let mut at = nb;
    loop {
        if at == window.end() {
            window.read_to(s, at + READ_ON)?;
            if at == window.end() {
                // The bytes end with the quote open: it is not stray.
                *saw_end = true;
                return Ok(None);
            }
        }
        let to = window.end();
        match scanner.feed(window.slice(at, to)) {
            // The record ends past the guess.
            Scan::Ends(_) => return Ok(None),
            Scan::More => {
                if let Some(stray) = scanner.stray_end() {
                    return Ok(Some(scan_start + stray));
                }
                if !before_nb(scanner) {
                    // The quote closed.
                    return Ok(None);
                }
                at = to;
            }
        }
    }
}
