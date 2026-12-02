// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Entry use cases. Each call is exactly one transaction.

use crate::recurring::settle;
use folio_core::ledger;
use folio_core::ports::{AccountRepository, AttachmentRepository, CategoryRepository, EntryRepository, Ledger, UnitOfWork};
use folio_core::{Account, AccountKind, Attachment, Category, Color, Currency, DomainError, Entry, EntryDraft, Posting, TransferDraft};
use std::collections::HashSet;
use time::Date;
use uuid::Uuid;

use crate::{Error, Result};

pub(crate) fn account_of(tx: &mut impl Ledger, id: Uuid) -> Result<Account> {
    tx.account(id)?.ok_or(Error::NotFound(id))
}

/// The number as typed, trimmed; none for cash, which no bank exports.
fn account_number(kind: AccountKind, number: Option<&str>) -> Option<String> {
    number.map(str::trim).filter(|n| !n.is_empty() && kind != AccountKind::Cash).map(str::to_owned)
}

/// Creates an account and returns its id.
pub fn create_account<U: UnitOfWork>(
    uow: &mut U,
    name: &str,
    kind: AccountKind,
    currency: Currency,
    opening_balance_cents: i64,
    number: Option<&str>,
) -> Result<Uuid> {
    let account = Account { number: account_number(kind, number), ..Account::new(name.trim(), kind, currency, opening_balance_cents)? };
    uow.transaction(|tx| {
        tx.insert_account(&account)?;
        Ok(account.id)
    })
}

/// Changes name, type and opening balance of an account. The currency stays, because the
/// entries carry it.
pub fn edit_account<U: UnitOfWork>(
    uow: &mut U,
    id: Uuid,
    name: &str,
    kind: AccountKind,
    opening_balance_cents: i64,
    number: Option<&str>,
) -> Result<Uuid> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::EmptyName.into());
    }
    folio_core::check_amount(opening_balance_cents)?;
    uow.transaction(|tx| {
        let account = account_of(tx, id)?;
        tx.update_account(&Account {
            name: name.to_owned(),
            kind,
            opening_balance_cents,
            number: account_number(kind, number),
            ..account
        })?;
        Ok(id)
    })
}

/// Archives or restores an account. Archived accounts keep their entries and balance but
/// take no new entries.
pub fn set_account_archived<U: UnitOfWork>(uow: &mut U, id: Uuid, archived: bool) -> Result<Uuid> {
    uow.transaction(|tx| {
        let account = account_of(tx, id)?;
        tx.update_account(&Account { archived, ..account })?;
        Ok(id)
    })
}

pub(crate) fn category_of(tx: &mut impl Ledger, id: Uuid) -> Result<Category> {
    tx.category(id)?.ok_or(Error::NotFound(id))
}

/// The entry `draft` describes, with its account and categories looked up. Not yet stored.
pub(crate) fn checked_entry(tx: &mut impl Ledger, draft: EntryDraft) -> Result<Entry> {
    for id in draft.splits.iter().filter_map(|p| p.category_id) {
        if category_of(tx, id)?.archived {
            return Err(DomainError::CategoryArchived(id).into());
        }
    }
    let category = draft.category_id.map(|id| category_of(tx, id)).transpose()?;
    Ok(ledger::new_entry(&account_of(tx, draft.account_id)?, category.as_ref(), draft)?)
}

/// What a transaction dialog holds.
#[derive(Debug, Clone)]
pub enum TransactionDraft {
    Entry(EntryDraft),
    Transfer(TransferDraft),
}

/// One save of a transaction, all of it in one transaction: record `draft`, or put it in place of
/// `editing`, or record it for the recurring item and due date `due`; attach `add` to it and remove
/// `remove` from the edited one. Returns its id and, for a due date, how far the item was settled before.
pub(crate) fn save<U: UnitOfWork>(
    uow: &mut U,
    draft: TransactionDraft,
    editing: Option<Uuid>,
    due: Option<(Uuid, Date)>,
    add: &[Attachment],
    remove: &[Uuid],
) -> Result<(Uuid, Option<Option<Date>>)> {
    // Only a new income or expense records a due date.
    if due.is_some() && (editing.is_some() || matches!(draft, TransactionDraft::Transfer(_))) {
        return Err(Error::Invalid("due date"));
    }
    uow.transaction(|tx| {
        let old = editing.map(|id| live(tx, id)).transpose()?;
        if let Some(old) = &old {
            remove_from(tx, old.id, remove)?;
        }
        let (id, before) = match (draft, old, due) {
            (TransactionDraft::Entry(draft), None, Some((item, due))) => {
                let (entry, before) = settle(tx, item, due, Some(draft))?;
                (entry.ok_or(Error::NotFound(item))?, Some(before))
            }
            (draft, old, _) => {
                let new = match draft {
                    TransactionDraft::Entry(draft) => checked_entry(tx, draft)?,
                    TransactionDraft::Transfer(draft) => transfer(tx, draft)?,
                };
                (store(tx, old, new)?, None)
            }
        };
        for attachment in add {
            tx.insert_attachment(&Attachment { entry_id: id, ..attachment.clone() })?;
        }
        Ok((id, before))
    })
}

