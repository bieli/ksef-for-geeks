//! Text helpers: everything shown on screen or written to disk that comes from
//! an invoice is untrusted input (any company can send you one).

use jiff::tz::TimeZone;
use jiff::{Timestamp, civil::Date};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

/// Removes control characters (terminal escapes) and invisible/bidi characters
/// that could make text look different from what it is. Whitespace is collapsed
/// to plain spaces.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\n' | '\t' | '\r' => Some(' '),
            c if c.is_control() => None,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}' => None,
            c => Some(c),
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Cuts text to `width` terminal columns, marking the cut with `…`.
pub fn fit(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// Amount in the smallest currency unit, so sums do not accumulate float error.
pub fn cents(amount: f64) -> i128 {
    (amount * 100.0).round() as i128
}

/// `-1234567` -> `-12 345.67`.
pub fn money(cents: i128) -> String {
    let abs = cents.unsigned_abs();
    group(&format!("{}{}.{:02}", if cents < 0 { "-" } else { "" }, abs / 100, abs % 100))
}

/// Groups thousands in a decimal number taken from XML, keeping its precision.
pub fn group(number: &str) -> String {
    let (sign, rest) = number.strip_prefix('-').map_or(("", number), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, ""), |(i, f)| (i, f));
    if int.is_empty() || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return number.to_owned();
    }
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// Pads to `width` columns, cutting what does not fit.
pub fn pad(s: &str, width: usize, right: bool) -> String {
    let s = fit(s, width);
    let fill = " ".repeat(width.saturating_sub(s.width()));
    if right { fill + &s } else { s + &fill }
}

/// KSeF dates are Polish local dates, whatever the zone of this computer is.
pub fn warsaw() -> TimeZone {
    TimeZone::get("Europe/Warsaw").unwrap_or_else(|_| TimeZone::system())
}

pub fn today() -> Date {
    Timestamp::now().to_zoned_datetime(warsaw()).date()
}

pub fn datetime(t: Timestamp) -> String {
    t.to_zoned_datetime(warsaw()).strftime("%Y-%m-%d %H:%M").to_string()
}

pub fn clock(t: Timestamp) -> String {
    t.to_zoned_datetime(warsaw()).strftime("%H:%M:%S").to_string()
}

/// A single safe path component: no separators, no leading dot, bounded length.
pub fn file_name(s: &str) -> String {
    let name: String = s
        .chars()
        .take(120)
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() { "_".to_owned() } else { name.to_owned() }
}

/// Quotes a CSV field. Text that a spreadsheet would run as a formula gets a
/// leading apostrophe: names and numbers on invoices are chosen by the sender.
pub fn csv_text(s: &str) -> String {
    let s = clean(s);
    let risky = s.starts_with(['=', '+', '-', '@']);
    format!("\"{}{}\"", if risky { "'" } else { "" }, s.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_terminal_escapes_and_bidi() {
        assert_eq!(clean("a\u{1b}[2Jb\u{202e}c\nd"), "a[2Jbc d");
    }

    #[test]
    fn formats_money() {
        assert_eq!(money(cents(1_234_567.891)), "1 234 567.89");
        assert_eq!(money(-5), "-0.05");
        assert_eq!(money(cents(0.1) + cents(0.2)), "0.30");
        assert_eq!(money(cents(100.0)), "100.00");
    }

    #[test]
    fn groups_numbers_from_xml() {
        assert_eq!(group("-1234567.5"), "-1 234 567.5");
        assert_eq!(group("100"), "100");
        assert_eq!(group("n/a"), "n/a");
    }

    #[test]
    fn file_names_cannot_escape_the_directory() {
        assert_eq!(file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(file_name(".."), "_");
        assert_eq!(file_name("FV/1/2026"), "FV_1_2026");
    }

    #[test]
    fn csv_neutralises_formulas() {
        assert_eq!(csv_text("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(csv_text("FV 1"), "\"FV 1\"");
    }

    #[test]
    fn fits_wide_text() {
        assert_eq!(fit("Łódź Fabryczna", 6), "Łódź …");
        assert_eq!(fit("ok", 6), "ok");
    }
}
