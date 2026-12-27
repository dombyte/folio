// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Money figures from the sums the database returns, shared by the overview and the reports.

use std::collections::HashMap;

use crate::format;
use folio_core::{Account, Category, Currency, GoalSource, SavingsGoal};
use folio_workflow as wf;
use time::Date;
use uuid::Uuid;

pub(super) const SHARES: usize = 6;

/// Adds `cents` to the running sum of `currency`.
pub(super) fn add(sums: &mut Vec<(Currency, i64)>, currency: Currency, cents: i64) {
    match sums.iter_mut().find(|(c, _)| *c == currency) {
        Some((_, sum)) => *sum = sum.saturating_add(cents),
        None => sums.push((currency, cents)),
    }
}

/// The currencies of the accounts, the one with the most accounts in use first.
pub(super) fn currencies(accounts: &[(Account, i64)]) -> Vec<Currency> {
    let mut found: Vec<(Currency, usize)> = Vec::new();
    for (a, _) in accounts {
        // An archived one is listed, and counts for nothing.
        let used = usize::from(!a.archived);
        match found.iter_mut().find(|(c, _)| *c == a.currency) {
            Some((_, n)) => *n += used,
            None => found.push((a.currency, used)),
        }
    }
    found.sort_by(|(a, n), (b, m)| m.cmp(n).then_with(|| a.to_string().cmp(&b.to_string())));
    found.into_iter().map(|(c, _)| c).collect()
}

/// The currency that figures over several accounts count in: the one most accounts have.
pub(super) fn main_currency(accounts: &[(Account, i64)]) -> Currency {
    currencies(accounts).first().copied().unwrap_or(Currency::EUR)
}

/// What a goal holds so far and in which currency: what its account is worth, what went into its category (`sums`),
/// which counts in `main` only, or net worth (`net`).
pub(super) fn saved(
    goal: &SavingsGoal,
    accounts: &[(Account, i64)],
    categories: &[Category],
    sums: &HashMap<Uuid, Vec<wf::CategorySum>>,
    main: Currency,
    net: (i64, Currency),
) -> (i64, Currency) {
    match goal.source {
        GoalSource::Account(id) => accounts.iter().find(|(a, _)| a.id == id).map_or((0, main), |(a, balance)| (*balance, a.currency)),
        // shortcut: the main currency only, like the budgets; a currency per goal if several are really used.
        GoalSource::NetWorth => net,
        GoalSource::Category(id) => (sums.get(&goal.id).map_or(0, |s| sum_within(s, categories, id, main)), main),
    }
}

/// Income and expenses (zero or negative) in `currency` from `from` to `to`.
pub(super) fn flow(days: &[wf::DaySum], currency: Currency, from: Date, to: Date) -> (i64, i64) {
    days.iter()
        .filter(|d| d.currency == currency && d.date >= from && d.date <= to)
        .fold((0, 0), |(i, e), d| (i.saturating_add(d.income_cents), e.saturating_add(d.expense_cents)))
}

/// How a signed figure is coloured: 1 above zero, 2 below, 0 none.
pub(super) fn tone(cents: i64) -> i32 {
    match cents.signum() {
        1 => 1,
        -1 => 2,
        _ => 0,
    }
}

/// The change from `was` to `now` by size, in tenths of a percent and written with its sign.
pub(super) fn change(now: i64, was: i64, german: bool) -> Option<(i64, String)> {
    let tenths = tenths(now.saturating_abs().saturating_sub(was.saturating_abs()), was.saturating_abs())?;
    Some((tenths, format!("{}{}", if tenths > 0 { "+" } else { "" }, format::percent(tenths, german))))
}

/// Accounts that hold `now` together, over `from` to `to`: what they hold at its end (today while it runs), what it
/// changed by from the day before it, and the balance of each of those days.
pub(super) fn standing(days: &[wf::DaySum], currency: Currency, now: i64, from: Date, to: Date, today: Date) -> (i64, i64, Vec<i64>) {
    let mut series = balances(days, currency, now, from, to);
    // While the period runs its last point is what is there, later-dated entries included, as of the net worth.
    if to >= today
        && let Some(last) = series.last_mut()
    {
        *last = now;
    }
    let change = series.last().zip(series.first()).map_or(0, |(last, first)| last.saturating_sub(*first));
    // A period that is over shows what was there at its end.
    let amount = if to < today { series.last().copied().unwrap_or(now) } else { now };
    (amount, change, series)
}

/// The balance at the end of each day from the one before `from` to `today`: today's balance less
/// what is dated after the day.
pub(super) fn balances(days: &[wf::DaySum], currency: Currency, balance: i64, from: Date, today: Date) -> Vec<i64> {
    let first = from.previous_day().unwrap_or(from);
    // Newest first, as the days come.
    let mut rest = days.iter().filter(|d| d.currency == currency).peekable();
    let mut later = 0i64;
    let mut points = Vec::new();
    let mut day = today;
    loop {
        while let Some(d) = rest.next_if(|d| d.date > day) {
            later = later.saturating_add(d.income_cents).saturating_add(d.expense_cents).saturating_add(d.transfer_cents);
        }
        points.push(balance.saturating_sub(later));
        if day <= first {
            break;
        }
        let Some(before) = day.previous_day() else { break };
        day = before;
    }
    points.reverse();
    points
}

