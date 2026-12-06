//! Records found in a file or a stream without reading it whole: a walk
//! through the bytes marks where records start and counts them, and moving
//! from record to record reads an interval of bytes at most, guessing where
//! the walk hasn't been yet and knowing where it has.

use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use csvwalker::scan::{RecordScanner, STRAY_QUOTE, Scan, records_start};
use csvwalker::{
    ByteSource, CsvWalker, DEFAULT_STRIDE, FileSource, RecordRange,
    Separator, WalkEnd, WalkStop,
};
use proptest::prelude::*;

/// Copies the bytes of `bytes` at `offset` into `buf`; how many.
fn copy(bytes: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let at = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    let n = buf.len().min(bytes.len() - at);
    buf[..n].copy_from_slice(&bytes[at..at + n]);
    n
}

/// Bytes in memory that count the bytes read from them: by readers
/// (`read_at`) and by the walk (`read_bulk`).
struct Probe {
    bytes: RwLock<Vec<u8>>,
    cached: AtomicU64,
    bulk: AtomicU64,
}

impl Probe {
    fn new(bytes: Vec<u8>) -> Probe {
        Probe {
            bytes: RwLock::new(bytes),
            cached: AtomicU64::new(0),
            bulk: AtomicU64::new(0),
        }
    }

    /// The bytes read either way since the last count, counting afresh.
    fn take_read(&self) -> u64 {
        self.cached.swap(0, Ordering::SeqCst)
            + self.bulk.swap(0, Ordering::SeqCst)
    }

    /// Puts `bytes` in place of the bytes held.
    fn set(&self, bytes: Vec<u8>) {
        *self.bytes.write().unwrap() = bytes;
    }
}

impl ByteSource for Probe {
    fn len(&self) -> u64 {
        self.bytes.read().unwrap().len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = copy(&self.bytes.read().unwrap(), offset, buf);
        self.cached.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = copy(&self.bytes.read().unwrap(), offset, buf);
        self.bulk.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }
}

/// Bytes whose reads reaching past `from` fail, or panic; counting the bytes
/// read.
struct Failing {
    bytes: Vec<u8>,
    from: AtomicU64,
    panics: bool,
    read: AtomicU64,
}

impl ByteSource for Failing {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset + buf.len() as u64 > self.from.load(Ordering::SeqCst) {
            assert!(!self.panics, "the source blew up");
            return Err(io::Error::other("the disk went away"));
        }
        let n = copy(&self.bytes, offset, buf);
        self.read.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }
}

/// Rows `000001,plain text,1` and on, numbered by `numbers`, one a line.
fn rows(numbers: std::ops::Range<u32>) -> Vec<u8> {
    numbers
        .flat_map(|n| format!("{n:06},plain text,{n}\n").into_bytes())
        .collect()
}

/// The records of `bytes` as one scanner pass finds them from their start
/// (past a byte-order mark), starting over where a stray quote ended a
/// record.
struct Parsed {
    /// Where each record starts: the first at 0, though its scan starts past
    /// a byte-order mark.
    starts: Vec<u64>,
    /// Whether the last record runs to the end of the bytes without a
    /// terminator.
    open: bool,
}

fn parsed(bytes: &[u8], separator: Separator) -> Parsed {
    let mut starts = Vec::new();
    if bytes.is_empty() {
        return Parsed {
            starts,
            open: false,
        };
    }
    starts.push(0);
    let mut scanner = RecordScanner::new(separator);
    let mut from = records_start(bytes);
    let mut at = from;
    loop {
        let end = match scanner.feed(&bytes[at..]) {
            Scan::Ends(i) => at + i,
            Scan::More => match scanner.stray_end() {
                Some(stray) => {
                    scanner.finish();
                    from + usize::try_from(stray).unwrap()
                }
                None => return Parsed { starts, open: true },
            },
        };
        if end == bytes.len() {
            return Parsed {
                starts,
                open: false,
            };
        }
        starts.push(end as u64);
        from = end;
        at = end;
    }
}

/// The lines of `bytes`: its line ends, and one more for a last line without
/// one.
fn lines_of(bytes: &[u8]) -> u64 {
    let ends = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
    ends + u64::from(bytes.last().is_some_and(|&b| b != b'\n'))
}

/// Where the record `bytes[start..end]` ends without its line end (LF or
/// CRLF).
fn content_end(bytes: &[u8], start: u64, end: u64) -> u64 {
    let record = &bytes[start as usize..end as usize];
    let body = record
        .strip_suffix(b"\n")
        .map_or(record, |r| r.strip_suffix(b"\r").unwrap_or(r));
    start + body.len() as u64
}

/// The records of `source` split by `separator`, marked and guessed every
/// `stride` bytes.
fn walker<S: ByteSource>(
    source: S,
    separator: Separator,
    stride: u64,
) -> CsvWalker<S> {
    CsvWalker::new(source, separator).with_stride(stride)
}

