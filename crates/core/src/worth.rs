// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! What an investment or asset is worth, and exchange rates. Values are entered by hand on a date; money
//! moved in or out later is added to them, and an asset's yearly rate moves them on.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::{AccountKind, Currency, DomainError, MAX_CENTS};

/// One euro in the fixed-point unit of [`Rate::per_eur`].
pub const RATE_ONE: i64 = 100_000_000;
/// The largest rate: a billion units for one euro.
const MAX_RATE: i64 = RATE_ONE * 1_000_000_000;
/// The largest yearly change, up or down: 100 %, in hundredths of a percent.
pub const MAX_YEARLY_RATE_BP: i32 = 10_000;

/// What an account was worth at the end of a day, in the account's currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Valuation {
    pub account_id: Uuid,
    pub date: Date,
    pub value_cents: i64,
}

impl Valuation {
    pub fn new(account_id: Uuid, date: Date, value_cents: i64) -> Result<Self, DomainError> {
        if value_cents < 0 {
            return Err(DomainError::NonPositiveAmount(value_cents));
        }
        crate::check_amount(value_cents)?;
        Ok(Self { account_id, date, value_cents })
    }
}

/// How much of `currency` one euro buys on a day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub currency: Currency,
    pub date: Date,
    /// In [`RATE_ONE`]ths.
    pub per_eur: i64,
    /// Entered by the user; a download never overwrites it.
    pub by_hand: bool,
}

impl Rate {
    pub fn check(&self) -> Result<(), DomainError> {
        if self.currency == Currency::EUR || !(1..=MAX_RATE).contains(&self.per_eur) {
            return Err(DomainError::InvalidRate);
        }
        Ok(())
    }
}

/// `value` after `days` at `rate_bp` a year: whole years of 365 days compound, the rest is linear.
pub fn moved(value: i64, rate_bp: i32, days: i64) -> i64 {
    if rate_bp == 0 || days <= 0 {
        return value;
    }
    let (rate, max) = (i128::from(rate_bp.clamp(-MAX_YEARLY_RATE_BP, MAX_YEARLY_RATE_BP)), i128::from(MAX_CENTS));
    let mut v = i128::from(value);
    for _ in 0..days / 365 {
        v = divide(v * (10_000 + rate), 10_000).clamp(-max, max);
    }
    let whole = 10_000 * 365;
    v = divide(v * (whole + rate * i128::from(days % 365)), whole).clamp(-max, max);
    i64::try_from(v).unwrap_or(value)
}

/// Rounded half away from zero.
fn divide(n: i128, by: i128) -> i128 {
    (n + n.signum() * (by / 2)) / by
}

/// What the account is worth on `day`. `valuation` is the last one on or before it and `since` what the
/// entries after that one add up to; without a valuation the account is worth its `balance`.
pub fn value(valuation: Option<&Valuation>, rate_bp: Option<i32>, since: i64, balance: i64, day: Date) -> i64 {
    match valuation {
        Some(v) => {
            let days = i64::from(day.to_julian_day() - v.date.to_julian_day());
            moved(v.value_cents, rate_bp.unwrap_or(0), days).saturating_add(since)
        }
        None => balance,
    }
}

/// `cents` of a currency at `from` per euro, in one at `to` per euro. None for a rate of 0 or less.
pub fn convert(cents: i64, from: i64, to: i64) -> Option<i64> {
    if from <= 0 || to <= 0 {
        return None;
    }
    i64::try_from(divide(i128::from(cents).checked_mul(i128::from(to))?, i128::from(from))).ok()
}

/// The units per euro of `currency` on `day`, by the last rate up to then, and the day of that rate.
pub fn rate_on(rates: &[Rate], currency: Currency, day: Date) -> Option<(i64, Date)> {
    if currency == Currency::EUR {
        return Some((RATE_ONE, day));
    }
    let last = rates.iter().filter(|r| r.currency == currency && r.date <= day).max_by_key(|r| r.date);
    last.map(|r| (r.per_eur, r.date))
}

/// One account as net worth counts it.
#[derive(Debug, Clone)]
pub struct Holding {
    pub kind: AccountKind,
    pub currency: Currency,
    pub rate_bp: Option<i32>,
    pub opening: i64,
    /// What moved on each day with entries, oldest first.
    pub moves: Vec<(Date, i64)>,
    /// What is dated after the last day asked for and still counts on it, after any value of that day.
    pub ahead: i64,
    /// The values entered for an investment or asset, oldest first.
    pub values: Vec<Valuation>,
}

/// What was owned and owed at the end of a day, in one currency. `debts` is zero or negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayWorth {
    pub date: Date,
    pub cash: i64,
    pub investments: i64,
    pub assets: i64,
    pub debts: i64,
}

impl DayWorth {
    pub fn total(&self) -> i64 {
        [self.cash, self.investments, self.assets, self.debts].into_iter().fold(0, i64::saturating_add)
    }
}

