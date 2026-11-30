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
    Csv(csv::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownEncoding(e) => write!(f, "unknown encoding {e:?}"),
            Self::Csv(e) => write!(f, "csv: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Every record of the file as text, header lines included. A BOM overrides the profile's encoding.
pub fn records(bytes: &[u8], profile: &BankProfile) -> Result<Vec<Vec<String>>, Error> {
    let encoding =
        encoding_rs::Encoding::for_label(profile.encoding.as_bytes()).ok_or_else(|| Error::UnknownEncoding(profile.encoding.clone()))?;
    let (text, _, _) = encoding.decode(bytes);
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
    let columns = Columns {
        date: date.unwrap_or(0),
        amount: amount.unwrap_or(0),
        description: all(&["zweck", "buchungstext", "descr"]),
        counterparty: all(&["beguenstigt", "begünstigt", "empf", "payee", "sender", "name"]),
        reference: first(&["referenz", "reference"]),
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
pub fn parse(
    bytes: &[u8],
    profile: &BankProfile,
    account_id: Uuid,
    rules: &[ImportRule],
) -> Result<(Vec<ImportRow>, Vec<SkippedRow>), Error> {
    let (mut rows, mut skipped) = (Vec::new(), Vec::new());
    let header = usize::try_from(profile.header_lines).unwrap_or(usize::MAX);
    for (i, record) in records(bytes, profile)?.into_iter().enumerate().skip(header) {
        if record.iter().all(String::is_empty) {
            continue;
        }
        if let Some(value) = swallowed(&record, profile) {
            skipped.push(SkippedRow { line: i + 1, field: SkippedField::Quote, value });
            continue;
        }
        match row(&record, profile, account_id, i + 1) {
            Ok(mut r) => {
                apply_rules(&mut r, rules);
                rows.push(r);
            }
            Err((field, value)) => skipped.push(SkippedRow { line: i + 1, field, value }),
        }
    }
    Ok((rows, skipped))
}

/// The first line of a field that holds further rows: the CSV reader takes everything after an
/// unclosed quote as one field, without an error.
fn swallowed(record: &[String], profile: &BankProfile) -> Option<String> {
    let date =
        |l: &str| l.split(profile.delimiter).nth(profile.columns.date).and_then(|d| parse_date(d.trim_matches('"'), &profile.date_format));
    let rows = |f: &&String| f.lines().skip(1).any(|l| date(l).is_some());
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

fn row(record: &[String], profile: &BankProfile, account_id: Uuid, line: usize) -> Result<ImportRow, (SkippedField, String)> {
    let c = &profile.columns;
    let field = |i: usize| record.get(i).map_or("", String::as_str);
    let date = parse_date(field(c.date), &profile.date_format).ok_or_else(|| (SkippedField::Date, field(c.date).to_owned()))?;
    let amount_cents = parse_amount(field(c.amount), profile.decimal_separator)
        .filter(|a| *a != 0)
        .ok_or_else(|| (SkippedField::Amount, field(c.amount).to_owned()))?;
    let description = c.description.iter().map(|i| field(*i)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let counterparty = c.counterparty.iter().map(|i| field(*i)).find(|s| !s.is_empty()).map(str::to_owned);
    let counterparty_iban = c.counterparty_iban.iter().map(|i| normalize_number(field(*i))).find(|s| !s.is_empty());
    let bank_category =
        Some(c.bank_category.iter().map(|i| field(*i)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" › ")).filter(|s| !s.is_empty());
    // The key uses the file's own text, so changed rules still find earlier imports.
    let text = format!("{description}\n{}", counterparty.as_deref().unwrap_or_default()).to_lowercase();
    let text_key =
        sha256_hex(format!("{account_id}\n{date}\n{amount_cents}\n{}", text.split_whitespace().collect::<Vec<_>>().join(" ")).as_bytes());
    // A bank reference names exactly one transaction, so equal ones on the same day stay apart.
    let reference = c.reference.iter().map(|i| field(*i).trim()).find(|s| !s.is_empty());
    let (import_hash, text_hash) = match reference {
        Some(r) => (sha256_hex(format!("{account_id}\nreference\n{r}").as_bytes()), Some(text_key)),
        None => (text_key, None),
    };
    let balance_cents = c.balance.iter().find_map(|i| parse_amount(field(*i), profile.decimal_separator));
    Ok(ImportRow {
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
/// newest first or last; the dates say which, else the way one balance follows from the other.
pub fn closing_balance(rows: &[ImportRow]) -> Option<(Date, i64)> {
    let with: Vec<(&ImportRow, i64)> = rows.iter().filter_map(|r| Some((r, r.balance_cents?))).collect();
    let (first, last) = (with.first()?, with.last()?);
    let newest_first = first.0.date > last.0.date
        || first.0.date == last.0.date && with.windows(2).next().is_some_and(|w| w[0].1 == w[1].1.saturating_add(w[0].0.amount_cents));
    let latest = with.iter().map(|(r, _)| r.date).max()?;
    let mut that_day = with.iter().filter(|(r, _)| r.date == latest);
    let found = if newest_first { that_day.next() } else { that_day.next_back() };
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
    let s = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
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
    for row in rows.iter_mut().filter(|r| !r.duplicate) {
        let near = |h: &(Date, i64)| h.1 == row.amount_cents && (h.0 - row.date).whole_days().abs() <= TRANSFER_DAYS;
        if let Some(i) = left.iter().position(near) {
            left.swap_remove(i);
            row.duplicate = true;
            row.include = false;
        }
    }
}
