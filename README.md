# csvwalker

csvwalker is a Rust crate that reads CSV and TSV files of any size without
loading them. It goes to any record at once, so a program can open a huge
table at its middle, at its end or wherever a scroll bar points. Beside that,
it walks the file on a thread of your choosing to number every record for
sure, while records go on being read. Where a streaming reader reads a file
from its first byte to get to a record, csvwalker reads only the part you look
at, and says which records it is sure of.

- **Any record at once.** The record halfway through a 256 MiB file in 36 µs,
  reading 82 KB of it; the same 82 KB at the middle of a 10 GiB source.
  Reading records up to the middle with the `csv` crate takes 168 ms.
- **Every record numbered on the side.** The walk counts the same file's
  4,366,189 records in 83 ms, where `csv`'s `ByteRecord` loop takes 334 ms,
  and other threads read records from the walker meanwhile.
- **Little memory.** After walking that file, the walker holds 197 KB: a
  24-byte mark for each 64 KiB of the file, in a list that doubles as it
  grows.
- **Tells a table.** Its separator, whether it has a header, and which columns
  hold numbers, from its first rows: 0.8 ms for that file's first MiB, with no
  name to go by.
- **Broken files stay readable.** A quote left open ends with its own line
  once it has held 64 KiB: a 71 KB sample with a quote left open on its third
  line reads as its 3,001 lines, not as one cell.
- **No unsafe code.** One dependency (memchr), and Rust 1.88 or later.

```rust,no_run
use csvwalker::{CsvWalker, FileSource, Separator};

fn main() -> std::io::Result<()> {
    let walker =
        CsvWalker::new(FileSource::open("ledger.csv")?, Separator::COMMA);
    let middle = walker
        .start_at_fraction(0.5)?
        .expect("the file holds records");
    let mut record = Vec::new();
    let range = walker.read_record(middle, &mut record)?;
    print!("{}", String::from_utf8_lossy(&record));
    // 2192094,2023-03-22,Aarhus,mirror,258,31.24,8.383e-3,back order
    println!("byte {middle}, guessed: {}", range.guessed);
    // byte 134217708, guessed: true
    Ok(())
}
```

