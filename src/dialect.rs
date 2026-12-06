//! Telling a table: which byte separates its cells, and whether its first
//! record names the columns.

use std::fmt;
use std::path::Path;

use crate::fields::fields;
use crate::head::RecordsIn;
use crate::scan::records_start;
use crate::shape::first_record_is_header;

/// The separators a table without a name is looked for with, in the order
/// ties go.
const CANDIDATES: [Separator; 4] = [
    Separator::COMMA,
    Separator::SEMICOLON,
    Separator::TAB,
    Separator::PIPE,
];

/// The bytes a table without a name has to show itself within.
const LOOK_WITHIN: usize = 64 * 1024;

/// The records a table without a name needs, all with the same number of
/// cells.
const FEWEST_RECORDS: usize = 3;

/// The byte between two cells of a record: any byte but a quote, a line feed
/// or a carriage return, which mean something else in a record.
/// [`Separator::new`] makes one, or `Separator::try_from` with the refusal as
/// an error ([`NotASeparator`]).
///
/// ```
/// use csvwalker::Separator;
///
/// assert_eq!(Separator::new(b';'), Some(Separator::SEMICOLON));
/// assert_eq!(Separator::new(b'"'), None);
/// assert_eq!(Separator::try_from(b'|'), Ok(Separator::PIPE));
/// assert_eq!(Separator::TAB.get(), b'\t');
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Separator(u8);

impl Separator {
    /// `,`, as CSV files have it.
    pub const COMMA: Separator = Separator(b',');
    /// `;`, as CSV files have it where the comma is the decimal point.
    pub const SEMICOLON: Separator = Separator(b';');
    /// A tab, as TSV files have it.
    pub const TAB: Separator = Separator(b'\t');
    /// `|`.
    pub const PIPE: Separator = Separator(b'|');

    /// `byte` as a separator; `None` for a quote, a line feed or a carriage
    /// return.
    #[must_use]
    pub const fn new(byte: u8) -> Option<Separator> {
        match byte {
            b'"' | b'\n' | b'\r' => None,
            byte => Some(Separator(byte)),
        }
    }

    /// The byte.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl From<Separator> for u8 {
    fn from(separator: Separator) -> u8 {
        separator.0
    }
}

/// `byte` as a separator, as [`Separator::new`] makes it: a quote, a line
/// feed or a carriage return is refused with [`NotASeparator`].
impl TryFrom<u8> for Separator {
    type Error = NotASeparator;

    fn try_from(byte: u8) -> Result<Separator, NotASeparator> {
        Separator::new(byte).ok_or(NotASeparator(byte))
    }
}

impl fmt::Debug for Separator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Separator(b'{}')", self.0.escape_ascii())
    }
}

/// A byte that can't separate cells, as `Separator::try_from` refuses it: a
/// quote, a line feed or a carriage return.
///
/// ```
/// use csvwalker::Separator;
///
/// let refused = Separator::try_from(b'\n').unwrap_err();
/// assert_eq!(refused.byte(), b'\n');
/// assert_eq!(refused.to_string(), r"b'\n' can't separate cells");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NotASeparator(u8);

impl NotASeparator {
    /// The byte refused.
    #[must_use]
    pub const fn byte(self) -> u8 {
        self.0
    }
}

impl fmt::Debug for NotASeparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NotASeparator(b'{}')", self.0.escape_ascii())
    }
}

impl fmt::Display for NotASeparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "b'{}' can't separate cells", self.0.escape_ascii())
    }
}

impl std::error::Error for NotASeparator {}

/// What a file's name says about how its cells are separated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NameHint {
    /// `.csv`: commas, or semicolons where they split the first rows better.
    Csv,
    /// `.tsv` or `.tab`: tabs.
    Tsv,
    /// Any other name, or none (a pipe, standard input): only the content can
    /// make it a table.
    Other,
}

impl NameHint {
    /// The hint of the file at `path`, by its extension, in any case.
    ///
    /// ```
    /// use csvwalker::NameHint;
    ///
    /// assert_eq!(NameHint::of("sales.CSV"), NameHint::Csv);
    /// assert_eq!(NameHint::of("readings.tab"), NameHint::Tsv);
    /// assert_eq!(NameHint::of("notes.txt"), NameHint::Other);
    /// ```
    #[must_use]
    pub fn of(path: impl AsRef<Path>) -> NameHint {
        let Some(extension) =
            path.as_ref().extension().and_then(|e| e.to_str())
        else {
            return NameHint::Other;
        };
        if extension.eq_ignore_ascii_case("csv") {
            NameHint::Csv
        } else if extension.eq_ignore_ascii_case("tsv")
            || extension.eq_ignore_ascii_case("tab")
        {
            NameHint::Tsv
        } else {
            NameHint::Other
        }
    }
}

