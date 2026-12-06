//! The same 256 MiB file (see `common`) read three ways, each reading 1 MiB
//! at a time:
//!
//! - `count_256mib`: every record counted, by this crate's walk, by the `csv`
//!   crate's `ByteRecord` loop and by the `simd-csv` crate's `Splitter`, its
//!   fastest reader, which finds where records end and nothing else;
//! - `middle_256mib`: the record halfway through the file reached, by this
//!   crate's `start_at_fraction(0.5)` and by reading records with the `csv`
//!   crate until half the file is behind.
//!
//! Each counts the header as a record, and opens the file anew every time.

mod common;

use std::fs::File;
use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use criterion::{Criterion, SamplingMode, criterion_group, criterion_main};
use csvwalker::{ByteSource, CsvWalker, FileSource, Separator};

use common::Big;

/// What each reader reads at a time: as much as the walk does.
const READ: usize = 1 << 20;

/// The records of the file, by this crate's walk.
fn walk_records(path: &Path) -> u64 {
    let walker =
        CsvWalker::new(FileSource::open(path).unwrap(), Separator::COMMA);
    walker.walk(&AtomicBool::new(false), |_| {}).unwrap();
    walker.walk_end().unwrap().records
}

/// The records of the file, by the `csv` crate's `ByteRecord` loop.
fn csv_records(path: &Path) -> u64 {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(READ)
        .from_path(path)
        .unwrap();
    let mut record = csv::ByteRecord::new();
    let mut records = 0;
    while reader.read_byte_record(&mut record).unwrap() {
        records += 1;
    }
    records
}

/// The records of the file, by the `simd-csv` crate's `Splitter`.
fn simd_csv_records(path: &Path) -> u64 {
    simd_csv::SplitterBuilder::with_capacity(READ)
        .has_headers(false)
        .from_reader(File::open(path).unwrap())
        .count_records()
        .unwrap()
}

/// Where the record halfway through the file starts, by this crate's jump.
fn walker_middle(path: &Path) -> u64 {
    let walker =
        CsvWalker::new(FileSource::open(path).unwrap(), Separator::COMMA);
    walker.start_at_fraction(0.5).unwrap().unwrap()
}

/// Where the first record past half the file starts, read to with the `csv`
/// crate.
fn csv_middle(path: &Path) -> u64 {
    let half = FileSource::open(path).unwrap().len() / 2;
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(READ)
        .from_path(path)
        .unwrap();
    let mut record = csv::ByteRecord::new();
    while reader.position().byte() < half {
        assert!(reader.read_byte_record(&mut record).unwrap());
    }
    reader.position().byte()
}

fn compare(c: &mut Criterion) {
    let big = Big::new();
    let path = big.path.as_path();
    // The three agree on what they count, and the two ways to the middle land
    // a record apart at most: the jump on the record holding the middle byte,
    // the reading on the next.
    let records = walk_records(path);
    assert_eq!(csv_records(path), records);
    assert_eq!(simd_csv_records(path), records);
    let walker =
        CsvWalker::new(FileSource::open(path).unwrap(), Separator::COMMA);
    let middle = walker_middle(path);
    assert_eq!(walker.next(middle).unwrap(), Some(csv_middle(path)));

    let mut group = c.benchmark_group("count_256mib");
    group
        .sampling_mode(SamplingMode::Flat)
        .sample_size(10)
        .measurement_time(Duration::from_secs(20));
    group.bench_function("csvwalker_walk", |b| {
        b.iter(|| black_box(walk_records(path)))
    });
    group.bench_function("csv_byte_records", |b| {
        b.iter(|| black_box(csv_records(path)))
    });
    group.bench_function("simd_csv_splitter", |b| {
        b.iter(|| black_box(simd_csv_records(path)))
    });
    group.finish();

    let mut group = c.benchmark_group("middle_256mib");
    group
        .sampling_mode(SamplingMode::Flat)
        .sample_size(10)
        .measurement_time(Duration::from_secs(10));
    group.bench_function("csvwalker_start_at_fraction", |b| {
        b.iter(|| black_box(walker_middle(path)))
    });
    group.bench_function("csv_read_half", |b| {
        b.iter(|| black_box(csv_middle(path)))
    });
    group.finish();
}

criterion_group!(benches, compare);
criterion_main!(benches);
