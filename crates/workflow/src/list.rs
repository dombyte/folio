// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! What the transaction list asks for: a filter as the user sets it, resolved against the categories.

use std::collections::HashMap;

use folio_core::GoalSource;
use folio_core::ports::{CategoryRepository, GoalRepository, UnitOfWork};
use folio_core::{Attachment, Category, Currency, EntryKind, budget};
use folio_storage::blob;
use folio_storage::{Categories, CategoryCount, CategorySum, DaySum, ImportSummary, ListRow, Selection};
use time::Date;
use uuid::Uuid;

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
    /// Only these accounts; empty for all.
    pub accounts: Vec<Uuid>,
    /// Only what this import made: the current version of edited ones, reversed ones marked.
    pub import_run: Option<Uuid>,
    /// With [`CategoryFilter::Any`]: only these categories and the ones below them; empty for all.
    pub only: Vec<Uuid>,
    /// With [`CategoryFilter::Any`] and nothing in `only`: all but these and the ones below them.
    pub without: Vec<Uuid>,
    /// Words that must all appear in the description, payee or IBAN, or in a category's name.
    pub search: String,
}

/// What the filtered list adds up to, per day and currency, newest day first.
pub fn transaction_days(workspace: &mut Workspace, filter: &ListFilter) -> Result<Vec<DaySum>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        Ok(tx.entry_days(&selection)?)
    })
}

/// The imports so far, newest first, with how much of each is still there.
pub fn import_history(workspace: &mut Workspace) -> Result<Vec<ImportSummary>> {
    workspace.transaction(|tx| Ok(tx.import_history()?))
}

/// How many transactions every category holds.
pub fn category_counts(workspace: &mut Workspace) -> Result<Vec<CategoryCount>> {
    workspace.transaction(|tx| Ok(tx.category_counts()?))
}

/// Expenses by category and currency from `from` to `to`, both included.
/// A payee of a period: payments and their net sum (negative).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payee {
    pub name: String,
    pub payments: usize,
    pub cents: i64,
}

/// The `take` payees with the most expenses in `currency` from `from` to `to`, spellings that
/// differ only in case merged under the first. A payee that nets to nothing is left out.
pub fn top_payees(workspace: &mut Workspace, currency: Currency, from: Date, to: Date, take: usize) -> Result<Vec<Payee>> {
    let sums = workspace.transaction(|tx| -> Result<_> { Ok(tx.payee_sums(from, to)?) })?;
    let mut places = std::collections::HashMap::new();
    let mut payees: Vec<Payee> = Vec::new();
    for s in sums.into_iter().filter(|s| s.currency == currency && !s.name.is_empty()) {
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
    let spends = workspace.transaction(|tx| -> Result<_> {
        let categories = tx.categories()?;
        let within = |id: Uuid| id == category || categories.iter().any(|c| c.id == id && c.parent_id == Some(category));
        let mut first = month.replace_day(1).unwrap_or(month);
        let mut spends = Vec::new();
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
            let spent = sums.iter().filter(|s| s.currency == currency && s.category.is_some_and(within));
            spends.push(spent.fold(0i64, |sum, s| sum.saturating_sub(s.cents)));
        }
        Ok(spends)
    })?;
    Ok(budget::suggestion(&spends))
}

/// What each category goal holds, by goal id: income and expenses netted from the goal's start.
pub fn goal_savings(workspace: &mut Workspace) -> Result<HashMap<Uuid, Vec<CategorySum>>> {
    workspace.transaction(|tx| {
        let categories = tx.categories()?;
        let mut saved = HashMap::new();
        for goal in tx.goals()? {
            if let GoalSource::Category(id) = goal.source {
                let filter = ListFilter { from: Some(goal.start), category: CategoryFilter::Only(id), ..ListFilter::default() };
                saved.insert(goal.id, tx.category_sums(&resolve(&filter, &categories), None)?);
            }
        }
        Ok(saved)
    })
}

/// Income per category and currency over the filtered transactions.
pub fn category_income(workspace: &mut Workspace, filter: &ListFilter) -> Result<Vec<CategorySum>> {
    category_sums(workspace, filter, EntryKind::Income)
}

/// `take` rows of the filtered list, newest first, after skipping `skip` rows from the newest one
/// dated `newest` or before.
pub fn transaction_page(workspace: &mut Workspace, filter: &ListFilter, newest: Date, skip: usize, take: usize) -> Result<Vec<ListRow>> {
    workspace.transaction(|tx| {
        let selection = resolve(filter, &tx.categories()?);
        Ok(tx.entry_page(&selection, newest, skip, take)?)
    })
}

/// One transaction with its attachments, each with whether its file is there. Damage shows only
/// on reading a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub row: ListRow,
    pub attachments: Vec<(Attachment, bool)>,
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
        Ok(tx.category_sums(&selection, Some(kind))?)
    })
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
    let below = |ids: &[Uuid]| {
        let within = |c: &&Category| ids.contains(&c.id) || c.parent_id.is_some_and(|p| ids.contains(&p));
        all.iter().filter(within).map(|c| c.id).collect()
    };
    let categories = match filter.category {
        CategoryFilter::Any if !filter.only.is_empty() => Categories::In(below(&filter.only)),
        CategoryFilter::Any if !filter.without.is_empty() => Categories::Without(below(&filter.without)),
        CategoryFilter::Any => Categories::Any,
        CategoryFilter::None => Categories::None,
        CategoryFilter::Only(id) => Categories::In(all.iter().filter(|c| c.id == id || c.parent_id == Some(id)).map(|c| c.id).collect()),
    };
    let (from, to, account, accounts) = (filter.from, filter.to, filter.account, filter.accounts.clone());
    Selection { from, to, account, accounts, import_run: filter.import_run, categories, terms, named }
}
