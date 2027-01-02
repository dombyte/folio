// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Recurring entries and contracts.
//! Planned only: a due date becomes an entry when the user records it or
//! ticks it off (it came in by import); `settled_until` remembers the last one handled.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use time::{Date, Duration, Month};

use uuid::Uuid;

use crate::ImportRow;
use crate::subscription::{similar, tolerance};

use crate::DomainError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Interval {
    Monthly,
    Quarterly,
    HalfYearly,
    Yearly,
}

text_enum!(Interval { Monthly => "monthly", Quarterly => "quarterly", HalfYearly => "half_yearly", Yearly => "yearly" });

impl Interval {
    pub const ALL: [Self; 4] = [Self::Monthly, Self::Quarterly, Self::HalfYearly, Self::Yearly];

    pub fn months(self) -> u32 {
        match self {
            Self::Monthly => 1,
            Self::Quarterly => 3,
            Self::HalfYearly => 6,
            Self::Yearly => 12,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeUnit {
    Day,
    Week,
    Month,
}

text_enum!(NoticeUnit { Day => "day", Week => "week", Month => "month" });

/// Contract terms of a recurring entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    /// End of the current (or first) term.
    pub term_until: Date,
    /// Notice period; none = cancellable up to the term's end.
    pub notice: Option<(u32, NoticeUnit)>,
    /// Automatic renewal by this many months; none = the contract ends with its term.
    pub renewal_months: Option<u32>,
    /// Remind this many days before the notice deadline (standard 14).
    pub reminder_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recurring {
    pub id: Uuid,
    pub account_id: Uuid,
    /// A regular transfer: where the money goes. `amount_cents` then is negative and leaves `account_id`.
    #[serde(default)]
    pub to_account_id: Option<Uuid>,
    /// Signed cents: income positive, expense negative.
    pub amount_cents: i64,
    pub interval: Interval,
    pub start: Date,
    /// Last due date included; none = open-ended.
    pub end: Option<Date>,
    pub category_id: Option<Uuid>,
    /// What the item is called.
    pub description: String,
    /// Who is paid or pays, and the text of the transaction; without one, the name.
    pub payee: Option<String>,
    pub note: String,
    /// The last due date recorded or ticked off.
    pub settled_until: Option<Date>,
    pub contract: Option<Contract>,
}

impl Recurring {
    /// Checks description, amount and dates.
    pub fn check(&self) -> Result<(), DomainError> {
        if self.description.trim().is_empty() {
            return Err(DomainError::EmptyName);
        }
        if self.amount_cents == 0 {
            return Err(DomainError::NonPositiveAmount(0));
        }
        crate::check_amount(self.amount_cents)?;
        if let Some(to) = self.to_account_id {
            if to == self.account_id {
                return Err(DomainError::TransferToSameAccount);
            }
            // Money leaves, and a transfer has no category.
            if self.amount_cents > 0 || self.category_id.is_some() {
                return Err(DomainError::Unbalanced);
            }
        }
        if self.end.is_some_and(|e| e < self.start) {
            return Err(DomainError::EndBeforeStart);
        }
        Ok(())
    }

    /// Due dates in `from..=to`, open or not. A day past the month's end falls on its last day.
    pub fn due_dates(&self, from: Date, to: Date) -> Vec<Date> {
        let to = self.end.map_or(to, |e| e.min(to));
        let mut out = Vec::new();
        let mut k = 0;
        while let Some(d) = add_months(self.start, k * i64::from(self.interval.months())) {
            if d > to {
                break;
            }
            if d >= from {
                out.push(d);
            }
            k += 1;
        }
        out
    }

    /// Due dates up to `to` that are neither recorded nor ticked off.
    pub fn open_dates(&self, to: Date) -> Vec<Date> {
        let from = self.settled_until.and_then(|d| d.next_day()).unwrap_or(self.start);
        self.due_dates(from, to)
    }

    /// The earliest open due date, however far ahead; one already overdue comes first.
    pub fn next_open(&self, today: Date) -> Option<Date> {
        // One settled ahead of time is due next a whole interval after that.
        let after = today.max(self.start).max(self.settled_until.unwrap_or(self.start));
        // A month to spare: from a shorter month an interval ends before the next due day.
        self.open_dates(add_months(after, i64::from(self.interval.months()) + 1)?).first().copied()
    }

    /// For a bill paid less often than monthly: its next open due date, and what should have been put aside
    /// for it by `today`, one share for each whole month since the due date before. `None` for other items.
    pub fn put_aside(&self, today: Date) -> Option<(Date, i64)> {
        let months = i64::from(self.interval.months());
        // A transfer is no bill: the money stays.
        if months == 1 || self.amount_cents >= 0 || self.to_account_id.is_some() {
            return None;
        }
        let due = self.next_open(today)?;
        let passed = (0..=months).rev().find(|k| add_months(due, k - months).is_some_and(|d| d <= today)).unwrap_or(0);
        let saved = i128::from(self.amount_cents.saturating_abs()) * i128::from(passed) / i128::from(months);
        Some((due, i64::try_from(saved).ok()?))
    }

    /// What it comes to in a year, to the cent: every interval divides it.
    pub fn per_year(&self) -> i64 {
        self.amount_cents.saturating_mul(i64::from(12 / self.interval.months()))
    }

    /// The amount per month on average, yearly ones spread over twelve months.
    pub fn per_month(&self) -> i64 {
        self.amount_cents / i64::from(self.interval.months())
    }
}

/// `d` moved by `months` (negative goes back), the day clamped to the target month's length
/// (31.01 + 1 = 28/29.02).
pub fn add_months(d: Date, months: i64) -> Option<Date> {
    let index = i64::from(d.year()) * 12 + i64::from(u8::from(d.month())) - 1 + months;
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(index.rem_euclid(12) + 1).ok()?).ok()?;
    Date::from_calendar_date(year, month, d.day().min(month.length(year))).ok()
}

/// Where a contract stands on `today`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractStatus {
    /// Cancel by `deadline` to end it at `term_end`; `remind` within the reminder days.
    Cancellable {
        deadline: Date,
        term_end: Date,
        remind: bool,
    },
    /// Runs out at `term_end` without renewal, or was cancelled (the recurring entry ends).
    Ends {
        term_end: Date,
    },
    Ended,
}

/// The status of a contract on `today`. With renewal, a term whose deadline passed rolls on to the
/// next one. A set end date of the recurring entry counts as cancelled.
pub fn contract_status(c: &Contract, end: Option<Date>, today: Date) -> ContractStatus {
    if let Some(end) = end {
        return if end < today { ContractStatus::Ended } else { ContractStatus::Ends { term_end: end } };
    }
    let deadline = |t: Date| match c.notice {
        None => Some(t),
        Some((n, NoticeUnit::Day)) => t.checked_sub(Duration::days(i64::from(n))),
        Some((n, NoticeUnit::Week)) => t.checked_sub(Duration::weeks(i64::from(n))),
        Some((n, NoticeUnit::Month)) => add_months(t, -i64::from(n)),
    };
    let mut term_end = c.term_until;
    // Bounded: a renewal of at least one month reaches today within a few thousand steps.
    for k in 1..10_000 {
        let Some(d) = deadline(term_end) else { return ContractStatus::Ended };
        if d >= today {
            let remind = (d - today).whole_days() <= i64::from(c.reminder_days);
            return ContractStatus::Cancellable { deadline: d, term_end, remind };
        }
        // Counted from the first term, so a short month does not pull every later term end back.
        match c.renewal_months.filter(|m| *m > 0).and_then(|m| add_months(c.term_until, k * i64::from(m))) {
            Some(next) => term_end = next,
            None => return if term_end < today { ContractStatus::Ended } else { ContractStatus::Ends { term_end } },
        }
    }
    ContractStatus::Ended
}

/// Says which rows of a statement of `account` pay which due date: same direction, amount within 10 %,
/// date within the interval's tolerance. An item's dates are taken in order, each by one included row.
pub fn mark_paid(items: &[Recurring], account: Uuid, rows: &mut [ImportRow]) {
    let Some(last) = rows.iter().map(|r| r.date).max() else { return };
    let ahead = last.saturating_add(Duration::days(31));
    // Each item with its open dates, the next one first.
    let mut open: Vec<(&Recurring, VecDeque<Date>)> = items.iter().map(|r| (r, r.open_dates(ahead).into())).collect();
    let mut order: Vec<usize> = (0..rows.len()).collect();
    // In file order within a day, however the rows are listed.
    order.sort_by_key(|i| (rows[*i].date, rows[*i].line));
    for i in order {
        let row = &mut rows[i];
        row.pays = None;
        if std::mem::take(&mut row.paid_category) {
            row.category_id = None;
        }
        if !row.include {
            continue;
        }
        let fits = |r: &Recurring| {
            let direction = match r.to_account_id {
                None => r.account_id == account && row.transfer_account_id.is_none() && (r.amount_cents < 0) == (row.amount_cents < 0),
                // Either side of the transfer, unless the row already names another account.
                Some(to) => {
                    let (own, other) = if row.amount_cents < 0 { (r.account_id, to) } else { (to, r.account_id) };
                    own == account && row.transfer_account_id.is_none_or(|t| t == other)
                }
            };
            direction && similar(r.amount_cents, row.amount_cents)
        };
        let best = open
            .iter_mut()
            .filter(|(r, _)| fits(r))
            .filter_map(|(r, dates)| {
                let days = (row.date - *dates.front()?).whole_days().abs();
                (days <= tolerance(r.interval)).then_some((
                    r.amount_cents.unsigned_abs().abs_diff(row.amount_cents.unsigned_abs()),
                    days,
                    r.id,
                    dates,
                ))
            })
            .min_by_key(|(off, days, ..)| (*off, *days));
        if let Some((.., id, dates)) = best {
            row.pays = dates.pop_front().map(|due| (id, due));
            // A row no rule placed takes the category of what it pays.
            if row.category_id.is_none() && row.pays.is_some() && !row.category_chosen && !row.keep_open {
                row.category_id = items.iter().find(|r| r.id == id).and_then(|r| r.category_id);
                row.paid_category = row.category_id.is_some();
            }
            // Dates are settled in order, so one left open leaves the later ones open too.
            if row.keep_open {
                dates.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    fn rent(start: Date) -> Recurring {
        Recurring {
            to_account_id: None,
            payee: None,
            note: String::new(),
            id: Uuid::nil(),
            account_id: Uuid::nil(),
            amount_cents: -1200,
            interval: Interval::Monthly,
            start,
            end: None,
            category_id: None,
            description: "Miete".into(),
            settled_until: None,
            contract: None,
        }
    }

    #[test]
    fn statement_rows_pay_due_dates_in_order() {
        let account = Uuid::nil();
        let item = rent(date!(2026 - 01 - 01));
        let item = Recurring { account_id: account, amount_cents: -100_000, ..item };
        let row = |date, amount_cents| crate::ImportRow {
            line: 1,
            date,
            amount_cents,
            balance_cents: None,
            description: String::new(),
            counterparty: None,
            counterparty_iban: None,
            bank_category: None,
            category_id: None,
            transfer_account_id: None,
            import_hash: String::new(),
            text_hash: None,
            duplicate: false,
            include: true,
            pays: None,
            keep_open: false,
            paid_category: false,
            category_chosen: false,
        };
        // Newest first, as banks write them; too much, too late and the wrong way pay nothing.
        let mut rows = [
            row(date!(2026 - 02 - 03), -105_000),
            row(date!(2026 - 01 - 02), -100_000),
            row(date!(2026 - 03 - 01), -150_000),
            row(date!(2026 - 03 - 20), -100_000),
            row(date!(2026 - 03 - 01), 100_000),
        ];
        let paid = |rows: &[crate::ImportRow]| rows.iter().map(|r| r.pays.map(|p| p.1)).collect::<Vec<_>>();
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!(paid(&rows), [Some(date!(2026 - 02 - 01)), Some(date!(2026 - 01 - 01)), None, None, None]);
        // Without January's row February is not next.
        rows[1].include = false;
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!(paid(&rows), [None; 5]);
        // January left open: February is not marked behind its back.
        (rows[1].include, rows[1].keep_open) = (true, true);
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!(paid(&rows), [None, Some(date!(2026 - 01 - 01)), None, None, None]);
        // The category follows the mark: given with it, taken back with it.
        let item = Recurring { category_id: Some(Uuid::from_u128(7)), ..item };
        rows[1].keep_open = false;
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!(rows[1].category_id, item.category_id);
        rows[1].include = false;
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!((rows[1].category_id, rows[1].paid_category), (None, false));
        // A row left open, or whose category the user cleared, keeps none.
        (rows[1].include, rows[1].keep_open) = (true, true);
        mark_paid(std::slice::from_ref(&item), account, &mut rows);
        assert_eq!(rows[1].category_id, None);
        (rows[1].keep_open, rows[1].category_chosen) = (false, true);
        mark_paid(&[item], account, &mut rows);
        assert_eq!((rows[1].category_id, rows[1].pays.is_some()), (None, true));
    }

    #[test]
    fn a_share_is_put_aside_for_each_month_since_the_last_due_date() {
        let yearly = Recurring { interval: Interval::Yearly, amount_cents: -60_000, ..rent(date!(2026 - 03 - 01)) };
        let paid = Recurring { settled_until: Some(date!(2026 - 03 - 01)), ..yearly.clone() };
        assert_eq!(paid.put_aside(date!(2026 - 12 - 04)), Some((date!(2027 - 03 - 01), 45_000)));
        assert_eq!(paid.put_aside(date!(2027 - 03 - 01)), Some((date!(2027 - 03 - 01), 60_000)), "all of it on the day");
        let early = Recurring { settled_until: Some(date!(2027 - 03 - 01)), ..yearly.clone() };
        assert_eq!(early.put_aside(date!(2027 - 02 - 15)), Some((date!(2028 - 03 - 01), 0)), "paid ahead of time");
        let halves = Recurring { interval: Interval::HalfYearly, ..rent(date!(2026 - 12 - 31)) };
        let early_june = Recurring { settled_until: Some(date!(2027 - 06 - 30)), ..halves };
        assert_eq!(early_june.put_aside(date!(2027 - 06 - 20)).map(|p| p.0), Some(date!(2027 - 12 - 31)));
        assert_eq!(yearly.put_aside(date!(2026 - 12 - 04)), Some((date!(2026 - 03 - 01), 60_000)), "all of it while overdue");
        let later = Recurring { start: date!(2029 - 01 - 01), ..yearly.clone() };
        assert_eq!(later.put_aside(date!(2026 - 12 - 04)), Some((date!(2029 - 01 - 01), 0)), "not yet");
        assert_eq!(Recurring { interval: Interval::Monthly, ..yearly.clone() }.put_aside(date!(2026 - 12 - 04)), None);
        assert_eq!(Recurring { amount_cents: 1, ..yearly.clone() }.put_aside(date!(2026 - 12 - 04)), None, "income");
        let ended = Some(date!(2026 - 06 - 01));
        assert_eq!(Recurring { end: ended, ..paid }.put_aside(date!(2026 - 12 - 04)), None, "over");
        let unpaid = Recurring { end: ended, ..yearly };
        assert_eq!(unpaid.put_aside(date!(2026 - 12 - 04)), Some((date!(2026 - 03 - 01), 60_000)), "its last one stays owed");
    }

    #[test]
    fn the_next_open_date_is_found_however_far_ahead() {
        let monthly = Recurring { settled_until: Some(date!(2027 - 01 - 02)), ..rent(date!(2027 - 01 - 02)) };
        assert_eq!(monthly.next_open(date!(2027 - 01 - 02)), Some(date!(2027 - 02 - 02)), "31 days on");
        let later = Recurring { interval: Interval::Yearly, ..rent(date!(2029 - 01 - 01)) };
        assert_eq!(later.next_open(date!(2027 - 01 - 02)), Some(date!(2029 - 01 - 01)));
        assert_eq!(Recurring { end: Some(date!(2027 - 01 - 31)), ..monthly }.next_open(date!(2027 - 01 - 02)), None);
    }

    #[test]
    fn due_dates_keep_the_day_and_clamp_short_months() {
        let r = rent(date!(2026 - 01 - 31));
        assert_eq!(
            r.due_dates(date!(2026 - 01 - 01), date!(2026 - 04 - 30)),
            [date!(2026 - 01 - 31), date!(2026 - 02 - 28), date!(2026 - 03 - 31), date!(2026 - 04 - 30)]
        );
        let recorded = Recurring { settled_until: Some(date!(2026 - 02 - 28)), end: Some(date!(2026 - 03 - 31)), ..r.clone() };
        assert_eq!(recorded.open_dates(date!(2026 - 12 - 31)), [date!(2026 - 03 - 31)]);
        let yearly = Recurring { interval: Interval::Yearly, amount_cents: -12_000, ..r };
        assert_eq!(yearly.per_month(), -1000, "yearly spread over the months");
        let odd = Recurring { amount_cents: -10_000, ..yearly.clone() };
        assert_eq!(odd.per_year(), -10_000, "a year loses nothing to rounding");
        assert_eq!(yearly.due_dates(date!(2026 - 06 - 01), date!(2028 - 06 - 01)), [date!(2027 - 01 - 31), date!(2028 - 01 - 31)]);
        assert_eq!(Recurring { end: Some(date!(2025 - 01 - 01)), ..yearly.clone() }.check(), Err(DomainError::EndBeforeStart));
        assert_eq!(Recurring { amount_cents: 0, ..yearly }.check(), Err(DomainError::NonPositiveAmount(0)));
    }

    #[test]
    fn deadline_rolls_with_renewal_and_reminds_ahead() {
        let gym = Contract {
            term_until: date!(2026 - 12 - 31),
            notice: Some((3, NoticeUnit::Month)),
            renewal_months: Some(12),
            reminder_days: 14,
        };
        let today = date!(2026 - 09 - 20);
        assert_eq!(
            contract_status(&gym, None, today),
            ContractStatus::Cancellable { deadline: date!(2026 - 09 - 30), term_end: date!(2026 - 12 - 31), remind: true }
        );
        // Deadline missed: the next term counts.
        assert_eq!(
            contract_status(&gym, None, date!(2026 - 10 - 01)),
            ContractStatus::Cancellable { deadline: date!(2027 - 09 - 30), term_end: date!(2027 - 12 - 31), remind: false }
        );
        let fixed = Contract { renewal_months: None, notice: Some((2, NoticeUnit::Week)), ..gym.clone() };
        assert_eq!(contract_status(&fixed, None, date!(2026 - 12 - 20)), ContractStatus::Ends { term_end: date!(2026 - 12 - 31) });
        assert_eq!(contract_status(&fixed, None, date!(2027 - 01 - 01)), ContractStatus::Ended);
        assert_eq!(
            contract_status(&fixed, None, date!(2026 - 12 - 01)),
            ContractStatus::Cancellable { deadline: date!(2026 - 12 - 17), term_end: date!(2026 - 12 - 31), remind: false }
        );
        assert_eq!(
            contract_status(&gym, Some(date!(2026 - 12 - 31)), today),
            ContractStatus::Ends { term_end: date!(2026 - 12 - 31) },
            "cancelled"
        );
        // Monthly from the 31st: April ends on the 30th and May on the 31st again, not the 28th.
        let monthly =
            Contract { term_until: date!(2026 - 01 - 31), notice: Some((2, NoticeUnit::Week)), renewal_months: Some(1), reminder_days: 14 };
        assert_eq!(
            contract_status(&monthly, None, date!(2026 - 04 - 20)),
            ContractStatus::Cancellable { deadline: date!(2026 - 05 - 17), term_end: date!(2026 - 05 - 31), remind: false }
        );
        assert_eq!(add_months(date!(2024 - 03 - 31), 11), Some(date!(2025 - 02 - 28)));
        assert_eq!(add_months(date!(2026 - 03 - 31), -1), Some(date!(2026 - 02 - 28)));
    }
}
