//! Records and cells read byte by byte, for a reader of its own: where
//! records end in bytes fed a piece at a time ([`RecordScanner`]), where the
//! first record starts ([`records_start`]), and a cell's quotes taken off
//! piece by piece ([`unquote`]).
//!
//! [`CsvWalker`](crate::CsvWalker) and [`fields`](crate::fields) are built on
//! these; most readers need only those.

use std::ops::ControlFlow;

use memchr::{memchr, memchr2};

use crate::Separator;

/// The most bytes a quoted cell may hold before its closing quote: 64 KiB. A
/// quote left open for more is stray: its record ends at the end of the line
/// where it opened, so a broken file never swallows the rest of itself into
/// one cell. Telling a stray quote reads one byte more than this past it (or
/// up to the end of its line, when that line is longer).
pub const STRAY_QUOTE: u64 = 64 * 1024;

/// The UTF-8 byte-order mark some programs write at the start of a file.
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

/// Where the first record's cells start in a source whose first bytes are
/// `bytes`: past a UTF-8 byte-order mark, which is no part of the first cell,
/// else at 0. The record itself still starts at 0: the mark is part of its
/// bytes, not of its text.
///
/// ```
/// use csvwalker::scan::records_start;
///
/// assert_eq!(records_start(b"\xef\xbb\xbfid,name\n"), 3);
/// assert_eq!(records_start(b"id,name\n"), 0);
/// ```
#[must_use]
pub fn records_start(bytes: &[u8]) -> usize {
    if bytes.starts_with(BYTE_ORDER_MARK) {
        BYTE_ORDER_MARK.len()
    } else {
        0
    }
}

/// What [`RecordScanner::feed`] found in a piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Scan {
    /// The record goes on past the piece, which was taken in whole; or its
    /// quote turned out stray ([`RecordScanner::stray_end`]).
    More,
    /// The record ends in the piece, just before this index (past its line
    /// end). The scanner is ready for the next record, starting there.
    Ends(usize),
}

/// Where the scan is within a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// At the start of a cell, where a quote opens a quoted cell: the
    /// record's start, or right after a separator the scan has passed (the
    /// last byte of the piece before, or the byte after a closing quote).
    CellStart,
    /// Outside quotes, past a cell's first byte. A quote opens a quoted cell
    /// only right after a separator; anywhere else it is just a character,
    /// and the scan passes the rest of its cell by.
    Unquoted,
    /// Outside quotes, in or past a cell that held a quote of its text: the
    /// scan stops at separators and line ends, looking at each cell's first
    /// byte, until a quoted cell opens or a piece ends with a separator.
    Separated,
    /// Inside a quoted cell.
    Quoted,
    /// Right after a quote inside a quoted cell: another quote makes the two
    /// one quote of the text, anything else means it closed the cell.
    AfterQuote,
}

/// Finds where records end, fed a record's bytes in pieces of any size: the
/// pieces of a file read block by block, or of a pipe as they arrive. A
/// record ends with a line end (LF, or CRLF) outside quotes; a quote opens a
/// quoted cell only at the start of a cell, and inside one `""` is a quote
/// and line ends and separators are text. A quote open for more than
/// [`STRAY_QUOTE`] bytes is stray ([`stray_end`](Self::stray_end)).
///
/// The scanner carries where it is from piece to piece and takes nothing from
/// the heap, so it can be kept and cloned at any point; it takes time in
/// proportion to the bytes fed.
///
/// ```
/// use csvwalker::Separator;
/// use csvwalker::scan::{RecordScanner, Scan};
///
/// let bytes = b"id,note\n1,\"two\nlines\"\n2,plain\n";
/// let mut scanner = RecordScanner::new(Separator::COMMA);
/// let (mut at, mut ends) = (0, Vec::new());
/// // Fed four bytes at a time, as a reader of a pipe might.
/// for piece in bytes.chunks(4) {
///     let mut piece = piece;
///     while let Scan::Ends(i) = scanner.feed(piece) {
///         ends.push(at + i);
///         (at, piece) = (at + i, &piece[i..]);
///     }
///     at += piece.len();
/// }
/// assert_eq!(ends, [8, 22, 30]);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordScanner {
    separator: u8,
    state: State,
    /// The bytes of the record taken in so far.
    taken: u64,
    /// Where the open quote is, from the record's start.
    quote_at: u64,
    /// Just past the first line end after the open quote, once seen, from the
    /// record's start.
    quote_line_end: Option<u64>,
    /// Where the record ends when its quote turned out stray.
    stray: Option<u64>,
}

