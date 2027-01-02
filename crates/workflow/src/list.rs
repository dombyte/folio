// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! What the transaction list asks for: a filter as the user sets it, resolved against the categories.

use std::collections::HashMap;

use folio_core::GoalSource;
use folio_core::ports::{AccountRepository, CategoryRepository, GoalRepository, RecurringRepository, UnitOfWork};
use folio_core::{Account, AccountKind, Attachment, Category, Currency, EntryKind, budget};
use folio_storage::blob;
use folio_storage::{Categories, CategoryCount, CategorySum, DaySum, ImportSummary, ListRow, Selection, Tx};
use time::Date;
use uuid::Uuid;

use crate::exchange::{Exchange, by_key};
use crate::worth::main_of;
use crate::{Result, Workspace};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CategoryFilter {
    #[default]
    Any,
    /// No category.
    None,
    /// This category and the ones below it.
    Only(Uuid),
}

impl CategoryFilter {
    /// Whether what is filed under `id` passes.
    pub fn matches<'a>(self, categories: impl IntoIterator<Item = &'a Category>, id: Option<Uuid>) -> bool {
        match self {
            Self::Any => true,
            Self::None => id.is_none(),
            Self::Only(top) => id.is_some_and(|id| id == top || categories.into_iter().any(|c| c.id == id && c.parent_id == Some(top))),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// First and last day, both included; `None` is open.
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub account: Option<Uuid>,
    pub category: CategoryFilter,
    /// Only what this import made: the current version of edited ones, reversed ones marked.
    pub import_run: Option<Uuid>,
    /// Words that must all appear in the description, payee or IBAN, or in a category's name.
    pub search: String,
}

/// What the filtered list adds up to, per day and currency, newest day first. Over all accounts it is in the
/// main currency, but for what has no rate.
pub fn transaction_days(workspace: &mut Workspace, filter: &ListFilter) -> Result<Vec<DaySum>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        let days = tx.entry_days(&selection)?;
        if filter.account.is_some() {
            return Ok(days);
        }
        Ok(converted_days(&Exchange::load(tx)?, days))
    })
}

/// Newest day first, then by currency.
fn converted_days(exchange: &Exchange, days: Vec<DaySum>) -> Vec<DaySum> {
    let mut out: Vec<DaySum> = Vec::with_capacity(days.len());
    for d in days {
        let at = |cents| exchange.at(cents, d.currency, d.date);
        let (currency, income_cents) = at(d.income_cents);
        let (expense_cents, transfer_cents) = (at(d.expense_cents).1, at(d.transfer_cents).1);
        // Several currencies of a day come together here.
        let same = out.iter_mut().rev().take_while(|x| x.date == d.date).find(|x| x.currency == currency);
        match same {
            Some(x) => {
                x.count += d.count;
                x.income_cents = x.income_cents.saturating_add(income_cents);
                x.expense_cents = x.expense_cents.saturating_add(expense_cents);
                x.transfer_cents = x.transfer_cents.saturating_add(transfer_cents);
            }
            None => out.push(DaySum { currency, income_cents, expense_cents, transfer_cents, ..d }),
        }
    }
    out
}

/// The imports so far, newest first, with how much of each is still there.
pub fn import_history(workspace: &mut Workspace) -> Result<Vec<ImportSummary>> {
    workspace.transaction(|tx| Ok(tx.import_history()?))
}

/// How many transactions every category holds.
pub fn category_counts(workspace: &mut Workspace) -> Result<Vec<CategoryCount>> {
    workspace.transaction(|tx| Ok(tx.category_counts()?))
}

/// A payee of a period: payments and their net sum (negative).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payee {
    pub name: String,
    pub payments: usize,
    pub cents: i64,
}

