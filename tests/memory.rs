//! What reading records takes from the heap, measured through the global
//! allocator: its own binary. Finding where records end and walking their
//! cells happen for every record read, so they take nothing from the heap; a
//! cell's text goes into a buffer the caller keeps.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;

use csvwalker::scan::{RecordScanner, Scan};
use csvwalker::{Separator, field_text, fields};

/// Counts the allocations of a thread while it asks to be counted.
struct Counted;

thread_local! {
    /// Whether this thread's allocations are counted.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// The allocations counted on this thread.
    static MADE: Cell<usize> = const { Cell::new(0) };
}

/// Counts an allocation, when this thread is counted.
fn count() {
    let _ = COUNTING.try_with(|counting| {
        if counting.get() {
            let _ = MADE.try_with(|m| m.set(m.get() + 1));
        }
    });
}

// SAFETY: every call goes to the system allocator as it is; only counts are
// kept besides, in thread-locals that never allocate.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: as the caller promised for `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: as the caller promised for `layout`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(
        &self,
        at: *mut u8,
        layout: Layout,
        size: usize,
    ) -> *mut u8 {
        count();
        // SAFETY: as the caller promised for `at`, `layout` and `size`.
        unsafe { System.realloc(at, layout, size) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: as the caller promised for `at` and `layout`.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

/// The allocations `f` makes on this thread.
fn allocations_of(f: impl FnOnce()) -> usize {
    MADE.with(|made| made.set(0));
    COUNTING.with(|counting| counting.set(true));
    f();
    COUNTING.with(|counting| counting.set(false));
    MADE.with(Cell::get)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

#[test]
fn reading_records_and_their_cells_takes_nothing_from_the_heap() {
    // Quoted cells over several lines, and a stray quote the scan starts over
    // after.
    let mut bytes = fixture("quoted.csv");
    bytes.extend(fixture("broken-quote.csv"));
    let mut text = Vec::with_capacity(1024);
    let mut records = 0;
    let mut cells = 0;
    let made = allocations_of(|| {
        let mut scanner = RecordScanner::new(Separator::COMMA);
        let mut start = 0;
        let mut at = 0;
        let mut each = |record: &[u8]| {
            records += 1;
            for f in fields(record, Separator::COMMA) {
                text.clear();
                field_text(record, f, &mut text);
                cells += 1;
            }
        };
        while at < bytes.len() {
            let piece = &bytes[at..bytes.len().min(at + 4096)];
            match scanner.feed(piece) {
                Scan::Ends(i) => {
                    at += i;
                    each(&bytes[start..at]);
                    start = at;
                }
                Scan::More if scanner.stray_end().is_some() => {
                    at = start + usize::try_from(scanner.finish()).unwrap();
                    each(&bytes[start..at]);
                    start = at;
                }
                Scan::More => at += piece.len(),
            }
        }
        if scanner.finish() > 0 {
            each(&bytes[start..]);
        }
    });
    assert_eq!(made, 0);
    // The first sample's header and four rows, then the second's 3001 lines.
    assert_eq!(records, 5 + 3001);
    assert!(cells > 4 * 3000);
}
