//! A CSV file of 256 MiB (see `common`): the walk through all its records,
//! and a jump to its middle and the 40 records after it before the walk has
//! been there.

mod common;

use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use criterion::{Criterion, SamplingMode, criterion_group, criterion_main};
use csvwalker::{CsvWalker, FileSource, Separator};

use common::Big;

/// The records a jump steps through.
const STEPS: usize = 40;

/// Opens the file, jumps to its middle and steps through the records after
/// it, all guessed; the bytes those records take.
fn jump(path: &Path) -> u64 {
    let walker =
        CsvWalker::new(FileSource::open(path).unwrap(), Separator::COMMA);
    let mut at = walker.start_at_fraction(0.5).unwrap();
    let mut bytes = 0;
    for _ in 0..STEPS {
        let Some(id) = at else { break };
        let range = walker.range(id).unwrap();
        assert!(range.guessed);
        bytes += range.end - range.start;
        at = walker.next(id).unwrap();
    }
    bytes
}

fn walk(c: &mut Criterion) {
    let mut big: Option<Big> = None;
    let mut group = c.benchmark_group("walk");
    group
        .sampling_mode(SamplingMode::Flat)
        .sample_size(10)
        .measurement_time(Duration::from_secs(10));
    group.bench_function("records_256mib", |b| {
        let big = big.get_or_insert_with(Big::new);
        b.iter(|| {
            let walker = CsvWalker::new(
                FileSource::open(&big.path).unwrap(),
                Separator::COMMA,
            );
            walker.walk(&AtomicBool::new(false), |_| {}).unwrap();
            black_box(walker.walk_end())
        });
    });
    group.finish();
    let mut group = c.benchmark_group("jump");
    group.bench_function("guessed_256mib", |b| {
        let big = big.get_or_insert_with(Big::new);
        b.iter(|| black_box(jump(&big.path)));
    });
    group.finish();
}

criterion_group!(benches, walk);
criterion_main!(benches);
