// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Undo and redo through command objects: running a [`Command`] returns its inverse, so
//! the app keeps two stacks and moves commands between them. Covered: cancellation and category merge
//! and budget changes. Every run is one transaction. A command whose entries or
//! categories were changed elsewhere in the meantime fails and changes nothing.

use folio_core::ports::{BudgetRepository, CategoryRepository, CategoryUse, EntryRepository, Ledger, UnitOfWork};
use folio_core::{Budget, Category, DomainError, EntryDraft, GoalSource};
use std::collections::HashSet;
use time::Date;
use uuid::Uuid;

use crate::entry::{cancel_entry, category_of, delete_all};
use crate::recurring::{hide_hint, settle, unsettle};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Reversal of a transaction.
    Cancel(Uuid),
    /// Removes this reversal again, which brings the original back.
    Uncancel(Uuid),
    /// Merges `from` into `into`.
    Merge { from: Uuid, into: Uuid },
    /// Restores a merged category as it was.
    Unmerge(Box<Merged>),
    /// Sets the budget of a category from `month` on; `None` removes the change made
    /// for that month, so the one before holds again.
    Budget { category_id: Uuid, month: Date, amount_cents: Option<i64> },
    /// Settles a due date of a recurring item, recording `draft` or only ticking it off.
    Settle { id: Uuid, due: Date, draft: Option<Box<EntryDraft>> },
    /// Takes that back; `recorded` is the transaction it made and what it was made from.
    Unsettle { id: Uuid, due: Date, before: Option<Date>, recorded: Option<(Uuid, Box<EntryDraft>)> },
    /// Dismisses a subscription hint, or shows it again.
    Hint { key: String, hide: bool },
}

/// What a merge changed, so it can be reversed exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    pub from: Category,
    pub into: Uuid,
    /// Sub-categories that moved to `into`.
    pub children: Vec<Uuid>,
    /// The entries and split parts that were in `from`.
    pub entries: Vec<CategoryUse>,
    /// Import rules (of any profile, or global) that pointed to `from`.
    pub rules: Vec<Uuid>,
    /// Budgets of `from`; they go with it.
    pub budgets: Vec<Budget>,
    /// Savings goals that counted `from` and now count `into`.
    pub goals: Vec<Uuid>,
    /// Recurring entries that were in `from`.
    pub recurring: Vec<Uuid>,
}

impl Command {
    /// Runs the command; returns its inverse.
    pub(crate) fn run<U: UnitOfWork>(&self, uow: &mut U) -> Result<Command> {
        match self {
            Self::Cancel(id) => Ok(Self::Uncancel(cancel_entry(uow, *id)?)),
            Self::Uncancel(id) => uncancel(uow, *id),
            Self::Merge { from, into } => Ok(Self::Unmerge(Box::new(merge_categories(uow, *from, *into)?))),
            Self::Unmerge(m) => {
                unmerge(uow, m)?;
                Ok(Self::Merge { from: m.from.id, into: m.into })
            }
            Self::Budget { category_id, month, amount_cents } => set_budget(uow, *category_id, *month, *amount_cents),
            Self::Settle { id, due, draft } => {
                let (entry, before) = uow.transaction(|tx| settle(tx, *id, *due, draft.as_deref().cloned()))?;
                Ok(Self::Unsettle { id: *id, due: *due, before, recorded: entry.zip(draft.clone()) })
            }
            Self::Unsettle { id, due, before, recorded } => {
                uow.transaction(|tx| unsettle(tx, *id, *due, *before, recorded.as_ref().map(|(entry, _)| *entry)))?;
                Ok(Self::Settle { id: *id, due: *due, draft: recorded.as_ref().map(|(_, draft)| draft.clone()) })
            }
            Self::Hint { key, hide } => {
                uow.transaction(|tx| hide_hint(tx, key, *hide))?;
                Ok(Self::Hint { key: key.clone(), hide: !hide })
            }
        }
    }
}

/// Writes or removes the budget change of `category_id` for the month of `month`; returns the
/// command that puts back what was there.
fn set_budget<U: UnitOfWork>(uow: &mut U, category_id: Uuid, month: Date, amount_cents: Option<i64>) -> Result<Command> {
    uow.transaction(|tx| {
        let category = category_of(tx, category_id)?;
        let new = amount_cents.map(|a| Budget::new(category_id, month, a)).transpose()?;
        if new.is_some() && category.archived {
            return Err(DomainError::CategoryArchived(category_id).into());
        }
        let month = Budget::new(category_id, month, 0)?.valid_from;
        let before = tx.budgets()?.into_iter().find(|b| b.category_id == category_id && b.valid_from == month).map(|b| b.amount_cents);
        match new {
            Some(b) => tx.save_budget(&b)?,
            None => tx.delete_budget(category_id, month)?,
        }
        Ok(Command::Budget { category_id, month, amount_cents: before })
    })
}

/// All budget changes, oldest month first.
pub fn budgets<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Budget>> {
    uow.transaction(|tx| {
        let mut all = tx.budgets()?;
        all.sort_by_key(|b| b.valid_from);
        Ok(all)
    })
}

/// The command that takes back the reversal of `id`, which is the reversed transaction or its
/// reversal.
pub fn uncancel_command<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<Command> {
    uow.transaction(|tx| {
        let entry = tx.entry(id)?.ok_or(Error::NotFound(id))?;
        let original = entry.cancels.unwrap_or(entry.id);
        Ok(Command::Uncancel(tx.cancelled_by(original)?.ok_or(Error::NotFound(original))?))
    })
}

