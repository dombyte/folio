// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! What an investment or asset is worth, and exchange rates. Values are entered by hand on a date; money
//! moved in or out later is added to them, and an asset's yearly rate moves them on.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::{Currency, DomainError, MAX_CENTS};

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
}
