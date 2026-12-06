//! Telling a table: the separator and header a file has, found by its name
//! and its first rows, and the columns those rows have; and text of other
//! kinds taken for no table.
//!
//! The samples in `tests/fixtures/` hold made-up data and serve for trying
//! files by hand too. Most are written out as they are. The others were made
//! with:
//!
//! ```text
//! # wide.csv: a station and 39 readings a row
//! awk 'BEGIN { printf "station";
//!     for (c = 1; c <= 39; c++) printf ",h%02d", c; printf "\n"
//!     split("NORTH-1 NORTH-2 HARBOUR HILLTOP VALLEY", s, " ")
//!     for (r = 1; r <= 5; r++) { printf "%s", s[r]
//!         for (c = 1; c <= 39; c++)
//!             printf ",%.1f", 4 + ((r * 37 + c * 13) % 120) / 10
//!         printf "\n" } }' > wide.csv
//! # broken-quote.csv: a quote opened on line 3 and never closed, then 70 KB
//! # of plain rows
//! awk 'BEGIN { print "id,product,note,price";
//!     print "1,Desk lamp,warm light,34.90"
//!     print "2,Bookshelf,\"oak finish,129.00"
//!     split("Stool,Mug,Teapot,Basket,Candle,Clock,Mirror,Rug,Vase,Blanket",
//!         p, ",")
//!     split("pine,stoneware,cast iron,willow,beeswax,walnut," \
//!         "round,wool,glass,linen", q, ",")
//!     for (n = 3; n <= 3000; n++) { i = (n % 10) + 1
//!         printf "%d,%s,%s,%d.%02d\n", n, p[i], q[i],
//!             5 + (n * 7) % 90, (n * 13) % 100 } }' \
//!     > broken-quote.csv
//! ```
//!
//! `bom.csv` starts with the UTF-8 byte-order mark (EF BB BF), right before a
//! quoted cell. `unicode.csv` writes its accents as combining marks after the
//! letter (`e` U+0301), its kana in halfwidth forms with the voiced marks as
//! characters of their own (U+FF9E, U+FF9F), and its people at work as emoji
//! ZWJ sequences (U+1F469 U+200D U+1F52C).

use csvwalker::shape::first_rows;
use csvwalker::{
    Dialect, HeaderSetting, NameHint, Separator, SeparatorSetting, sniff,
};
use std::path::{Path, PathBuf};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap()
}

/// `head` read as its name says, with nothing overridden.
fn sniffed(head: &[u8], hint: NameHint) -> Option<Dialect> {
    sniff(head, hint, SeparatorSetting::Auto, HeaderSetting::Auto)
}

/// A table's separator, whether it has a header, and its columns.
type Table = (char, bool, usize);

/// The separator and header `sniff` finds, with the number of columns the
/// first rows have.
fn table_of(bytes: &[u8], hint: NameHint) -> Option<Table> {
    sniffed(bytes, hint).map(|dialect| {
        let shape = first_rows(bytes, dialect, true);
        (
            char::from(dialect.separator.get()),
            dialect.header,
            shape.columns,
        )
    })
}

#[test]
fn separator_and_header_are_found_in_the_samples() {
    // Each sample read by its own name, then as if it had none (standard
    // input, a .txt file).
    let samples: [(&str, Option<Table>, Option<Table>); 13] = [
        ("simple.csv", Some((',', true, 5)), Some((',', true, 5))),
        // Decimal commas: a .csv name still splits on the semicolons.
        ("semicolon.csv", Some((';', true, 5)), Some((';', true, 5))),
        // Separators and line breaks inside quotes don't count.
        ("quoted.csv", Some((',', true, 4)), Some((',', true, 4))),
        ("wide.csv", Some((',', true, 40)), Some((',', true, 40))),
        ("long-cells.csv", Some((',', true, 4)), Some((',', true, 4))),
        // Every number column holds a number in the first record too: it is
        // data.
        (
            "no-header.csv",
            Some((',', false, 5)),
            Some((',', false, 5)),
        ),
        // Its rows don't agree on a count: only its name makes it a table.
        ("ragged.csv", Some((',', true, 5)), None),
        ("unicode.csv", Some((',', true, 5)), Some((',', true, 5))),
        ("bom.csv", Some((',', true, 3)), Some((',', true, 3))),
        // Commas in its cells, but tabs between them.
        ("data.tsv", Some(('\t', true, 5)), Some(('\t', true, 5))),
        ("table.txt", Some(('|', true, 5)), Some(('|', true, 5))),
        // The quote left open on line 3 runs past the first 64 KiB, so only
        // two records end there: too few for a table without a name.
        ("broken-quote.csv", Some((',', true, 4)), None),
        ("numbers.csv", Some((',', true, 5)), Some((',', true, 5))),
    ];
    for (name, by_name, unnamed) in samples {
        let bytes = fixture(name);
        let hint = NameHint::of(fixture_path(name));
        assert_eq!(table_of(&bytes, hint), by_name, "{name} by its name");
        assert_eq!(
            table_of(&bytes, NameHint::Other),
            unnamed,
            "{name} without a name"
        );
    }
}