/// Where a record lies, all said: start, content end, end, and whether it is
/// guessed.
fn spot(range: RecordRange) -> (u64, u64, u64, bool) {
    (range.start, range.content_end, range.end, range.guessed)
}

/// What a walk counted at the end of the bytes: their length, the records,
/// the lines, and where a last record left open starts.
fn counted(end: WalkEnd) -> (u64, u64, u64, Option<u64>) {
    (end.len, end.records, end.lines, end.open)
}

/// Every record start from the first on, by stepping forward.
fn forward<S: ByteSource>(walker: &CsvWalker<S>) -> Vec<u64> {
    let len = walker.source().len();
    let mut starts = Vec::new();
    let mut at = (len > 0).then_some(0);
    while let Some(start) = at {
        assert!(
            starts.last().is_none_or(|&last| last < start),
            "steps go forward: {start} after {starts:?}"
        );
        assert!(start < len, "a record starts within the bytes");
        starts.push(start);
        at = walker.next(start).unwrap();
    }
    starts
}

/// Every record start from the last back, by stepping back, in order.
fn backward<S: ByteSource>(walker: &CsvWalker<S>) -> Vec<u64> {
    let mut starts = Vec::new();
    let mut at = walker.last().unwrap();
    while let Some(start) = at {
        starts.push(start);
        at = walker.prev(start).unwrap();
    }
    starts.reverse();
    starts
}

/// Walks all of the walker's source to the end.
fn walked<S: ByteSource>(walker: &CsvWalker<S>) {
    let stop = walker.walk(&AtomicBool::new(false), |_| {});
    assert_eq!(stop.unwrap(), WalkStop::Ended);
}

/// The line `walker` says some of the record `starts` of `bytes` lie on, and
/// the line each does: the first start at or after each multiple of the
/// stride, where the walk's mark is, and some between.
fn lines<S: ByteSource>(
    walker: &CsvWalker<S>,
    bytes: &[u8],
    starts: &[u64],
) -> (Vec<Option<u64>>, Vec<Option<u64>>) {
    let stride = walker.stride();
    let marked = (0..=bytes.len() as u64 / stride).filter_map(|k| {
        starts
            .get(starts.partition_point(|&s| s < k * stride))
            .copied()
    });
    let some = starts.iter().copied().step_by((starts.len() / 64).max(1));
    let mut chosen: Vec<u64> = marked.chain(some).collect();
    chosen.sort_unstable();
    chosen.dedup();
    let said = chosen.iter().map(|&s| walker.line_of(s).unwrap()).collect();
    let mut line = 1;
    let mut counted = 0;
    let lines = chosen
        .iter()
        .map(|&s| {
            let s = s as usize;
            line += bytes[counted..s].iter().filter(|&&b| b == b'\n').count()
                as u64;
            counted = s;
            Some(line)
        })
        .collect();
    (said, lines)
}

/// A part of a generated file.
#[derive(Clone, Debug)]
enum Part {
    /// Records written the RFC 4180 way: each cell's text and whether to
    /// quote it anyway, and whether the record ends with CRLF.
    Table(Vec<(Vec<(String, bool)>, bool)>),
    /// Any of the bytes that matter to records, in any order.
    Raw(Vec<u8>),
    /// A quote opened at a cell's start, over lines of plain rows: `held`
    /// bytes, then closed or not.
    LongQuote { held: usize, closed: bool },
}

fn cell() -> impl Strategy<Value = (String, bool)> {
    let piece = prop_oneof![
        "[a-z0-9 ]{1,4}",
        Just("\"".to_owned()),
        Just("\"\"".to_owned()),
        Just(",".to_owned()),
        Just(";".to_owned()),
        Just("\t".to_owned()),
        Just("|".to_owned()),
        Just("\n".to_owned()),
        Just("\r\n".to_owned()),
        Just("\r".to_owned()),
        Just("é".to_owned()),
    ];
    (
        prop::collection::vec(piece, 0..5).prop_map(|pieces| pieces.concat()),
        any::<bool>(),
    )
}

fn part() -> impl Strategy<Value = Part> {
    prop_oneof![
        8 => prop::collection::vec(
            (prop::collection::vec(cell(), 1..5), any::<bool>()),
            1..8,
        )
        .prop_map(Part::Table),
        3 => prop::collection::vec(
            prop::sample::select(vec![
                b'"', b',', b';', b'\t', b'|', b'\n', b'\r', b'a', 0xc3, 0xa9,
            ]),
            1..80,
        )
        .prop_map(Part::Raw),
        1 => (
            STRAY_QUOTE as usize - 2..STRAY_QUOTE as usize + 3,
            any::<bool>(),
        )
            .prop_map(|(held, closed)| Part::LongQuote { held, closed }),
    ]
}

