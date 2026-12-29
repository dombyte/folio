// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Numbers and dates as the screens show them; no words, those come from the translations.

use std::sync::atomic::{AtomicU8, Ordering};

use folio_core::Currency;
use time::{Date, OffsetDateTime, UtcOffset};

/// A count with thousands grouped: "412.000" in German, "412,000" in English.
pub fn count(n: usize, german: bool) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(if german { '.' } else { ',' });
        }
        out.push(c);
    }
    out
}

/// A positive amount as typed, in cents: "1234", "1.234,56" or "1,234.56", with or without `€`.
/// A separator before one or two last digits marks the cents; the others group thousands.
pub fn parse_amount(input: &str) -> Option<i64> {
    parse_cents(input).filter(|c| *c > 0)
}

/// A balance as typed, which may be zero or owed: [`parse_amount`] with a sign; nothing typed is zero.
pub fn parse_balance(input: &str) -> Option<i64> {
    let input = input.trim();
    if input.is_empty() {
        return Some(0);
    }
    match input.strip_prefix(['-', '−']) {
        Some(rest) => parse_cents(rest).map(|c| -c),
        None => parse_cents(input.strip_prefix('+').unwrap_or(input)),
    }
}

/// Whether a separator in `input` groups thousands, which is easily meant as the decimal point.
pub fn groups_thousands(input: &str) -> bool {
    input
        .rfind([',', '.'])
        .is_some_and(|i| input[i + 1..].chars().filter(char::is_ascii_digit).count() > 2 || input[..i].contains([',', '.']))
}

fn parse_cents(input: &str) -> Option<i64> {
    let s: String = input.trim().trim_end_matches('€').trim_end_matches("EUR").chars().filter(|c| !c.is_whitespace()).collect();
    let (whole, frac, point) = match s.rfind([',', '.']) {
        Some(i) if s.len() - i - 1 <= 2 => (&s[..i], &s[i + 1..], s[i..].chars().next()),
        _ => (s.as_str(), "", None),
    };
    let groups: Vec<&str> = whole.split([',', '.']).collect();
    let mut separators = whole.chars().filter(|c| matches!(c, ',' | '.'));
    let first = separators.next();
    // One kind of separator, not the decimal one, before exactly three digits each.
    if first.is_some()
        && (first == point
            || separators.any(|c| Some(c) != first)
            || groups[0].is_empty()
            || groups[0].len() > 3
            || groups[0].starts_with('0')
            || groups[1..].iter().any(|g| g.len() != 3))
    {
        return None;
    }
    let digits = groups.concat();
    if (digits.is_empty() && frac.is_empty()) || !digits.chars().chain(frac.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let units: i64 = if digits.is_empty() { 0 } else { digits.parse().ok()? };
    let cents: i64 = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 10,
        _ => frac.parse().ok()?,
    };
    units.checked_mul(100)?.checked_add(cents).filter(|c| *c <= folio_core::MAX_CENTS)
}

/// Cents as a text to edit, which [`parse_amount`] reads back: "1234,05" or "1234.05".
pub fn amount_input(cents: i64, german: bool) -> String {
    let abs = cents.unsigned_abs();
    format!("{}{}{:02}", abs / 100, if german { ',' } else { '.' }, abs % 100)
}

/// Tenths of a percent with one decimal and a proper minus sign.
pub fn percent(tenths: i64, german: bool) -> String {
    let sign = if tenths < 0 { "−" } else { "" };
    let (whole, tenth) = (tenths.unsigned_abs() / 10, tenths.unsigned_abs() % 10);
    let mark = if german { ',' } else { '.' };
    format!("{sign}{whole}{mark}{tenth}")
}

/// An amount; the sign is always shown, so meaning never depends on colour. "−1.234,50 €" in German,
/// "−1,234.50 €" in English; other currencies keep their code.
pub fn money(cents: i64, currency: Currency, german: bool) -> String {
    let sign = match cents.signum() {
        -1 => "−",
        1 => "+",
        _ => "",
    };
    let abs = cents.unsigned_abs();
    let whole = count(usize::try_from(abs / 100).unwrap_or(usize::MAX), german);
    let symbol = symbol(&currency);
    format!("{sign}{whole}{}{:02} {symbol}", if german { ',' } else { '.' }, abs % 100)
}

/// "€" for the euro; other currencies keep their code.
pub fn symbol(currency: &Currency) -> &str {
    if *currency == Currency::EUR { "€" } else { currency.as_str() }
}

/// [`money`] without the plus: for balances, limits and totals, which are not a movement.
pub fn balance(cents: i64, currency: Currency, german: bool) -> String {
    money(cents, currency, german).trim_start_matches('+').to_owned()
}

/// A file's size: "412 KB" below a megabyte, "4,2 MB" above.
pub fn size(bytes: u64, german: bool) -> String {
    if bytes.div_ceil(1000) < 1000 {
        return format!("{} KB", bytes.div_ceil(1000));
    }
    let tenths = i64::try_from(bytes / 100_000).unwrap_or(i64::MAX).max(10);
    format!("{} MB", percent(tenths, german))
}

/// The date styles of the settings: `DD.MM.YYYY`, `YYYY-MM-DD`, `DD/MM/YYYY` and `MM/DD/YYYY`.
pub const DATE_STYLES: u8 = 4;