The record is "guessed" because nothing has walked that far yet: see
[Records, guesses and the walk](#records-guesses-and-the-walk).

> [!WARNING]
> This crate was produced entirely by Claude Opus.
> It is nicely tested and benchmarked, but if you are anti-AI, you've been warned.

---

## Contents

- [Getting started](#getting-started)
- [Why another CSV library](#why-another-csv-library)
- [What it is for, and what it isn't](#what-it-is-for-and-what-it-isnt)
- [Records, guesses and the walk](#records-guesses-and-the-walk)
- [Telling a table](#telling-a-table)
- [Threads](#threads)
- [Numbers](#numbers)
- [Platforms](#platforms)
- [License](#license)

## Getting started

1. Make a project and add csvwalker to it from crates.io:

   ```sh
   cargo new tables
   cd tables
   cargo add csvwalker
   ```

2. Put this in `src/main.rs`. It tells how the file is written, prints the
   cells of the record halfway through, and then counts every record:

   ```rust,no_run
   use std::env;
   use std::sync::atomic::AtomicBool;

   use csvwalker::{
       CsvWalker, FileSource, HeaderSetting, NameHint, SeparatorSetting,
       field_text, fields, read_head, sniff,
   };

   fn main() -> std::io::Result<()> {
       let path = env::args().nth(1).expect("name a CSV or TSV file");
       let source = FileSource::open(&path)?;

       // Is it a table, and how is it written?
       let head = read_head(&source)?;
       let auto = (SeparatorSetting::Auto, HeaderSetting::Auto);
       let Some(dialect) =
           sniff(&head.bytes, NameHint::of(&path), auto.0, auto.1)
       else {
           eprintln!("{path} doesn't look like a table");
           std::process::exit(1);
       };
       println!("{dialect:?}");

       // The record halfway through, read at once.
       let walker = CsvWalker::new(source, dialect.separator);
       let middle = walker
           .start_at_fraction(0.5)?
           .expect("the file holds records");
       let mut record = Vec::new();
       walker.read_record(middle, &mut record)?;
       for cell in fields(&record, dialect.separator) {
           let mut text = Vec::new();
           field_text(&record, cell, &mut text);
           println!("{}", String::from_utf8_lossy(&text));
       }

       // Every record counted.
       walker.walk(&AtomicBool::new(false), |progress| {
           eprintln!("{} of {} bytes", progress.upto, progress.len);
       })?;
       println!("{} records", walker.walk_end().unwrap().records);
       Ok(())
   }
   ```

3. Run it on any CSV or TSV file:

   ```sh
   cargo run --release -- ledger.csv
   ```

   On the 256 MiB file the benches write (see [Numbers](#numbers)), it prints:

   ```text
   Dialect { separator: Separator(b','), header: true }
   2192094
   2023-03-22
   Aarhus
   mirror
   258
   31.24
   8.383e-3
   back order
   1048551 of 268435479 bytes
   85983218 of 268435479 bytes
   179306485 of 268435479 bytes
   268435479 of 268435479 bytes
   4366189 records
   ```

4. Read the API documentation, with more examples, on
   [docs.rs](https://docs.rs/csvwalker), or on your machine:

   ```sh
   cargo doc --open -p csvwalker
   ```

Two more programs are in this repository's `examples/`: `count` walks a file
on a thread of its own and stops after ten seconds, and `jump` prints the
records a share of the way through a file. Run them from the repository:

```text
cargo run --release --example count -- ledger.csv
4366188 rows and a header on 4374921 lines, read in 0.10 s

cargo run --release --example jump -- ledger.csv 0.5
byte 134217708 of 268435479, guessed:
  0: 2192094
  1: 2023-03-22
...
```

## Why another CSV library

Each of these is good at what it is made for. What their own documentation
says:

- **[csv] 1.4.0** and **[csv-core] 0.1.13** read and write CSV fast, as a
  stream from the start, with Serde for turning records into your own types.
  - Going back to a record is `Reader::seek` to a `Position`. Its docs say:
    "If the given position does not correspond to a position immediately
    before the start of a record, then the behavior of this reader is
    unspecified." So positions come from earlier reads (`Reader::position`),
    or from an index.
  - Reading goes through `&mut self`: one reader, one place in the file.
- **[csv-index] 0.1.6** (last released in 2019) keeps an index of where each
  record starts, for csv's `seek`.
  - `RandomAccessSimple::create` reads the CSV "until EOF" and writes the
    index to a writer of your choosing; its example writes a file beside the
    data.
  - Its format is 8 bytes a record: worked out from it, 35 MB for the 4.4
    million records of the bench file.
  - Its docs say it "cannot be updated": "if your CSV data has changed since
    the index was created, then the index will need to be regenerated".
- **[csv-sniffer] 0.3.1** (2022) tells a file's delimiter, quote character,
  header row, preamble rows and field types, and opens a `csv` reader set up
  for them. Reading is then csv's.
- **[simd-csv] 0.14.0** (2026) has fast readers built on SIMD. Its `Splitter`
  counts the bench file's records a little faster than csvwalker's walk: 76 ms
  against 83 ms (see [Numbers](#numbers)).
  - Its `Seeker` finds the record after a byte offset in a `Read + Seek`
    stream, through `&mut self`. `find_record_after` gives `None` when it
    finds no record start, which "can typically happen when seeking too close
    to the end of the stream, since this method needs to read ahead of the
    stream to test its heuristics".
  - The `Seeker`'s count is exact only "if the initial sample built when
    instantiating the seeker exhausted the whole stream"; otherwise
    `approx_count` gives "an approximation based on statistics sampled from
    the beginning of the stream and the total stream length".
  - Its docs don't say how a jump treats a quoted cell that holds line breaks,
    nor anything of telling the separator or of files that grow.
- **[polars-io] 0.55.2** and **[arrow-csv] 60.0.0** read tables into columns,
  for analysis. polars-io's `CsvReader` makes "a new DataFrame by reading a
  csv file"; arrow-csv loads records "in batches" and converts them "from
  row-based data to columnar data".

None of them does all of this together, which is what csvwalker is for:

- **any record at once**, from a byte or a share of the file, said to be
  guessed until the walk has passed it, and exact after;
- **a walk beside the reads**: it runs while records are read, stops when told
  and goes on later from where it got, and keeps what it found as the file
  grows;
- **little memory**: 24 bytes a 64 KiB stride walked, held by the walker, with
  no index file;
- **sniffing built in**: decimal commas (so semicolons between the cells), a
  first row that is data rather than a header, and text that isn't a table at
  all;
- **a quote left open is bounded**, so a broken file never turns into one huge
  cell;
- **positional reads shared between threads**: any number of threads read
  records from one walker at once;
- **no unsafe code**.

[csv]: https://docs.rs/csv/1.4.0/csv/
[csv-core]: https://docs.rs/csv-core/0.1.13/csv_core/
[csv-index]: https://docs.rs/csv-index/0.1.6/csv_index/
[csv-sniffer]: https://docs.rs/csv-sniffer/0.3.1/csv_sniffer/
[simd-csv]: https://docs.rs/simd-csv/0.14.0/simd_csv/
[polars-io]: https://docs.rs/polars-io/0.55.2/polars_io/
[arrow-csv]: https://docs.rs/arrow-csv/60.0.0/arrow_csv/

## What it is for, and what it isn't

It is for:

- **viewers and pagers of huge tables**, which show any part of a file at once
  and number the rows as the walk gets there;
- **following a log of records as it grows**: what the walk found stays, and
  the next walk goes on from where it got (`FileSource` takes a file's length
  once, when opened; a source of your own can say the new length);
- **sampling a file without reading it**: records at any shares of the way
  through;
- **jumping to a share of a file**, as a scroll bar does;
- **counting a file's records and lines** on a thread, saying how far it got;
- **telling whether a file is a table**, and how it is written.

It isn't for:

- **writing CSV**: it only reads. Use [csv].
- **turning records into structs**: there is no Serde. Cells come as the bytes
  the file holds; numbers, dates and types of your own are up to you. Use
  [csv].
- **pipes**: a source must read at any offset. Keep what arrives in memory or
  in a file first, and read that.
- **computing over whole tables**: use [polars-io] or [arrow-csv].

## Records, guesses and the walk

- **A record is named by its first byte.** The first record is at 0, and each
  other one starts where the one before ends. `next`, `prev`, `start_of`,
  `start_at_fraction`, `first` and `last` move between records; `range` and
  `read_record` read them.
- **Before the walk gets somewhere, records there are guessed.** csvwalker
  takes the first line start after a multiple of the stride (64 KiB unless
  set) for a record start, and scans records from there. Those records say
  they are guessed (`RecordRange::guessed`): one may be a part of a record
  whose quoted cell holds line breaks.
- **The walk makes them exact.** Where a record starts hangs on the quotes of
  everything before it, so only a walk from the start knows for sure.
  `CsvWalker::walk` goes through the bytes once, keeping a mark every stride
  and counting records and lines. Once it has passed, records are exact and
  have their numbers (`number`, `nth`) and lines (`line_of`).
- **The walk runs where you call it.** It blocks until the end of the bytes or
  until told to stop, says how far it got as it goes, and the next walk goes
  on from where it got. It starts no thread and catches no panic.
- **Files that grow keep what was found.** Marks sit only at record ends that
  more bytes can't move. When a file shrinks or is written anew, `reset` the
  walker.
- **Records as files have them.** Quotes as RFC 4180 has them: separators and
  line breaks inside quoted cells, `""` for a quote. A UTF-8 byte-order mark
  at the start is no part of the first cell, and a CR before a record's LF
  belongs to its line end. A quote left open for more than 64 KiB is stray:
  its record ends with the line where it opened.
- **Bytes come from anything that reads at an offset.** `FileSource` reads a
  file with positional reads; `[u8]` and `Vec<u8>` read memory; `ByteSource`
  is the trait to implement for a source of your own, such as a file read
  through a cache.

## Telling a table

`read_head` reads a source's first rows (its first MiB at most), and `sniff`
tells from them and the file's name:

- **The separator.** A `.tsv` or `.tab` file uses tabs. A `.csv` file uses
  commas, or semicolons when they split the first records better, as where the
  comma is the decimal point. With no such name, the content is a table when 3
  records or more split into the same number of cells, 2 or more, on `,` `;`
  tab or `|`. Commas need more, since prose, logs, JSON and code are full of
  them.
- **The header.** The first record is the header unless it looks like data:
  the columns that hold numbers in most later records hold numbers in it too.
- **Your say.** `SeparatorSetting::Given` and `HeaderSetting::Yes` or `No`
  override either.

`shape::first_rows` then says how many columns there are and which hold
numbers, so a viewer can align them right; `is_number` reads numbers as tables
of figures write them (`1,234.50`, `1.234,50`, `1 234 567`).

## Threads

The crate starts no thread of its own: a walk runs where it is called, until
the end of the file or until it is told to stop. A walker can be shared, so
records can be read on one thread while another walks:

```rust,no_run
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use csvwalker::{CsvWalker, FileSource, Separator};

fn main() -> std::io::Result<()> {
    let walker = Arc::new(CsvWalker::new(
        FileSource::open("big.csv")?,
        Separator::COMMA,
    ));
    let cancel = Arc::new(AtomicBool::new(false));
    let walking = thread::spawn({
        let (walker, cancel) = (Arc::clone(&walker), Arc::clone(&cancel));
        move || {
            walker
                .walk(&cancel, |p| eprintln!("{} of {} bytes", p.upto, p.len))
        }
    });

    // Meanwhile, any record is a step away.
    let last = walker.last()?;
    println!("the last record starts at byte {last:?}");

    // Stop the walk: the next one goes on from where it got.
    cancel.store(true, Ordering::Relaxed);
    walking.join().expect("the walk panicked")?;
    Ok(())
}
```

## Numbers

Measured on an Apple M1 Pro with Rust 1.99.1, the file in the page cache, one
run at a load average of about 4. Run them with:

```sh
cargo bench --bench compare
```

The bench writes a 256 MiB file shaped like a shop's ledger
(`benches/common/mod.rs`) into a temporary directory and removes it at the
end: 4,366,189 records of 8 cells, about one in 50 with a quoted note holding
a comma, one in 500 with a line break too. Every reader reads 1 MiB at a time
and opens the file anew each time.

| Every record counted | Time |
|---|---|
| csvwalker, `CsvWalker::walk` | 83 ms |
| csv 1.4.0, `Reader::read_byte_record` in a loop | 334 ms |
| simd-csv 0.14.0, `Splitter::count_records` | 76 ms |

| The record halfway through | Time |
|---|---|
| csvwalker, `CsvWalker::start_at_fraction(0.5)` | 36 µs |
| csv 1.4.0, records read until half the file is behind | 168 ms |

The walk is a little slower than simd-csv's `Splitter`, which only counts: the
walk also keeps a mark every stride and counts lines. Outside quotes it stops
only at quotes and line ends, so cells holding no quote cost it nothing.
After a cell holding a quote of its text, such as a height like `5'11"`, it
goes from separator to separator until its record ends or a quoted cell
opens, since the cells after are likely to hold such quotes too: a 64 MiB TSV
with such a height in every cell walks in 120 ms, where a scan that stops at
every separator takes 114 ms. When counting is all you need, the `Splitter`
is the fastest here.

Memory, worked out from the stride and checked with a counting allocator:

- **Marks.** 24 bytes each, one a stride walked: 4,097 marks for the 256 MiB
  file, 98 KB. The list grows by doubling, so after the walk the walker held
  197 KB. At the default stride, 10 GB of file takes 3.7 MB of marks, 7.3 MB
  at most while the list grows.
- **While walking.** The walk holds a megabyte of the file it reads through:
  1.25 MB at its peak for this file.
- **A jump.** It reads 82 KB here, and holds no more than that while it reads.
  The record starts of the last four intervals read are kept, 8 bytes a
  record.

The walk's own bench, `cargo bench --bench walk`, times the walk and a jump
with 40 steps after it.

## Platforms

Pure Rust, with no unsafe code. Files are read through the system on Unix and
Windows; elsewhere, bytes in memory and sources of your own still work. Rust
1.88 or later.

## Assisted by

Claude Opus 5.5+

## License

MIT
