//! Opens a CSV or TSV file of any size, goes to a record part of the way
//! through it before anything else is read (halfway unless told), and prints
//! that record's cells and the next few records:
//!
//! ```text
//! cargo run --release --example jump -- FILE [FRACTION]
//! ```

use std::path::PathBuf;
use std::{env, io, process};

use csvwalker::{
    ByteSource, CsvWalker, FileSource, HeaderSetting, NameHint,
    SeparatorSetting, field_text, fields, read_head, sniff,
};

/// The records printed after the first.
const MORE: usize = 4;

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let Some(path) = args.next().map(PathBuf::from) else {
        eprintln!("usage: jump FILE [FRACTION]");
        process::exit(2);
    };
    let fraction =
        match args.next().map(|f| f.to_string_lossy().parse::<f64>()) {
            None => 0.5,
            Some(Ok(f)) => f,
            Some(Err(e)) => {
                eprintln!("jump: the fraction: {e}");
                process::exit(2);
            }
        };
    let source = FileSource::open(&path)?;
    let head = read_head(&source)?;
    let auto = (SeparatorSetting::Auto, HeaderSetting::Auto);
    let Some(dialect) =
        sniff(&head.bytes, NameHint::of(&path), auto.0, auto.1)
    else {
        eprintln!(
            "jump: {} doesn't look like a table; name it .csv or .tsv \
             to read it as one",
            path.display()
        );
        process::exit(1);
    };
    let walker = CsvWalker::new(source, dialect.separator);

    let len = walker.source().len();
    let mut at = walker.start_at_fraction(fraction)?;
    let mut record = Vec::new();
    let mut text = Vec::new();
    for _ in 0..=MORE {
        let Some(id) = at else { break };
        let range = walker.read_record(id, &mut record)?;
        // Not walked yet: the record starts where a line does, which is a
        // guess.
        let guessed = if range.guessed { ", guessed" } else { "" };
        println!("byte {id} of {len}{guessed}:");
        for (column, cell) in fields(&record, walker.separator()).enumerate()
        {
            text.clear();
            field_text(&record, cell, &mut text);
            println!("  {column}: {}", String::from_utf8_lossy(&text));
        }
        at = walker.next(id)?;
    }
    Ok(())
}