/// `part` of `whole` as a fraction of one, for a position on screen.
pub(super) fn fraction(part: i64, whole: i64) -> f32 {
    if whole <= 0 {
        return 0.;
    }
    let thousandths = (i128::from(part.max(0)) * 1000 / i128::from(whole)).min(1000);
    f32::from(u16::try_from(thousandths).unwrap_or(0)) / 1000.
}

/// Tenths of a percent of `part` in `whole`; none without a whole.
pub(super) fn tenths(part: i64, whole: i64) -> Option<i64> {
    if whole <= 0 {
        return None;
    }
    i64::try_from(i128::from(part) * 1000 / i128::from(whole)).ok()
}

/// Whether `id` is `category` or below it.
fn within(categories: &[Category], category: Uuid, id: Option<Uuid>) -> bool {
    id.is_some_and(|id| id == category || categories.iter().any(|c| c.id == id && c.parent_id == Some(category)))
}

pub(super) fn sum_within(sums: &[wf::CategorySum], categories: &[Category], category: Uuid, currency: Currency) -> i64 {
    sums.iter().filter(|s| s.currency == currency && within(categories, category, s.category)).fold(0, |sum, s| sum.saturating_add(s.cents))
}

/// What was spent per top category in `c`, largest first, as (kind, category, cents spent); beyond
/// [`SHARES`] the tail is "Other". Kinds: 0 a category, 1 none, 2 the rest.
pub(super) fn shares(sums: &[wf::CategorySum], categories: &[Category], c: Currency, limit: usize) -> Vec<(i32, Option<Uuid>, i64)> {
    largest(all_shares(sums, categories, c), limit)
}

/// The largest of `rows` with the rest summed up as "the rest".
pub(super) fn largest(mut rows: Vec<(i32, Option<Uuid>, i64)>, limit: usize) -> Vec<(i32, Option<Uuid>, i64)> {
    if rows.len() > limit {
        let rest = rows.drain(limit - 1..).fold(0i64, |s, r| s.saturating_add(r.2));
        rows.push((2, None, rest));
    }
    rows
}

/// Every top-level category's expenses, largest first: kind (0 a category, 1 none), id and cents spent.
pub(super) fn all_shares(sums: &[wf::CategorySum], categories: &[Category], c: Currency) -> Vec<(i32, Option<Uuid>, i64)> {
    let mut found: Vec<(Option<Uuid>, i64)> = Vec::new();
    for s in sums.iter().filter(|s| s.currency == c) {
        let own = s.category.and_then(|id| categories.iter().find(|x| x.id == id));
        let top = own.map(|x| x.parent_id.unwrap_or(x.id));
        let spent = s.cents.saturating_neg();
        match found.iter_mut().find(|(id, _)| *id == top) {
            Some((_, sum)) => *sum = sum.saturating_add(spent),
            None => found.push((top, spent)),
        }
    }
    found.retain(|(_, v)| *v > 0);
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    found.into_iter().map(|(id, v)| (i32::from(id.is_none()), id, v)).collect()
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn archived_accounts_do_not_pick_the_main_currency() {
        let account = |currency: &str, archived| {
            let a = Account::new("a", folio_core::AccountKind::Cash, currency.parse().unwrap(), 0).unwrap();
            (Account { archived, ..a }, 0)
        };
        let accounts = [account("CHF", true), account("CHF", true), account("EUR", false)];
        assert_eq!(main_currency(&accounts), Currency::EUR);
        assert_eq!(currencies(&accounts).len(), 2, "still listed");
    }

    #[test]
    fn a_running_period_ends_on_what_is_there() {
        let today = date!(2026 - 06 - 10);
        let tomorrow = wf::DaySum {
            date: date!(2026 - 06 - 11),
            currency: Currency::EUR,
            count: 1,
            income_cents: 0,
            expense_cents: -200,
            transfer_cents: 0,
        };
        let (amount, change, series) = standing(&[tomorrow], Currency::EUR, 800, date!(2026 - 06 - 09), today, today);
        assert_eq!((amount, change, series.last()), (800, -200, Some(&800)));
    }

    #[test]
    fn balances_walk_back_from_today() {
        let day = |date, income_cents, expense_cents| wf::DaySum {
            date,
            currency: Currency::EUR,
            count: 1,
            income_cents,
            expense_cents,
            transfer_cents: 0,
        };
        // Newest first; one is dated ahead.
        let days = [day(date!(2026 - 11 - 20), 0, -7), day(date!(2026 - 11 - 03), 500, 0), day(date!(2026 - 11 - 01), 0, -200)];
        let points = balances(&days, Currency::EUR, 1_293, date!(2026 - 11 - 01), date!(2026 - 11 - 03));
        assert_eq!(points, [1_000, 800, 800, 1_300]);
        assert_eq!(flow(&days, Currency::EUR, date!(2026 - 11 - 01), date!(2026 - 11 - 03)), (500, -200));
    }
}
