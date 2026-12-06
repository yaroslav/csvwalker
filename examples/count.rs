//! Counts the records and lines of a CSV or TSV file, walking it on a thread
//! of its own while the main thread waits, and stops the walk after ten
//! seconds:
//!
//! ```text
//! cargo run --release --example count -- FILE
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, io, process, thread};

use csvwalker::{
    ByteSource, CsvWalker, FileSource, HeaderSetting, NameHint,
    SeparatorSetting, WalkStop, read_head, sniff,
};

/// How long the walk may take.
const WITHIN: Duration = Duration::from_secs(10);

fn main() -> io::Result<()> {
    let Some(path) = env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: count FILE");
        process::exit(2);
    };
    let source = FileSource::open(&path)?;
    let head = read_head(&source)?;
    // As the file's name and first rows say.
    let auto = (SeparatorSetting::Auto, HeaderSetting::Auto);
    let Some(dialect) =
        sniff(&head.bytes, NameHint::of(&path), auto.0, auto.1)
    else {
        eprintln!(
            "count: {} doesn't look like a table; name it .csv or .tsv \
             to read it as one",
            path.display()
        );
        process::exit(1);
    };
    let walker = Arc::new(CsvWalker::new(source, dialect.separator));

    let cancel = Arc::new(AtomicBool::new(false));
    let walking = thread::spawn({
        let (walker, cancel) = (Arc::clone(&walker), Arc::clone(&cancel));
        move || {
            walker.walk(&cancel, |p| {
                eprint!("\r{}%", p.upto * 100 / p.len.max(1));
            })
        }
    });
    let started = Instant::now();
    while !walking.is_finished() {
        if started.elapsed() > WITHIN {
            cancel.store(true, Ordering::Relaxed);
        }
        thread::sleep(Duration::from_millis(10));
    }
    eprintln!();

    match walking.join().expect("the walk panicked")? {
        WalkStop::Ended => {
            let end = walker.walk_end().expect("the walk reached the end");
            let rows =
                end.records - u64::from(dialect.header && end.records > 0);
            let header = if dialect.header { " and a header" } else { "" };
            println!(
                "{rows} rows{header} on {} lines, read in {:.2} s",
                end.lines,
                started.elapsed().as_secs_f64()
            );
        }
        WalkStop::Cancelled => println!(
            "stopped after {} s, {} of {} bytes walked",
            WITHIN.as_secs(),
            walker.walked_upto(),
            walker.source().len()
        ),
        // Only another walk of the same walker, or a reset, would get in its
        // way.
        stop => unreachable!("{stop:?}: the walk is the only one"),
    }
    Ok(())
}
