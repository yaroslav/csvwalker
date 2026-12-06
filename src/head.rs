//! The first rows of a source, in memory: read from its start
//! ([`read_head`]), and split into records for telling the table they belong
//! to and its columns.

use std::io;

use crate::dialect::Separator;
use crate::scan::{RecordScanner, Scan};
use crate::shape::FIRST_ROWS_BYTES;
use crate::source::{ByteSource, read_full};

/// The first rows of a source, as [`read_head`] reads them: what
/// [`sniff`](crate::sniff) and [`first_rows`](crate::shape::first_rows) look
/// at.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Head {
    /// The source's first bytes: all of them, or its first
    /// [`FIRST_ROWS_BYTES`](crate::shape::FIRST_ROWS_BYTES) (1 MiB) when it
    /// is longer.
    pub bytes: Vec<u8>,
    /// Whether `bytes` are all the source will ever hold: they reach its end,
    /// and it is complete ([`ByteSource::is_complete`]).
    pub at_end: bool,
}

/// Reads the first rows of `source`: at most its first 1 MiB as it is now,
/// into memory. A source cut short while it is read gives what it held.
///
/// # Errors
///
/// When the source can't be read.
///
/// ```
/// use csvwalker::read_head;
///
/// let head = read_head(&b"id,name\n1,lamp\n"[..])?;
/// assert_eq!(head.bytes, b"id,name\n1,lamp\n");
/// assert!(head.at_end);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn read_head<S: ByteSource + ?Sized>(source: &S) -> io::Result<Head> {
    let len = source.len();
    let mut bytes = vec![0; len.min(FIRST_ROWS_BYTES as u64) as usize];
    let read = read_full(source, 0, &mut bytes)?;
    bytes.truncate(read);
    let at_end = bytes.len() as u64 == len && source.is_complete();
    Ok(Head { bytes, at_end })
}

/// A record of bytes in memory, with its terminator.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Record<'a> {
    pub(crate) bytes: &'a [u8],
    /// Whether a line end (or a stray quote) ended it; else the end of the
    /// bytes did.
    pub(crate) ended: bool,
}

/// The records of bytes in memory, all of them there: the first rows, as
/// sniffing and the columns' survey split them.
pub(crate) struct RecordsIn<'a> {
    bytes: &'a [u8],
    at: usize,
    scanner: RecordScanner,
}

impl<'a> RecordsIn<'a> {
    pub(crate) fn new(bytes: &'a [u8], separator: Separator) -> Self {
        RecordsIn {
            bytes,
            at: 0,
            scanner: RecordScanner::new(separator),
        }
    }

    /// Where the next record starts.
    pub(crate) fn at(&self) -> usize {
        self.at
    }
}

impl<'a> Iterator for RecordsIn<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        let rest = &self.bytes[self.at..];
        if rest.is_empty() {
            return None;
        }
        let (len, ended) = match self.scanner.feed(rest) {
            Scan::Ends(len) => (len, true),
            Scan::More => {
                let stray = self.scanner.stray_end().is_some();
                // No more than the bytes fed, which are in memory.
                (self.scanner.finish() as usize, stray)
            }
        };
        self.at += len;
        Some(Record {
            bytes: &rest[..len],
            ended,
        })
    }
}