fn uncancel<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<Command> {
    uow.transaction(|tx| {
        let reversed = tx.entry(id)?.ok_or(Error::NotFound(id))?;
        let original = reversed.cancels.ok_or(DomainError::CannotCancelReversal)?;
        delete_all(tx, vec![reversed])?;
        Ok(Command::Cancel(original))
    })
}

/// Merges category `from` into `into` in one transaction: its entries and import rules
/// move to `into`, its sub-categories become sub-categories of `into`, and `from` is removed.
pub fn merge_categories<U: UnitOfWork>(uow: &mut U, from: Uuid, into: Uuid) -> Result<Merged> {
    uow.transaction(|tx| {
        let source = category_of(tx, from)?;
        let target = category_of(tx, into)?;
        if from == into || target.parent_id == Some(from) {
            return Err(DomainError::MergeIntoItself.into());
        }
        if target.archived {
            return Err(DomainError::CategoryArchived(into).into());
        }
        let children: Vec<Category> = tx.categories()?.into_iter().filter(|c| c.parent_id == Some(from)).collect();
        if !children.is_empty() && target.parent_id.is_some() {
            return Err(DomainError::CategoryTooDeep.into());
        }
        for c in &children {
            tx.update_category(&Category { parent_id: Some(into), ..c.clone() })?;
        }
        let entries = tx.entries_in_category(from)?;
        for at in &entries {
            tx.set_entry_category(*at, Some(into))?;
        }
        let rules = move_rules(tx, from, into, None)?;
        let budgets = tx.budgets()?.into_iter().filter(|b| b.category_id == from).collect();
        let goals = move_goals(tx, from, into, None)?;
        let recurring = move_recurring(tx, from, into, None)?;
        tx.delete_category(from)?;
        Ok(Merged { from: source, into, children: children.iter().map(|c| c.id).collect(), entries, rules, budgets, goals, recurring })
    })
}

/// Points savings goals from category `from` to `to`; with `only`, just those. Returns what moved.
fn move_goals(tx: &mut impl Ledger, from: Uuid, to: Uuid, only: Option<&[Uuid]>) -> Result<Vec<Uuid>> {
    let mut moved = Vec::new();
    for mut g in tx.goals()? {
        if g.source == GoalSource::Category(from) && only.is_none_or(|o| o.contains(&g.id)) {
            g.source = GoalSource::Category(to);
            tx.save_goal(&g)?;
            moved.push(g.id);
        }
    }
    Ok(moved)
}

/// Moves recurring entries from category `from` to `to`; with `only`, just those. Returns what moved.
fn move_recurring(tx: &mut impl Ledger, from: Uuid, to: Uuid, only: Option<&[Uuid]>) -> Result<Vec<Uuid>> {
    let mut moved = Vec::new();
    for mut r in tx.recurring()? {
        if r.category_id == Some(from) && only.is_none_or(|o| o.contains(&r.id)) {
            r.category_id = Some(to);
            tx.save_recurring(&r)?;
            moved.push(r.id);
        }
    }
    Ok(moved)
}

/// Points rules from `from` to `to`; with `only`, just those rules. Returns what moved.
fn move_rules(tx: &mut impl Ledger, from: Uuid, to: Uuid, only: Option<&[Uuid]>) -> Result<Vec<Uuid>> {
    let mut moved = Vec::new();
    let owners: Vec<Option<Uuid>> = tx.bank_profiles()?.iter().map(|p| Some(p.id)).chain([None]).collect();
    for owner in owners {
        let mut rules = tx.import_rules(owner)?;
        let mut changed = false;
        for r in rules.iter_mut().filter(|r| r.category_id == Some(from)) {
            if only.is_none_or(|o| o.contains(&r.id)) {
                r.category_id = Some(to);
                moved.push(r.id);
                changed = true;
            }
        }
        if changed {
            tx.replace_import_rules(owner, &rules)?;
        }
    }
    Ok(moved)
}

/// Reverses a merge: `from` comes back with its id, and whatever still sits in `into` from the
/// merge moves back. Entries, sub-categories and rules changed since then stay where they are.
fn unmerge<U: UnitOfWork>(uow: &mut U, m: &Merged) -> Result<()> {
    uow.transaction(|tx| {
        if tx.category(m.from.id)?.is_some() {
            return Err(Error::Repo(folio_core::ports::RepoError::Conflict("category exists".into())));
        }
        tx.insert_category(&m.from)?;
        for c in tx.categories()?.into_iter().filter(|c| m.children.contains(&c.id) && c.parent_id == Some(m.into)) {
            tx.update_category(&Category { parent_id: Some(m.from.id), ..c })?;
        }
        let still: HashSet<CategoryUse> = tx.entries_in_category(m.into)?.into_iter().collect();
        for at in m.entries.iter().filter(|at| still.contains(at)) {
            tx.set_entry_category(*at, Some(m.from.id))?;
        }
        move_rules(tx, m.into, m.from.id, Some(&m.rules))?;
        for b in &m.budgets {
            tx.save_budget(b)?;
        }
        move_goals(tx, m.into, m.from.id, Some(&m.goals))?;
        move_recurring(tx, m.into, m.from.id, Some(&m.recurring))?;
        Ok(())
    })
}
