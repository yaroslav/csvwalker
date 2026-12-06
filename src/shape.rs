//! What the first rows of a table say about its columns, for a viewer that
//! lays them out: how many there are, which hold numbers (to align them
//! right), and whether the first rows hold any data yet.
//!
//! The first rows are the first [`FIRST_ROWS_RECORDS`] records starting
//! within the first [`FIRST_ROWS_BYTES`] of the source, the bytes
//! [`read_head`](crate::read_head) reads.
//!
//! ```
//! use csvwalker::shape::first_rows;
//! use csvwalker::{Dialect, Separator};
//!
//! let head =
//!     b"city,population,note\nLisbon,545000,\nPorto,232000,by the river\n";
//! let shape = first_rows(head, Dialect::new(Separator::COMMA, true), true);
//! assert_eq!(shape.columns, 3);
//! assert_eq!(shape.numeric, [false, true, false]);
//! ```

use crate::dialect::{Dialect, Separator};
use crate::fields::{FieldRange, field_text, fields};
use crate::head::RecordsIn;
use crate::number::is_number;
use crate::scan::records_start;

/// The most records the first rows hold: 1,000.
pub const FIRST_ROWS_RECORDS: usize = 1000;

/// The bytes the first rows start within, 1 MiB: a record starting later is
/// not one of them.
pub const FIRST_ROWS_BYTES: usize = 1024 * 1024;

/// The columns of a table as its first rows show them: what [`first_rows`]
/// finds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Shape {
    /// The most cells a record of the first rows has.
    pub columns: usize,
    /// Whether each column holds numbers: every cell of the first rows, empty
    /// cells and the header left out, is a number, and there is one or more.
    pub numeric: Vec<bool>,
    /// Whether the first record is the header.
    pub header: bool,
}

/// The shape of the table whose source starts with `bytes`, as `dialect` says
/// it is written: its first rows are the first [`FIRST_ROWS_RECORDS`] records
/// starting within its first [`FIRST_ROWS_BYTES`]. A UTF-8 byte-order mark is
/// skipped.
///
/// `at_end` says whether `bytes` reach the end of the source for good
/// ([`Head::at_end`](crate::Head::at_end)). When they do, a last record
/// without its line end counts as it is (a file often lacks a final line
/// end); when more may still come (a pipe still arriving, a file still being
/// written), such a record may be cut short, and a cell cut to `1e` or `-`
/// would take its column for text, so it is left out.
#[must_use]
pub fn first_rows(bytes: &[u8], dialect: Dialect, at_end: bool) -> Shape {
    first_rows_with(bytes, dialect, at_end, |_, _, _| {})
}

/// The shape [`first_rows`] gives, calling `each_cell(column, record, cell)`
/// on the way for every cell of the first rows, in order: the column it is in
/// (from 0), the bytes of its record, and where it lies in them. So a caller
/// measures exactly the cells the shape is made of (how wide each column
/// should start, say), in the same pass.
pub fn first_rows_with(
    bytes: &[u8],
    dialect: Dialect,
    at_end: bool,
    mut each_cell: impl FnMut(usize, &[u8], FieldRange),
) -> Shape {
    let columns = survey(
        &bytes[records_start(bytes)..],
        dialect.separator,
        at_end,
        &mut each_cell,
    );
    Shape {
        columns: columns.len(),
        numeric: columns
            .iter()
            .map(|c| c.holds_numbers(dialect.header))
            .collect(),
        header: dialect.header,
    }
}

/// Whether the first rows of the table whose source starts with `bytes` hold
/// a record of data: one past the header, when the first record is one, ended
/// by its line end. A record without one doesn't count even at the end of the
/// bytes: a file being written may end partway through a record, and a file
/// can't tell that from one whose last line has no line end. So a table whose
/// only record of data lacks its line end counts as holding none until more
/// comes, or until its first rows fill their bytes.
///
/// A viewer of a file that grows asks it to know whether the header and the
/// columns it took from the first rows may still change: while they hold no
/// data, the next bytes decide them.
#[must_use]
pub fn holds_data(bytes: &[u8], dialect: Dialect) -> bool {
    let header = usize::from(dialect.header);
    let records =
        RecordsIn::new(&bytes[records_start(bytes)..], dialect.separator)
            .take_while(|record| record.ended)
            .take(header + 1)
            .count();
    records > header
}

/// Whether the first record of `bytes`, records starting at its first byte,
/// is a header: it is, unless it looks like data, which it does when there
/// are columns holding numbers in most later records of the first rows (empty
/// cells left out) and each of them holds a number in the first record too.
pub(crate) fn first_record_is_header(
    bytes: &[u8],
    separator: Separator,
) -> bool {
    let columns = survey(bytes, separator, true, &mut |_, _, _| {});
    let mut number_columns =
        columns.iter().filter(|c| c.mostly_numbers()).peekable();
    number_columns.peek().is_none()
        || !number_columns.all(|c| c.first == Kind::Number)
}

/// What a cell holds, as far as numbers go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Nothing but spaces, or no cell at all: a record with fewer cells.
    Empty,
    Number,
    Text,
}

/// A column over the first rows.
#[derive(Clone, Copy, Debug)]
struct Column {
    /// Its cell in the first record.
    first: Kind,
    /// Its cells in later records that aren't empty.
    later: usize,
    /// Those that are numbers.
    later_numbers: usize,
}

impl Column {
    const NEW: Column = Column {
        first: Kind::Empty,
        later: 0,
        later_numbers: 0,
    };

    /// Every cell is a number, the first record's too unless it is the
    /// header.
    fn holds_numbers(&self, header: bool) -> bool {
        let (first, first_number) = match (header, self.first) {
            (true, _) | (false, Kind::Empty) => (0, 0),
            (false, Kind::Number) => (1, 1),
            (false, Kind::Text) => (1, 0),
        };
        let numbers = self.later_numbers + first_number;
        numbers > 0 && numbers == self.later + first
    }

    /// Most cells of later records are numbers.
    fn mostly_numbers(&self) -> bool {
        self.later_numbers * 2 > self.later
    }
}

/// The columns of the first rows of `bytes`, records starting at its first
/// byte; a last record without its line end left out unless `bytes` reach the
/// end of the source (`at_end`). Each cell surveyed goes to `each_cell` too.
fn survey(
    bytes: &[u8],
    separator: Separator,
    at_end: bool,
    each_cell: &mut impl FnMut(usize, &[u8], FieldRange),
) -> Vec<Column> {
    let mut columns: Vec<Column> = Vec::new();
    let mut text = Vec::new();
    let mut records = RecordsIn::new(bytes, separator);
    for n in 0..FIRST_ROWS_RECORDS {
        if records.at() >= FIRST_ROWS_BYTES {
            break;
        }
        let Some(record) = records.next().filter(|r| r.ended || at_end)
        else {
            break;
        };
        for (i, f) in fields(record.bytes, separator).enumerate() {
            text.clear();
            field_text(record.bytes, f, &mut text);
            let text = String::from_utf8_lossy(&text);
            if i == columns.len() {
                columns.push(Column::NEW);
            }
            let column = &mut columns[i];
            each_cell(i, record.bytes, f);
            let kind = if text.trim().is_empty() {
                Kind::Empty
            } else if is_number(&text) {
                Kind::Number
            } else {
                Kind::Text
            };
            if n == 0 {
                column.first = kind;
            } else if kind != Kind::Empty {
                column.later += 1;
                column.later_numbers += usize::from(kind == Kind::Number);
            }
        }
    }
    columns
}