/// Each day from `from` to `to` in `main`. An account counts where its sign and type put it: below zero is
/// a debt. One without a rate for a day is left out of it; those left out on `to` are named.
pub fn series(holdings: &[Holding], rates: &[Rate], main: Currency, from: Date, to: Date) -> (Vec<DayWorth>, Vec<Currency>) {
    // What had moved up to and including each day of `moves`.
    let sums: Vec<Vec<i64>> = holdings
        .iter()
        .map(|h| {
            h.moves
                .iter()
                .scan(0i64, |sum, m| {
                    *sum = sum.saturating_add(m.1);
                    Some(*sum)
                })
                .collect()
        })
        .collect();
    // By currency and day, so that a day's rate is found by halving: years of daily rates are a lot.
    let mut sorted = rates.to_vec();
    sorted.sort_by(|a, b| a.currency.as_str().cmp(b.currency.as_str()).then(a.date.cmp(&b.date)));
    let listed = |currency: Currency| {
        let start = sorted.partition_point(|r| r.currency.as_str() < currency.as_str());
        &sorted[start..start + sorted[start..].partition_point(|r| r.currency == currency)]
    };
    let lists: Vec<&[Rate]> = holdings.iter().map(|h| listed(h.currency)).collect();
    let of_main = listed(main);
    let on = |list: &[Rate], currency: Currency, day: Date| {
        if currency == Currency::EUR {
            return Some(RATE_ONE);
        }
        list.partition_point(|r| r.date <= day).checked_sub(1).map(|i| list[i].per_eur)
    };
    let mut days = Vec::new();
    let mut missing = Vec::new();
    let mut date = from;
    while date <= to {
        let mut day = DayWorth { date, cash: 0, investments: 0, assets: 0, debts: 0 };
        for ((h, sums), list) in holdings.iter().zip(&sums).zip(&lists) {
            let upto = |d: Date| h.moves.partition_point(|m| m.0 <= d).checked_sub(1).map_or(0, |i| sums[i]);
            let ahead = if date == to { h.ahead } else { 0 };
            let moved = upto(date).saturating_add(ahead);
            let last = h.values.partition_point(|v| v.date <= date).checked_sub(1).map(|i| &h.values[i]);
            let last = last.filter(|_| h.kind.is_valued());
            let since = last.map_or(0, |v| moved.saturating_sub(upto(v.date)));
            let mut cents = value(last, h.rate_bp, since, h.opening.saturating_add(moved), date);
            if h.currency != main {
                match (on(list, h.currency, date), on(of_main, main, date)) {
                    (Some(from), Some(to)) => cents = convert(cents, from, to).unwrap_or(0),
                    _ => {
                        if date == to && !missing.contains(&h.currency) {
                            missing.push(h.currency);
                        }
                        continue;
                    }
                }
            }
            let side = match h.kind {
                _ if cents < 0 => &mut day.debts,
                AccountKind::Investment => &mut day.investments,
                AccountKind::Asset => &mut day.assets,
                _ => &mut day.cash,
            };
            *side = side.saturating_add(cents);
        }
        days.push(day);
        let Some(next) = date.next_day() else { break };
        date = next;
    }
    (days, missing)
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn a_yearly_rate_compounds_whole_years_and_is_linear_in_between() {
        assert_eq!(moved(1_800_000, -1500, 300), 1_578_082);
        assert_eq!(moved(28_000_000, 200, 345), 28_529_315);
        assert_eq!(moved(10_000, 1000, 730), 12_100);
        assert_eq!(moved(10_000, -10_000, 400), 0);
        assert_eq!(moved(10_000, 500, -3), 10_000, "not before its date");
        assert_eq!(moved(MAX_CENTS, 10_000, 365 * 200), MAX_CENTS);
    }

    #[test]
    fn a_value_counts_what_moved_after_it() {
        let v = Valuation::new(Uuid::nil(), date!(2026 - 01 - 01), 5_000).unwrap();
        assert_eq!(value(Some(&v), None, 250, 4_000, date!(2026 - 06 - 01)), 5_250);
        assert_eq!(value(None, Some(500), 0, 4_000, date!(2026 - 06 - 01)), 4_000);
        assert!(Valuation::new(Uuid::nil(), date!(2026 - 01 - 01), -1).is_err());
    }

    #[test]
    fn a_rate_converts_over_the_euro() {
        let (eur, usd, chf) = (RATE_ONE, 107_060_000, 92_849_000);
        assert_eq!(convert(10_706, usd, eur), Some(10_000));
        assert_eq!(convert(-10_706, usd, chf), Some(-9_285));
        assert_eq!(convert(1, 0, eur), None);
        let rate = Rate { currency: Currency::EUR, date: date!(2026 - 01 - 01), per_eur: eur, by_hand: true };
        assert_eq!(rate.check(), Err(DomainError::InvalidRate));
    }

    #[test]
    fn net_worth_follows_values_entries_and_rates_day_by_day() {
        let usd: Currency = "USD".parse().unwrap();
        let day = |d: u8| date!(2026 - 01 - 01).replace_day(d).unwrap();
        let holding = |kind, currency, opening, moves: &[(u8, i64)], values: &[(u8, i64)]| Holding {
            kind,
            currency,
            rate_bp: None,
            opening,
            moves: moves.iter().map(|(d, c)| (day(*d), *c)).collect(),
            ahead: 0,
            values: values.iter().map(|(d, c)| Valuation::new(Uuid::nil(), day(*d), *c).unwrap()).collect(),
        };
        let holdings = [
            holding(AccountKind::Checking, Currency::EUR, 1_000, &[(2, -1_500)], &[]),
            // Valued on the 2nd; what moved that day is in the value, what moved later is added.
            holding(AccountKind::Investment, Currency::EUR, 100, &[(2, 50), (3, 10)], &[(2, 700)]),
            holding(AccountKind::Cash, usd, 200, &[], &[]),
        ];
        let rates = [Rate { currency: usd, date: day(2), per_eur: 2 * RATE_ONE, by_hand: true }];
        let (days, missing) = series(&holdings, &rates, Currency::EUR, day(1), day(3));
        let sides: Vec<_> = days.iter().map(|d| (d.cash, d.investments, d.debts, d.total())).collect();
        assert_eq!(sides, [(1_000, 100, 0, 1_100), (100, 700, -500, 300), (100, 710, -500, 310)]);
        assert!(missing.is_empty(), "the first day had no rate, the last one has");
        assert_eq!(series(&holdings, &[], Currency::EUR, day(3), day(3)).1, [usd]);
    }
}
