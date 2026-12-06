# Changelog

## 0.1.0 - 2026-12-06

- `CsvWalker`: any record of a source of any size, reached at once: the one
  halfway through a 256 MiB file in 36 µs. Records are named by their first
  byte; `next`, `prev`, `start_of`, `start_at_fraction`, `first` and `last`
  move between them, `range` and `read_record` read them. Where the walk
  hasn't been yet, records start where lines do and say they are guessed.
  `into_source` gives the source back.
- `CsvWalker::walk`: the walk through the bytes that finds where every record
  starts for sure and counts records and lines, so records get their numbers
  (`number`, `nth`) and lines (`line_of`). It walks that file in 83 ms. It
  blocks, says how far it got, stops when told to, goes on from where it got
  the next time, and keeps what it found as the source grows. It starts no
  thread and catches no panic.
- `read_head` and `sniff`: whether a file is a table, which byte separates its
  cells (`Separator`), and whether its first record names the columns
  (`Dialect`), from its name and its first rows. Commas, semicolons, tabs and
  bars are found; any other separator can be given, made with
  `Separator::new` or `Separator::try_from`, which refuses a quote, a line
  feed or a carriage return with a `NotASeparator` error. `SeparatorSetting`
  and `HeaderSetting` say what is given, and are `Auto` by default.
- `fields` and `field_text`: a record's cells and their text, quoted the RFC
  4180 way.
- `ByteSource`: where the bytes come from. Implemented for `FileSource`
  (positional reads, on Unix and Windows; `into_file` gives the file back),
  `[u8]`, `Vec<u8>`, and references, `Box` and `Arc` of a source, and `Rc` of
  one for a walker kept on one thread.
- `shape`: what the first rows say about the columns: how many, which hold
  numbers, and whether they hold any data yet.
- `is_number`: whether a cell's text is a number, as tables of figures write
  them.
- `scan`: the byte-level pieces: `RecordScanner`, fed a record's bytes in
  pieces of any size; `records_start`, past a UTF-8 byte-order mark;
  `unquote`, a cell's quotes taken off piece by piece; and `STRAY_QUOTE`, the
  bound past which an open quote ends its record at its line.
- The README says what the crate is for and what it isn't, how to get
  started, how it compares with other CSV crates, and what it measured.
- Two benches: `cargo bench --bench walk` times the walk and a jump with 40
  steps after it, and `cargo bench --bench compare` times counting a 256 MiB
  file's records and reaching its middle against the `csv` and `simd-csv`
  crates.
