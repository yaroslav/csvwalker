//! Where records end and what their cells hold, a record's bytes fed in
//! pieces of any size: quotes, line breaks and separators in quotes, a stray
//! quote ending its record at its line, and which cells are numbers.

use csvwalker::scan::{RecordScanner, STRAY_QUOTE, Scan, records_start};
use csvwalker::{FieldRange, Separator, field_text, fields, is_number};
use proptest::prelude::*;
use std::path::Path;

/// A sample from `tests/fixtures/` (see `tests/sniff.rs` for how they were
/// made).
fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Where the records of `bytes` end, fed to a scanner in pieces of `piece(n)`
/// bytes for the `n`th feed, as a reader of a file or a pipe would: after a
/// record ends, what is left of the piece is fed again; after a stray quote,
/// the scan starts over where its record ended. Each end says whether a stray
/// quote made it.
fn record_ends(
    bytes: &[u8],
    separator: Separator,
    piece: impl Fn(usize) -> usize,
) -> Vec<(usize, bool)> {
    let mut ends = Vec::new();
    let mut scanner = RecordScanner::new(separator);
    let mut start = 0;
    let mut at = 0;
    let mut feeds = 0;
    while at < bytes.len() {
        let len = piece(feeds).clamp(1, bytes.len() - at);
        feeds += 1;
        match scanner.feed(&bytes[at..at + len]) {
            Scan::Ends(i) => {
                at += i;
                start = at;
                ends.push((at, false));
            }
            Scan::More => match scanner.stray_end() {
                Some(stray) => {
                    let end = scanner.finish();
                    assert_eq!(
                        end, stray,
                        "finish gives the stray quote's record end"
                    );
                    start += usize::try_from(end).unwrap();
                    at = start;
                    ends.push((at, true));
                }
                None => at += len,
            },
        }
    }
    match scanner.finish() {
        0 => {}
        last => ends.push((start + usize::try_from(last).unwrap(), false)),
    }
    ends
}

fn whole(_: usize) -> usize {
    usize::MAX
}

/// The text of each cell of a record, and whether it was quoted.
type Cells = Vec<(String, bool)>;

/// The text of each cell of `record`, and whether it was quoted.
fn cells(record: &[u8], separator: Separator) -> Cells {
    fields(record, separator)
        .map(|f| {
            let mut text = Vec::new();
            field_text(record, f, &mut text);
            (String::from_utf8(text).unwrap(), f.quoted)
        })
        .collect()
}

#[test]
fn a_stray_quote_ends_its_record_at_its_line() {
    let bytes = fixture("broken-quote.csv");
    let line_ends: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    let quote = bytes.iter().position(|&b| b == b'"').unwrap();
    assert!(
        bytes.len() - quote > 64 * 1024 + 1,
        "the sample has more than 64 KiB after its quote"
    );
    // Every line is a record: line 3's by the stray quote, the ones after as
    // usual.
    let expected: Vec<(usize, bool)> = line_ends
        .iter()
        .enumerate()
        .map(|(line, &end)| (end, line == 2))
        .collect();
    for piece in [1, 7, 4096, usize::MAX] {
        assert_eq!(
            record_ends(&bytes, Separator::COMMA, |_| piece),
            expected,
            "in pieces of {piece}"
        );
    }
    let third = &bytes[line_ends[1]..line_ends[2]];
    assert_eq!(
        cells(third, Separator::COMMA),
        [
            ("2".to_owned(), false),
            ("Bookshelf".to_owned(), false),
            ("oak finish,129.00".to_owned(), true)
        ],
        "the stray quote's cell runs to its line's end"
    );

    // A quote closed within 64 KiB keeps its lines in one record.
    let mut closed = b"id,note\n1,\"".to_vec();
    while closed.len() < 60 * 1024 {
        closed.extend_from_slice(b"a line of the note\n");
    }
    closed.extend_from_slice(b"end\"\n2,x\n");
    let note_end = closed.len() - 4;
    assert_eq!(
        record_ends(&closed, Separator::COMMA, |n| 1 + n % 5000),
        [(8, false), (note_end, false), (closed.len(), false)]
    );

    // A quote opening a cell after cells holding quotes of their text is held
    // to the bound from where it opens, also when it opens in a later piece:
    // holding just the bound it closes, holding a byte more it is stray.
    let bound = usize::try_from(STRAY_QUOTE).unwrap();
    for more in [0, 1] {
        let mut bytes = b"5'11\",6'0\",\"\n".to_vec();
        bytes.extend(vec![b'a'; bound - 1 + more]);
        bytes.extend_from_slice(b"\"\nx\n");
        let len = bytes.len();
        let expected: &[(usize, bool)] = if more == 0 {
            &[(len - 2, false), (len, false)]
        } else {
            &[(13, true), (len - 2, false), (len, false)]
        };
        for piece in [1, 7, 4096, usize::MAX] {
            assert_eq!(
                record_ends(&bytes, Separator::COMMA, |_| piece),
                expected,
                "a quote holding {more} bytes past the bound, in pieces of \
                 {piece}"
            );
        }
    }
}