#[test]
fn text_that_isnt_a_table_is_not_taken_for_one() {
    let texts: [(&str, &[u8]); 7] = [
        (
            "prose with commas",
            b"The ferry left at dawn, as it always did, and the harbour was \
              quiet.\n\
              By noon the wind had turned, and the gulls came in over the \
              roofs.\n\
              Nobody minded the rain.\n\
              In the evening, the lamps along the quay were lit one by one, \
              slowly.\n",
        ),
        (
            "a web server's access log",
            b"203.0.113.7 - - [09/Oct/2026:10:00:01 +0000] \"GET /index.html \
              HTTP/1.1\" 200 5120 \
              \"-\" \"Mozilla/5.0 (X11; Linux x86_64; rv:131.0) \
              Gecko/20100101 Firefox/131.0\"\n\
              198.51.100.23 - - [09/Oct/2026:10:00:02 +0000] \"GET \
              /style.css HTTP/1.1\" 200 1432 \
              \"https://example.org/\" \"Mozilla/5.0 (Macintosh; Intel Mac \
              OS X 14_6) \
              AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 \
              Safari/605.1.15\"\n\
              192.0.2.44 - - [09/Oct/2026:10:00:05 +0000] \"POST /api/cart \
              HTTP/1.1\" 201 87 \
              \"-\" \"curl/8.9.1\"\n\
              203.0.113.7 - - [09/Oct/2026:10:00:09 +0000] \"GET \
              /favicon.ico HTTP/1.1\" 404 0 \
              \"-\" \"Mozilla/5.0 (X11; Linux x86_64; rv:131.0) \
              Gecko/20100101 Firefox/131.0\"\n",
        ),
        (
            "an application's log",
            b"2026-10-09 10:00:01 INFO  starting, version 2.4.1\n\
              2026-10-09 10:00:01 INFO  listening on port 8080\n\
              2026-10-09 10:00:02 WARN  cache is cold, warming up, this may \
              take a while\n\
              2026-10-09 10:00:07 INFO  ready\n",
        ),
        (
            "Rust code",
            b"fn area(width: u32, height: u32) -> u32 {\n\
              \x20   let (w, h) = (width, height);\n\
              \x20   w * h\n\
              }\n\
              \n\
              fn main() {\n\
              \x20   println!(\"{}\", area(3, 4));\n\
              }\n",
        ),
        ("one column", b"apples\npears\nplums\nfigs\ncherries\n"),
        ("two lines", b"city,population\nLisbon,545000\n"),
        ("nothing", b""),
    ];
    for (what, text) in texts {
        assert_eq!(sniffed(text, NameHint::Other), None, "{what}");
        // A .csv name decides by itself.
        assert!(sniffed(text, NameHint::Csv).is_some(), "{what} named .csv");
    }
}

#[test]
fn comma_text_without_a_name_is_a_table_only_when_it_looks_like_one() {
    let not_tables: [(&str, &[u8]); 10] = [
        (
            "a log with comma milliseconds",
            b"2026-10-09 10:00:01,123 INFO Started\n\
              2026-10-09 10:00:01,456 INFO Listening\n\
              2026-10-09 10:00:02,789 WARN Cold cache\n\
              2026-10-09 10:00:03,012 INFO Ready\n",
        ),
        (
            "JSON Lines",
            b"{\"a\":1,\"b\":2,\"c\":3}\n\
              {\"a\":4,\"b\":5,\"c\":6}\n  {\"a\":7,\"b\":8,\"c\":9}\n",
        ),
        ("a JSON array over lines", b"[1,2,3]\n[4,5,6]\n[7,8,9]\n"),
        (
            "SQL inserts",
            b"INSERT INTO t VALUES (1, 'a', 2);\nINSERT INTO t VALUES (2, \
              'b', 3);\n\
              INSERT INTO t VALUES (3, 'c', 4);\n",
        ),
        ("a tab before a brace", b"a,b,c\n\t{d,e,f\ng,h,i\n"),
        ("a brace on a later record", b"a,b,c\nd,e,f\n{g,h,i\n"),
        ("calls", b"foo(a, b, c);\nbar(d, e, f);\nbaz(g, h, i);\n"),
        (
            "prose",
            b"Well, then, we left.\nAfter that, again, nothing.\n\
              So, yes, it ended.\n",
        ),
        ("key and value", b"host,example.org\nport,8080\nmode,fast\n"),
        ("two columns of commas", b"a,b\nc,d\ne,f\n"),
    ];
    for (what, text) in not_tables {
        assert_eq!(sniffed(text, NameHint::Other), None, "{what}");
    }
    // A name, or a forced separator, still makes the same text a table.
    for text in [
        &b"host,example.org\nport,8080\nmode,fast\n"[..],
        b"a, b, c\nd, e, f\n",
    ] {
        assert!(sniffed(text, NameHint::Csv).is_some());
    }
    let forced = sniff(
        b"a,b\nc,d\ne,f\n",
        NameHint::Other,
        SeparatorSetting::Given(Separator::COMMA),
        HeaderSetting::Auto,
    );
    assert_eq!(forced.map(|d| d.separator), Some(Separator::COMMA));

    let tables: [(&str, &[u8], char); 8] = [
        (
            "psql style",
            b"id,name,qty\n1,pen,10\n2,ink,4\n3,pad,7\n",
            ',',
        ),
        (
            "a minority with a space inside a cell",
            b"id,name,qty\n1,red pen, 10\n2,ink,4\n3,pad,7\n4,tape,9\n",
            ',',
        ),
        (
            "quoted cells holding comma and space",
            b"\"a, b\",\"c, d\",x\n\"e, f\",\"g, h\",y\n\
              \"i, j\",\"k, l\",z\n",
            ',',
        ),
        ("semicolons in two columns", b"a;b\nc;d\ne;f\n", ';'),
        (
            "semicolons ending only some records",
            b"a;b;\nc;d;\ne;f;g\n",
            ';',
        ),
        ("tabs in two columns", b"a\tb\nc\td\ne\tf\n", '\t'),
        ("bars in two columns", b"a|b\nc|d\ne|f\n", '|'),
        // Commas fail the rule; the semicolons split evenly.
        (
            "semicolons beside spaced commas",
            b"a, b;1\nc, d;2\ne, f;3\n",
            ';',
        ),
    ];
    for (what, text, separator) in tables {
        let found = sniffed(text, NameHint::Other)
            .map(|d| char::from(d.separator.get()));
        assert_eq!(found, Some(separator), "{what}");
    }
}