/// A generated file: its bytes and separator.
fn file() -> impl Strategy<Value = (Vec<u8>, Separator)> {
    (
        prop::sample::select(vec![
            Separator::COMMA,
            Separator::SEMICOLON,
            Separator::TAB,
            Separator::PIPE,
        ]),
        any::<bool>(),
        prop::collection::vec(part(), 0..6),
        any::<bool>(),
    )
        .prop_map(|(separator, bom, parts, last_line_end)| {
            let mut bytes = Vec::new();
            if bom {
                bytes.extend_from_slice(b"\xef\xbb\xbf");
            }
            for part in parts {
                write_part(&mut bytes, separator, &part);
            }
            if !last_line_end && bytes.ends_with(b"\n") {
                bytes.pop();
            }
            (bytes, separator)
        })
}

fn write_part(bytes: &mut Vec<u8>, separator: Separator, part: &Part) {
    let separator = separator.get();
    match part {
        Part::Table(records) => {
            for (cells, crlf) in records {
                for (i, (text, quote_anyway)) in cells.iter().enumerate() {
                    if i > 0 {
                        bytes.push(separator);
                    }
                    let needs_quotes = text.bytes().any(|b| {
                        matches!(b, b'"' | b'\n' | b'\r') || b == separator
                    });
                    if needs_quotes || *quote_anyway {
                        bytes.push(b'"');
                        bytes.extend_from_slice(
                            text.replace('"', "\"\"").as_bytes(),
                        );
                        bytes.push(b'"');
                    } else {
                        bytes.extend_from_slice(text.as_bytes());
                    }
                }
                bytes.extend_from_slice(if *crlf { b"\r\n" } else { b"\n" });
            }
        }
        Part::Raw(raw) => bytes.extend_from_slice(raw),
        Part::LongQuote { held, closed } => {
            bytes.push(b'q');
            bytes.push(separator);
            bytes.push(b'"');
            let mut text = Vec::new();
            let mut n = 0;
            while text.len() < *held {
                text.extend_from_slice(
                    format!("held row {n}{}x\n", char::from(separator))
                        .as_bytes(),
                );
                n += 1;
            }
            text.truncate(*held);
            bytes.extend_from_slice(&text);
            if *closed {
                bytes.push(b'"');
            }
            bytes.push(separator);
            bytes.extend_from_slice(b"end\n");
        }
    }
}

fn stride() -> impl Strategy<Value = u64> {
    prop_oneof![
        4 => 1u64..96,
        1 => Just(4096),
        1 => Just(DEFAULT_STRIDE),
    ]
}