/// Which separator [`sniff`] takes: unless set ([`Default`]),
/// [`Auto`](Self::Auto).
///
/// ```
/// use csvwalker::{
///     HeaderSetting, NameHint, Separator, SeparatorSetting, sniff,
/// };
///
/// let head = b"id|name\n1|lamp\n2|kettle\n";
/// // As the content says, both.
/// let auto = (SeparatorSetting::default(), HeaderSetting::default());
/// let dialect =
///     sniff(head, NameHint::Other, auto.0, auto.1).expect("a table");
/// assert_eq!((dialect.separator, dialect.header), (Separator::PIPE, true));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeparatorSetting {
    /// The one the name and the content say.
    #[default]
    Auto,
    /// This one, whatever the content says.
    Given(Separator),
}

/// Whether [`sniff`] takes the first record for a header: unless set
/// ([`Default`]), [`Auto`](Self::Auto).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeaderSetting {
    /// As the content says.
    #[default]
    Auto,
    /// It is the header.
    Yes,
    /// It is data.
    No,
}

/// How a table is written: what [`sniff`] finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Dialect {
    /// The byte between two cells.
    pub separator: Separator,
    /// Whether the first record names the columns.
    pub header: bool,
}

impl Dialect {
    /// A table whose cells `separator` separates, its first record the header
    /// when `header`.
    #[must_use]
    pub const fn new(separator: Separator, header: bool) -> Dialect {
        Dialect { separator, header }
    }
}

/// How the table whose source starts with `head` is written, or `None` when
/// it is no table: only when its name says nothing (`hint` is
/// [`NameHint::Other`]) and its content doesn't look like one. A UTF-8
/// byte-order mark is skipped. `head` is the first rows
/// ([`read_head`](crate::read_head)), or any part of the source from its
/// start.
///
/// - A `.tsv` or `.tab` file uses tabs. A `.csv` file uses commas, or
///   semicolons when more of the first records split into as many cells as
///   the first one on them.
/// - Without such a name, the content is a table when 3 records or more
///   within the first 64 KiB all split into the same number of cells, 2 or
///   more, on one separator outside quotes: `,` `;` tab `|`, the first that
///   does in that order. Commas, which prose, logs, JSON and code are full
///   of, need more: 3 cells or more in every record, no record starting with
///   `{` or `[` (after spaces and tabs), and fewer than half of the records
///   with a space right after a comma outside quotes; text failing that is
///   tried on the other separators. Semicolons are no table when every record
///   ends with one. A last record the end of `head` may have cut short
///   doesn't count against it, nor do lines at the end that are empty or hold
///   only spaces and tabs.
/// - [`SeparatorSetting::Given`] puts its separator in place of the one
///   found; without a name, the content still has to split evenly on it.
/// - The first record is the header unless it looks like data: some columns
///   hold numbers ([`is_number`](crate::is_number)) in most later records of
///   the first rows (empty cells left out), and each of them holds a number
///   in the first record too. [`HeaderSetting`] can say otherwise.
///
/// It reads the first rows only, so it takes time in proportion to their
/// length, at most about a megabyte's worth.
///
/// ```
/// use csvwalker::{
///     Dialect, HeaderSetting, NameHint, Separator, SeparatorSetting, sniff,
/// };
///
/// let head = b"date;rain\n2026-10-01;1,5\n2026-10-02;0\n2026-10-03;12,25\n";
/// let auto = (SeparatorSetting::Auto, HeaderSetting::Auto);
/// assert_eq!(
///     sniff(head, NameHint::Other, auto.0, auto.1),
///     Some(Dialect::new(Separator::SEMICOLON, true)),
/// );
/// // Prose has commas, but no table in them.
/// let prose = b"Well, then, we left.\nAfter that, again, nothing.\n\
///               So, yes, it ended.\n";
/// assert_eq!(sniff(prose, NameHint::Other, auto.0, auto.1), None);
/// ```
#[must_use]
pub fn sniff(
    head: &[u8],
    hint: NameHint,
    separator: SeparatorSetting,
    header: HeaderSetting,
) -> Option<Dialect> {
    let records = &head[records_start(head)..];
    let separator = match (hint, separator) {
        (NameHint::Other, SeparatorSetting::Given(separator)) => {
            Some(separator).filter(|&s| splits_evenly(records, s, false))?
        }
        (_, SeparatorSetting::Given(separator)) => separator,
        (NameHint::Csv, SeparatorSetting::Auto) => {
            if agreeing(records, Separator::SEMICOLON)
                > agreeing(records, Separator::COMMA)
            {
                Separator::SEMICOLON
            } else {
                Separator::COMMA
            }
        }
        (NameHint::Tsv, SeparatorSetting::Auto) => Separator::TAB,
        (NameHint::Other, SeparatorSetting::Auto) => {
            CANDIDATES
                .into_iter()
                .find(|&s| splits_evenly(records, s, true))?
        }
    };
    let header = match header {
        HeaderSetting::Yes => true,
        HeaderSetting::No => false,
        HeaderSetting::Auto => first_record_is_header(records, separator),
    };
    Some(Dialect { separator, header })
}