impl RecordScanner {
    /// A scanner at the start of a record whose cells `separator` separates.
    #[must_use]
    pub fn new(separator: Separator) -> Self {
        RecordScanner {
            separator: separator.get(),
            state: State::CellStart,
            taken: 0,
            quote_at: 0,
            quote_line_end: None,
            stray: None,
        }
    }

    /// Takes in the next piece of the record. On [`Scan::Ends`] the scanner
    /// is at the start of the next record, which the rest of the piece
    /// begins; feed that rest next.
    ///
    /// Once the record's quote is stray ([`stray_end`](Self::stray_end)), the
    /// scan stops there: this returns [`Scan::More`] and takes in nothing
    /// more until [`finish`](Self::finish).
    pub fn feed(&mut self, piece: &[u8]) -> Scan {
        if self.stray.is_some() {
            return Scan::More;
        }
        // The record's offset of `piece[0]`.
        let base = self.taken;
        let at = |i: usize| base + i as u64;
        let mut i = 0;
        while i < piece.len() {
            match self.state {
                State::CellStart => {
                    if piece[i] == b'"' {
                        self.state = State::Quoted;
                        self.quote_at = at(i);
                        self.quote_line_end = None;
                        i += 1;
                    } else {
                        self.state = State::Unquoted;
                    }
                }
                State::AfterQuote => {
                    if piece[i] == b'"' {
                        self.state = State::Quoted;
                        i += 1;
                    } else if piece[i] == self.separator {
                        // The quote closed the cell, and the next cell starts
                        // right after it.
                        self.state = State::CellStart;
                        i += 1;
                    } else if piece[i] == b'\n' {
                        // The quote closed the cell, and the record ends
                        // right after it.
                        self.restart();
                        return Scan::Ends(i + 1);
                    } else {
                        self.state = State::Unquoted;
                    }
                }
                // Outside quotes the scan stops at quotes and line ends,
                // passing separators by: the byte before a quote tells
                // whether it is a cell's first byte.
                State::Unquoted => match memchr2(b'\n', b'"', &piece[i..]) {
                    Some(found) if piece[i + found] == b'\n' => {
                        self.restart();
                        return Scan::Ends(i + found + 1);
                    }
                    Some(found) => {
                        let quote = i + found;
                        // It opens a quoted cell when the byte before it is a
                        // separator. As the piece's first byte (`found` 0) it
                        // is text: a piece ending with a separator leaves the
                        // scan at a cell's start.
                        if found > 0 && piece[quote - 1] == self.separator {
                            self.state = State::Quoted;
                            self.quote_at = at(quote);
                            self.quote_line_end = None;
                            i = quote + 1;
                            continue;
                        }
                        // A quote of the text: no quote opens a quoted cell
                        // before the next separator, so the scan goes on to
                        // that or to a line end, passing the cell's other
                        // quotes by, and on by separators.
                        match self.past_cell(piece, quote + 1, base) {
                            ControlFlow::Break(end) => {
                                return Scan::Ends(end);
                            }
                            ControlFlow::Continue(next) => i = next,
                        }
                    }
                    None => {
                        // The next piece's first byte starts a cell after a
                        // separator.
                        if piece.last() == Some(&self.separator) {
                            self.state = State::CellStart;
                        }
                        i = piece.len();
                    }
                },
                // Where cells hold quotes of their text, as a table of
                // heights like `5'11"` does in every cell, the next cell is
                // likely to hold one too: stopping at separators, a cell
                // costs one stop, where stopping at quotes it costs two.
                State::Separated => match self.past_cell(piece, i, base) {
                    ControlFlow::Break(end) => return Scan::Ends(end),
                    ControlFlow::Continue(next) => i = next,
                },
                State::Quoted => match self.quote_line_end {
                    // Until the first line end in the quote, a quote may stay
                    // open as long as it likes: the record's end would be
                    // past that line end anyway.
                    None => match memchr2(b'"', b'\n', &piece[i..]) {
                        Some(found) => {
                            i += found + 1;
                            if piece[i - 1] == b'"' {
                                self.state = State::AfterQuote;
                            } else {
                                self.quote_line_end = Some(at(i));
                            }
                        }
                        None => i = piece.len(),
                    },
                    Some(line_end) => {
                        let held = at(i) - (self.quote_at + 1);
                        if held > STRAY_QUOTE {
                            self.stray = Some(line_end);
                            break;
                        }
                        // What the quote may still hold, and one more byte:
                        // its closing quote.
                        let room = usize::try_from(STRAY_QUOTE - held + 1)
                            .unwrap_or(usize::MAX);
                        let window = &piece
                            [i..piece.len().min(i.saturating_add(room))];
                        match memchr(b'"', window) {
                            Some(found) => {
                                i += found + 1;
                                self.state = State::AfterQuote;
                            }
                            None if window.len() == room => {
                                self.stray = Some(line_end);
                                i += room;
                                break;
                            }
                            None => i = piece.len(),
                        }
                    }
                },
            }
        }
        self.taken = at(i);
        Scan::More
    }