proptest! {
    #[test]
    fn walked_records_are_a_whole_parse(
        (bytes, separator) in file(),
        stride in stride(),
    ) {
        let walker = walker(Probe::new(bytes.clone()), separator, stride);
        // Stepped through on guesses first: what is kept of them gives way to
        // the walk.
        forward(&walker);
        // It says how far it got, never going back, and last that it got to
        // the end.
        let len = bytes.len() as u64;
        let mut told = Vec::new();
        let stop = walker
            .walk(&AtomicBool::new(false), |progress| told.push(progress));
        prop_assert_eq!(stop.unwrap(), WalkStop::Ended);
        prop_assert!(
            told.windows(2).all(|two| two[0].upto <= two[1].upto),
            "{:?}",
            told
        );
        prop_assert_eq!(
            told.last().map(|p| (p.upto, p.len)),
            Some((len, len))
        );
        let expected = parsed(&bytes, separator);
        let count = expected.starts.len() as u64;
        let open = expected.open.then(|| *expected.starts.last().unwrap());
        prop_assert_eq!(
            walker.walk_end().map(counted),
            Some((len, count, lines_of(&bytes), open))
        );
        // Known for sure up to the end, or to a last record left open.
        let sure = open.unwrap_or(len);
        prop_assert_eq!(walker.walked_upto(), sure);
        prop_assert_eq!(walker.unwalked(), 0);

        // Every byte lies in the record `start_of` names, from the end back.
        let step = usize::try_from(len / 4096).unwrap().max(1);
        for byte in (0..len).rev().step_by(step) {
            let holding = expected.starts
                [expected.starts.partition_point(|&s| s <= byte) - 1];
            prop_assert_eq!(
                walker.start_of(byte).unwrap(),
                holding,
                "byte {}",
                byte
            );
        }
        prop_assert_eq!(&forward(&walker), &expected.starts);
        prop_assert_eq!(&backward(&walker), &expected.starts);
        let mut record = Vec::new();
        for (n, &start) in expected.starts.iter().enumerate() {
            let end = expected.starts.get(n + 1).copied().unwrap_or(len);
            prop_assert_eq!(walker.number(start).unwrap(), Some(n as u64));
            prop_assert_eq!(walker.nth(n as u64).unwrap(), Some(start));
            let range = (start, content_end(&bytes, start, end), end, false);
            prop_assert_eq!(spot(walker.range(start).unwrap()), range);
            // Its bytes as they are, but for a byte-order mark before the
            // first.
            prop_assert_eq!(
                spot(walker.read_record(start, &mut record).unwrap()),
                range
            );
            let from = if start == 0 {
                records_start(&bytes) as u64
            } else {
                start
            };
            prop_assert_eq!(&record[..], &bytes[from as usize..end as usize]);
        }
        prop_assert_eq!(walker.nth(count).unwrap(), None);

        // The line records start on, and after a last line end the line past
        // it; nothing past where the walk is sure of.
        let (said, lines) = self::lines(&walker, &bytes, &expected.starts);
        prop_assert_eq!(said, lines);
        if open.is_none() {
            let after =
                bytes.iter().filter(|&&b| b == b'\n').count() as u64 + 1;
            prop_assert_eq!(walker.line_of(len).unwrap(), Some(after));
        }
        prop_assert_eq!(walker.line_of(sure + 1).unwrap(), None);
    }

    #[test]
    fn a_file_growing_while_it_is_walked_steps_as_a_whole_parse(
        (bytes, separator) in file(),
        stride in stride(),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 1..4),
    ) {
        // The lengths the file has as it grows, the last its whole.
        let mut lengths: Vec<usize> =
            cuts.iter().map(|c| c.index(bytes.len() + 1)).collect();
        lengths.push(bytes.len());
        lengths.sort_unstable();
        lengths.dedup();
        // One walker throughout, as a document keeps one.
        let walker = walker(
            Probe::new(bytes[..lengths[0]].to_vec()),
            separator,
            stride,
        );
        // What each walk said is known for sure, and the record starts before
        // it then.
        let mut said = Vec::new();
        for (stage, &length) in lengths.iter().enumerate() {
            let prefix = &bytes[..length];
            let truth = parsed(prefix, separator).starts;
            if stage > 0 {
                walker.source().set(prefix.to_vec());
                // Before the walk goes on: steps agree both ways, and the
                // records before where the last walk got are the true ones,
                // numbered.
                let blocks = forward(&walker);
                prop_assert_eq!(&backward(&walker), &blocks);
                let sure = walker.walked_upto();
                let known: Vec<u64> =
                    truth.iter().copied().filter(|&s| s < sure).collect();
                let stepped: Vec<u64> =
                    blocks.iter().copied().filter(|&s| s < sure).collect();
                prop_assert_eq!(&stepped, &known);
                for (n, &start) in known.iter().enumerate() {
                    prop_assert_eq!(
                        walker.number(start).unwrap(),
                        Some(n as u64)
                    );
                    prop_assert_eq!(
                        walker.nth(n as u64).unwrap(),
                        Some(start)
                    );
                }
            }
            walked(&walker);
            prop_assert_eq!(&forward(&walker), &truth);
            prop_assert_eq!(&backward(&walker), &truth);
            // What it found is what a walk of the prefix all at once finds.
            let fresh =
                self::walker(Probe::new(prefix.to_vec()), separator, stride);
            walked(&fresh);
            prop_assert_eq!(walker.walk_end(), fresh.walk_end());
            let (found, lines) = lines(&walker, prefix, &truth);
            prop_assert_eq!(found, lines);
            let upto = walker.walked_upto();
            said.push((
                upto,
                truth.into_iter().filter(|&s| s < upto).collect::<Vec<_>>(),
            ));
        }
        // No record start before what a walk said is known moved as the file
        // grew.
        let whole = parsed(&bytes, separator).starts;
        for (upto, starts) in said {
            let now: Vec<u64> =
                whole.iter().copied().filter(|&s| s < upto).collect();
            prop_assert_eq!(now, starts, "before {}", upto);
        }
    }

    #[test]
    fn guesses_agree_both_ways(
        (bytes, separator) in file(),
        stride in 1u64..64,
    ) {
        let walker = walker(Probe::new(bytes.clone()), separator, stride);
        let len = bytes.len() as u64;
        let blocks = forward(&walker);
        prop_assert_eq!(blocks.first().copied(), (len > 0).then_some(0));
        prop_assert_eq!(walker.last().unwrap(), blocks.last().copied());
        prop_assert_eq!(walker.prev(0).unwrap(), None);
        for (n, &block) in blocks.iter().enumerate() {
            let end = blocks.get(n + 1).copied().unwrap_or(len);
            if n > 0 {
                // `next` led here from the block before, and `prev` leads
                // back.
                prop_assert_eq!(
                    walker.prev(block).unwrap(),
                    Some(blocks[n - 1])
                );
            }
            let range = walker.range(block).unwrap();
            prop_assert_eq!((range.start, range.end), (block, end));
            prop_assert_eq!(
                range.content_end,
                content_end(&bytes, block, end)
            );
            // A number, when known, counts the blocks before.
            let number = walker.number(block).unwrap();
            prop_assert!(
                number.is_none_or(|number| number == n as u64),
                "{:?} for block {}",
                number,
                n
            );
        }
        prop_assert_eq!(walker.number(0).unwrap(), (len > 0).then_some(0));
        // Every byte lies in the block `start_of` names.
        let step = usize::try_from(len / 4096).unwrap().max(1);
        let bytes_to_try = (0..len)
            .step_by(step)
            .chain(
                blocks.iter().flat_map(|&b| [b.saturating_sub(1), b, b + 1]),
            )
            .filter(|&b| b < len);
        for byte in bytes_to_try {
            let holding = blocks[blocks.partition_point(|&b| b <= byte) - 1];
            prop_assert_eq!(
                walker.start_of(byte).unwrap(),
                holding,
                "byte {}",
                byte
            );
        }
    }
}

