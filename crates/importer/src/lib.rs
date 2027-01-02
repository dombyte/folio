// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! CSV import: decode and split a bank export by its profile,
//! apply the profile's rules and mark duplicate candidates. No I/O, no database.

use std::collections::HashMap;
use std::fmt;

use folio_core::{
    BankProfile, Columns, EntryKind, ImportRow, ImportRule, RuleField, RuleOperator, SkippedField, SkippedRow, normalize_number,
};
use folio_fs::sha256_hex;
use time::{Date, Month};
use uuid::Uuid;

/// Why a file cannot be read at all. Single bad rows are [`SkippedRow`]s instead.
#[derive(Debug)]
pub enum Error {
    UnknownEncoding(String),
    /// Bytes that do not exist in the profile's encoding.
    WrongEncoding(String),
    Csv(csv::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownEncoding(e) => write!(f, "unknown encoding {e:?}"),
            Self::WrongEncoding(e) => write!(f, "the file is not {e}"),
            Self::Csv(e) => write!(f, "csv: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Every record of the file as text, header lines included. A BOM overrides the profile's encoding.
pub fn records(bytes: &[u8], profile: &BankProfile) -> Result<Vec<Vec<String>>, Error> {
    let encoding =
        encoding_rs::Encoding::for_label(profile.encoding.as_bytes()).ok_or_else(|| Error::UnknownEncoding(profile.encoding.clone()))?;
    let (text, _, broken) = encoding.decode(bytes);
    if broken {
        return Err(Error::WrongEncoding(profile.encoding.clone()));
    }
    let delimiter = u8::try_from(profile.delimiter).unwrap_or(b';');
    csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes())
        .records()
        .map(|r| r.map(|r| r.iter().map(|f| f.trim().to_owned()).collect()).map_err(Error::Csv))
        .collect()
}

/// Guesses what the columns hold from their names, as banks word them. The flags say whether no name fits
/// the date (first) or the amount.
pub fn detect_columns(names: &[String]) -> (Columns, [bool; 2]) {
    let names: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let all = |words: &[&str]| -> Vec<usize> { (0..names.len()).filter(|&i| words.iter().any(|w| names[i].contains(w))).collect() };
    let first = |words: &[&str]| all(words).into_iter().take(1).collect::<Vec<_>>();
    let date = all(&["buchung", "date", "datum"]).into_iter().find(|&i| !names[i].contains("text"));
    let amount = all(&["betrag", "amount"]).first().copied();
    // No bank reference: a "Mandatsreferenz" is the same every month, so the user picks that column.
    let columns = Columns {
        date: date.unwrap_or(0),
        amount: amount.unwrap_or(0),
        description: all(&["zweck", "buchungstext", "descr"]),
        counterparty: all(&["beguenstigt", "begünstigt", "empf", "payee", "sender", "name"]),
        balance: first(&["saldo", "balance"]),
        ..Columns::default()
    };
    (columns, [date.is_none(), amount.is_none()])
}

/// Shorter numbers could match by chance anywhere in a file.
const MIN_NUMBER: usize = 6;

/// The id whose number appears most often in the file, compared without spaces and case. The
/// own account's IBAN stands on every row (or in the head), a transfer partner's only on some.
/// `None` when no number appears or two tie.
pub fn account_in_file<'a>(bytes: &[u8], numbers: impl IntoIterator<Item = (Uuid, &'a str)>) -> Option<Uuid> {
    let text = normalize_number(&String::from_utf8_lossy(bytes));
    let mut counts: Vec<(usize, Uuid)> = numbers
        .into_iter()
        .map(|(id, n)| (normalize_number(n), id))
        .filter(|(n, _)| n.chars().count() >= MIN_NUMBER)
        .map(|(n, id)| (text.matches(n.as_str()).count(), id))
        .filter(|(c, _)| *c > 0)
        .collect();
    counts.sort_by_key(|(c, _)| std::cmp::Reverse(*c));
    match counts.as_slice() {
        [(a, id), (b, _), ..] if a > b => Some(*id),
        [(_, id)] => Some(*id),
        _ => None,
    }
}

/// Reads the data rows with `rules` applied and duplicates still unmarked.
pub fn parse(bytes: &[u8], profile: &BankProfile, rules: &[ImportRule]) -> Result<(Vec<ImportRow>, Vec<SkippedRow>), Error> {
    let (mut rows, mut skipped, mut zero) = (Vec::new(), Vec::new(), Vec::new());
    let header = usize::try_from(profile.header_lines).unwrap_or(usize::MAX);
    let records = records(bytes, profile)?;
    let named = header.checked_sub(1).and_then(|h| records.get(h)).map_or(0, Vec::len);
    // A field that ends a quote and goes on with the separator, in a line short of columns, took its neighbour in.
    let glued = format!("\"{}", profile.delimiter);
    for (i, record) in records.into_iter().enumerate().skip(header) {
        if record.iter().all(String::is_empty) {
            continue;
        }
        let first = |f: &String| f.lines().next().unwrap_or_default().to_owned();
        let joined = record.iter().find(|f| record.len() < named && f.contains(&glued)).map(first);
        if let Some(value) = joined.or_else(|| swallowed(&record, profile)) {
            skipped.push(SkippedRow { line: i + 1, field: SkippedField::Quote, value });
            continue;
        }
        match row(&record, profile, i + 1) {
            // A closing line with 0,00 has nothing to record: left out like an empty row.
            Ok(r) if r.amount_cents == 0 => {
                let value = record.get(profile.columns.amount).cloned().unwrap_or_default();
                zero.push(SkippedRow { line: r.line, field: SkippedField::Amount, value });
            }
            Ok(mut r) => {
                apply_rules(&mut r, rules);
                rows.push(r);
            }
            Err((field, value)) => skipped.push(SkippedRow { line: i + 1, field, value }),
        }
    }
    // Nothing but zeros points to the wrong amount column, so those lines are named after all.
    if rows.is_empty() {
        skipped.append(&mut zero);
        skipped.sort_by_key(|s| s.line);
    }
    Ok((rows, skipped))
}