/// Where the records of `bytes` end as a walk finds them, fed in pieces of
/// `piece(n)` bytes (see [`record_ends`]): the first record's scan starts
/// past a byte-order mark.
fn walked_ends(
    bytes: &[u8],
    separator: Separator,
    piece: impl Fn(usize) -> usize,
) -> Vec<(usize, bool)> {
    let skip = records_start(bytes);
    record_ends(&bytes[skip..], separator, piece)
        .into_iter()
        .map(|(end, stray)| (skip + end, stray))
        .collect()
}

/// Where a reading a byte at a time is in a record.
#[derive(Clone, Copy)]
enum Reading {
    /// At a cell's first byte: the record's first, or the one after a
    /// separator.
    CellStart,
    /// In a cell, outside quotes.
    Text,
    /// In a quoted cell whose quote is at `open`; `line_end` is just past the
    /// first line end after it, once one came.
    Quoted {
        open: usize,
        line_end: Option<usize>,
    },
    /// Right after a quote in a quoted cell.
    AfterQuote {
        open: usize,
        line_end: Option<usize>,
    },
}

/// Where the records of `bytes` end, read a byte at a time by the rules
/// alone, and whether a stray quote ended each. A quote opens a quoted cell
/// only as the cell's first byte: the record's first (past a byte-order mark
/// for the first record), or the byte after a separator; anywhere else it is
/// text. In a quoted cell `""` is a quote and anything else is text, until a
/// quote not followed by another closes it; what follows the closing quote is
/// text of the same cell. A line end outside quotes ends the record. Once a
/// line end has come in a quoted cell, the quote turns stray at the first
/// byte after it that the quote would hold past [`STRAY_QUOTE`] bytes: a byte
/// that is no quote with that many before it in the cell, or any byte with
/// more. Its record then ends just past that first line end, and the bytes
/// after are read again as records. The bytes left at the end are a last
/// record.
fn ends_by_the_rules(
    bytes: &[u8],
    separator: Separator,
) -> Vec<(usize, bool)> {
    let separator = separator.get();
    let bound = usize::try_from(STRAY_QUOTE).unwrap();
    let mut ends = Vec::new();
    let mut start = 0;
    let mut i = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let mut reading = Reading::CellStart;
    while i < bytes.len() {
        let byte = bytes[i];
        match reading {
            Reading::CellStart if byte == b'"' => {
                reading = Reading::Quoted {
                    open: i,
                    line_end: None,
                };
            }
            Reading::CellStart | Reading::Text => {
                if byte == b'\n' {
                    ends.push((i + 1, false));
                    start = i + 1;
                    reading = Reading::CellStart;
                } else if byte == separator {
                    reading = Reading::CellStart;
                } else {
                    reading = Reading::Text;
                }
            }
            Reading::Quoted { open, line_end } => {
                let held = i - open - 1;
                if let Some(end) = line_end
                    && (held > bound || (held == bound && byte != b'"'))
                {
                    ends.push((end, true));
                    start = end;
                    i = end;
                    reading = Reading::CellStart;
                    continue;
                }
                if byte == b'"' {
                    reading = Reading::AfterQuote { open, line_end };
                } else if byte == b'\n' && line_end.is_none() {
                    reading = Reading::Quoted {
                        open,
                        line_end: Some(i + 1),
                    };
                }
            }
            Reading::AfterQuote { open, line_end } => {
                if byte == b'"' {
                    reading = Reading::Quoted { open, line_end };
                } else {
                    // The quote closed the cell: this byte is text after it.
                    reading = Reading::Text;
                    continue;
                }
            }
        }
        i += 1;
    }
    if start < bytes.len() {
        ends.push((bytes.len(), false));
    }
    ends
}

/// A part of the bytes [`a_quote_opens_a_quoted_cell_only_as_its_first_byte`]
/// makes: a byte; a run of one byte about as long as a quote may hold; or a
/// quote opening a record, a line end and text up to about where the quote
/// would turn stray.
fn part() -> impl Strategy<Value = Vec<u8>> {
    let bound = usize::try_from(STRAY_QUOTE).unwrap();
    prop_oneof![
        12 => prop::sample::select(b"\",;\t|\n\ra".to_vec())
            .prop_map(|byte| vec![byte]),
        1 => (prop::sample::select(b"a,\r".to_vec()), bound - 4..=bound + 4)
            .prop_map(|(byte, n)| vec![byte; n]),
        1 => (bound - 4..=bound + 1)
            .prop_map(|n| [&b"\n\"\n"[..], &vec![b'a'; n]].concat()),
    ]
}