#[test]
fn a_jump_into_a_quoted_line_break_resyncs_at_the_next_terminator() {
    let stride = 256;
    // Rows, then a record whose quoted note runs over three lines, its first
    // line end the last byte before the stride: the guess there is a line
    // start inside the quotes.
    let mut bytes = b"id,note,count\n".to_vec();
    bytes.extend(rows(1..8));
    let opening = b"9,\"first line";
    let pad = stride - 1 - bytes.len() - opening.len() - b"p,,0\n".len();
    bytes.extend_from_slice(format!("p,{},0\n", "x".repeat(pad)).as_bytes());
    let quoted = bytes.len() as u64;
    bytes.extend_from_slice(opening);
    bytes.push(b'\n');
    assert_eq!(bytes.len(), stride);
    bytes.extend_from_slice(b"second line\nthird line\",9\n");
    let after = bytes.len() as u64;
    bytes.extend(rows(10..20));
    let truth = parsed(&bytes, Separator::COMMA).starts;
    assert!(truth.contains(&quoted) && truth.contains(&after));
    assert!(!truth.iter().any(|&s| s > quoted && s < after));

    let stride = stride as u64;
    let walker = walker(Probe::new(bytes.clone()), Separator::COMMA, stride);
    // Jumping into the second line of the note lands in a fragment: the scan
    // from the guess takes the line for a record, and the closing quote for a
    // quote in the middle of a cell.
    assert_eq!(walker.start_of(stride + 3).unwrap(), stride);
    let fragment = walker.range(stride).unwrap();
    assert_eq!(spot(fragment), (stride, stride + 11, stride + 12, true));
    assert_eq!(
        walker.next(stride).unwrap(),
        Some(stride + 12),
        "the third line is a fragment too"
    );
    assert_eq!(
        walker.next(stride + 12).unwrap(),
        Some(after),
        "the terminator after the closing quote ends it"
    );
    // From there on the guessed blocks are the true records.
    let mut at = Some(after);
    let mut found = Vec::new();
    while let Some(start) = at {
        found.push(start);
        at = walker.next(start).unwrap();
    }
    assert_eq!(
        found,
        truth[truth.iter().position(|&s| s == after).unwrap()..]
    );
    // The record before the guess is cut there.
    assert_eq!(walker.prev(stride).unwrap(), Some(quoted));
    let cut = walker.range(quoted).unwrap();
    assert_eq!((cut.end, cut.guessed), (stride, true));

    // Once the walk has passed, the fragments are gone.
    walked(&walker);
    assert_eq!(walker.start_of(stride + 3).unwrap(), quoted);
    assert_eq!(
        spot(walker.range(quoted).unwrap()),
        (quoted, after - 1, after, false)
    );
    assert_eq!(forward(&walker), truth);
}

