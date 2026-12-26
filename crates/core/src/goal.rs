// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Savings goals: a target amount, an optional target date, and progress
//! from what one account is worth, from the entries of one category or from net worth.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::DomainError;

/// Where a goal's progress comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalSource {
    /// The account's balance.
    Account(Uuid),
    /// What was recorded to the category and its sub-categories: money put aside counts as saved.
    Category(Uuid),
    /// Net worth in the main currency.
    NetWorth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavingsGoal {
    pub id: Uuid,
    pub name: String,
    /// Positive cents.
    pub target_cents: i64,
    pub target_date: Option<Date>,
    pub source: GoalSource,
    /// A goal on a category counts from this day; one on an account shows its balance.
    pub start: Date,
}

impl SavingsGoal {
    /// Checks name and amount; keeps `id`, so an edit passes the existing one.
    pub fn new(
        id: Uuid,
        name: &str,
        target_cents: i64,
        target_date: Option<Date>,
        source: GoalSource,
        start: Date,
    ) -> Result<Self, DomainError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(DomainError::EmptyName);
        }
        if target_cents <= 0 {
            return Err(DomainError::NonPositiveAmount(target_cents));
        }
        crate::check_amount(target_cents)?;
        Ok(Self { id, name: name.to_owned(), target_cents, target_date, source, start })
    }
}

/// The monthly rate still needed to reach `target` from `saved` by `target_date`, the current
/// month included; `None` when reached. A past date asks for the whole rest now.
pub fn monthly_rate(target: i64, saved: i64, target_date: Date, today: Date) -> Option<i64> {
    let rest = target.saturating_sub(saved);
    if rest <= 0 {
        return None;
    }
    let index = |d: Date| i64::from(d.year()) * 12 + i64::from(u8::from(d.month()));
    let months = (index(target_date) - index(today) + 1).max(1);
    // Rounded up, so the last month never falls short.
    Some((rest + months - 1) / months)
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn rate_spreads_the_rest_over_the_months_left() {
        let today = date!(2026 - 11 - 24);
        assert_eq!(monthly_rate(1200, 0, date!(2027 - 10 - 31), today), Some(100), "Nov to Oct: 12 months");
        assert_eq!(monthly_rate(1000, 0, date!(2027 - 01 - 01), today), Some(334), "rounded up");
        assert_eq!(monthly_rate(1000, 400, date!(2026 - 11 - 30), today), Some(600), "this month");
        assert_eq!(monthly_rate(1000, 400, date!(2026 - 01 - 01), today), Some(600), "overdue");
        assert_eq!(monthly_rate(1000, 1000, date!(2027 - 01 - 01), today), None);
        assert!(SavingsGoal::new(Uuid::nil(), " ", 1, None, GoalSource::Account(Uuid::nil()), today).is_err());
        assert!(SavingsGoal::new(Uuid::nil(), "Urlaub", 0, None, GoalSource::Account(Uuid::nil()), today).is_err());
    }
}