    /// Scans `piece` from `from`, outside quotes in a cell, to the separator
    /// or line end that ends the cell, passing its quotes by. Gives where the
    /// record ends, just past its line end, when it ends in the piece; else
    /// where the scan goes on: past the next cell's opening quote, in
    /// `Quoted`; at the next cell's first byte, no quote, in `Separated`; or
    /// at the piece's end, in `CellStart` when the separator was its last
    /// byte and in `Separated` when the piece ends inside the cell. `base` is
    /// the record's offset of `piece[0]`. Inlined at both its calls: the
    /// first separator after a quote of the text is found without going
    /// round the scan again.
    #[inline(always)]
    fn past_cell(
        &mut self,
        piece: &[u8],
        from: usize,
        base: u64,
    ) -> ControlFlow<usize, usize> {
        let Some(next) = memchr2(b'\n', self.separator, &piece[from..])
        else {
            // The piece ends inside the cell, on a byte that is no
            // separator.
            self.state = State::Separated;
            return ControlFlow::Continue(piece.len());
        };
        let end = from + next;
        if piece[end] == b'\n' {
            self.restart();
            return ControlFlow::Break(end + 1);
        }
        // The next cell starts past the separator: at a quote that opens
        // it, in its text, or in the next piece.
        let i = end + 1;
        match piece.get(i) {
            Some(b'"') => {
                self.state = State::Quoted;
                self.quote_at = base + i as u64;
                self.quote_line_end = None;
                ControlFlow::Continue(i + 1)
            }
            Some(_) => {
                self.state = State::Separated;
                ControlFlow::Continue(i)
            }
            None => {
                self.state = State::CellStart;
                ControlFlow::Continue(i)
            }
        }
    }

    /// With the record's quote open for more than [`STRAY_QUOTE`] bytes,
    /// where the record ends: from its start, just past the line end of the
    /// line where the quote opened. The bytes after it are records of their
    /// own, to be scanned again from there.
    #[must_use]
    pub fn stray_end(&self) -> Option<u64> {
        self.stray
    }

