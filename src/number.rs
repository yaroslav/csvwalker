//! Which cells hold numbers, written as tables of figures write them: the
//! header of a table is told from its data by them, and a reader aligns a
//! column of them right.

/// Whether `text` is a number: an optional sign, digits with digit-group
/// separators, at most one decimal point, and an optional exponent (`e` or
/// `E`, a sign, digits). Spaces around it don't count.
///
/// The decimal point is `.` or `,`, whichever isn't the group separator. A
/// group separator (`,` `.` `'` `’`, a space, a no-break space, a narrow or
/// thin space) follows one to three digits and comes before each further
/// group of three: `1,234.50`, `1.234,50`, `1 234 567`, `12'345.6`. With one
/// `.` or `,` alone, either reading makes a number (`1,5`, `1.500`). Dates,
/// times, versions and addresses (`2026-03-01`, `12:30`, `1.2.3`) are not
/// numbers. It takes time in proportion to the text's length, and nothing
/// from the heap.
///
/// ```
/// use csvwalker::is_number;
///
/// assert!(is_number("1,234.50"));
/// assert!(is_number(" -1.5e3 "));
/// assert!(!is_number("2026-03-01"));
/// ```
#[must_use]
pub fn is_number(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(e) => (&text[..e], Some(&text[e + 1..])),
        None => (text, None),
    };
    if let Some(exponent) = exponent {
        let digits = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    is_mantissa(mantissa)
}

/// Whether `c` may separate groups of digits.
fn is_group_separator(c: char) -> bool {
    matches!(
        c,
        ',' | '.'
            | '\''
            | '\u{2019}'
            | ' '
            | '\u{a0}'
            | '\u{202f}'
            | '\u{2009}'
    )
}

/// Whether `text` is digits with group separators and at most one decimal
/// point.
fn is_mantissa(text: &str) -> bool {
    let mut digits = 0;
    // The digits before the first separator, and since the last one.
    let mut first_run = 0;
    let mut run = 0;
    let mut separators = 0;
    let mut first = None;
    let mut last = None;
    // Whether every run of digits between two separators is three long.
    let mut groups_of_three = true;
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits += 1;
            run += 1;
            continue;
        }
        if !is_group_separator(c) {
            return false;
        }
        match last {
            None => {
                first_run = run;
                first = Some(c);
            }
            Some(before) => {
                // Two separators in a row; or one that isn't the last, so is
                // a group separator, unlike the first.
                if run == 0 || Some(before) != first {
                    return false;
                }
                groups_of_three &= run == 3;
            }
        }
        last = Some(c);
        separators += 1;
        run = 0;
    }
    let (Some(first), Some(last)) = (first, last) else {
        return digits > 0;
    };
    let is_point = |c| c == '.' || c == ',';
    let groups = (1..=3).contains(&first_run) && groups_of_three;
    if separators == 1 && is_point(first) {
        // A decimal point, or a group separator before three digits: either
        // way a number.
        digits > 0
    } else if last == first {
        // Group separators only.
        groups && run == 3
    } else {
        // Group separators, then a decimal point.
        is_point(last) && groups
    }
}