/// The first line of a field that holds further rows: the CSV reader takes everything after an
/// unclosed quote as one field, without an error.
fn swallowed(record: &[String], profile: &BankProfile) -> Option<String> {
    // Where the date stands, a date that starts the column, and then either an amount that reads as one or a
    // column without a leading space, or the quote that closed the next text: a text may mention a date, "am 03.12.2026; Karte" or "03.12.2026, 14:30".
    let is_row = |l: &str| {
        let column = |i: usize| l.split(profile.delimiter).nth(i).map(|f| f.trim_matches('"'));
        let date = column(profile.columns.date).map(str::trim_start).filter(|f| f.starts_with(|c: char| c.is_ascii_digit()));
        let padded = column(profile.columns.date + 1).is_some_and(|next| next.starts_with(' '));
        let amount = || column(profile.columns.amount).and_then(|a| parse_amount(a, profile.decimal_separator));
        l.contains(profile.delimiter)
            && date.and_then(|d| parse_date(d, &profile.date_format)).is_some()
            && (!padded || amount().is_some() || l.ends_with('"'))
    };
    let rows = |f: &&String| f.lines().skip(1).any(is_row);
    record.iter().find(rows).map(|f| f.lines().next().unwrap_or_default().to_owned())
}

/// Whether the file's header line differs from the one the profile was made with.
pub fn header_differs(bytes: &[u8], profile: &BankProfile) -> Result<bool, Error> {
    let (expected, Some(line)) = (&profile.columns.header, usize::try_from(profile.header_lines).unwrap_or(0).checked_sub(1)) else {
        return Ok(false);
    };
    let names = |r: &[String]| r.iter().take(r.iter().rposition(|f| !f.is_empty()).map_or(0, |i| i + 1)).cloned().collect::<Vec<_>>();
    Ok(!expected.is_empty() && records(bytes, profile)?.get(line).is_none_or(|r| names(r) != names(expected)))
}