#[test]
fn a_quote_opens_a_quoted_cell_only_as_its_first_byte() {
    // Each record's end, as the rules give it, fed whole and with every byte
    // at a piece's edge.
    let rows: [(&str, Separator, &[u8], &[usize]); 11] = [
        (
            "after a separator",
            Separator::COMMA,
            b"a,\"b\nc\",d\ne\n",
            &[10, 12],
        ),
        (
            "after a line end",
            Separator::COMMA,
            b"a\n\"b\nc\"\n",
            &[2, 8],
        ),
        (
            "at the record's start",
            Separator::COMMA,
            b"\"a\nb\",c\n",
            &[8],
        ),
        (
            "right after a byte-order mark",
            Separator::COMMA,
            b"\xef\xbb\xbf\"a\nb\"\nc\n",
            &[9, 11],
        ),
        (
            "after a quoted cell",
            Separator::COMMA,
            b"\"a\",\"b\nc\"\n",
            &[10],
        ),
        ("mid-cell", Separator::COMMA, b"a\"b\nc\"\n", &[4, 7]),
        (
            "after another dialect's separator",
            Separator::TAB,
            b"a,\"b\nc\"\n",
            &[5, 8],
        ),
        (
            "after a closing quote's text",
            Separator::COMMA,
            b"\"a\"b\"c\nd\n",
            &[7, 9],
        ),
        (
            "after a lone CR",
            Separator::COMMA,
            b"a,\r\"b\nc\"\n",
            &[6, 9],
        ),
        (
            "after cells holding quotes of their text",
            Separator::COMMA,
            b"a\"b\",c\"d,\"e\nf\"\ng\n",
            &[15, 17],
        ),
        (
            "later in a record whose first cell holds a quote of its text",
            Separator::TAB,
            b"5'11\"\t\"a\"b\"\t\"c\td\ne\"\t\"f\"\n\"g\nh\"\n",
            &[24, 30],
        ),
    ];
    for (quote, separator, bytes, ends) in rows {
        let expected: Vec<(usize, bool)> =
            ends.iter().map(|&end| (end, false)).collect();
        assert_eq!(
            ends_by_the_rules(bytes, separator),
            expected,
            "by the rules, a quote {quote}"
        );
        for piece in [1, 2, 3, usize::MAX] {
            assert_eq!(
                walked_ends(bytes, separator, |_| piece),
                expected,
                "a quote {quote}, in pieces of {piece}"
            );
        }
    }

    // Any bytes, quotes held open past the bound among them, in pieces of any
    // size.
    proptest!(|(
        separator in separator(),
        bom in any::<bool>(),
        parts in prop::collection::vec(part(), 1..48),
        pieces in prop::collection::vec(
            prop_oneof![1usize..64, 1usize..100_000],
            1..20,
        ),
    )| {
        let mut bytes = if bom {
            b"\xef\xbb\xbf".to_vec()
        } else {
            Vec::new()
        };
        bytes.extend(parts.concat());
        prop_assert_eq!(
            walked_ends(&bytes, separator, |n| pieces[n % pieces.len()]),
            ends_by_the_rules(&bytes, separator)
        );
    });
}

/// A cell of a generated table: its text, and whether to quote it even when
/// it needs no quotes.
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
        Just("東京".to_owned()),
        Just("\u{1f469}\u{200d}\u{1f52c}".to_owned()),
    ];
    (
        prop::collection::vec(piece, 0..6).prop_map(|pieces| pieces.concat()),
        any::<bool>(),
    )
}

/// A record's cells, and whether it ends with CRLF.
type Record = (Cells, bool);

/// `records` written the RFC 4180 way, and where each ends.
fn write_table(
    separator: Separator,
    records: &[Record],
    final_line_end: bool,
) -> (Vec<u8>, Vec<usize>) {
    let separator = separator.get();
    let mut bytes = Vec::new();
    let mut ends = Vec::new();
    for (n, (cells, crlf)) in records.iter().enumerate() {
        for (i, (text, quote_anyway)) in cells.iter().enumerate() {
            if i > 0 {
                bytes.push(separator);
            }
            let needs_quotes = text
                .bytes()
                .any(|b| matches!(b, b'"' | b'\n' | b'\r') || b == separator)
                || (cells.len() == 1 && text.is_empty());
            if needs_quotes || *quote_anyway {
                bytes.push(b'"');
                bytes.extend_from_slice(text.replace('"', "\"\"").as_bytes());
                bytes.push(b'"');
            } else {
                bytes.extend_from_slice(text.as_bytes());
            }
        }
        if n + 1 < records.len() || final_line_end {
            bytes.extend_from_slice(if *crlf { b"\r\n" } else { b"\n" });
        }
        ends.push(bytes.len());
    }
    (bytes, ends)
}