/// The `take` payees with the most expenses in `currency` from `from` to `to`, spellings that
/// differ only in case merged under the first. A payee that nets to nothing is left out.
/// Of all accounts, or of `account` alone.
pub fn top_payees(
    workspace: &mut Workspace,
    currency: Currency,
    from: Date,
    to: Date,
    account: Option<Uuid>,
    take: usize,
) -> Result<Vec<Payee>> {
    let (exchange, sums) = workspace.transaction(|tx| -> Result<_> { Ok((Exchange::load(tx)?, tx.payee_sums(from, to, account)?)) })?;
    let mut places = std::collections::HashMap::new();
    let mut payees: Vec<Payee> = Vec::new();
    // In the main currency the others count too.
    let sums = sums.into_iter().map(|mut s| {
        if currency == exchange.main {
            (s.currency, s.cents) = exchange.at(s.cents, s.currency, s.date);
        }
        s
    });
    for s in sums.filter(|s| s.currency == currency && !s.name.is_empty()) {
        let at = *places.entry(s.name.to_lowercase()).or_insert(payees.len());
        match payees.get_mut(at) {
            Some(p) => {
                p.payments += s.payments;
                p.cents = p.cents.saturating_add(s.cents);
            }
            None => payees.push(Payee { name: s.name, payments: s.payments, cents: s.cents }),
        }
    }
    payees.retain(|p| p.cents < 0);
    payees.sort_by(|a, b| a.cents.cmp(&b.cents).then_with(|| a.name.cmp(&b.name)));
    payees.truncate(take);
    Ok(payees)
}

pub fn category_spending(workspace: &mut Workspace, from: Date, to: Date) -> Result<Vec<CategorySum>> {
    category_expenses(workspace, &ListFilter { from: Some(from), to: Some(to), ..ListFilter::default() })
}

/// The expenses the filter leaves, by category and currency.
pub fn category_expenses(workspace: &mut Workspace, filter: &ListFilter) -> Result<Vec<CategorySum>> {
    category_sums(workspace, filter, EntryKind::Expense)
}

/// A budget for `category` from the month of `month` on: a typical month of the six full
/// months before. Months before the first transaction do not count.
pub fn budget_suggestion(workspace: &mut Workspace, category: Uuid, currency: Currency, month: Date) -> Result<Option<i64>> {
    workspace.transaction(|tx| {
        let months = months_of(tx, month)?;
        Ok(budget::suggestion(&monthly_spends(tx, &months, Some(category), currency)?))
    })
}

/// The expenses of each of the up to six full months before the month of `month`, the newest first, by
/// category in the main or their own currency. Months before the first transaction are left out.
pub fn monthly_expenses(workspace: &mut Workspace, month: Date) -> Result<Vec<Vec<CategorySum>>> {
    workspace.transaction(|tx| months_of(tx, month))
}

fn months_of(tx: &mut Tx<'_>, month: Date) -> Result<Vec<Vec<CategorySum>>> {
    let categories = tx.categories()?;
    let mut first = month.replace_day(1).unwrap_or(month);
    let mut months = Vec::new();
    let exchange = Exchange::load(tx)?;
    for _ in 0..6 {
        let Some(to) = first.previous_day() else { break };
        first = to.replace_day(1).unwrap_or(to);
        // The newest transaction up to a month's end tells whether the workspace was in use by then.
        let until = ListFilter { to: Some(to), ..ListFilter::default() };
        if tx.entry_page(&resolve(&until, &categories), Date::MAX, 0, 1)?.is_empty() {
            break;
        }
        let month = ListFilter { from: Some(first), ..until };
        let sums = tx.category_sums(&resolve(&month, &categories), Some(EntryKind::Expense))?;
        months.push(converted_sums(&exchange, sums));
    }
    Ok(months)
}

/// What was spent, positive, in each of `months`, on `category` and what is below it, or on everything.
fn monthly_spends(tx: &mut Tx<'_>, months: &[Vec<CategorySum>], category: Option<Uuid>, currency: Currency) -> Result<Vec<i64>> {
    let categories = tx.categories()?;
    let within = |id: Option<Uuid>| {
        let Some(wanted) = category else { return true };
        id.is_some_and(|id| id == wanted || categories.iter().any(|c| c.id == id && c.parent_id == Some(wanted)))
    };
    let spent = |sums: &Vec<CategorySum>| {
        let of = sums.iter().filter(|s| s.currency == currency && within(s.category));
        of.fold(0i64, |sum, s| sum.saturating_sub(s.cents))
    };
    Ok(months.iter().map(spent).collect())
}

/// Records older than this many days are behind.
const BEHIND_DAYS: i64 = 7;

/// An account in use this long ago still counts; one left alone longer is not waited for.
const IN_USE_DAYS: i64 = 90;

/// Records that stop short of today, and what that means for the month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behind {
    /// Each everyday account that is behind, with the day of its newest transaction.
    pub accounts: Vec<(String, Date)>,
    /// What everyday spending, without the regular payments, usually adds up to over the days not yet
    /// recorded, in the main currency; `None` without a full month to judge by.
    pub missing: Option<i64>,
}