#[test]
fn reads_stay_bounded() {
    let stride = DEFAULT_STRIDE;
    /// A walker of `store` that has kept nothing it read yet; walked to the
    /// end when `walk`, what that read not counted.
    fn fresh(store: &Probe, walk: bool) -> CsvWalker<&Probe> {
        let walker = walker(store, Separator::COMMA, DEFAULT_STRIDE);
        if walk {
            walked(&walker);
        }
        store.take_read();
        walker
    }

    // A quote opened just before the third multiple of the stride, on a line
    // that ends before it, and left open: telling whether it is stray takes
    // reading on past the guess there. Then the same quote closed 10 KB on:
    // the record runs across the guess, and is cut there.
    for closes in [false, true] {
        let mut bytes = Vec::new();
        let mut n = 0;
        while bytes.len() < 3 * stride as usize - 60 {
            bytes.extend(rows(n..n + 1));
            n += 1;
        }
        let quote = bytes.len() as u64;
        bytes.extend_from_slice(b"x,\"a note\n");
        let held = if closes {
            10_000
        } else {
            STRAY_QUOTE as usize + 1000
        };
        while bytes.len() < quote as usize + held {
            bytes.extend_from_slice(b"inside the note,still\n");
        }
        if closes {
            bytes.extend_from_slice(b"\",end\n");
        }
        bytes.extend(rows(0..5000));
        let truth = parsed(&bytes, Separator::COMMA).starts;
        assert!(truth.contains(&quote));
        assert!(quote + 10 < 3 * stride && quote + 100 > 3 * stride);
        // The first line start at or after the multiple: where the guess is.
        let guess = (3 * stride..)
            .find(|&p| bytes[p as usize - 1] == b'\n')
            .unwrap();
        let store = Probe::new(bytes);

        for byte in [
            3 * stride - 20,
            3 * stride + 100,
            2 * stride + 5,
            4 * stride,
        ] {
            let start = fresh(&store, false).start_of(byte).unwrap();
            let read = store.take_read();
            assert!(
                read <= stride + STRAY_QUOTE + 2 * stride,
                "start_of({byte}) read {read} bytes"
            );
            if byte < 3 * stride {
                assert_eq!(
                    start,
                    truth[truth.partition_point(|&s| s <= byte) - 1]
                );
            }
        }
        let range = fresh(&store, false).range(quote).unwrap();
        if closes {
            assert_eq!(
                (range.end, range.guessed),
                (guess, true),
                "the record is cut at the guess"
            );
        } else {
            assert_eq!(
                range.end,
                quote + 10,
                "the stray quote's record is its line"
            );
        }
    }

    // A record of 4 MiB: quoted cells over many lines each. Once walked,
    // stepping over it reads a stride at most, either way.
    let mut bytes = rows(0..5000);
    let big = bytes.len() as u64;
    bytes.extend_from_slice(b"big");
    while bytes.len() < big as usize + (4 << 20) {
        bytes.extend_from_slice(b",\"");
        for _ in 0..20 {
            bytes.extend_from_slice(b"a line of a long cell, with commas,\n");
        }
        bytes.push(b'"');
    }
    bytes.push(b'\n');
    let after = bytes.len() as u64;
    bytes.extend(rows(5000..10_000));
    let len = bytes.len() as u64;
    let outside = len - (after - big);
    let store = Probe::new(bytes.clone());
    assert_eq!(fresh(&store, true).next(big).unwrap(), Some(after));
    let read = store.take_read();
    assert!(read <= stride, "next over the record read {read} bytes");
    assert_eq!(fresh(&store, true).prev(after).unwrap(), Some(big));
    let read = store.take_read();
    assert!(read <= stride, "prev over the record read {read} bytes");

    // Stepping through every record reads each interval once: the bytes
    // outside the big record, and a stride around each of its ends.
    let walker = fresh(&store, true);
    let truth = parsed(&bytes, Separator::COMMA).starts;
    assert_eq!(forward(&walker), truth);
    let read = store.take_read();
    assert!(
        read <= outside + 2 * stride,
        "stepping forward read {read} bytes"
    );
    assert_eq!(backward(&walker), truth);
    let read = store.take_read();
    assert!(
        read <= outside + 2 * stride,
        "stepping back read {read} bytes"
    );
    // Steps within an interval already read are binary searches.
    let middle = truth[truth
        .partition_point(|&s| s < (after / stride + 2) * stride + 1000)];
    let mut at = walker.next(middle).unwrap().unwrap();
    store.take_read();
    for _ in 0..10 {
        let next = walker.next(at).unwrap().unwrap();
        assert_eq!(walker.prev(next).unwrap(), Some(at));
        at = next;
    }
    assert_eq!(
        store.take_read(),
        0,
        "steps within an interval read nothing"
    );

    // Without a walk, the same: every interval is read about once.
    let starts = forward(&fresh(&store, false));
    assert_eq!(starts[..5000], truth[..5000]);
    let read = store.take_read();
    assert!(
        read <= 2 * len,
        "stepping forward on guesses read {read} bytes"
    );
}

