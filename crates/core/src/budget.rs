// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Budgets: a monthly limit per category, stored as one row per change that holds
//! from its month on. An amount of 0 ends the budget from that month; without a budget before it, it means
//! nothing. A parent's limit is the total of its family: at least what its sub-categories' budgets add up to.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::{Category, DomainError};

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

/// The changes of `category` that mean something, by month.
fn changes(budgets: &[Budget], category: Uuid) -> Vec<&Budget> {
    let mut rows: Vec<&Budget> = budgets.iter().filter(|b| b.category_id == category).collect();
    rows.sort_by_key(|b| b.valid_from);
    let mut held = false;
    rows.retain(|b| {
        let meant = held || b.amount_cents > 0;
        held = b.amount_cents > 0;
        meant
    });
    rows
}

/// All rows of `category` once its budget is `amount_cents` from the month of `month` on. A new amount keeps
/// the later changes; 0 removes the budget and drops them. The amount that already carries into the month is no
/// change, so earlier edits still reach it.
pub fn changed(budgets: &[Budget], category: Uuid, month: Date, amount_cents: i64) -> Result<Vec<Budget>, DomainError> {
    let change = Budget::new(category, month, amount_cents)?;
    let mut rows: Vec<Budget> = changes(budgets, category).into_iter().cloned().collect();
    if amount_cents == 0 {
        rows.retain(|b| b.valid_from < change.valid_from);
        if rows.last().is_some_and(|b| b.amount_cents > 0) {
            rows.push(change);
        }
    } else {
        rows.retain(|b| b.valid_from != change.valid_from);
        let carried = rows.iter().rfind(|b| b.valid_from < change.valid_from);
        if carried.is_none_or(|b| b.amount_cents != amount_cents) {
            rows.push(change);
            rows.sort_by_key(|b| b.valid_from);
        }
    }
    Ok(rows)
}

/// The first change of `category` after the month of `month`: its month and amount, 0 where the budget ends.
pub fn next_change(budgets: &[Budget], category: Uuid, month: Date) -> Option<(Date, i64)> {
    changes(budgets, category).into_iter().find(|b| b.valid_from > month).map(|b| (b.valid_from, b.amount_cents))
}

/// What limits a category in a month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// The amount set on the category itself.
    pub own: Option<i64>,
    /// What the budgets of its sub-categories add up to; archived ones do not count.
    pub parts: i64,
}

impl Limit {
    pub fn total(self) -> i64 {
        self.own.unwrap_or(0).max(self.parts)
    }
}

/// The limit of `category` in the month of `month`; none without a budget of its own or below it.
pub fn limit_in(budgets: &[Budget], categories: &[Category], category: Uuid, month: Date) -> Option<Limit> {
    let own = budget_in(budgets, category, month);
    let parts = categories
        .iter()
        .filter(|c| c.parent_id == Some(category) && !c.archived)
        .filter_map(|c| budget_in(budgets, c.id, month))
        .fold(0i64, i64::saturating_add);
    (own.is_some() || parts > 0).then_some(Limit { own, parts })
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

    /// The rows after each change, as (month, amount).
    fn after(changes: &[(Date, i64)]) -> Vec<Budget> {
        let c = Uuid::nil();
        changes.iter().fold(Vec::new(), |rows, &(month, amount)| changed(&rows, c, month, amount).unwrap())
    }

    fn months(rows: &[Budget]) -> Vec<(Date, i64)> {
        rows.iter().map(|b| (b.valid_from, b.amount_cents)).collect()
    }

    #[test]
    fn a_budget_carries_on_until_it_is_removed() {
        let (dec, jan, later) = (date!(2026 - 12 - 01), date!(2027 - 01 - 01), date!(2028 - 01 - 01));
        let holds = |rows: &[Budget], month| budget_in(rows, Uuid::nil(), month);
        // Set and removed again in January, then set in December: nothing is left in January to cut it off.
        let rows = after(&[(jan, 500), (jan, 0), (dec, 300)]);
        assert_eq!((holds(&rows, jan), holds(&rows, later)), (Some(300), Some(300)));
        // Nor does such a row from before this rule.
        let left = [Budget::new(Uuid::nil(), jan, 0).unwrap()];
        assert_eq!(months(&changed(&left, Uuid::nil(), dec, 300).unwrap()), [(dec, 300)]);
        assert_eq!(next_change(&left, Uuid::nil(), dec), None);
    }

    #[test]
    fn a_change_keeps_later_ones_and_a_removal_drops_them() {
        let (jan, mar, may, jul) = (date!(2026 - 01 - 01), date!(2026 - 03 - 01), date!(2026 - 05 - 01), date!(2026 - 07 - 01));
        let rows = after(&[(mar, 300), (jan, 250)]);
        assert_eq!(months(&rows), [(jan, 250), (mar, 300)]);
        assert_eq!(next_change(&rows, Uuid::nil(), date!(2026 - 02 - 15)), Some((mar, 300)));
        assert_eq!(next_change(&rows, Uuid::nil(), mar), None);
        // A real end stays.
        let ended = after(&[(jan, 100), (may, 0), (mar, 200)]);
        assert_eq!(months(&ended), [(jan, 100), (mar, 200), (may, 0)]);
        assert_eq!(next_change(&ended, Uuid::nil(), mar), Some((may, 0)));
        assert_eq!(months(&after(&[(jan, 100), (may, 300), (jul, 400), (mar, 0)])), [(jan, 100), (mar, 0)]);
        assert!(after(&[(jan, 100), (may, 300), (jan, 0)]).is_empty());
    }

    #[test]
    fn saving_the_carried_amount_does_not_pin_the_month() {
        let (dec, jan) = (date!(2026 - 12 - 01), date!(2027 - 01 - 01));
        assert_eq!(months(&after(&[(dec, 300), (jan, 300), (dec, 400)])), [(dec, 400)]);
        // A month's own change goes when it is set back to what carries into it.
        assert_eq!(months(&after(&[(dec, 300), (jan, 500), (jan, 300)])), [(dec, 300)]);
        // After an end the same amount is a new start.
        assert_eq!(months(&after(&[(dec, 300), (jan, 0), (date!(2027 - 02 - 01), 300)])).len(), 3);
    }

    #[test]
    fn a_parent_limit_is_at_least_the_sum_of_its_parts() {
        let month = date!(2026 - 12 - 01);
        let food = Category::new("Food", None, None).unwrap();
        let bread = Category::new("Bread", Some(&food), None).unwrap();
        let out = Category::new("Out", Some(&food), None).unwrap();
        let old = Category { archived: true, ..Category::new("Old", Some(&food), None).unwrap() };
        let set = |c: &Category, cents| Budget::new(c.id, month, cents).unwrap();
        let categories = [food.clone(), bread.clone(), out.clone(), old.clone()];
        let limit = |rows: &[Budget]| limit_in(rows, &categories, food.id, month).map(|l| (l.own, l.parts, l.total()));
        assert_eq!(limit(&[]), None);
        assert_eq!(limit(&[set(&food, 400), set(&bread, 250), set(&old, 900)]), Some((Some(400), 250, 400)));
        assert_eq!(limit(&[set(&food, 400), set(&bread, 250), set(&out, 200)]), Some((Some(400), 450, 450)));
        assert_eq!(limit(&[set(&bread, 250), set(&out, 100)]), Some((None, 350, 350)));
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