    /// Ends the last record at the end of the input and gives its length: the
    /// bytes taken in since the record before it ended (0: there is no last
    /// record), or its [`stray_end`](Self::stray_end), counted from the
    /// record's start as that is. The scanner is then at the start of a
    /// record again.
    pub fn finish(&mut self) -> u64 {
        let end = self.stray.unwrap_or(self.taken);
        self.restart();
        end
    }

    /// Back at the start of a record.
    fn restart(&mut self) {
        *self = RecordScanner {
            separator: self.separator,
            state: State::CellStart,
            taken: 0,
            quote_at: 0,
            quote_line_end: None,
            stray: None,
        };
    }

    /// Whether the scan is inside a quoted cell: its quote opened and not
    /// closed yet. A quote that closes the cell unless another follows it
    /// counts as closing it. After a stray quote has ended the record
    /// ([`stray_end`](Self::stray_end)), this stays true until
    /// [`finish`](Self::finish), so look at `stray_end` first.
    #[must_use]
    pub fn in_quotes(&self) -> bool {
        self.state == State::Quoted
    }

    /// While the record's open quote may still turn out stray: where the
    /// record would end then, from its start, just past the first line end
    /// after the quote. `None` before a line end came after the quote, once
    /// the quote closed for good, and once it is stray.
    pub(crate) fn pending_stray_end(&self) -> Option<u64> {
        match self.state {
            // A quote right after the closing one would carry the cell on,
            // its bytes still counting against the bound.
            State::Quoted | State::AfterQuote if self.stray.is_none() => {
                self.quote_line_end
            }
            _ => None,
        }
    }
}

/// What a piece of a cell's bytes is to its text: see [`unquote`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unquoted {
    /// Text, as it is.
    Text,
    /// `""`: one quote of the text.
    DoubledQuote,
    /// The quote opening or closing a quoted cell: no part of its text.
    Enclosing,
}

/// Walks the bytes of a cell (as [`fields`](crate::fields) gives them,
/// `quoted` when it starts with a quote), handing `each` its pieces in order
/// with what each is to the cell's text: a quoted cell's opening quote, its
/// text and each `""` in it, its closing quote if it has one, and any text
/// after that; an unquoted cell's bytes are all text. The pieces cover the
/// cell's bytes, so a reader can tell where each byte of the text came from;
/// nothing is copied. Stops when `each` returns false; whether it went to the
/// end.
///
/// [`field_text`](crate::field_text) is this, the text pieces kept.
///
/// ```
/// use csvwalker::scan::{Unquoted, unquote};
///
/// // The enclosing quotes shown as bars, each doubled quote as one.
/// let mut shown = String::new();
/// unquote(br#""say ""hi""""#, true, |bytes, what| {
///     match what {
///         Unquoted::Enclosing => shown.push('|'),
///         Unquoted::DoubledQuote => shown.push('"'),
///         Unquoted::Text => {
///             shown.push_str(std::str::from_utf8(bytes).unwrap())
///         }
///     }
///     true
/// });
/// assert_eq!(shown, r#"|say "hi"|"#);
/// ```
pub fn unquote(
    cell: &[u8],
    quoted: bool,
    mut each: impl FnMut(&[u8], Unquoted) -> bool,
) -> bool {
    let mut rest = cell;
    if quoted && cell.first() == Some(&b'"') {
        if !each(&cell[..1], Unquoted::Enclosing) {
            return false;
        }
        rest = &cell[1..];
        while let Some(quote) = memchr(b'"', rest) {
            if quote > 0 && !each(&rest[..quote], Unquoted::Text) {
                return false;
            }
            if rest.get(quote + 1) == Some(&b'"') {
                if !each(&rest[quote..quote + 2], Unquoted::DoubledQuote) {
                    return false;
                }
                rest = &rest[quote + 2..];
            } else {
                if !each(&rest[quote..=quote], Unquoted::Enclosing) {
                    return false;
                }
                rest = &rest[quote + 1..];
                break;
            }
        }
    }
    rest.is_empty() || each(rest, Unquoted::Text)
}