#[test]
fn a_walk_that_cant_read_keeps_what_it_found_and_the_next_goes_on_from_there()
{
    let bytes = rows(0..150_000);
    let truth = parsed(&bytes, Separator::COMMA).starts;
    for panics in [false, true] {
        let walker = walker(
            Failing {
                bytes: bytes.clone(),
                from: AtomicU64::new(2 << 20),
                panics,
                read: AtomicU64::new(0),
            },
            Separator::COMMA,
            DEFAULT_STRIDE,
        );
        let failed = catch_unwind(AssertUnwindSafe(|| {
            walker.walk(&AtomicBool::new(false), |_| {})
        }));
        match failed {
            // A read error is the source's own; a panic unwinds through the
            // walk.
            Ok(Err(e)) if !panics => {
                assert_eq!(e.to_string(), "the disk went away")
            }
            Err(_) if panics => {}
            other => panic!(
                "{:?}",
                other.map(|walked| walked.map_err(|e| e.kind()))
            ),
        }
        // What was walked before stays.
        let upto = walker.walked_upto();
        assert!(upto > DEFAULT_STRIDE);
        assert_eq!(walker.walk_end(), None);

        // Once the bytes read again, the records before are known, and the
        // next walk reads on from where that one got.
        let source = walker.source();
        source.from.store(u64::MAX, Ordering::SeqCst);
        let before = truth.partition_point(|&s| s < upto) as u64;
        assert_eq!(walker.number(upto).unwrap(), Some(before));
        source.read.store(0, Ordering::SeqCst);
        walked(&walker);
        assert_eq!(
            source.read.load(Ordering::SeqCst),
            bytes.len() as u64 - upto
        );
        assert_eq!(
            walker.walk_end().map(|e| e.records),
            Some(truth.len() as u64)
        );
    }
}

#[test]
fn a_file_reads_as_its_bytes_in_memory_do() {
    // A byte-order mark before a quoted cell, a quoted line break, and a
    // quote left open on a line of its own, over a few strides.
    let mut bytes = b"\xef\xbb\xbf\"id\",note,count\n".to_vec();
    bytes.extend(rows(0..4000));
    bytes.extend_from_slice(b"x,\"a note\nover two lines\",1\n");
    bytes.extend_from_slice(b"y,\"left open,2\n");
    bytes.extend(rows(4000..9000));
    let truth = parsed(&bytes, Separator::COMMA).starts;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    std::fs::write(&path, &bytes).unwrap();

    let file = walker(
        FileSource::open(&path).unwrap(),
        Separator::COMMA,
        DEFAULT_STRIDE,
    );
    let in_memory = walker(bytes.clone(), Separator::COMMA, DEFAULT_STRIDE);
    let borrowed = walker(&bytes[..], Separator::COMMA, DEFAULT_STRIDE);
    // Records guessed in the middle before any walk, then all of them walked.
    let middle = bytes.len() as u64 / 2;
    let guessed = in_memory.start_of(middle).unwrap();
    assert!(in_memory.range(guessed).unwrap().guessed);
    assert_eq!(file.start_of(middle).unwrap(), guessed);
    assert_eq!(borrowed.start_of(middle).unwrap(), guessed);
    walked(&in_memory);
    walked(&borrowed);
    // The file's length is taken when it is opened: bytes written to it later
    // are not read.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"z,after\n")
        .unwrap();
    assert_eq!(file.source().len(), bytes.len() as u64);
    walked(&file);
    assert_eq!(file.walk_end(), in_memory.walk_end());
    assert_eq!(borrowed.walk_end(), in_memory.walk_end());
    assert_eq!(forward(&file), truth);
    let (mut from_file, mut from_memory) = (Vec::new(), Vec::new());
    for &start in &truth {
        assert_eq!(
            spot(file.read_record(start, &mut from_file).unwrap()),
            spot(in_memory.read_record(start, &mut from_memory).unwrap())
        );
        assert_eq!(from_file, from_memory);
    }
    // The first record without its byte-order mark, the open quote's ended by
    // its line.
    in_memory.read_record(0, &mut from_memory).unwrap();
    assert_eq!(from_memory, b"\"id\",note,count\n");
    let open = truth[truth.len() - 5001];
    in_memory.read_record(open, &mut from_memory).unwrap();
    assert_eq!(from_memory, b"y,\"left open,2\n");
}

/// What a walk held back by a [`Held`] source does.
#[derive(Debug, PartialEq, Eq)]
enum Behind {
    /// It waits to read.
    Waiting,
    /// It ended.
    Done,
}

/// Bytes whose reads from the thread named `behind` wait until the test lets
/// each through, saying so first.
struct Held {
    bytes: Vec<u8>,
    heard: Mutex<mpsc::Sender<Behind>>,
    through: Mutex<mpsc::Receiver<()>>,
}

impl ByteSource for Held {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if std::thread::current().name() == Some("behind") {
            let _ = self.heard.lock().unwrap().send(Behind::Waiting);
            // Every read goes through once the test lets go.
            let _ = self.through.lock().unwrap().recv();
        }
        Ok(copy(&self.bytes, offset, buf))
    }
}