#[test]
fn the_header_is_the_first_record_unless_it_looks_like_data() {
    for (text, header) in [
        // No column holds numbers: the first record names the columns.
        (&b"name,city\nlamp,Porto\nmug,Riga\n"[..], true),
        (b"item,qty\nlamp,3\nmug,12\n", true),
        (b"lamp,3\nmug,12\nvase,7\n", false),
        // Every number column has to hold a number in the first record.
        (b"7,qty\n1,3\n2,12\n", true),
        // A column holds numbers when most of its later cells are numbers ...
        (b"1,2\nlamp,5\nmug,6\nvase,old\n", false),
        (b"1,2\nlamp,5\nmug,new\nvase,old\n", true),
        // ... empty cells left out.
        (b"1,2\nlamp,\nmug,7\nvase,\n", false),
        // One record only: nothing says it is data.
        (b"10,20,30\n", true),
    ] {
        let dialect = sniffed(text, NameHint::Csv).unwrap();
        assert_eq!(
            dialect.header,
            header,
            "{:?}",
            String::from_utf8_lossy(text)
        );
    }
}

#[test]
fn a_table_without_a_name_needs_three_records_that_agree() {
    for (text, found) in [
        (&b"a,b,x\nc,d,y\ne,f,z\n"[..], Some(',')),
        // The last record needs no line end.
        (b"a,b,x\nc,d,y\ne,f,z", Some(',')),
        // Empty lines at the end are no records of the table, nor are lines
        // of spaces and tabs alone.
        (b"a,b,x\nc,d,y\ne,f,z\n\n\n", Some(',')),
        (b"a,b,x\nc,d,y\ne,f,z\n \n", Some(',')),
        (b"a,b,x\nc,d,y\ne,f,z\n\t \r\n\n  ", Some(',')),
        // An empty line between is a record of one cell, and so is one of
        // spaces ...
        (b"a,b,x\n\nc,d,y\ne,f,z\n", None),
        (b"a,b,x\n \nc,d,y\ne,f,z\n", None),
        // ... while a row of empty cells between is a record like any other.
        (b"a\tb\n\t\nc\td\ne\tf\n", Some('\t')),
        (b"a,b,x\nc,d,y\ne,f,z,w\n", None),
        // A record cut off by the end of what was read doesn't count against
        // it.
        (b"a,b,x\nc,d,y\ne,f,z\ng", Some(',')),
        (b"a,b,x\nc,d,y\ne", None),
        // A comma on every line, and a semicolon on every line too: commas
        // come first when they make a table, else the semicolon does.
        (b"a,b,c;x\nd,e,f;y\ng,h,i;z\n", Some(',')),
        (b"a,b;c\nd,e;f\ng,h;i\n", Some(';')),
        (b"a,b;c\nd;e\ng,h;i\n", Some(';')),
        (b"a\tb\nc\td\ne\tf\n", Some('\t')),
        (b"a|b\nc|d\ne|f\n", Some('|')),
        // Separators inside quotes don't count, line breaks inside quotes end
        // nothing.
        (b"\"a,b\",c,x\n\"d\ne\",f,y\ng,h,z\n", Some(',')),
        // A quote in the middle of a cell is only a character.
        (
            b"5\" screen,x,1\n7\" screen,y,2\n9\" screen,z,3\n",
            Some(','),
        ),
    ] {
        let found_by = sniffed(text, NameHint::Other)
            .map(|d| char::from(d.separator.get()));
        assert_eq!(found_by, found, "{:?}", String::from_utf8_lossy(text));
    }
}
