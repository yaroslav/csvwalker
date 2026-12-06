//! Read CSV and TSV files of any size without loading them: tell whether a
//! file is a table and how it is written, go to any record at once (the
//! middle of a 10 GB file included), and walk the file to number every record
//! for sure.
//!
//! It is made for programs that show huge tables as they are, such as a pager
//! or a viewer: nothing is read until asked for, a jump reads a few strides
//! of the file (64 KiB each unless set), and the walk that numbers the
//! records runs wherever the caller likes while records are read beside it.
//! It reads records and cells as bytes, and leaves turning them into values
//! to the caller.
//!
//! # Telling a table
//!
//! [`read_head`] reads the first rows of a [`ByteSource`]: a file through
//! [`FileSource`], bytes in memory, or a source of your own. [`sniff`] tells
//! from them and the file's name ([`NameHint`]) whether it is a table, which
//! byte separates its cells ([`Separator`]) and whether its first record
//! names the columns ([`Dialect`]).
//!
//! ```
//! # let dir = tempfile::tempdir()?;
//! # let path = dir.path().join("rain.csv");
//! # std::fs::write(
//! #     &path,
//! #     "day;station;mm\n2026-10-01;Lisbon;1,5\n2026-10-02;Porto;12,25\n",
//! # )?;
//! use csvwalker::{
//!     FileSource, HeaderSetting, NameHint, Separator, SeparatorSetting,
//! };
//! use csvwalker::{read_head, sniff};
//!
//! let source = FileSource::open(&path)?;
//! let head = read_head(&source)?;
//! let hint = NameHint::of(&path);
//! let dialect = sniff(
//!     &head.bytes,
//!     hint,
//!     SeparatorSetting::Auto,
//!     HeaderSetting::Auto,
//! )
//! .expect("a .csv file is always read as a table");
//! // Decimal commas, so semicolons between the cells.
//! assert_eq!(dialect.separator, Separator::SEMICOLON);
//! assert!(dialect.header);
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # Any record at once
//!
//! A [`CsvWalker`] moves from record to record anywhere in a source. A record
//! is named by its first byte. Where the walk (below) hasn't been yet, a jump
//! lands where a line starts, and the records found there say they are
//! guessed ([`RecordRange::guessed`]): one may be a part of a record whose
//! quoted cell holds line breaks. Once the walk has passed, they are exact.
//!
//! [`CsvWalker::read_record`] reads a record's bytes, and [`fields`] and
//! [`field_text`] take its cells apart.
//!
//! ```
//! # let dir = tempfile::tempdir()?;
//! # let path = dir.path().join("big.csv");
//! # let rows: String = (0..100_000)
//! #     .map(|n| format!("{n},\"sensor {n}, north\",21.5\n"))
//! #     .collect();
//! # std::fs::write(&path, format!("id,name,reading\n{rows}"))?;
//! use csvwalker::{CsvWalker, FileSource, Separator, field_text, fields};
//!
//! let walker = CsvWalker::new(FileSource::open(&path)?, Separator::COMMA);
//! // The record halfway through, read at once.
//! let middle = walker
//!     .start_at_fraction(0.5)?
//!     .expect("the file holds records");
//! let mut record = Vec::new();
//! let range = walker.read_record(middle, &mut record)?;
//! assert!(range.guessed, "the walk hasn't been there");
//! let mut cells = Vec::new();
//! for cell in fields(&record, walker.separator()) {
//!     let mut text = Vec::new();
//!     field_text(&record, cell, &mut text);
//!     cells.push(String::from_utf8_lossy(&text).into_owned());
//! }
//! assert_eq!(cells[1], format!("sensor {}, north", cells[0]));
//! // And the records after it.
//! let next = walker.next(middle)?.expect("more records follow");
//! assert_eq!(next, range.end);
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # The walk
//!
//! Where a record starts hangs on the quotes of everything before it, so only
//! a walk from the start knows for sure. [`CsvWalker::walk`] goes through the
//! bytes record by record, keeping a mark every [stride](CsvWalker::stride)
//! of bytes and counting records and lines, so that records get their numbers
//! ([`CsvWalker::number`], [`CsvWalker::nth`]) and lines
//! ([`CsvWalker::line_of`]). It blocks until the end of the bytes or until
//! told to stop, and goes on from there the next time; records can be read
//! from other threads meanwhile.
//!
//! ```
//! # let dir = tempfile::tempdir()?;
//! # let path = dir.path().join("big.csv");
//! # let rows: String =
//! #     (0..100_000).map(|n| format!("{n},north,21.5\n")).collect();
//! # std::fs::write(&path, rows)?;
//! use std::sync::Arc;
//! use std::sync::atomic::{AtomicBool, Ordering};
//! use std::thread;
//!
//! use csvwalker::{CsvWalker, FileSource, Separator, WalkStop};
//!
//! let walker =
//!     Arc::new(CsvWalker::new(FileSource::open(&path)?, Separator::COMMA));
//! let cancel = Arc::new(AtomicBool::new(false));
//! let walking = thread::spawn({
//!     let (walker, cancel) = (Arc::clone(&walker), Arc::clone(&cancel));
//!     move || {
//!         walker
//!             .walk(&cancel, |p| eprintln!("{} of {} bytes", p.upto, p.len))
//!     }
//! });
//! // Records are a step away while it walks.
//! let middle = walker.start_at_fraction(0.5)?;
//! // Stop the walk, if it hasn't ended yet ...
//! cancel.store(true, Ordering::Relaxed);
//! let stop = walking.join().expect("the walk didn't panic")?;
//! assert!(matches!(stop, WalkStop::Ended | WalkStop::Cancelled));
//! // ... and go on from where it got, here on this thread to the end.
//! walker.walk(&AtomicBool::new(false), |_| {})?;
//! let end = walker.walk_end().expect("the walk reached the end");
//! assert_eq!((end.records, end.lines), (100_000, 100_000));
//! assert_eq!(walker.nth(99_999)?, walker.last()?);
//! assert!(walker.number(middle.unwrap())?.is_some());
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # Records
//!
//! Records are quoted the RFC 4180 way: a cell starting with `"` may hold
//! separators and line breaks, `""` in it is a quote, and a CR before the LF
//! that ends a record belongs to its line end; a quote in the middle of a
//! cell is a character like any other. A UTF-8 byte-order mark before the
//! first record is no part of its first cell. A quote left open for more than
//! [`scan::STRAY_QUOTE`] bytes is stray: its record ends with the line where
//! it opened, so a broken file never turns into one cell.
//!
//! The [`scan`] module has the pieces for reading records and cells byte by
//! byte, and [`shape`] what the first rows say about the columns.
//! [`is_number`] says whether a cell's text is a number, as tables of figures
//! write them.
//!
//! # Threads, panics and costs
//!
//! The crate starts no thread and catches no panic: [`CsvWalker::walk`] runs
//! where it is called, and a panic from a source unwinds through it, what was
//! found before staying. A caller that reports panics wraps the call.
//!
//! Every failure is an [`io::Error`](std::io::Error): the source's own, or
//! one saying the source ran out before the length it gave
//! ([`UnexpectedEof`](std::io::ErrorKind)) or that a record is too long to
//! hold in memory ([`OutOfMemory`](std::io::ErrorKind)). So the crate has no
//! error type of its own.
//!
//! [`CsvWalker`] says what a walker reads and holds at worst.

#![deny(missing_docs)]
#![warn(missing_debug_implementations)]
#![forbid(unsafe_code)]

mod dialect;
mod fields;
mod head;
mod index;
mod lines;
mod number;
mod records;
pub mod scan;
pub mod shape;
mod source;
mod walk;
mod walker;

pub use dialect::{
    Dialect, HeaderSetting, NameHint, NotASeparator, Separator,
    SeparatorSetting, sniff,
};
pub use fields::{FieldRange, Fields, field_text, fields};
pub use head::{Head, read_head};
pub use index::WalkEnd;
pub use number::is_number;
pub use records::RecordRange;
pub use source::ByteSource;
#[cfg(any(unix, windows))]
pub use source::FileSource;
pub use walk::{WalkProgress, WalkStop};
pub use walker::{CsvWalker, DEFAULT_STRIDE};

/// The README's examples, compiled as doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