/// Which everyday accounts have nothing recorded for over a week; `None` if all are up to date.
/// `months`: [`monthly_expenses`] of the month of `today`, where the caller has it.
pub fn records_behind(workspace: &mut Workspace, today: Date, months: Option<&[Vec<CategorySum>]>) -> Result<Option<Behind>> {
    let everyday = |a: &Account| !a.archived && matches!(a.kind, AccountKind::Checking | AccountKind::Cash | AccountKind::CreditCard);
    workspace.transaction(|tx| {
        let categories = tx.categories()?;
        let held = tx.accounts()?;
        let mut accounts = Vec::new();
        let mut oldest = today;
        for account in held.iter().filter(|a| everyday(a)) {
            let filter = ListFilter { account: Some(account.id), to: Some(today), ..ListFilter::default() };
            let Some(newest) = tx.entry_page(&resolve(&filter, &categories), today, 0, 1)?.first().map(|r| r.entry.date) else { continue };
            if (BEHIND_DAYS + 1..=IN_USE_DAYS).contains(&(today - newest).whole_days()) {
                oldest = oldest.min(newest);
                accounts.push((account.name.clone(), newest));
            }
        }
        if accounts.is_empty() {
            return Ok(None);
        }
        let currency = main_of(tx, &held)?;
        let loaded;
        let months = match months {
            Some(months) => months,
            None => {
                loaded = months_of(tx, today)?;
                &loaded
            }
        };
        let typical = budget::suggestion(&monthly_spends(tx, months, None, currency)?);
        let days = today.month().length(today.year());
        let month_end = today.replace_day(days).unwrap_or(today);
        let exchange = Exchange::load(tx)?;
        let planned = (tx.recurring()?.iter())
            // One that has not started by the month's end is not part of this month's spending.
            .filter(|r| r.amount_cents < 0 && r.to_account_id.is_none() && r.start <= month_end && r.end.is_none_or(|e| e >= today))
            .filter_map(|r| held.iter().find(|a| a.id == r.account_id).map(|a| exchange.at(r.per_month(), a.currency, today)))
            .filter(|p| p.0 == currency)
            .fold(0i64, |s, p| s.saturating_add(p.1.saturating_abs()));
        let days = i64::from(days);
        // The days of this month after the newest record of the account furthest behind.
        let open = if oldest.month() == today.month() && oldest.year() == today.year() { days - i64::from(oldest.day()) } else { days };
        let missing = typical.map(|t| t.saturating_sub(planned).max(0).saturating_mul(open) / days);
        Ok(Some(Behind { accounts, missing }))
    })
}

pub fn goal_savings(workspace: &mut Workspace, to: Option<Date>) -> Result<HashMap<Uuid, Vec<CategorySum>>> {
    Ok(goal_savings_at(workspace, &[to])?.pop().unwrap_or_default())
}

/// [`goal_savings`] up to each of `ends`, reading each goal's sums once.
pub fn goal_savings_at(workspace: &mut Workspace, ends: &[Option<Date>]) -> Result<Vec<HashMap<Uuid, Vec<CategorySum>>>> {
    workspace.transaction(|tx| {
        let categories = tx.categories()?;
        let mut saved = vec![HashMap::new(); ends.len()];
        let exchange = Exchange::load(tx)?;
        for goal in tx.goals()? {
            if let GoalSource::Category(id) = goal.source {
                let filter = ListFilter { from: Some(goal.start), category: CategoryFilter::Only(id), ..ListFilter::default() };
                let sums = tx.category_sums(&resolve(&filter, &categories), None)?;
                for (end, saved) in ends.iter().zip(&mut saved) {
                    let within = sums.iter().filter(|(day, _)| end.is_none_or(|end| *day <= end)).cloned().collect();
                    saved.insert(goal.id, converted_sums(&exchange, within));
                }
            }
        }
        Ok(saved)
    })
}

/// `take` rows of the filtered list, newest first, after skipping `skip` rows from the newest one
/// dated `newest` or before.
pub fn transaction_page(workspace: &mut Workspace, filter: &ListFilter, newest: Date, skip: usize, take: usize) -> Result<Vec<ListRow>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        Ok(tx.entry_page(&selection, newest, skip, take)?)
    })
}

