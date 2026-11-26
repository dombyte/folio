// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Budgets: a monthly limit per category, stored as one row per change that holds
//! from its month on. An amount of 0 ends the budget from that month.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::DomainError;

/// Share of the budget from which it warns (standard 80 %).
pub const WARN_PERCENT: i64 = 80;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub id: Uuid,
    pub category_id: Uuid,
    /// Always the first day of a month.
    pub valid_from: Date,
    /// Cents per month, ≥ 0; 0 = no budget from this month on.
    pub amount_cents: i64,
}

impl Budget {
    /// A change of `category`'s budget from the month of `month` on.
    pub fn new(category_id: Uuid, month: Date, amount_cents: i64) -> Result<Self, DomainError> {
        if amount_cents < 0 {
            return Err(DomainError::NonPositiveAmount(amount_cents));
        }
        crate::check_amount(amount_cents)?;
        Ok(Self { id: Uuid::now_v7(), category_id, valid_from: month.replace_day(1).map_err(|_| DomainError::Overflow)?, amount_cents })
    }
}

/// The budget of `category` in the month of `month`: the latest change up to then; none if 0.
pub fn budget_in(budgets: &[Budget], category: Uuid, month: Date) -> Option<i64> {
    budgets
        .iter()
        .filter(|b| b.category_id == category && (b.valid_from.year(), b.valid_from.month()) <= (month.year(), month.month()))
        .max_by_key(|b| b.valid_from)
        .map(|b| b.amount_cents)
        .filter(|a| *a > 0)
}

/// A budget suggestion: the median of what the full months before spent, rounded up to
/// whole currency units; none without history or spending.
pub fn suggestion(spends: &[i64]) -> Option<i64> {
    let mut spends: Vec<i128> = spends.iter().map(|s| i128::from((*s).max(0))).collect();
    spends.sort_unstable();
    let n = spends.len();
    let median = match n {
        0 => return None,
        _ if n % 2 == 1 => spends[n / 2],
        _ => (spends[n / 2 - 1] + spends[n / 2] + 1) / 2,
    };
    let rounded = (median + 99) / 100 * 100;
    i64::try_from(rounded).ok().filter(|r| *r > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// At or above [`WARN_PERCENT`].
    Warning,
    Over,
}

/// How `spent` stands against a positive `budget`.
pub fn status(spent: i64, budget: i64) -> Status {
    if spent > budget {
        Status::Over
    } else if i128::from(spent) * 100 >= i128::from(budget) * i128::from(WARN_PERCENT) {
        Status::Warning
    } else {
        Status::Ok
    }
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn latest_change_holds_and_zero_ends_it() {
        let c = Uuid::now_v7();
        let b = |m, a| Budget::new(c, m, a).unwrap();
        let rows = [b(date!(2026 - 03 - 15), 300), b(date!(2026 - 01 - 01), 100), b(date!(2026 - 06 - 01), 0)];
        assert_eq!(rows[0].valid_from, date!(2026 - 03 - 01));
        assert_eq!(budget_in(&rows, c, date!(2025 - 12 - 31)), None);
        assert_eq!(budget_in(&rows, c, date!(2026 - 02 - 28)), Some(100));
        assert_eq!(budget_in(&rows, c, date!(2026 - 05 - 31)), Some(300));
        assert_eq!(budget_in(&rows, c, date!(2026 - 06 - 01)), None);
        assert_eq!(budget_in(&rows, Uuid::now_v7(), date!(2026 - 04 - 01)), None);
        assert!(Budget::new(c, date!(2026 - 01 - 01), -1).is_err());
    }

    #[test]
    fn a_budget_warns_from_80_percent_and_is_over_past_it() {
        assert_eq!(status(79, 100), Status::Ok);
        assert_eq!(status(80, 100), Status::Warning);
        assert_eq!(status(100, 100), Status::Warning);
        assert_eq!(status(101, 100), Status::Over);
    }

    #[test]
    fn the_suggestion_is_the_median_rounded_up_to_a_unit() {
        assert_eq!(suggestion(&[1000, 200]), Some(600));
        assert_eq!(suggestion(&[950]), Some(1000));
        assert_eq!(suggestion(&[-500, 300, 201]), Some(300));
        assert_eq!(suggestion(&[0, 0]), None);
        assert_eq!(suggestion(&[]), None);
    }
}
