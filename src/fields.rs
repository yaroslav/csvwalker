//! The cells of a record and what each holds.

use std::iter::FusedIterator;
use std::ops::Range;

use memchr::memchr;

use crate::Separator;
use crate::scan::{Unquoted, unquote};

/// Where a cell lies in its record, quotes included, as [`fields`] finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldRange {
    /// The cell's first byte, from the record's start.
    pub start: u32,
    /// Just past the cell's last byte.
    pub end: u32,
    /// Whether the cell starts with a quote: its text is what [`field_text`]
    /// takes out.
    pub quoted: bool,
}

impl FieldRange {
    /// The cell's bytes in its record, quotes included:
    /// `&record[cell.range()]`.
    #[must_use]
    pub fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// The cells of one record, in order, as [`fields`] splits them.
#[derive(Clone, Debug)]
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Fields<'a> {
    /// The record without its terminator.
    body: &'a [u8],
    separator: u8,
    /// Where the next cell starts.
    at: usize,
    done: bool,
}

/// The cells of `record` (one record's bytes, as [`CsvWalker::read_record`]
/// reads them), split by `separator` outside quotes. A trailing line end (LF,
/// or CRLF) is the record's terminator, not part of its last cell, also when
/// a stray quote left that cell open. A record always has one cell or more,
/// perhaps empty; a separator at its end is followed by an empty cell. A
/// record longer than 4 GiB is split up to there.
///
/// The cells come one at a time, found with no allocation, each in time in
/// proportion to its length.
///
/// ```
/// use csvwalker::{Separator, field_text, fields};
///
/// let record = b"7,\"Porto, by the river\",\"say \"\"hi\"\"\"\r\n";
/// let texts: Vec<String> = fields(record, Separator::COMMA)
///     .map(|cell| {
///         let mut text = Vec::new();
///         field_text(record, cell, &mut text);
///         String::from_utf8(text).unwrap()
///     })
///     .collect();
/// assert_eq!(texts, ["7", "Porto, by the river", "say \"hi\""]);
/// ```
///
/// [`CsvWalker::read_record`]: crate::CsvWalker::read_record
pub fn fields(record: &[u8], separator: Separator) -> Fields<'_> {
    let body = record
        .strip_suffix(b"\n")
        .map_or(record, |line| line.strip_suffix(b"\r").unwrap_or(line));
    let most = usize::try_from(u32::MAX).unwrap_or(usize::MAX);
    Fields {
        body: &body[..body.len().min(most)],
        separator: separator.get(),
        at: 0,
        done: false,
    }
}

impl Iterator for Fields<'_> {
    type Item = FieldRange;

    fn next(&mut self) -> Option<FieldRange> {
        if self.done {
            return None;
        }
        let start = self.at;
        let rest = &self.body[start..];
        let quoted = rest.first() == Some(&b'"');
        let len = if quoted {
            quoted_len(rest, self.separator)
        } else {
            memchr(self.separator, rest).unwrap_or(rest.len())
        };
        let end = start + len;
        if end == self.body.len() {
            self.done = true;
        } else {
            self.at = end + 1;
        }
        // Both within `body`, which is at most `u32::MAX` long.
        Some(FieldRange {
            start: start as u32,
            end: end as u32,
            quoted,
        })
    }
}

impl FusedIterator for Fields<'_> {}

/// The length of the quoted cell `cell` starts with: up to its closing quote,
/// then any text after that up to the next separator. A quote never closed
/// runs to the end.
fn quoted_len(cell: &[u8], separator: u8) -> usize {
    let mut i = 1;
    while let Some(found) = memchr(b'"', &cell[i..]) {
        let quote = i + found;
        if cell.get(quote + 1) == Some(&b'"') {
            i = quote + 2;
            continue;
        }
        let after = quote + 1;
        return after
            + memchr(separator, &cell[after..])
                .unwrap_or(cell.len() - after);
    }
    cell.len()
}

/// Appends the text of the cell `f` of `record` to `out`: a quoted cell
/// without its quotes and with each `""` as one `"`, line breaks inside it
/// kept as they are, and any text after its closing quote. An unquoted cell
/// is its bytes. The text is bytes as the file has them, UTF-8 or not. To
/// walk a cell's text without copying it, see
/// [`unquote`](crate::scan::unquote).
///
/// # Panics
///
/// When `f` lies past the end of `record`: it should come from [`fields`]
/// over that record.
pub fn field_text(record: &[u8], f: FieldRange, out: &mut Vec<u8>) {
    let cell = &record[f.range()];
    unquote(cell, f.quoted, |bytes, piece| {
        match piece {
            Unquoted::Text => out.extend_from_slice(bytes),
            Unquoted::DoubledQuote => out.push(b'"'),
            Unquoted::Enclosing => {}
        }
        true
    });
}