fn separator() -> impl Strategy<Value = Separator> {
    prop::sample::select(vec![
        Separator::COMMA,
        Separator::SEMICOLON,
        Separator::TAB,
        Separator::PIPE,
    ])
}

proptest! {
    #[test]
    fn records_come_back_whole_in_any_pieces(
        separator in separator(),
        records in prop::collection::vec(
            (prop::collection::vec(cell(), 1..6), any::<bool>()),
            1..12,
        ),
        final_line_end in any::<bool>(),
        pieces in prop::collection::vec(1usize..64, 1..20),
    ) {
        let (bytes, ends) = write_table(separator, &records, final_line_end);
        let found =
            record_ends(&bytes, separator, |n| pieces[n % pieces.len()]);
        let expected: Vec<(usize, bool)> =
            ends.iter().map(|&end| (end, false)).collect();
        prop_assert_eq!(&found, &expected);
        let mut start = 0;
        for (&end, (cells_written, _)) in ends.iter().zip(&records) {
            let texts: Vec<String> = cells(&bytes[start..end], separator)
                .into_iter()
                .map(|(text, _)| text)
                .collect();
            let written: Vec<&String> =
                cells_written.iter().map(|(text, _)| text).collect();
            prop_assert_eq!(texts.iter().collect::<Vec<_>>(), written);
            start = end;
        }
    }

    #[test]
    fn any_bytes_split_the_same_in_any_pieces(
        separator in separator(),
        bytes in prop::collection::vec(
            prop::sample::select(vec![
                b'"', b',', b';', b'\t', b'|', b'\n', b'\r', b'a', 0xc3, 0xa9,
            ]),
            0..300,
        ),
        pieces in prop::collection::vec(1usize..32, 1..20),
    ) {
        let found =
            record_ends(&bytes, separator, |n| pieces[n % pieces.len()]);
        prop_assert_eq!(&found, &record_ends(&bytes, separator, whole));
        // The records cover the bytes, each but the last ending with a line
        // end.
        let mut start = 0;
        for (n, &(end, stray)) in found.iter().enumerate() {
            prop_assert!(!stray);
            prop_assert!(end > start);
            if n + 1 < found.len() {
                prop_assert_eq!(bytes[end - 1], b'\n');
            }
            // The cells of a record lie side by side, one separator between
            // two, from its start to its terminator.
            let record = &bytes[start..end];
            let body = record
                .strip_suffix(b"\n")
                .map_or(record, |r| r.strip_suffix(b"\r").unwrap_or(r));
            let ranges: Vec<FieldRange> = fields(record, separator).collect();
            prop_assert_eq!(ranges[0].start, 0);
            prop_assert_eq!(
                ranges[ranges.len() - 1].end as usize,
                body.len()
            );
            for pair in ranges.windows(2) {
                prop_assert_eq!(body[pair[0].end as usize], separator.get());
                prop_assert_eq!(pair[1].start, pair[0].end + 1);
            }
            start = end;
        }
        prop_assert_eq!(start, bytes.len());
    }

    #[test]
    fn numbers_written_in_common_styles_are_numbers(
        sign in prop::sample::select(vec!["", "-", "+"]),
        digits in "[0-9]{1,13}",
        style in prop::sample::select(vec![
            (None, '.'),
            (None, ','),
            (Some(','), '.'),
            (Some('.'), ','),
            (Some(' '), ','),
            (Some('\''), '.'),
            (Some('\u{a0}'), ','),
            (Some('\u{202f}'), '.'),
        ]),
        fraction in prop::option::of("[0-9]{0,5}"),
        exponent in prop::option::of(("[eE]", "[+-]?", "[0-9]{1,3}")),
        spaces in ("[ ]{0,2}", "[ ]{0,2}"),
        letter in "[a-df-zA-DF-Z%$]",
        at in any::<prop::sample::Index>(),
    ) {
        let (group, point) = style;
        let mut text = String::from(spaces.0.as_str());
        text.push_str(sign);
        for (i, digit) in digits.chars().enumerate() {
            let left = digits.len() - i;
            if i > 0
                && left % 3 == 0
                && let Some(group) = group
            {
                text.push(group);
            }
            text.push(digit);
        }
        if let Some(fraction) = &fraction {
            text.push(point);
            text.push_str(fraction);
        }
        if let Some((e, sign, power)) = &exponent {
            text.push_str(e);
            text.push_str(sign);
            text.push_str(power);
        }
        text.push_str(&spaces.1);
        prop_assert!(is_number(&text), "{:?}", text);
        // A letter anywhere makes it text.
        let mut chars: Vec<char> = text.chars().collect();
        chars.insert(
            at.index(chars.len() + 1),
            letter.chars().next().unwrap(),
        );
        let spoilt: String = chars.into_iter().collect();
        prop_assert!(!is_number(&spoilt), "{:?}", spoilt);
    }
}