#[test]
fn a_walk_behind_another_takes_back_nothing_it_found() {
    // Rows walked to the end by the other walk, where the walk behind would
    // move where the walker got back and take back the end; one record open
    // to the end, where it would take back the end alone; and rows the other
    // walk stopped in after two megabytes, where it would move where the
    // walker got back. A stride longer than the bytes leaves either walk with
    // no mark to find.
    let mut open = b"x,\"".to_vec();
    open.resize(3 << 20, b'y');
    for (bytes, other_stops) in [
        (rows(0..140_000), false),
        (open, false),
        (rows(0..140_000), true),
    ] {
        let (heard_tx, heard) = mpsc::channel();
        let (through, through_rx) = mpsc::channel();
        let held = Held {
            bytes,
            heard: Mutex::new(heard_tx.clone()),
            through: Mutex::new(through_rx),
        };
        let walker = Arc::new(
            walker(held, Separator::COMMA, 4 << 20)
                .with_report_interval(Duration::ZERO),
        );
        let behind = {
            let walker = Arc::clone(&walker);
            std::thread::Builder::new()
                .name("behind".to_owned())
                .spawn(move || {
                    let stop = walker.walk(&AtomicBool::new(false), |_| {});
                    assert_eq!(stop.unwrap(), WalkStop::Overtaken);
                    let _ = heard_tx.send(Behind::Done);
                })
                .unwrap()
        };
        // The walk behind has started and waits for its first piece; another
        // gets further.
        assert_eq!(heard.recv().unwrap(), Behind::Waiting);
        let stop = AtomicBool::new(false);
        let reports = AtomicU64::new(0);
        let stopped = walker
            .walk(&stop, |_| {
                if other_stops && reports.fetch_add(1, Ordering::SeqCst) == 1
                {
                    stop.store(true, Ordering::SeqCst);
                }
            })
            .unwrap();
        let expected = if other_stops {
            WalkStop::Cancelled
        } else {
            WalkStop::Ended
        };
        assert_eq!(stopped, expected);
        let (upto, ended) = (walker.walked_upto(), walker.walk_end());
        assert!(upto > 1 << 20 || ended.is_some());
        // Its first piece read, the walk behind finds it is behind.
        through.send(()).unwrap();
        heard.recv().unwrap();
        assert_eq!((walker.walked_upto(), walker.walk_end()), (upto, ended));
        drop(through);
        behind.join().unwrap();
        assert_eq!((walker.walked_upto(), walker.walk_end()), (upto, ended));
    }
}

#[test]
fn a_reset_forgets_the_records_and_a_walk_under_way_keeps_nothing() {
    // A first record megabytes long: the walk has found no mark when the
    // reset comes, in its first report. Its next read then fails, as a read
    // of bytes that are no more may.
    let mut bytes = vec![b'x'; 2 << 20];
    bytes.push(b'\n');
    bytes.extend(rows(0..150_000));
    let failing = Failing {
        bytes: bytes.clone(),
        from: AtomicU64::new(u64::MAX),
        panics: false,
        read: AtomicU64::new(0),
    };
    let walker = walker(failing, Separator::COMMA, DEFAULT_STRIDE);
    let generation = walker.generation();
    let mut told = Vec::new();
    let stop = walker.walk(&AtomicBool::new(false), |progress| {
        if told.is_empty() {
            walker.reset();
            walker.source().from.store(0, Ordering::SeqCst);
        }
        told.push(progress);
    });
    // Nothing more is told, the failure neither.
    assert_eq!(stop.unwrap(), WalkStop::Overtaken);
    assert_eq!(told.len(), 1);
    walker.source().from.store(u64::MAX, Ordering::SeqCst);
    assert_ne!(walker.generation(), generation);
    assert_eq!((walker.walked_upto(), walker.walk_end()), (0, None));
    assert_eq!(walker.number(1 << 20).unwrap(), None);
    // The next walk goes through the bytes from their start.
    walked(&walker);
    let before = parsed(&bytes, Separator::COMMA).starts;
    assert_eq!(walker.next(0).unwrap(), Some(before[1]));
    assert_eq!(walker.walk_end().unwrap().records, before.len() as u64);

    // Walked to the end and stepped through, then the file is written anew,
    // shorter, and walked again: what was known of the bytes before is of no
    // use.
    let walker =
        self::walker(Probe::new(bytes), Separator::COMMA, DEFAULT_STRIDE);
    walked(&walker);
    assert_eq!(walker.next(0).unwrap(), Some(before[1]));
    let mut shorter = b"a,\"b\nc\"\n".to_vec();
    shorter.extend(rows(0..100_000));
    walker.source().set(shorter.clone());
    walker.reset();
    walked(&walker);
    let truth = parsed(&shorter, Separator::COMMA).starts;
    assert_eq!(walker.next(0).unwrap(), Some(truth[1]));
    assert_eq!(walker.walk_end().unwrap().records, truth.len() as u64);
    assert_eq!(forward(&walker), truth);
}