/// A record looked at for a table.
struct Seen {
    /// Its cells.
    cells: usize,
    /// Whether it ended where it was looked at; else the end of what was
    /// looked at cut it.
    ended: bool,
    /// Whether it holds nothing but spaces and tabs, or nothing at all,
    /// before its line end.
    blank: bool,
    /// Whether its last cell is empty, so it ends with the separator.
    ends_open: bool,
    /// Whether it starts with `{` or `[`, after any spaces and tabs.
    opens_bracket: bool,
    /// Whether a cell after the first starts with a space, so a separator is
    /// followed by one outside quotes.
    spaced: bool,
}

/// The records within the first [`LOOK_WITHIN`] bytes of `bytes`.
fn seen(bytes: &[u8], separator: Separator) -> impl Iterator<Item = Seen> {
    let within = &bytes[..bytes.len().min(LOOK_WITHIN)];
    RecordsIn::new(within, separator).map(move |record| Seen {
        cells: fields(record.bytes, separator).count(),
        ended: record.ended,
        blank: is_blank(record.bytes),
        ends_open: fields(record.bytes, separator)
            .last()
            .is_some_and(|f| f.start == f.end),
        opens_bracket: record
            .bytes
            .iter()
            .find(|&&b| b != b' ' && b != b'\t')
            .is_some_and(|&b| b == b'{' || b == b'['),
        spaced: fields(record.bytes, separator)
            .skip(1)
            .any(|f| record.bytes.get(f.start as usize) == Some(&b' ')),
    })
}

/// Whether `record` holds nothing but spaces and tabs before its line end.
fn is_blank(record: &[u8]) -> bool {
    let line = record
        .strip_suffix(b"\n")
        .map_or(record, |line| line.strip_suffix(b"\r").unwrap_or(line));
    line.iter().all(|&b| b == b' ' || b == b'\t')
}

/// How many records within the first 64 KiB have as many cells as the first
/// one on `separator`, when that is 2 or more; else 0.
fn agreeing(bytes: &[u8], separator: Separator) -> usize {
    let mut counts = seen(bytes, separator).map(|record| record.cells);
    match counts.next() {
        Some(first) if first >= 2 => {
            1 + counts.filter(|&cells| cells == first).count()
        }
        _ => 0,
    }
}

/// Whether [`FEWEST_RECORDS`] records or more within the first 64 KiB, and
/// every record there, split into the same number of cells on `separator`, 2
/// or more. A last record cut short by the end of what was looked at counts
/// only when it agrees. Blank lines (empty, or spaces and tabs alone) at the
/// end don't count; between records they are records like any other, so an
/// empty line there is a record of one cell, and a row of empty cells agrees.
///
/// With `by_content` (a table found by its content alone), commas, which text
/// of every other kind has too, also need 3 cells or more in every record,
/// none starting with `{` or `[`, and fewer than half of the records with a
/// space right after a comma outside quotes; and semicolons are no table when
/// every record ends with one, as lines of code and statements do.
fn splits_evenly(
    bytes: &[u8],
    separator: Separator,
    by_content: bool,
) -> bool {
    let strict = by_content && separator == Separator::COMMA;
    let terminated = by_content && separator == Separator::SEMICOLON;
    let fewest = if strict { 3 } else { 2 };
    let mut cells = None;
    let mut records = 0;
    let mut spaced = 0;
    let mut shown = 0;
    let mut open_ended = 0;
    // The blank lines since the last record that wasn't one: how many, the
    // cells of the first, and whether any other has another number of cells.
    let mut blank = (0, 0, false);
    for record in seen(bytes, separator) {
        if record.blank {
            blank = match blank {
                (0, _, _) => (1, record.cells, false),
                (lines, first, mixed) => {
                    (lines + 1, first, mixed || record.cells != first)
                }
            };
            continue;
        }
        match cells {
            None if record.cells >= fewest => cells = Some(record.cells),
            Some(cells) if cells == record.cells => {}
            // The end of what was looked at may have cut this record short.
            _ if !record.ended => break,
            _ => return false,
        }
        let (lines, first, mixed) = blank;
        if lines > 0 && (mixed || Some(first) != cells) {
            return false;
        }
        if strict && record.opens_bracket {
            return false;
        }
        shown += 1;
        spaced += usize::from(record.spaced);
        open_ended += usize::from(record.ends_open);
        records += lines + 1;
        blank = (0, 0, false);
    }
    records >= FEWEST_RECORDS
        && !(strict && spaced * 2 >= shown)
        && !(terminated && open_ended == shown)
}