fn row(record: &[String], profile: &BankProfile, line: usize) -> Result<ImportRow, (SkippedField, String)> {
    let c = &profile.columns;
    let field = |i: usize| record.get(i).map_or("", String::as_str);
    let date = parse_date(field(c.date), &profile.date_format).ok_or_else(|| (SkippedField::Date, field(c.date).to_owned()))?;
    let amount_cents =
        parse_amount(field(c.amount), profile.decimal_separator).ok_or_else(|| (SkippedField::Amount, field(c.amount).to_owned()))?;
    let description = c.description.iter().map(|i| field(*i)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let counterparty = c.counterparty.iter().map(|i| field(*i)).find(|s| !s.is_empty()).map(str::to_owned);
    let counterparty_iban = c.counterparty_iban.iter().map(|i| normalize_number(field(*i))).find(|s| !s.is_empty());
    let bank_category =
        Some(c.bank_category.iter().map(|i| field(*i)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" › ")).filter(|s| !s.is_empty());
    // The key uses the file's own text, so changed rules still find earlier imports.
    let text = format!("{description}\n{}", counterparty.as_deref().unwrap_or_default()).to_lowercase();
    let text_key = sha256_hex(format!("{date}\n{amount_cents}\n{}", text.split_whitespace().collect::<Vec<_>>().join(" ")).as_bytes());
    // A bank reference names exactly one transaction, so equal ones on the same day stay apart.
    // SEPA files say NOTPROVIDED where there is none.
    let reference = c.reference.iter().map(|i| field(*i).trim()).find(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NOTPROVIDED"));
    let (import_hash, text_hash) = match reference {
        Some(r) => (sha256_hex(format!("reference\n{r}").as_bytes()), Some(text_key)),
        None => (text_key, None),
    };
    let balance_cents = c.balance.iter().find_map(|i| parse_amount(field(*i), profile.decimal_separator));
    Ok(ImportRow {
        pays: None,
        keep_open: false,
        paid_category: false,
        category_chosen: false,
        line,
        date,
        amount_cents,
        balance_cents,
        description,
        counterparty,
        counterparty_iban,
        bank_category,
        category_id: None,
        transfer_account_id: None,
        import_hash,
        text_hash,
        duplicate: false,
        include: true,
    })
}

/// The balance the statement ends on and its day: the one of the latest row that has one. Banks list
/// newest first or last; the dates say which, else the way more balances follow from each other. `None`
/// if that does not decide it.
pub fn closing_balance(rows: &[ImportRow]) -> Option<(Date, i64)> {
    let with: Vec<(&ImportRow, i64)> = rows.iter().filter_map(|r| Some((r, r.balance_cents?))).collect();
    let (first, last) = (with.first()?, with.last()?);
    // Pairs that add up if `w[newer]` is the newer row of each.
    let fits = |newer: usize| with.windows(2).filter(|w| w[newer].1 == w[1 - newer].1.saturating_add(w[newer].0.amount_cents)).count();
    let order = first.0.date.cmp(&last.0.date).then_with(|| fits(0).cmp(&fits(1)));
    if order.is_eq() && with.len() > 1 {
        return None;
    }
    let latest = with.iter().map(|(r, _)| r.date).max()?;
    let mut that_day = with.iter().filter(|(r, _)| r.date == latest);
    let found = if order.is_gt() { that_day.next() } else { that_day.next_back() };
    found.map(|(r, balance)| (r.date, *balance))
}

/// Reads a date laid out as one of [`folio_core::DATE_FORMATS`]; two-digit years are 20xx.
pub fn parse_date(input: &str, format: &str) -> Option<Date> {
    let parts: Vec<u32> =
        input.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let mut order: Vec<char> = format.chars().filter(|c| matches!(c, 'D' | 'M' | 'Y')).collect();
    order.dedup();
    if parts.len() != 3 || order.len() != 3 {
        return None;
    }
    let get = |c: char| order.iter().position(|o| *o == c).map(|i| parts[i]);
    let year = get('Y')?;
    let year = if year < 100 { year + 2000 } else { year };
    let month = Month::try_from(u8::try_from(get('M')?).ok()?).ok()?;
    Date::from_calendar_date(i32::try_from(year).ok()?, month, u8::try_from(get('D')?).ok()?).ok()
}

/// Reads a signed amount into cents: `-1.234,56`, `1234,5-`, `+12`, `12,34 €`. The other
/// separator groups thousands. More than two decimals are rejected rather than rounded.
pub fn parse_amount(input: &str, decimal_separator: char) -> Option<i64> {
    let s: String = input.chars().filter(|c| !c.is_whitespace() && !matches!(c, '€' | '\'')).collect();
    // Only a currency code goes: an `S` for a debit must not turn into income.
    let letters = s.len() - s.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len();
    let s = if letters == 3 { &s[..s.len() - 3] } else { &s };
    let (negative, s) = match (s.strip_prefix(['-', '−']), s.strip_suffix('-')) {
        (Some(rest), _) | (None, Some(rest)) => (true, rest),
        (None, None) => (false, s.trim_prefix('+')),
    };
    let (whole, frac) = s.split_once(decimal_separator).unwrap_or((s, ""));
    // `12.50` with a decimal comma is a mistake, not 1250: groups hold exactly three digits.
    let group = if decimal_separator == ',' { '.' } else { ',' };
    let mut groups = whole.split(group);
    let first = groups.next().unwrap_or_default();
    if whole.contains(group) && (first.is_empty() || first.len() > 3 || first.starts_with('0') || groups.any(|g| g.len() != 3)) {
        return None;
    }
    let whole: String = whole.chars().filter(|c| *c != group).collect();
    if whole.is_empty() && frac.is_empty() || frac.len() > 2 || !whole.chars().chain(frac.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let euros: i64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let cents: i64 = format!("{frac:0<2}").parse().ok()?;
    let value = euros.checked_mul(100)?.checked_add(cents).filter(|v| *v <= folio_core::MAX_CENTS)?;
    Some(if negative { -value } else { value })
}

/// The first matching rule sets category, description and type; profile rules by position
/// first, then the global ones.
pub fn apply_rules(row: &mut ImportRow, rules: &[ImportRule]) {
    if let Some(rule) = first_match(row, rules) {
        row.transfer_account_id = rule.transfer_account_id;
        if rule.category_id.is_some() {
            row.category_id = rule.category_id;
        }
        if let Some(d) = rule.description.as_ref().filter(|d| !d.trim().is_empty()) {
            row.description.clone_from(d);
        }
    }
}

/// The rule that decides `row`, if any (also the rule test).
pub fn first_match<'a>(row: &ImportRow, rules: &'a [ImportRule]) -> Option<&'a ImportRule> {
    let mut sorted: Vec<&ImportRule> = rules.iter().collect();
    sorted.sort_by_key(|r| (r.bank_profile_id.is_none(), r.position));
    sorted.into_iter().find(|r| matches(r, row))
}

/// Whether `rule` matches `row`, ignoring case; an empty pattern never matches. A rule for income or
/// expenses leaves rows of the other sign alone.
pub fn matches(rule: &ImportRule, row: &ImportRow) -> bool {
    // Parsed rows are never zero; the rule test's row is, and has either sign.
    let other_sign = match rule.kind {
        Some(EntryKind::Income) => row.amount_cents < 0,
        Some(EntryKind::Expense) => row.amount_cents > 0,
        _ => false,
    };
    if other_sign {
        return false;
    }
    let text = match rule.field {
        RuleField::Description => row.description.as_str(),
        RuleField::Counterparty => row.counterparty.as_deref().unwrap_or_default(),
        RuleField::CounterpartyIban => row.counterparty_iban.as_deref().unwrap_or_default(),
        RuleField::BankCategory => row.bank_category.as_deref().unwrap_or_default(),
    }
    .to_lowercase();
    // An IBAN is compared without its spaces, however the rule was typed.
    let pattern = if rule.field == RuleField::CounterpartyIban { normalize_number(&rule.pattern) } else { rule.pattern.trim().to_owned() }
        .to_lowercase();
    !pattern.is_empty()
        && match rule.operator {
            RuleOperator::Contains => text.contains(&pattern),
            RuleOperator::StartsWith => text.starts_with(&pattern),
            RuleOperator::Equals => text.trim() == pattern,
        }
}

/// Marks rows whose key an earlier import already holds and leaves them out by default.
/// Counts matter: two equal coffees in the file against one recorded mark only one. A row with a
/// bank reference falls back to its text key for entries imported without one.
pub fn mark_duplicates<'a>(rows: &mut [ImportRow], existing: impl IntoIterator<Item = &'a str>) {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for h in existing {
        *left.entry(h).or_default() += 1;
    }
    for row in rows {
        let keys = [Some(row.import_hash.as_str()), row.text_hash.as_deref()];
        let key = keys.into_iter().flatten().find(|k| left.get(k).is_some_and(|n| *n > 0));
        if let Some(n) = key.and_then(|k| left.get_mut(k)) {
            *n -= 1;
            row.duplicate = true;
            row.include = false;
        }
    }
}