/// One setting for the whole app, independent of the language, so it is not passed through every caller.
static DATE_STYLE: AtomicU8 = AtomicU8::new(0);

pub fn set_date_style(style: u8) {
    DATE_STYLE.store(style, Ordering::Relaxed);
}

pub fn date_in(d: Date, style: u8) -> String {
    let (day, month, year) = (d.day(), u8::from(d.month()), d.year());
    match style {
        1 => format!("{year}-{month:02}-{day:02}"),
        2 => format!("{day:02}/{month:02}/{year}"),
        3 => format!("{month:02}/{day:02}/{year}"),
        _ => format!("{day:02}.{month:02}.{year}"),
    }
}

/// A date written in numbers, in the chosen style.
pub fn date(d: Date) -> String {
    date_in(d, DATE_STYLE.load(Ordering::Relaxed))
}

/// The day of a stored RFC 3339 timestamp on this computer's calendar; empty if it is not one.
pub fn date_of(timestamp: &str) -> String {
    let at = OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339);
    at.map(|at| date(local(at).date())).unwrap_or_default()
}

/// `at` on this computer's clock; UTC where the system does not say.
pub fn local(at: OffsetDateTime) -> OffsetDateTime {
    UtcOffset::local_offset_at(at).map_or(at, |offset| at.to_offset(offset))
}

/// A timestamp as this computer's clock showed it.
pub fn date_time(at: std::time::SystemTime) -> String {
    let t = local(OffsetDateTime::from(at));
    format!("{}, {:02}:{:02}", date(t.date()), t.hour(), t.minute())
}

#[cfg(test)]
mod tests {
    #[test]
    fn thousands_separators_are_told_from_decimal_points() {
        for grouped in ["12.345", "1,234", "1.234,50", "1,234.5 €", "1.234.567"] {
            assert!(groups_thousands(grouped), "{grouped}");
        }
        for plain in ["", "12", "12.5", "12,50", "1234.56 €"] {
            assert!(!groups_thousands(plain), "{plain}");
        }
    }

    #[test]
    fn typed_amounts() {
        let of = super::parse_amount;
        for (text, cents) in [
            ("12", 1200),
            ("12,5", 1250),
            ("1.50", 150),
            ("1,5", 150),
            ("1.234,56", 123_456),
            ("1,234.56", 123_456),
            ("1.234", 123_400),
            (",5", 50),
            (" 3 € ", 300),
        ] {
            assert_eq!(of(text), Some(cents), "{text}");
        }
        for text in ["", "0", "-1", "1,2,3", "1,5000", "12.34.5", "1.234.5678", "abc", "99999999999999999999"] {
            assert_eq!(of(text), None, "{text}");
        }
        assert_eq!(of(&super::amount_input(123_405, true)), Some(123_405));
    }

    use super::*;

    #[test]
    fn file_sizes() {
        assert_eq!((size(0, true), size(411_001, false)), ("0 KB".into(), "412 KB".into()));
        assert_eq!((size(4_250_000, true), size(12_000_000, false)), ("4,2 MB".into(), "12.0 MB".into()));
        assert_eq!((size(999_000, false), size(999_500, false)), ("999 KB".into(), "1.0 MB".into()));
    }

    #[test]
    fn date_styles() {
        let day = time::macros::date!(2026 - 12 - 03);
        let all: Vec<String> = (0..DATE_STYLES).map(|s| date_in(day, s)).collect();
        assert_eq!(all, ["03.12.2026", "2026-12-03", "03/12/2026", "12/03/2026"]);
    }

    #[test]
    fn balances_may_be_zero_or_owed() {
        assert_eq!(parse_balance(""), Some(0));
        assert_eq!(parse_balance("0,00"), Some(0));
        assert_eq!(parse_balance("−1.234,50"), Some(-123_450));
        assert_eq!(parse_balance("+12"), Some(1_200));
        assert_eq!((parse_balance("-"), parse_balance("--1"), parse_balance("1,2345")), (None, None, None));
    }

    #[test]
    fn a_typed_amount_with_misplaced_separators_is_refused() {
        for bad in ["0.005", "0,001", "1234.567", "0.500,00"] {
            assert_eq!(parse_amount(bad), None, "{bad}");
        }
        // Either convention groups thousands, so this is one thousand nine hundred and ninety-nine.
        assert_eq!(parse_amount("1.999"), Some(199_900));
    }

    #[test]
    fn numbers_and_dates() {
        assert_eq!(money(-123_450, Currency::EUR, true), "−1.234,50 €");
        assert_eq!(money(5, Currency::EUR, false), "+0.05 €");
        assert_eq!(money(0, "USD".parse().unwrap(), false), "0.00 USD");
        assert_eq!(count(0, true), "0");
        assert_eq!(count(999, false), "999");
        assert_eq!(count(2000, true), "2.000");
        assert_eq!(count(1_234_567, false), "1,234,567");
        assert_eq!(date_of("2026-12-03T12:00:00Z"), date(local(time::macros::datetime!(2026-12-03 12:00 UTC)).date()));
        assert_eq!(date_of("junk"), "");
        let t = local(time::OffsetDateTime::UNIX_EPOCH);
        assert_eq!(date_time(std::time::UNIX_EPOCH), format!("{}, {:02}:{:02}", date(t.date()), t.hour(), t.minute()));
    }
}