/// Records `new`, or puts it in place of `old` with a reversal; attachments stay with the transaction.
fn store(tx: &mut impl Ledger, old: Option<Entry>, new: Entry) -> Result<Uuid> {
    let Some(old) = old else {
        tx.insert_entry(&new)?;
        return Ok(new.id);
    };
    let (reversed, new) = ledger::edit(&old, new)?;
    tx.insert_entry(&reversed)?;
    tx.insert_entry(&new)?;
    tx.move_attachments(old.id, new.id)?;
    Ok(new.id)
}

/// The transfer `draft` describes, with its accounts looked up. Not yet stored.
pub(crate) fn transfer(tx: &mut impl Ledger, draft: TransferDraft) -> Result<Entry> {
    let (from, to) = (account_of(tx, draft.from_account_id)?, account_of(tx, draft.to_account_id)?);
    Ok(ledger::transfer(&from, &to, draft)?)
}

/// Removes the attachments `ids`, which must be on one of `entries`.
fn remove_from(tx: &mut impl Ledger, entry: Uuid, ids: &[Uuid]) -> Result<()> {
    let all = tx.attachments()?;
    for id in ids {
        all.iter().find(|r| r.id == *id && r.entry_id == entry).ok_or(Error::NotFound(*id))?;
        tx.delete_attachment(*id)?;
    }
    Ok(())
}

/// Reversal of one transaction; returns the reversal's id.
pub fn cancel_entry<U: UnitOfWork>(uow: &mut U, entry_id: Uuid) -> Result<Uuid> {
    uow.transaction(|tx| {
        let target = tx.entry(entry_id)?.ok_or(Error::NotFound(entry_id))?;
        if tx.cancelled_by(target.id)?.is_some() {
            return Err(Error::AlreadyCancelled(target.id));
        }
        let reversed = ledger::reversal(&target)?;
        tx.insert_entry(&reversed)?;
        Ok(reversed.id)
    })
}

/// The entry with `id`, refused if it is a reversal or reversed already: only live entries edit.
fn live(tx: &mut impl Ledger, id: Uuid) -> Result<Entry> {
    let b = tx.entry(id)?.ok_or(Error::NotFound(id))?;
    if b.cancels.is_some() {
        return Err(DomainError::CannotCancelReversal.into());
    }
    if tx.cancelled_by(b.id)?.is_some() {
        return Err(Error::AlreadyCancelled(b.id));
    }
    Ok(b)
}

/// How a category looks: its colour and the name of its icon.
pub type Look = (Option<Color>, Option<String>);

/// Creates a category, optionally below a top-level `parent`, and returns its id.
pub fn create_category<U: UnitOfWork>(uow: &mut U, name: &str, parent_id: Option<Uuid>, (color, icon): Look) -> Result<Uuid> {
    uow.transaction(|tx| {
        let parent = parent_id.map(|id| category_of(tx, id)).transpose()?;
        let category = Category { icon, ..Category::new(name, parent.as_ref(), color)? };
        tx.insert_category(&category)?;
        Ok(category.id)
    })
}

/// A starter set of top-level categories with sub-categories, created in one transaction.
pub fn create_categories<U: UnitOfWork>(uow: &mut U, set: &[(&str, Color, &str, &[&str])]) -> Result<Vec<Uuid>> {
    uow.transaction(|tx| {
        let mut made = Vec::new();
        for (name, color, icon, children) in set {
            let parent = Category { icon: Some((*icon).to_owned()), ..Category::new(*name, None, Some(*color))? };
            tx.insert_category(&parent)?;
            made.push(parent.id);
            for child in *children {
                let child = Category::new(*child, Some(&parent), None)?;
                tx.insert_category(&child)?;
                made.push(child.id);
            }
        }
        Ok(made)
    })
}

/// Renames a category and changes its look. Its entries keep pointing to it.
pub fn edit_category<U: UnitOfWork>(uow: &mut U, id: Uuid, name: &str, (color, icon): Look) -> Result<Uuid> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::EmptyName.into());
    }
    uow.transaction(|tx| {
        let category = category_of(tx, id)?;
        tx.update_category(&Category { name: name.to_owned(), color, icon, ..category })?;
        Ok(id)
    })
}