/// How far apart two banks may date the same transfer, e.g. posting day against value day.
pub const TRANSFER_DAYS: i64 = 3;

/// Marks rows that are the other side of a transfer an import from another account already
/// recorded here: same signed amount, at most [`TRANSFER_DAYS`] apart.
/// Each half counts once.
pub fn mark_transfer_counterparts(rows: &mut [ImportRow], halves: impl IntoIterator<Item = (Date, i64)>) {
    let mut left: Vec<(Date, i64)> = halves.into_iter().collect();
    left.sort_unstable();
    // Oldest first on both sides, each row taking the oldest half in reach: whichever way the file is
    // sorted, as many pair up as can.
    let mut open: Vec<&mut ImportRow> = rows.iter_mut().filter(|r| !r.duplicate).collect();
    open.sort_by_key(|r| r.date);
    for row in open {
        let near = |h: &(Date, i64)| h.1 == row.amount_cents && (h.0 - row.date).whole_days().abs() <= TRANSFER_DAYS;
        if let Some(i) = left.iter().position(near) {
            left.remove(i);
            row.duplicate = true;
            row.include = false;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wrong_encoding_is_refused_instead_of_garbled() {
        let latin = b"date;amount;text\n01.11.2026;-3,00;M\xfcller\n";
        let utf8 = BankProfile::new("b");
        assert!(matches!(records(latin, &utf8), Err(Error::WrongEncoding(_))));
        let windows = BankProfile { encoding: "windows-1252".into(), ..utf8 };
        assert_eq!(records(latin, &windows).unwrap()[1][2], "M\u{fc}ller");
    }

    #[test]
    fn a_wrong_separator_is_refused_and_an_unclosed_quote_is_seen() {
        for bad in ["12.50", "1.5", ".5", "1..000,00", "0.500", "1234.567"] {
            assert_eq!(super::parse_amount(bad, ','), None, "{bad}");
        }
        assert_eq!(super::parse_amount("1.234.567,89", ','), Some(123_456_789));
        let mut profile = folio_core::BankProfile::new("p");
        profile.columns.amount = 1;
        let lines = |f: &str| super::swallowed(&[f.to_owned()], &profile);
        assert_eq!(lines("Meyer\n03.12.2026;-300,00;x;y"), Some("Meyer".into()));
        assert_eq!(lines("two\nlines; of text; kept"), None);
        assert_eq!(lines("Kartenzahlung\nam 03.12.2026"), None, "a date alone is text, not a row");
        // A stray quote before the amount: the next line ends where its own text begins.
        profile.columns.amount = 2;
        profile.header_lines = 0;
        let file = b"01.12.2026;\"Monitor 27\"\";-300,00;EUR\n03.12.2026;\"Netto\";-4,00;EUR\n";
        let (rows, skipped) = super::parse(file, &profile, &[]).unwrap();
        assert_eq!((rows.len(), skipped.len()), (0, 1), "{rows:?}");
        profile.columns.amount = 1;
        for text in ["am 03.12.2026; Karte 1234", "03.12.2026, 14:30 Uhr; Filiale", "03.12.2026; Karte 1234"] {
            assert_eq!(super::swallowed(&[format!("Kartenzahlung\n{text}")], &profile), None, "{text}");
        }
        // A bank may pad its columns: the amount still reads as one.
        profile.columns.amount = 1;
        profile.header_lines = 0;
        let file = b"01.12.2026; -300,00;\"Monitor 27\"\";EUR\n03.12.2026;   -4,00;\"Netto\";EUR\n";
        let (rows, skipped) = super::parse(file, &profile, &[]).unwrap();
        assert_eq!((rows.len(), skipped.len()), (0, 1), "{rows:?}");
        // Padded, and cut off before its amount: the closing quote of the next text ends the line.
        profile.columns.amount = 3;
        profile.header_lines = 1;
        let file = b"Datum;Code;Text;Betrag\n01.12.2026;  105;\"Monitor 27\"\";-300,00\n03.12.2026;  805;\"Netto\";-4,00\n";
        let (rows, skipped) = super::parse(file, &profile, &[]).unwrap();
        assert_eq!((rows.len(), skipped.len()), (0, 1), "{rows:?}");
        profile.columns.amount = 1;
        profile.header_lines = 0;
        // A stray quote can also pull the next column into its own: fewer columns than the header names.
        profile.header_lines = 1;
        let file = b"date;text;amount;balance\n\"01.12.2026\";\"Monitor 27\"\";\"-300,00\";\"1.000,00\"\n";
        profile.columns.amount = 2;
        let (rows, skipped) = super::parse(file, &profile, &[]).unwrap();
        assert_eq!((rows.len(), skipped.len()), (0, 1), "{rows:?}");
        // The message names the first line, not the whole rest of the file.
        let file = b"date;text;amount;balance\n\"01.12.2026\";\"Monitor 27\"\";-300,00;EUR\n02.12.2026;Miete;-900,00;EUR\n";
        let (_, skipped) = super::parse(file, &profile, &[]).unwrap();
        assert!(!skipped.is_empty() && skipped.iter().all(|s| !s.value.contains('\n')), "{skipped:?}");
    }

    use folio_core::Columns;
    use proptest::prelude::*;
    use time::macros::date;

    use super::*;

    /// The Bank 1 layout with made-up data.
    const BANK1: &str = "\u{feff}Datum;Valuta;Art;Notiz;Summe;Waehrung;Eigenes Konto;Gruppe;Von;An;Zweck
19.10.2026;19.10.2026;Lastschrift;NORDMARKT SAGT DANKE;-17,80;EUR;DE00;;;Nordmarkt GmbH;Einkauf 456
12.10.2026;12.10.2026;Gutschrift;LOHN;1.980,00;EUR;DE00;;Beispielbetrieb AG;;Gehalt Oktober
19.10.2026;18.10.2026;Lastschrift;NORDMARKT SAGT DANKE;-17,80;EUR;DE00;;;Nordmarkt GmbH;Einkauf 456
;;;;;;;;;;
06.10.2026;06.10.2026;;;;;;;;;
";

    fn bank1() -> BankProfile {
        BankProfile {
            columns: Columns { date: 0, amount: 4, description: vec![3, 10], counterparty: vec![8, 9], ..Columns::default() },
            ..BankProfile::new("Bank 1")
        }
    }

    fn rule(position: i64, field: RuleField, operator: RuleOperator, pattern: &str, category: Option<Uuid>) -> ImportRule {
        ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: Some(Uuid::nil()),
            position,
            field,
            operator,
            pattern: pattern.into(),
            description: None,
            category_id: category,
            transfer_account_id: None,
            kind: None,
        }
    }

    #[test]
    fn a_rule_can_compare_the_whole_text_and_apply_to_one_sign() {
        let (profile, csv) = (
            BankProfile {
                header_lines: 0,
                columns: Columns { date: 0, amount: 1, description: vec![2], ..Columns::default() },
                ..BankProfile::new("b")
            },
            "01.12.2026;12,00;Card\n01.12.2026;-3,00;Card payment\n",
        );
        let rule = ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: None,
            position: 0,
            field: RuleField::Description,
            operator: RuleOperator::Equals,
            pattern: "CARD".into(),
            description: Some("Cash".into()),
            category_id: None,
            transfer_account_id: None,
            kind: Some(EntryKind::Expense),
        };
        let amounts = |kind| {
            let rows = parse(csv.as_bytes(), &profile, &[ImportRule { kind, ..rule.clone() }]).unwrap().0;
            rows.into_iter().map(|r| (r.amount_cents, r.description)).collect::<Vec<_>>()
        };
        let second: (i64, String) = (-300, "Card payment".into());
        assert_eq!(amounts(Some(EntryKind::Expense)), [(1200, "Card".into()), second.clone()], "income is no expense");
        assert_eq!(amounts(Some(EntryKind::Income)), [(1200, "Cash".into()), second.clone()]);
        assert_eq!(amounts(None), [(1200, "Cash".into()), second]);
        // A rule passed over leaves the row to the next one.
        let next = ImportRule { position: 1, kind: None, description: Some("Next".into()), ..rule.clone() };
        let rows = parse(csv.as_bytes(), &profile, &[rule.clone(), next]).unwrap().0;
        assert_eq!(rows[0].description, "Next");
        // The rule test's row has no amount: either kind of rule can decide it.
        let probe = ImportRow { amount_cents: 0, description: "card".into(), ..rows[0].clone() };
        assert!(matches(&rule, &probe) && matches(&ImportRule { kind: Some(EntryKind::Income), ..rule.clone() }, &probe));
    }

    #[test]
    fn reads_the_bank_1_layout() {
        let (rows, skipped) = parse(BANK1.as_bytes(), &bank1(), &[]).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].date, rows[0].amount_cents), (date!(2026 - 10 - 19), -1780));
        assert_eq!(rows[0].description, "NORDMARKT SAGT DANKE Einkauf 456");
        assert_eq!(rows[0].counterparty.as_deref(), Some("Nordmarkt GmbH"));
        assert_eq!(rows[1].amount_cents, 198_000);
        assert_eq!(rows[1].counterparty.as_deref(), Some("Beispielbetrieb AG"), "sender for income, recipient for expenses");
        assert_eq!(rows[0].import_hash, rows[2].import_hash, "same day, amount and text: same key");
        assert_eq!(
            skipped,
            [SkippedRow { line: 6, field: SkippedField::Amount, value: String::new() }],
            "blank records are ignored, broken ones listed"
        );
        assert!(records(b"a", &BankProfile { encoding: "klingon".into(), ..bank1() }).is_err());
    }

    #[test]
    fn a_zero_amount_is_left_out_without_a_warning() {
        let file = format!("{BANK1}30.10.2026;30.10.2026;Abschluss;SALDO;0,00;EUR;DE00;;;;\n");
        let (rows, skipped) = parse(file.as_bytes(), &bank1(), &[]).unwrap();
        assert_eq!((rows.len(), skipped.len()), (3, 1), "as without the row");

        let file = format!("{BANK1}someday;30.10.2026;Abschluss;SALDO;0,00;EUR;DE00;;;;\n");
        let (_, skipped) = parse(file.as_bytes(), &bank1(), &[]).unwrap();
        assert_eq!(skipped.last().map(|s| s.field), Some(SkippedField::Date), "a bad date is still reported");

        let header: String = BANK1.lines().take(bank1().header_lines as usize).map(|l| format!("{l}\n")).collect();
        let file = format!("{header}30.10.2026;30.10.2026;Abschluss;SALDO;0,00;EUR;DE00;;;;\n");
        let (rows, skipped) = parse(file.as_bytes(), &bank1(), &[]).unwrap();
        assert!(rows.is_empty());
        assert_eq!(skipped.iter().map(|s| (s.field, s.value.as_str())).collect::<Vec<_>>(), [(SkippedField::Amount, "0,00")]);
    }

    #[test]
    fn transfer_counterparts_match_amount_within_days_once() {
        let (rows, _) = parse(BANK1.as_bytes(), &bank1(), &[]).unwrap();
        let mut rows = rows;
        // Two equal Nordmarkt rows, one recorded half four days off and one in reach: only one matches.
        mark_transfer_counterparts(
            &mut rows,
            [(date!(2026 - 10 - 15), -1780), (date!(2026 - 10 - 16), -1780), (date!(2026 - 10 - 16), 1780)],
        );
        let marked: Vec<bool> = rows.iter().map(|r| r.duplicate && !r.include).collect();
        assert_eq!(marked, [true, false, false]);

        let at = |date| ImportRow { date, duplicate: false, include: true, ..rows[0].clone() };
        let mut two = [at(date!(2026 - 10 - 19)), at(date!(2026 - 10 - 14))];
        mark_transfer_counterparts(&mut two, [(date!(2026 - 10 - 16), -1780), (date!(2026 - 10 - 19), -1780)]);
        assert!(two.iter().all(|r| r.duplicate), "each finds its own half, listed newest first");
        let mut two = [at(date!(2026 - 10 - 15)), at(date!(2026 - 10 - 18))];
        mark_transfer_counterparts(&mut two, [(date!(2026 - 10 - 16), -1780), (date!(2026 - 10 - 13), -1780)]);
        assert!(two.iter().all(|r| r.duplicate), "and oldest first, booked days later");
    }

    #[test]
    fn windows_1252_and_quoted_fields() {
        let bytes = b"Datum,Betrag,Text\n2026-11-02,\"1,234.50\",\"Caf\xe9, \"\"Sch\xf6n\"\"\"\n";
        let profile = BankProfile {
            delimiter: ',',
            encoding: "windows-1252".into(),
            decimal_separator: '.',
            date_format: "YYYY-MM-DD".into(),
            columns: Columns { date: 0, amount: 1, description: vec![2], counterparty: vec![], ..Columns::default() },
            ..BankProfile::new("x")
        };
        let (rows, _) = parse(bytes, &profile, &[]).unwrap();
        assert_eq!((rows[0].amount_cents, rows[0].description.as_str()), (123_450, "Café, \"Schön\""));
    }

    /// The Bank 2 layout with its own account number on every row, the
    /// other party's IBAN and the bank's category and sub-category.
    const BANK2: &str = "Art,Datum,Summe,Partner,Partnerkonto,Gruppe,Untergruppe,Konto
