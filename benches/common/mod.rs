//! The file both benches read: a CSV file of 256 MiB shaped like a shop's
//! ledger, written into a temporary directory the first time a bench needs
//! it, and gone with the directory once they have all run. Its records hold
//! an id, a date, a city, a product, a quantity, a price, a ratio and a note;
//! about one note in 50 is quoted and holds a comma, one in 500 a line break
//! too.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// How long the file is, or a little more: it ends on a whole record.
pub const SIZE: u64 = 256 << 20;

/// The file, in a directory of its own that goes with it.
pub struct Big {
    _dir: TempDir,
    pub path: PathBuf,
}

impl Big {
    pub fn new() -> Big {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.csv");
        write_ledger(&path, SIZE).unwrap();
        Big { _dir: dir, path }
    }
}

/// A small generator of numbers that look random, the same every run.
struct Dice(u64);

impl Dice {
    /// The next number below `n`.
    fn below(&mut self, n: u64) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    /// One of `words`.
    fn pick<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[self.below(words.len() as u64) as usize]
    }
}

/// Writes a ledger of `size` bytes or a little more to `path`: a header, then
/// records numbered from 1, each with one of 1000 bodies in turn.
fn write_ledger(path: &Path, size: u64) -> io::Result<()> {
    let cities = [
        "Lisbon",
        "Porto",
        "Tallinn",
        "Riga",
        "Vilnius",
        "Ljubljana",
        "Valletta",
        "Bergen",
        "Turku",
        "Gdansk",
        "Brno",
        "Graz",
        "Ghent",
        "Utrecht",
        "Aarhus",
    ];
    let products = [
        "lamp", "kettle", "notebook", "stool", "shelf", "mug", "blanket",
        "teapot", "ladder", "basket", "candle", "clock", "mirror", "rug",
        "vase",
    ];
    let notes = [
        "in stock",
        "back order",
        "discontinued",
        "on display",
        "seasonal",
        "clearance",
        "new",
        "returned",
    ];
    let mut dice = Dice(1);
    let bodies: Vec<String> = (0..1000)
        .map(|k| {
            let note = dice.pick(&notes);
            let note = if k % 500 == 0 {
                format!("\"{note}, see the store\nchecked again\"")
            } else if k % 50 == 0 {
                format!("\"{note}, see the store\"")
            } else {
                note.to_owned()
            };
            format!(
                ",20{:02}-{:02}-{:02},{},{},{},{}.{:02},{}.{:03}e-3,{note}\n",
                20 + dice.below(7),
                1 + dice.below(12),
                1 + dice.below(28),
                dice.pick(&cities),
                dice.pick(&products),
                1 + dice.below(500),
                dice.below(1000),
                dice.below(100),
                1 + dice.below(9),
                dice.below(1000),
            )
        })
        .collect();
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let header = b"id,date,city,product,quantity,price,ratio,note\n";
    out.write_all(header)?;
    let mut written = header.len() as u64;
    let mut n = 1;
    while written < size {
        let id = n.to_string();
        let body = &bodies[n % bodies.len()];
        out.write_all(id.as_bytes())?;
        out.write_all(body.as_bytes())?;
        written += (id.len() + body.len()) as u64;
        n += 1;
    }
    out.flush()
}