/// The `take` largest expenses over the filtered transactions, largest first. Over all accounts they are
/// compared in the main currency; those without a rate come last.
pub fn largest_expenses(workspace: &mut Workspace, filter: &ListFilter, take: usize) -> Result<Vec<ListRow>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        let mut found = tx.expense_candidates(&selection, take)?;
        // One account keeps its currency.
        let exchange = match filter.account {
            Some(_) => None,
            None => Some(Exchange::load(tx)?),
        };
        // Expenses are negative, so the largest sorts first.
        found.sort_by_cached_key(|&(id, day, currency, cents)| {
            let (unrated, cents) = exchange.as_ref().map_or((false, cents), |x| {
                let (to, cents) = x.at(cents, currency, day);
                (to != x.main, cents)
            });
            (unrated, cents, std::cmp::Reverse(day), id)
        });
        let mut rows = Vec::new();
        for (id, ..) in found.into_iter().take(take) {
            rows.extend(tx.entry_row(id, filter.account)?);
        }
        Ok(rows)
    })
}

/// One transaction with its attachments, each with whether its file is there. Damage shows only
/// on reading a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub row: ListRow,
    pub attachments: Vec<(Attachment, bool)>,
}

/// The other transactions of `payee` still filed under `from` or nothing: what a correction of one of them
/// would likely apply to. Splits and reversed ones are left alone.
pub fn same_payee(workspace: &mut Workspace, payee: &str, kind: EntryKind, from: Option<Uuid>) -> Result<Vec<Uuid>> {
    let filter = ListFilter { search: payee.to_owned(), ..ListFilter::default() };
    workspace.transaction(|tx| {
        let selection = resolve(&filter, &tx.categories()?);
        Ok(tx.same_payee(&selection, payee, kind, from)?)
    })
}

/// `account` picks the side of a transfer; without it the receiving one is shown.
pub fn transaction_detail(workspace: &mut Workspace, id: Uuid, account: Option<Uuid>) -> Result<Option<Detail>> {
    let found = workspace.transaction(|tx| -> Result<_> {
        let Some(row) = tx.entry_row(id, account)? else { return Ok(None) };
        Ok(Some((row, tx.attachments_of(id)?)))
    })?;
    Ok(found.map(|(row, attachments)| {
        let present = |a: Attachment| {
            let there = blob::exists(&workspace.layout, &a.blob);
            (a, there)
        };
        Detail { row, attachments: attachments.into_iter().map(present).collect() }
    }))
}

fn category_sums(workspace: &mut Workspace, filter: &ListFilter, kind: EntryKind) -> Result<Vec<CategorySum>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        let sums = tx.category_sums(&selection, Some(kind))?;
        // One account keeps its currency.
        if filter.account.is_some() {
            return Ok(by_category(sums.into_iter()));
        }
        Ok(converted_sums(&Exchange::load(tx)?, sums))
    })
}

fn converted_sums(exchange: &Exchange, sums: Vec<(Date, CategorySum)>) -> Vec<CategorySum> {
    let rows = sums.into_iter().map(|(day, s)| (day, s.category, s.currency, s.cents));
    by_key(exchange, rows).into_iter().map(|(category, currency, cents)| CategorySum { category, currency, cents }).collect()
}

/// The days of each category and currency added up.
fn by_category(sums: impl Iterator<Item = (Date, CategorySum)>) -> Vec<CategorySum> {
    let mut out: Vec<CategorySum> = Vec::new();
    for (_, s) in sums {
        match out.iter_mut().find(|x| x.category == s.category && x.currency == s.currency) {
            Some(x) => x.cents = x.cents.saturating_add(s.cents),
            None => out.push(s),
        }
    }
    out
}

pub(crate) fn resolve(filter: &ListFilter, all: &[Category]) -> Selection {
    let terms: Vec<String> = filter.search.split_whitespace().map(str::to_lowercase).collect();
    let name = |c: &Category| {
        let parent = c.parent_id.and_then(|p| all.iter().find(|x| x.id == p));
        parent.map_or_else(|| c.name.clone(), |p| format!("{} {}", p.name, c.name)).to_lowercase()
    };
    let named = match terms.is_empty() {
        true => Vec::new(),
        false => all.iter().filter(|c| terms.iter().all(|t| name(c).contains(t.as_str()))).map(|c| c.id).collect(),
    };
    let categories = match filter.category {
        CategoryFilter::Any => Categories::Any,
        CategoryFilter::None => Categories::None,
        CategoryFilter::Only(id) => Categories::In(all.iter().filter(|c| c.id == id || c.parent_id == Some(id)).map(|c| c.id).collect()),
    };
    let (from, to, account) = (filter.from, filter.to, filter.account);
    Selection { from, to, account, import_run: filter.import_run, categories, terms, named }
}