/// Archives or restores a category with its sub-categories. Restoring a sub-category
/// restores its parent too, so it never sits under an archived parent.
pub fn set_category_archived<U: UnitOfWork>(uow: &mut U, id: Uuid, archived: bool) -> Result<Vec<Uuid>> {
    uow.transaction(|tx| {
        let parent = category_of(tx, id)?.parent_id.filter(|_| !archived);
        let mut changed = Vec::new();
        for c in tx.categories()? {
            if (c.id == id || c.parent_id == Some(id) || Some(c.id) == parent) && c.archived != archived {
                changed.push(c.id);
                tx.update_category(&Category { archived, ..c })?;
            }
        }
        Ok(changed)
    })
}

/// All categories, archived ones included, ordered by name.
pub fn categories<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Category>> {
    uow.transaction(|tx| Ok(tx.categories()?))
}

/// The entries that go together with `target`: its thread, so every version and reversal. A
/// reversal alone goes by itself, which brings the original back into the balance, except the
/// reversal of an edit: alone it would revive the old version next to the new one.
pub(crate) fn delete_unit(tx: &mut impl Ledger, target: Entry) -> Result<Vec<Entry>> {
    if let Some(original) = target.cancels
        && tx.replaced_by(original)?.is_none()
    {
        return Ok(vec![target]);
    }
    Ok(tx.thread(target.thread)?)
}

/// Deletes `entries` with their attachments, newest first: a reversal or a replacing entry is
/// always younger (UUIDv7) than the entry it points to, so no reference is left dangling. Returns
/// how many there were.
pub(crate) fn delete_all(tx: &mut impl Ledger, mut entries: Vec<Entry>) -> Result<usize> {
    entries.sort_by_key(|b| std::cmp::Reverse(b.id));
    entries.dedup_by_key(|b| b.id);
    let ids: HashSet<Uuid> = entries.iter().map(|b| b.id).collect();
    for r in tx.attachments()?.iter().filter(|r| ids.contains(&r.entry_id)) {
        tx.delete_attachment(r.id)?;
    }
    for b in &entries {
        tx.delete_entry(b.id)?;
    }
    Ok(entries.len())
}

/// Deletes a transaction for good, with every version and reversal of it.
/// A reversal stays the way to correct one and keep the history.
pub fn delete_entry<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<usize> {
    uow.transaction(|tx| {
        let target = tx.entry(id)?.ok_or(Error::NotFound(id))?;
        let unit = delete_unit(tx, target)?;
        delete_all(tx, unit)
    })
}

/// Deletes an account with all its entries. A transfer to another account goes on both sides.
pub(crate) fn delete_account<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<usize> {
    uow.transaction(|tx| {
        account_of(tx, id)?;
        let mut all = Vec::new();
        for row in tx.postings_of(id)? {
            let entry = tx.entry(row.id)?.ok_or(Error::NotFound(row.id))?;
            all.extend(delete_unit(tx, entry)?);
        }
        let deleted = delete_all(tx, all)?;
        tx.delete_account(id)?;
        Ok(deleted)
    })
}

/// Deletes a category and its sub-categories; their entries stay, without a category. Returns
/// how many lines lost theirs.
pub fn delete_category<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<usize> {
    uow.transaction(|tx| {
        category_of(tx, id)?;
        let children = tx.categories()?.into_iter().filter(|c| c.parent_id == Some(id)).map(|c| c.id);
        let mut unassigned = 0;
        for c in children.chain([id]).collect::<Vec<_>>() {
            unassigned += tx.unassign_category(c)?;
            tx.delete_category(c)?;
        }
        Ok(unassigned)
    })
}

/// All accounts, ordered by name.
pub fn accounts<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Account>> {
    uow.transaction(|tx| Ok(tx.accounts()?))
}

/// All accounts with their computed balance.
pub fn account_balances<U: UnitOfWork>(uow: &mut U) -> Result<Vec<(Account, i64)>> {
    uow.transaction(|tx| {
        let mut out = Vec::new();
        for account in tx.accounts()? {
            let balance = balance_in(tx, &account)?;
            out.push((account, balance));
        }
        Ok(out)
    })
}

/// Opening balance plus every entry, cancellations and old versions included, summed by the
/// database instead of over loaded rows.
fn balance_in(tx: &mut impl Ledger, account: &Account) -> Result<i64> {
    Ok(account.opening_balance_cents.checked_add(tx.amount_total(account.id)?).ok_or(DomainError::Overflow)?)
}

/// The rows of one account, each with the id of the reversal that reversed it, if any.
pub fn entries_of<U: UnitOfWork>(uow: &mut U, account_id: Uuid) -> Result<Vec<(Posting, Option<Uuid>)>> {
    uow.transaction(|tx| {
        // A reversal always lives in its original's account.
        let list = tx.postings_of(account_id)?;
        let reversals: std::collections::HashMap<Uuid, Uuid> = list.iter().filter_map(|s| Some((s.cancels?, s.id))).collect();
        Ok(list
            .into_iter()
            .map(|b| {
                let by = reversals.get(&b.id).copied();
                (b, by)
            })
            .collect())
    })
}