Einzug,19.10.2026,\"-11,00 €\",Funknetz Probe,DE11 2222 3333 4444 5555 66,Haushalt,Telefon,2222222222
Zahlung,20.10.2026,\"-75,00 €\",Ich,DE99 0000 0000 0000 1234 56,,,2222222222
";

    #[test]
    fn reads_iban_and_bank_category_and_rules_match_them() {
        let profile = BankProfile {
            delimiter: ',',
            columns: Columns {
                header: Vec::new(),
                date: 1,
                amount: 2,
                description: vec![0],
                counterparty: vec![3],
                counterparty_iban: vec![4],
                bank_category: vec![5, 6],
                reference: vec![],
                balance: vec![],
            },
            ..BankProfile::new("Bank 2")
        };
        let (rows, _) = parse(BANK2.as_bytes(), &profile, &[]).unwrap();
        assert_eq!(rows[0].counterparty_iban.as_deref(), Some("DE11222233334444555566"), "spaces dropped");
        assert_eq!(rows[0].bank_category.as_deref(), Some("Haushalt › Telefon"));
        assert_eq!(rows[1].bank_category, None);
        let phone = Some(Uuid::now_v7());
        let by_iban = rule(0, RuleField::CounterpartyIban, RuleOperator::Contains, "de11 2222 3333", phone);
        let by_bank = rule(1, RuleField::BankCategory, RuleOperator::Contains, "telefon", phone);
        assert!(matches(&by_iban, &rows[0]) && !matches(&by_iban, &rows[1]), "IBAN compared without spaces or case");
        assert!(matches(&by_bank, &rows[0]) && !matches(&by_bank, &rows[1]));
    }

    #[test]
    fn the_account_named_most_often_is_picked() {
        let (giro, spar, card) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let numbers = [(giro, "2222222222"), (spar, "DE99 0000 0000 0000 1234 56"), (card, "0000 00XX")];
        assert_eq!(account_in_file(BANK2.as_bytes(), numbers), Some(giro), "own number on every row beats the transfer partner");
        assert_eq!(account_in_file(b"Karte;0000 00XX XXXX XXXX", numbers), Some(card));
        assert_eq!(account_in_file(b"nothing here", numbers), None);
        assert_eq!(account_in_file(b"12345 12345", [(giro, "12345")]), None, "too short to trust");
        assert_eq!(account_in_file(b"DE11111111 DE22222222", [(giro, "DE11111111"), (spar, "DE22222222")]), None, "a tie picks none");
    }

    #[test]
    fn the_closing_balance_is_the_latest_in_either_order() {
        let profile = BankProfile {
            delimiter: ';',
            header_lines: 0,
            columns: Columns { date: 0, amount: 1, balance: vec![2], ..Columns::default() },
            ..BankProfile::new("B")
        };
        let of = |csv: &str| closing_balance(&parse(csv.as_bytes(), &profile, &[]).unwrap().0).map(|(_, b)| b);
        assert_eq!(of("01.11.2026;10,00;10,00\n02.11.2026;-1,00;9,00\n02.11.2026;-2,00;7,00\n"), Some(700));
        assert_eq!(of("02.11.2026;-2,00;7,00\n02.11.2026;-1,00;9,00\n01.11.2026;10,00;10,00\n"), Some(700));
        // One day only: the balances say which row came last.
        assert_eq!(of("02.11.2026;-2,00;7,00\n02.11.2026;-1,00;9,00\n"), Some(700));
        assert_eq!(of("02.11.2026;-1,00;9,00\n02.11.2026;-2,00;7,00\n"), Some(700));
        assert_eq!(of("02.11.2026;-1,00;\n"), None);
        // A payment and its refund fit both ways; only a further row tells them apart.
        assert_eq!(of("02.11.2026;50,00;60,00\n02.11.2026;-50,00;10,00\n"), None);
        assert_eq!(of("02.11.2026;50,00;60,00\n02.11.2026;-50,00;10,00\n02.11.2026;1,00;11,00\n"), Some(1100));
        assert_eq!(of("02.11.2026;1,00;11,00\n02.11.2026;-50,00;10,00\n02.11.2026;50,00;60,00\n"), Some(1100));
    }

    #[test]
    fn columns_are_guessed_from_their_names() {
        let names = |n: &str| n.split(';').map(str::to_owned).collect::<Vec<_>>();
        let (c, unset) = detect_columns(&names("Buchungstext;Buchungsdatum;Empfänger;Verwendungszweck;Betrag;Saldo;Mandatsreferenz"));
        assert_eq!((c.date, c.amount, unset), (1, 4, [false; 2]));
        assert_eq!((c.description, c.counterparty, c.balance), (vec![0, 3], vec![2], vec![5]));
        assert!(c.reference.is_empty());
        assert_eq!(detect_columns(&names("a;b")).1, [true; 2]);
    }

    #[test]
    fn amounts_and_dates() {
        for (input, sep, cents) in [
            ("-1.234,56", ',', Some(-123_456)),
            ("1234,5-", ',', Some(-123_450)),
            ("+12", ',', Some(1200)),
            ("12,34 €", ',', Some(1234)),
            ("12,34 EUR", ',', Some(1234)),
            ("12,50 S", ',', None),
            ("12,50 H", ',', None),
            ("−0,05", ',', Some(-5)),
            ("1,234.56", '.', Some(123_456)),
            ("12,345", ',', None),
            ("", ',', None),
            ("abc", ',', None),
            ("99999999999999999999", ',', None),
        ] {
            assert_eq!(parse_amount(input, sep), cents, "{input}");
        }
        assert_eq!(parse_date("05.11.2026", "DD.MM.YYYY"), Some(date!(2026 - 11 - 05)));
        assert_eq!(parse_date("2026-11-05", "YYYY-MM-DD"), Some(date!(2026 - 11 - 05)));
        assert_eq!(parse_date("11/05/2026", "MM/DD/YYYY"), Some(date!(2026 - 11 - 05)));
        assert_eq!(parse_date("05.11.26", "DD.MM.YY"), Some(date!(2026 - 11 - 05)));
        assert_eq!(parse_date("31.02.2026", "DD.MM.YYYY"), None);
        assert_eq!(parse_date("5.11", "DD.MM.YYYY"), None);
    }

    #[test]
    fn first_matching_rule_by_position_wins() {
        let (food, other) = (Uuid::now_v7(), Uuid::now_v7());
        let mut renamed = rule(0, RuleField::Counterparty, RuleOperator::StartsWith, "nordmarkt", Some(food));
        renamed.description = Some("Einkauf".into());
        let rules = [rule(1, RuleField::Description, RuleOperator::Contains, "nordmarkt", Some(other)), renamed];
        let (rows, _) = parse(BANK1.as_bytes(), &bank1(), &rules).unwrap();
        assert_eq!((rows[0].category_id, rows[0].description.as_str()), (Some(food), "Einkauf"));
        assert_eq!(rows[1].category_id, None, "no rule, no category");
        assert!(!matches(&rule(0, RuleField::Description, RuleOperator::Contains, " ", None), &rows[0]), "empty pattern");
        assert!(!matches(&rule(0, RuleField::Description, RuleOperator::StartsWith, "dank", None), &rows[0]));

        // A global rule comes after every profile rule, whatever its position; a rule of
        // type transfer marks the row.
        let giro = Uuid::now_v7();
        let global = ImportRule {
            bank_profile_id: None,
            transfer_account_id: Some(giro),
            ..rule(-5, RuleField::Description, RuleOperator::Contains, "nordmarkt", None)
        };
        let unmatched = ImportRule { pattern: "nichts".into(), ..rules[0].clone() };
        let rules = [global.clone(), rules[0].clone(), rules[1].clone()];
        let (rows, _) = parse(BANK1.as_bytes(), &bank1(), &rules).unwrap();
        assert_eq!((rows[0].category_id, rows[0].transfer_account_id), (Some(food), None), "profile rule first");
        let (rows, _) = parse(BANK1.as_bytes(), &bank1(), &[global.clone(), unmatched]).unwrap();
        assert_eq!(rows[0].transfer_account_id, Some(giro));
        assert_eq!(first_match(&rows[0], std::slice::from_ref(&global)).map(|r| r.id), Some(global.id));
    }

    #[test]
    fn duplicates_are_counted() {
        let (mut rows, _) = parse(BANK1.as_bytes(), &bank1(), &[]).unwrap();
        let recorded = rows[0].import_hash.clone();
        mark_duplicates(&mut rows, [recorded.as_str()]);
        assert_eq!(rows.iter().map(|r| r.duplicate).collect::<Vec<_>>(), [true, false, false], "one recorded, one new");
        assert!(!rows[0].include && rows[2].include);
    }

    #[test]
    fn a_bank_reference_keeps_equal_rows_apart() {
        // The value date stands in for a reference: rows 0 and 2 differ only there.
        let profile = BankProfile { columns: Columns { reference: vec![1], ..bank1().columns }, ..bank1() };
        let (mut rows, _) = parse(BANK1.as_bytes(), &profile, &[]).unwrap();
        assert_ne!(rows[0].import_hash, rows[2].import_hash, "same day, amount and text, other reference");
        let recorded = rows[0].import_hash.clone();
        mark_duplicates(&mut rows, [recorded.as_str()]);
        assert_eq!(rows.iter().map(|r| r.duplicate).collect::<Vec<_>>(), [true, false, false]);

        // An entry imported before the column was mapped still counts, once.
        let (old, _) = parse(BANK1.as_bytes(), &bank1(), &[]).unwrap();
        let (mut rows, _) = parse(BANK1.as_bytes(), &profile, &[]).unwrap();
        mark_duplicates(&mut rows, [old[0].import_hash.as_str()]);
        assert_eq!(rows.iter().map(|r| r.duplicate).collect::<Vec<_>>(), [true, false, false]);
    }

    #[test]
    fn a_reference_that_says_there_is_none_is_none() {
        let profile = BankProfile { columns: Columns { reference: vec![1], ..bank1().columns }, ..bank1() };
        let file = BANK1.replace(";19.10.2026;", ";NOTPROVIDED;").replace(";12.10.2026;", ";NotProvided;");
        let (rows, _) = parse(file.as_bytes(), &profile, &[]).unwrap();
        let (plain, _) = parse(BANK1.as_bytes(), &bank1(), &[]).unwrap();
        let keys = |rows: &[ImportRow]| rows[..2].iter().map(|r| (r.import_hash.clone(), r.text_hash.clone())).collect::<Vec<_>>();
        assert_eq!(keys(&rows), keys(&plain), "told apart by their text, as without a reference column");
    }

    proptest! {
        #[test]
        fn amounts_roundtrip(cents in -10_000_000_000i64..10_000_000_000) {
            let abs = cents.unsigned_abs();
            let (mut whole, mut groups) = (abs / 100, String::new());
            while whole >= 1000 {
                groups = format!(".{:03}{groups}", whole % 1000);
                whole /= 1000;
            }
            let text = format!("{}{whole}{groups},{:02}", if cents < 0 { "-" } else { "" }, abs % 100);
            prop_assert_eq!(parse_amount(&text, ','), Some(cents));
        }

        /// A bank file is untrusted input: any bytes give rows or an error, never a panic.
        #[test]
        fn any_file_parses_without_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048), lines in 0u32..4) {
            let profile = BankProfile { header_lines: lines, ..bank1() };
            let _ = parse(&bytes, &profile, &[]);
            let _ = parse(&bytes, &BankProfile { encoding: "windows-1252".into(), ..profile }, &[]);
        }

        #[test]
        fn any_text_parses_without_panic(text in "[0-9a-zA-Z;,.\\-\"\n ]{0,400}") {
            let _ = parse(text.as_bytes(), &bank1(), &[]);
            let _ = parse_amount(&text, ',');
            let _ = parse_date(&text, "DD.MM.YYYY");
        }
    }
}
