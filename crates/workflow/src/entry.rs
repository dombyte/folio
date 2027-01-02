// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Entry use cases. Each call is exactly one transaction.

use crate::recurring::settle;
use crate::worth::yearly_rate;
use folio_core::ledger;
use folio_core::ports::{AccountRepository, AttachmentRepository, CategoryRepository, EntryRepository, Ledger, UnitOfWork};
use folio_core::{Account, AccountKind, Attachment, Category, Color, Currency, DomainError, Entry, EntryDraft, TransferDraft};
use std::collections::{HashMap, HashSet};
use time::Date;
use uuid::Uuid;

use crate::{Error, Result};

pub(crate) fn account_of(tx: &mut impl Ledger, id: Uuid) -> Result<Account> {
    tx.account(id)?.ok_or(Error::NotFound(id))
}

/// The number as typed, trimmed; none for cash and assets, which no bank exports.
fn account_number(kind: AccountKind, number: Option<&str>) -> Option<String> {
    number.map(str::trim).filter(|n| !n.is_empty() && !matches!(kind, AccountKind::Cash | AccountKind::Asset)).map(str::to_owned)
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

/// Changes name, type, opening balance and an asset's yearly rate. The currency stays, because the entries
/// carry it. Values of an account that stops taking them are kept, unused.
pub fn edit_account<U: UnitOfWork>(
    uow: &mut U,
    id: Uuid,
    name: &str,
    kind: AccountKind,
    opening_balance_cents: i64,
    number: Option<&str>,
    yearly_rate_bp: Option<i32>,
) -> Result<Uuid> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::EmptyName.into());
    }
    folio_core::check_amount(opening_balance_cents)?;
    let yearly_rate_bp = yearly_rate(kind, yearly_rate_bp)?;
    uow.transaction(|tx| {
        let account = account_of(tx, id)?;
        tx.update_account(&Account {
            name: name.to_owned(),
            kind,
            opening_balance_cents,
            number: account_number(kind, number),
            yearly_rate_bp,
            ..account
        })?;
        Ok(id)
    })
}

/// Sets the opening balance so that the account holds `balance_cents` at the end of `on`: after importing
/// a history, what the bank showed on the statement's last day.
pub fn set_balance<U: UnitOfWork>(uow: &mut U, id: Uuid, balance_cents: i64, on: Date) -> Result<Uuid> {
    folio_core::check_amount(balance_cents)?;
    uow.transaction(|tx| {
        let account = account_of(tx, id)?;
        let opening_balance_cents = balance_cents.checked_sub(tx.amount_until(id, on)?).ok_or(DomainError::Overflow)?;
        folio_core::check_amount(opening_balance_cents)?;
        tx.update_account(&Account { opening_balance_cents, ..account })?;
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

/// Whether `old`, the entry being edited, already names the account or category `id`.
fn names(old: Option<&Entry>, id: Uuid) -> bool {
    old.is_some_and(|e| e.lines.iter().any(|l| l.account_id == Some(id) || l.category_id == Some(id)))
}

/// The account of a new line: an archived one counts as open if the edited entry has it.
fn account_for(tx: &mut impl Ledger, id: Uuid, old: Option<&Entry>) -> Result<Account> {
    let account = account_of(tx, id)?;
    Ok(Account { archived: account.archived && !names(old, id), ..account })
}

/// Like [`account_for`].
fn category_for(tx: &mut impl Ledger, id: Uuid, old: Option<&Entry>) -> Result<Category> {
    let category = category_of(tx, id)?;
    Ok(Category { archived: category.archived && !names(old, id), ..category })
}

/// The entry `draft` describes in place of `old`, with its account and categories looked up. Not
/// yet stored.
pub(crate) fn checked_entry(tx: &mut impl Ledger, draft: EntryDraft, old: Option<&Entry>) -> Result<Entry> {
    for id in draft.splits.iter().filter_map(|p| p.category_id) {
        if category_for(tx, id, old)?.archived {
            return Err(DomainError::CategoryArchived(id).into());
        }
    }
    let category = draft.category_id.map(|id| category_for(tx, id, old)).transpose()?;
    Ok(ledger::new_entry(&account_for(tx, draft.account_id, old)?, category.as_ref(), draft)?)
}

/// What a transaction dialog holds.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    if due.is_some() && editing.is_some() {
        return Err(Error::Invalid("due date"));
    }
    uow.transaction(|tx| {
        let old = editing.map(|id| live(tx, id)).transpose()?;
        if let Some(old) = &old {
            remove_from(tx, old.id, remove)?;
        }
        let (id, before) = match (draft, old, due) {
            (draft, None, Some((item, due))) => {
                let (entry, before) = settle(tx, item, due, Some(draft))?;
                (entry.ok_or(Error::NotFound(item))?, Some(before))
            }
            (draft, old, _) => {
                let new = match draft {
                    TransactionDraft::Entry(draft) => checked_entry(tx, draft, old.as_ref())?,
                    TransactionDraft::Transfer(draft) => transfer(tx, draft, old.as_ref())?,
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
pub(crate) fn store(tx: &mut impl Ledger, old: Option<Entry>, new: Entry) -> Result<Uuid> {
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
pub(crate) fn transfer(tx: &mut impl Ledger, draft: TransferDraft, old: Option<&Entry>) -> Result<Entry> {
    let (from, to) = (account_for(tx, draft.from_account_id, old)?, account_for(tx, draft.to_account_id, old)?);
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
pub(crate) fn live(tx: &mut impl Ledger, id: Uuid) -> Result<Entry> {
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

/// Deletes `entries` with their attachments; `entries` must hold everything that points to one of
/// them. Returns how many there were.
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

/// Deletes an account with all its entries. A transfer to another account goes on both sides. An
/// entry that an edit moved away stays, as a new entry without its history here.
pub(crate) fn delete_account<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<usize> {
    uow.transaction(|tx| {
        account_of(tx, id)?;
        let mut threads: HashMap<Uuid, Vec<Entry>> = HashMap::new();
        for entry in tx.account_threads(id)? {
            threads.entry(entry.thread).or_default().push(entry);
        }
        let (mut all, mut kept) = (Vec::new(), Vec::new());
        for entries in threads.into_values() {
            let replaced: HashSet<Uuid> = entries.iter().filter_map(|e| e.replaces).collect();
            let live = entries.iter().find(|e| e.cancels.is_none() && !replaced.contains(&e.id));
            if let Some(live) = live.filter(|e| !names(Some(e), id)) {
                kept.push(Entry { replaces: None, ..live.clone() });
                kept.extend(entries.iter().filter(|e| e.cancels == Some(live.id)).cloned());
            }
            all.extend(entries);
        }
        // Entries cannot be updated: the kept ones go with their history and come back without it.
        let files: Vec<Attachment> = tx.attachments()?.into_iter().filter(|a| kept.iter().any(|e| e.id == a.entry_id)).collect();
        let deleted = delete_all(tx, all)?;
        for entry in &kept {
            tx.insert_entry(entry)?;
        }
        for file in &files {
            tx.insert_attachment(file)?;
        }
        tx.delete_account(id)?;
        Ok(deleted - kept.len())
    })
}

/// Deletes a category and its sub-categories; their entries stay, without a category. Returns
/// how many lines lost theirs.
pub(crate) fn delete_category<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<usize> {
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
pub(crate) fn balance_in(tx: &mut impl Ledger, account: &Account) -> Result<i64> {
    Ok(account.opening_balance_cents.checked_add(tx.amount_total(account.id)?).ok_or(DomainError::Overflow)?)
}

#[cfg(test)]
pub(crate) mod tests {
    //! Use-case tests against an in-memory substitute for the ports.
    use folio_core::ports::CategoryUse;
    use std::assert_matches;

    use folio_core::ports::{
        AttachmentRepository, BudgetRepository, GoalRepository, ImportRepository, RateRepository, RecurringRepository, RepoError,
        RepoResult, ValuationRepository,
    };
    use folio_core::{
        Attachment, BankProfile, Budget, DomainError, EntryKind, GoalSource, ImportRule, ImportRun, Posting, Rate, Recurring, SavingsGoal,
        Valuation,
    };
    use proptest::prelude::*;
    use time::macros::date;

    use super::*;
    use crate::testing::{create_entry, create_transfer, edit_entry, edit_transfer, entries_of};

    /// Transaction = work on a clone, keep it only on success.
    #[derive(Debug, Default, Clone)]
    pub(crate) struct Mem {
        pub(crate) accounts: Vec<Account>,
        pub(crate) categories: Vec<Category>,
        pub(crate) entries: Vec<Entry>,
        attachments: Vec<Attachment>,
        pub(crate) profiles: Vec<BankProfile>,
        pub(crate) rules: Vec<ImportRule>,
        pub(crate) runs: Vec<ImportRun>,
        pub(crate) budgets: Vec<Budget>,
        pub(crate) goals: Vec<SavingsGoal>,
        pub(crate) recurring: Vec<Recurring>,
        pub(crate) valuations: Vec<Valuation>,
        pub(crate) rates: Vec<Rate>,
        pub(crate) settings: std::collections::BTreeMap<String, String>,
    }

    impl Mem {
        /// The entries as the lists show them.
        pub(crate) fn rows(&self) -> Vec<Posting> {
            self.entries.iter().flat_map(Entry::postings).collect()
        }
    }

    impl folio_core::ports::SettingRepository for Mem {
        fn settings(&mut self) -> RepoResult<Vec<(String, String)>> {
            Ok(self.settings.clone().into_iter().collect())
        }
        fn read_setting(&mut self, key: &str) -> RepoResult<Option<String>> {
            Ok(self.settings.get(key).cloned())
        }
        fn write_setting(&mut self, key: &str, value: &str) -> RepoResult<()> {
            self.settings.insert(key.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete_setting(&mut self, key: &str) -> RepoResult<()> {
            self.settings.remove(key);
            Ok(())
        }
    }

    impl RecurringRepository for Mem {
        fn recurring(&mut self) -> RepoResult<Vec<Recurring>> {
            let mut all = self.recurring.clone();
            all.sort_by(|a, b| (&a.description, a.id).cmp(&(&b.description, b.id)));
            Ok(all)
        }
        fn save_recurring(&mut self, r: &Recurring) -> RepoResult<()> {
            self.delete_recurring(r.id)?;
            self.recurring.push(r.clone());
            Ok(())
        }
        fn delete_recurring(&mut self, id: Uuid) -> RepoResult<()> {
            self.recurring.retain(|r| r.id != id);
            Ok(())
        }
    }

    impl ValuationRepository for Mem {
        fn valuations(&mut self) -> RepoResult<Vec<Valuation>> {
            let mut all = self.valuations.clone();
            all.sort_by_key(|v| (v.account_id, v.date));
            Ok(all)
        }
        fn save_valuation(&mut self, v: &Valuation) -> RepoResult<()> {
            self.delete_valuation(v.account_id, v.date)?;
            self.valuations.push(*v);
            Ok(())
        }
        fn delete_valuation(&mut self, account_id: Uuid, date: time::Date) -> RepoResult<()> {
            self.valuations.retain(|v| (v.account_id, v.date) != (account_id, date));
            Ok(())
        }
    }

    impl RateRepository for Mem {
        fn rates(&mut self) -> RepoResult<Vec<Rate>> {
            let mut all = self.rates.clone();
            all.sort_by_key(|r| (r.currency, r.date));
            Ok(all)
        }
        fn save_rate(&mut self, rate: &Rate) -> RepoResult<()> {
            if !rate.by_hand && self.rates.iter().any(|r| (r.currency, r.date) == (rate.currency, rate.date) && r.by_hand) {
                return Ok(());
            }
            self.delete_rate(rate.currency, rate.date)?;
            self.rates.push(*rate);
            Ok(())
        }
        fn delete_rate(&mut self, currency: Currency, date: time::Date) -> RepoResult<()> {
            self.rates.retain(|r| (r.currency, r.date) != (currency, date));
            Ok(())
        }
    }

    impl GoalRepository for Mem {
        fn goals(&mut self) -> RepoResult<Vec<SavingsGoal>> {
            let mut all = self.goals.clone();
            all.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
            Ok(all)
        }
        fn save_goal(&mut self, g: &SavingsGoal) -> RepoResult<()> {
            self.delete_goal(g.id)?;
            self.goals.push(g.clone());
            Ok(())
        }
        fn delete_goal(&mut self, id: Uuid) -> RepoResult<()> {
            self.goals.retain(|g| g.id != id);
            Ok(())
        }
    }

    impl BudgetRepository for Mem {
        fn budgets(&mut self) -> RepoResult<Vec<Budget>> {
            Ok(self.budgets.clone())
        }
        fn save_budget(&mut self, b: &Budget) -> RepoResult<()> {
            self.delete_budget(b.category_id, b.valid_from)?;
            self.budgets.push(b.clone());
            Ok(())
        }
        fn delete_budget(&mut self, category_id: Uuid, valid_from: time::Date) -> RepoResult<()> {
            self.budgets.retain(|b| (b.category_id, b.valid_from) != (category_id, valid_from));
            Ok(())
        }
    }

    impl ImportRepository for Mem {
        fn bank_profiles(&mut self) -> RepoResult<Vec<BankProfile>> {
            Ok(self.profiles.clone())
        }
        fn save_bank_profile(&mut self, p: &BankProfile) -> RepoResult<()> {
            self.profiles.retain(|x| x.id != p.id);
            self.profiles.push(p.clone());
            Ok(())
        }
        fn delete_bank_profile(&mut self, id: Uuid) -> RepoResult<()> {
            self.rules.retain(|r| r.bank_profile_id != Some(id));
            self.profiles.retain(|p| p.id != id);
            for a in self.accounts.iter_mut().filter(|a| a.bank_profile_id == Some(id)) {
                a.bank_profile_id = None;
            }
            Ok(())
        }
        fn import_rules(&mut self, profile_id: Option<Uuid>) -> RepoResult<Vec<ImportRule>> {
            Ok(self.rules.iter().filter(|r| r.bank_profile_id == profile_id).cloned().collect())
        }
        fn replace_import_rules(&mut self, profile_id: Option<Uuid>, rules: &[ImportRule]) -> RepoResult<()> {
            self.rules.retain(|r| r.bank_profile_id != profile_id);
            self.rules.extend_from_slice(rules);
            Ok(())
        }
        fn import_keys(&mut self, account_id: Uuid) -> RepoResult<Vec<String>> {
            let replaced: HashSet<Uuid> = self.entries.iter().filter_map(|b| b.replaces).collect();
            let live = self.rows().into_iter().filter(|b| b.account_id == account_id && !replaced.contains(&b.id));
            Ok(live.filter_map(|b| b.import_hash).collect())
        }
        fn transfer_halves(&mut self, account_id: Uuid) -> RepoResult<Vec<(Date, i64)>> {
            let gone: HashSet<Uuid> = self.entries.iter().flat_map(|b| [b.replaces, b.cancels]).flatten().collect();
            let halves = self.rows().into_iter().filter(|b| {
                b.account_id == account_id && b.kind == EntryKind::Transfer && b.import_run.is_some() && b.import_hash.is_none()
            });
            Ok(halves.filter(|b| b.cancels.is_none() && !gone.contains(&b.id)).map(|b| (b.date, b.amount_cents)).collect())
        }
        fn file_imported(&mut self, file_hash: &str) -> RepoResult<bool> {
            Ok(self.runs.iter().any(|r| r.file_hash == file_hash))
        }
        fn insert_import_run(&mut self, run: &ImportRun) -> RepoResult<()> {
            if self.runs.iter().any(|r| r.file_hash == run.file_hash) {
                return Err(RepoError::Conflict("file_hash".into()));
            }
            self.runs.push(run.clone());
            Ok(())
        }
        fn import_runs(&mut self) -> RepoResult<Vec<ImportRun>> {
            Ok(self.runs.iter().rev().cloned().collect())
        }
        fn entries_of_run(&mut self, run_id: Uuid) -> RepoResult<Vec<Entry>> {
            Ok(self.entries.iter().filter(|b| b.import_run == Some(run_id)).cloned().collect())
        }
        fn delete_import_run(&mut self, run_id: Uuid) -> RepoResult<()> {
            if self.entries.iter().any(|b| b.import_run == Some(run_id)) {
                return Err(RepoError::Conflict("import run in use".into()));
            }
            self.runs.retain(|r| r.id != run_id);
            Ok(())
        }
    }

    impl UnitOfWork for Mem {
        type Tx<'a> = Mem;
        fn transaction<R, E: From<RepoError>>(
            &mut self,
            f: impl FnOnce(&mut Mem) -> std::result::Result<R, E>,
        ) -> std::result::Result<R, E> {
            let mut tx = self.clone();
            let r = f(&mut tx)?;
            *self = tx;
            Ok(r)
        }
    }

    impl AccountRepository for Mem {
        fn insert_account(&mut self, a: &Account) -> RepoResult<()> {
            self.accounts.push(a.clone());
            Ok(())
        }
        fn update_account(&mut self, a: &Account) -> RepoResult<()> {
            let slot = self.accounts.iter_mut().find(|x| x.id == a.id).ok_or_else(|| RepoError::Conflict("account".into()))?;
            *slot = Account { currency: slot.currency, ..a.clone() };
            Ok(())
        }
        fn account(&mut self, id: Uuid) -> RepoResult<Option<Account>> {
            Ok(self.accounts.iter().find(|a| a.id == id).cloned())
        }
        fn delete_account(&mut self, id: Uuid) -> RepoResult<()> {
            if self.rows().iter().any(|b| b.account_id == id) {
                return Err(RepoError::Conflict("account in use".into()));
            }
            self.accounts.retain(|a| a.id != id);
            self.valuations.retain(|v| v.account_id != id);
            self.goals.retain(|g| g.source != GoalSource::Account(id));
            self.recurring.retain(|r| r.account_id != id && r.to_account_id != Some(id));
            Ok(())
        }
        fn accounts(&mut self) -> RepoResult<Vec<Account>> {
            Ok(self.accounts.clone())
        }
    }

    impl EntryRepository for Mem {
        fn insert_entry(&mut self, b: &Entry) -> RepoResult<()> {
            // Mirrors the UNIQUE constraint on entry.cancels.
            if b.cancels.is_some() && self.entries.iter().any(|x| x.cancels == b.cancels) {
                return Err(RepoError::Conflict("cancels".into()));
            }
            self.entries.push(b.clone());
            Ok(())
        }
        fn entry(&mut self, id: Uuid) -> RepoResult<Option<Entry>> {
            Ok(self.entries.iter().find(|b| b.id == id).cloned())
        }
        fn thread(&mut self, thread: Uuid) -> RepoResult<Vec<Entry>> {
            Ok(self.entries.iter().filter(|b| b.thread == thread).cloned().collect())
        }
        fn account_threads(&mut self, account_id: Uuid) -> RepoResult<Vec<Entry>> {
            let on = |e: &&Entry| e.lines.iter().any(|l| l.account_id == Some(account_id));
            let threads: HashSet<Uuid> = self.entries.iter().filter(on).map(|e| e.thread).collect();
            Ok(self.entries.iter().filter(|e| threads.contains(&e.thread)).cloned().collect())
        }
        fn cancelled_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>> {
            Ok(self.entries.iter().find(|b| b.cancels == Some(id)).map(|b| b.id))
        }
        fn replaced_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>> {
            Ok(self.entries.iter().find(|b| b.replaces == Some(id)).map(|b| b.id))
        }
        fn all_entries(&mut self) -> RepoResult<Vec<Entry>> {
            Ok(self.entries.clone())
        }
        fn amount_total(&mut self, account_id: Uuid) -> RepoResult<i64> {
            Ok(self.rows().iter().filter(|b| b.account_id == account_id).map(|b| b.amount_cents).sum())
        }
        fn amount_until(&mut self, account_id: Uuid, until: Date) -> RepoResult<i64> {
            Ok(self.rows().iter().filter(|b| b.account_id == account_id && b.date <= until).map(|b| b.amount_cents).sum())
        }
        fn account_days(&mut self, until: Date) -> RepoResult<Vec<(Uuid, Date, i64)>> {
            let mut days = std::collections::BTreeMap::new();
            for b in self.rows().iter().filter(|b| b.date <= until) {
                *days.entry((b.account_id, b.date)).or_insert(0) += b.amount_cents;
            }
            Ok(days.into_iter().map(|((account, date), cents)| (account, date, cents)).collect())
        }
        fn delete_entry(&mut self, id: Uuid) -> RepoResult<()> {
            // Mirrors the foreign keys on attachment, cancels and replaces.
            if self.attachments.iter().any(|a| a.entry_id == id)
                || self.entries.iter().any(|b| b.cancels == Some(id) || b.replaces == Some(id))
            {
                return Err(RepoError::Conflict("entry in use".into()));
            }
            self.entries.retain(|b| b.id != id);
            Ok(())
        }
        fn unassign_category(&mut self, category_id: Uuid) -> RepoResult<usize> {
            let mut changed = 0;
            for l in self.entries.iter_mut().flat_map(|e| &mut e.lines).filter(|l| l.category_id == Some(category_id)) {
                l.category_id = None;
                changed += 1;
            }
            Ok(changed)
        }
        fn entries_in_category(&mut self, category_id: Uuid) -> RepoResult<Vec<CategoryUse>> {
            let uses = self.entries.iter().flat_map(|e| {
                (0..)
                    .zip(&e.lines)
                    .filter(|(_, l)| l.category_id == Some(category_id))
                    .map(|(position, _)| CategoryUse { entry_id: e.id, position })
            });
            Ok(uses.collect())
        }
        fn set_entry_category(&mut self, at: CategoryUse, category_id: Option<Uuid>) -> RepoResult<()> {
            if let Some(e) = self.entries.iter_mut().find(|e| e.id == at.entry_id) {
                e.lines[at.position as usize].category_id = category_id;
            }
            Ok(())
        }
    }

    impl CategoryRepository for Mem {
        fn insert_category(&mut self, c: &Category) -> RepoResult<()> {
            self.categories.push(c.clone());
            Ok(())
        }
        fn update_category(&mut self, c: &Category) -> RepoResult<()> {
            let slot = self.categories.iter_mut().find(|x| x.id == c.id).ok_or_else(|| RepoError::Conflict("category".into()))?;
            *slot = c.clone();
            Ok(())
        }
        fn category(&mut self, id: Uuid) -> RepoResult<Option<Category>> {
            Ok(self.categories.iter().find(|c| c.id == id).cloned())
        }
        fn categories(&mut self) -> RepoResult<Vec<Category>> {
            Ok(self.categories.clone())
        }
        fn delete_category(&mut self, id: Uuid) -> RepoResult<()> {
            if self.entries.iter().any(|b| b.lines.iter().any(|l| l.category_id == Some(id)))
                || self.categories.iter().any(|c| c.parent_id == Some(id))
            {
                return Err(RepoError::Conflict("category in use".into()));
            }
            self.categories.retain(|c| c.id != id);
            self.budgets.retain(|b| b.category_id != id);
            self.goals.retain(|g| g.source != GoalSource::Category(id));
            for r in self.recurring.iter_mut().filter(|r| r.category_id == Some(id)) {
                r.category_id = None;
            }
            for r in self.rules.iter_mut().filter(|r| r.category_id == Some(id)) {
                r.category_id = None;
            }
            Ok(())
        }
    }

    impl AttachmentRepository for Mem {
        fn insert_attachment(&mut self, r: &Attachment) -> RepoResult<()> {
            self.attachments.push(r.clone());
            Ok(())
        }
        fn attachments(&mut self) -> RepoResult<Vec<Attachment>> {
            Ok(self.attachments.clone())
        }
        fn move_attachments(&mut self, from: Uuid, to: Uuid) -> RepoResult<()> {
            self.attachments.iter_mut().filter(|r| r.entry_id == from).for_each(|r| r.entry_id = to);
            Ok(())
        }
        fn delete_attachment(&mut self, id: Uuid) -> RepoResult<()> {
            self.attachments.retain(|r| r.id != id);
            Ok(())
        }
    }

    fn draft(account_id: Uuid, kind: EntryKind, amount_cents: i64) -> EntryDraft {
        EntryDraft {
            splits: Vec::new(),
            account_id,
            date: date!(2026 - 11 - 23),
            kind,
            amount_cents,
            description: "x".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
        }
    }

    fn transfer(from: Uuid, to: Uuid, amount_cents: i64) -> TransferDraft {
        TransferDraft {
            from_account_id: from,
            to_account_id: to,
            date: date!(2026 - 11 - 23),
            amount_cents,
            received_cents: None,
            description: "x".into(),
        }
    }

    fn balances(m: &mut Mem) -> Vec<i64> {
        account_balances(m).unwrap().into_iter().map(|(_, b)| b).collect()
    }

    #[test]
    fn balances_summed_by_the_store_match_the_ledger() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        let b = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 50, None).unwrap();
        create_transfer(&mut m, transfer(a, b, 300)).unwrap();
        let coffee = create_entry(&mut m, draft(a, EntryKind::Expense, 250)).unwrap();
        cancel_entry(&mut m, coffee).unwrap();
        create_entry(&mut m, draft(b, EntryKind::Income, 7)).unwrap();
        for (account, sum) in account_balances(&mut m).unwrap() {
            let entries: Vec<Posting> = entries_of(&mut m, account.id).unwrap().into_iter().map(|(e, _)| e).collect();
            assert_eq!(sum, account.opening_balance_cents + entries.iter().map(|b| b.amount_cents).sum::<i64>());
        }
        assert_eq!(balances(&mut m), [700, 357]);
    }

    #[test]
    fn a_transfer_reverses_once_as_a_whole() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        let b = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let moved = create_transfer(&mut m, transfer(a, b, 300)).unwrap();
        assert_eq!(balances(&mut m), [700, 300]);

        let reversed = cancel_entry(&mut m, moved).unwrap();
        assert_eq!(balances(&mut m), [1000, 0]);
        assert_matches!(cancel_entry(&mut m, moved), Err(Error::AlreadyCancelled(_)));
        assert_matches!(cancel_entry(&mut m, reversed), Err(Error::Domain(DomainError::CannotCancelReversal)));
        assert_eq!(m.entries.len(), 2, "failed reversals write nothing");
    }

    #[test]
    fn an_edit_keeps_its_archived_account_and_category() {
        let mut m = Mem::default();
        let account = |m: &mut Mem, name| create_account(m, name, AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let transfer_draft = |from_account_id, to_account_id, amount_cents| TransferDraft {
            from_account_id,
            to_account_id,
            date: date!(2026 - 11 - 23),
            amount_cents,
            received_cents: None,
            description: String::new(),
        };
        let (a, b) = (account(&mut m, "A"), account(&mut m, "B"));
        let cat = create_category(&mut m, "Alt", None, Default::default()).unwrap();
        let spent = EntryDraft { category_id: Some(cat), ..draft(a, EntryKind::Expense, 5) };
        let entry = create_entry(&mut m, spent.clone()).unwrap();
        let moved = create_transfer(&mut m, transfer_draft(a, b, 5)).unwrap();
        let plain = create_entry(&mut m, draft(b, EntryKind::Expense, 5)).unwrap();
        set_account_archived(&mut m, a, true).unwrap();
        set_category_archived(&mut m, cat, true).unwrap();

        edit_entry(&mut m, entry, EntryDraft { amount_cents: 6, ..spent.clone() }).unwrap();
        edit_transfer(&mut m, moved, transfer_draft(a, b, 6)).unwrap();
        // An entry that did not have them does not get them.
        assert!(edit_entry(&mut m, plain, draft(a, EntryKind::Expense, 5)).is_err());
        assert!(edit_entry(&mut m, plain, EntryDraft { account_id: b, ..spent }).is_err());
    }

    #[test]
    fn deleting_an_account_keeps_what_an_edit_moved_away() {
        let mut m = Mem::default();
        let account = |m: &mut Mem, name| create_account(m, name, AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let (old, keep) = (account(&mut m, "Old"), account(&mut m, "Keep"));
        let moved = create_entry(&mut m, draft(old, EntryKind::Expense, 5)).unwrap();
        let moved = edit_entry(&mut m, moved, draft(keep, EntryKind::Expense, 5)).unwrap();
        let reversed = create_entry(&mut m, draft(old, EntryKind::Expense, 7)).unwrap();
        let reversed = edit_entry(&mut m, reversed, draft(keep, EntryKind::Expense, 7)).unwrap();
        cancel_entry(&mut m, reversed).unwrap();
        create_entry(&mut m, draft(old, EntryKind::Expense, 1)).unwrap();

        // Two old versions with their reversals, and the entry still on the account.
        assert_eq!(delete_account(&mut m, old).unwrap(), 5);
        let left = entries_of(&mut m, keep).unwrap();
        assert_eq!(left.len(), 3, "the moved entry, the reversed one and its reversal");
        assert!(left.iter().any(|(e, _)| e.id == moved && e.replaces.is_none()));
        assert_eq!(balances(&mut m), [-5]);
    }

    #[test]
    fn archiving_cascades_down_and_archived_categories_take_no_entries() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let green: Color = "#16A34A".parse().unwrap();
        let food = create_category(&mut m, "Lebensmittel", None, (Some(green), None)).unwrap();
        let bakery = create_category(&mut m, "Bäckerei", Some(food), Default::default()).unwrap();
        assert_matches!(
            create_category(&mut m, "Brot", Some(bakery), Default::default()),
            Err(Error::Domain(DomainError::CategoryTooDeep))
        );

        let mut d = draft(a, EntryKind::Expense, 250);
        d.category_id = Some(bakery);
        let recorded = create_entry(&mut m, d.clone()).unwrap();

        set_category_archived(&mut m, food, true).unwrap();
        assert!(m.categories.iter().all(|c| c.archived), "children follow their parent");
        assert_matches!(create_entry(&mut m, d.clone()), Err(Error::Domain(DomainError::CategoryArchived(_))));
        assert_eq!(m.rows().iter().find(|b| b.id == recorded).unwrap().category_id, Some(bakery), "old entries keep it");
        set_category_archived(&mut m, bakery, false).unwrap();
        assert!(m.categories.iter().all(|c| !c.archived), "a restored child brings its parent back");

        set_category_archived(&mut m, food, true).unwrap();
        set_category_archived(&mut m, food, false).unwrap();
        assert!(m.categories.iter().all(|c| !c.archived), "a restored parent brings its children back");
        create_entry(&mut m, d).unwrap();

        edit_category(&mut m, food, " Essen ", Default::default()).unwrap();
        assert_eq!(categories(&mut m).unwrap().iter().find(|c| c.id == food).map(|c| (c.name.as_str(), c.color)), Some(("Essen", None)));
        assert_matches!(edit_category(&mut m, food, " ", Default::default()), Err(Error::Domain(DomainError::EmptyName)));
        let mut unknown = draft(a, EntryKind::Expense, 1);
        unknown.category_id = Some(Uuid::now_v7());
        assert_matches!(create_entry(&mut m, unknown), Err(Error::NotFound(_)));

        create_categories(&mut m, &[("Wohnen", green, "home", &["Miete", "Strom"]), ("Freizeit", green, "film", &[])]).unwrap();
        assert_eq!(m.categories.len(), 6);
        assert!(create_categories(&mut m, &[("Ok", green, "tag", &[]), ("", green, "tag", &[])]).is_err());
        assert_eq!(m.categories.len(), 6, "a failing starter set writes nothing");
    }

    #[test]
    fn deleting_takes_reversals_transfer_halves_and_attachments_along() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        let b = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let coffee = create_entry(&mut m, draft(a, EntryKind::Expense, 300)).unwrap();
        let reversed = cancel_entry(&mut m, coffee).unwrap();
        let rent = create_entry(&mut m, draft(a, EntryKind::Expense, 500)).unwrap();
        m.attachments.push(Attachment {
            id: Uuid::now_v7(),
            entry_id: rent,
            file_name: "miete.pdf".into(),
            mime: "application/pdf".into(),
            size: 1,
            blob: String::new(),
        });
        let moved = create_transfer(&mut m, transfer(a, b, 100)).unwrap();
        cancel_entry(&mut m, moved).unwrap();
        assert_eq!(m.entries.len(), 5);

        // Deleting a cancellation alone revives the original.
        assert_eq!(delete_entry(&mut m, reversed).unwrap(), 1);
        assert_eq!(balances(&mut m), [200, 0]);
        // Deleting a transfer takes its reversal.
        assert_eq!(delete_entry(&mut m, moved).unwrap(), 2);
        assert_eq!(delete_entry(&mut m, rent).unwrap(), 1);
        assert!(m.attachments.is_empty());
        assert_matches!(delete_entry(&mut m, rent), Err(Error::NotFound(_)));

        create_transfer(&mut m, transfer(b, a, 50)).unwrap();
        assert_eq!(delete_account(&mut m, a).unwrap(), 2, "coffee and the transfer");
        assert!(m.entries.is_empty());
        assert_eq!(balances(&mut m), [0]);
    }

    #[test]
    fn an_edit_removes_the_files_it_names_and_keeps_the_rest() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let rent = create_entry(&mut m, draft(a, EntryKind::Expense, 500)).unwrap();
        let other = create_entry(&mut m, draft(a, EntryKind::Expense, 1)).unwrap();
        let file = |entry_id| Attachment {
            id: Uuid::now_v7(),
            entry_id,
            file_name: "miete.pdf".into(),
            mime: "application/pdf".into(),
            size: 1,
            blob: String::new(),
        };
        m.attachments = vec![file(rent), file(rent), file(other)];
        let (drop, keep, foreign) = (m.attachments[0].id, m.attachments[1].id, m.attachments[2].id);
        // Another entry's file is refused.
        let mut untouched = m.clone();
        let change = || TransactionDraft::Entry(draft(a, EntryKind::Expense, 600));
        assert_matches!(save(&mut untouched, change(), Some(rent), None, &[], &[foreign]), Err(Error::NotFound(_)));
        let new = save(&mut m, change(), Some(rent), None, &[], &[drop]).unwrap().0;
        assert_eq!(m.attachments.iter().map(|f| (f.id, f.entry_id)).collect::<Vec<_>>(), [(keep, new), (foreign, other)]);
    }

    #[test]
    fn editing_is_a_reversal_plus_new_entry_and_deleting_takes_the_history() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        let b = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let coffee = create_entry(&mut m, draft(a, EntryKind::Expense, 300)).unwrap();
        let v2 = edit_entry(&mut m, coffee, EntryDraft { description: "Espresso".into(), ..draft(a, EntryKind::Expense, 250) }).unwrap();
        assert_eq!(balances(&mut m), [750, 0]);
        let new = m.entries.iter().find(|x| x.id == v2).unwrap();
        assert_eq!((new.replaces, new.description.as_str()), (Some(coffee), "Espresso"));
        assert!(
            matches!(edit_entry(&mut m, coffee, draft(a, EntryKind::Expense, 1)), Err(Error::AlreadyCancelled(_))),
            "old version is history"
        );
        let v3 = edit_entry(&mut m, v2, draft(a, EntryKind::Income, 100)).unwrap();
        assert_eq!(balances(&mut m), [1100, 0]);
        assert_eq!(m.entries.len(), 5, "three versions, two reversals");

        let moved = create_transfer(&mut m, transfer(a, b, 400)).unwrap();
        let again = edit_transfer(&mut m, moved, transfer(b, a, 50)).unwrap();
        assert_eq!(balances(&mut m), [1150, -50], "direction and amount changed on both sides");
        assert_eq!(m.entries.iter().find(|x| x.id == again).unwrap().replaces, Some(moved));
        assert_matches!(edit_entry(&mut m, again, draft(a, EntryKind::Expense, 1)), Err(Error::Domain(DomainError::TransferNeedsGroup)));

        // Deleting the latest version removes all versions and their reversals, in a valid order.
        assert_eq!(delete_entry(&mut m, v3).unwrap(), 5);
        assert_eq!(delete_entry(&mut m, again).unwrap(), 3);
        assert!(m.entries.is_empty());
        assert_eq!(balances(&mut m), [1000, 0]);
    }

    #[test]
    fn edited_and_archived_accounts_keep_their_entries() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        create_entry(&mut m, draft(a, EntryKind::Expense, 300)).unwrap();
        edit_account(&mut m, a, " Haushalt ", AccountKind::Cash, 500, None, None).unwrap();
        assert_eq!((m.accounts[0].name.as_str(), m.accounts[0].kind), ("Haushalt", AccountKind::Cash));
        assert_eq!(balances(&mut m), [200], "the new opening balance counts");
        assert_matches!(edit_account(&mut m, a, " ", AccountKind::Cash, 0, None, None), Err(Error::Domain(DomainError::EmptyName)));

        set_account_archived(&mut m, a, true).unwrap();
        assert_matches!(create_entry(&mut m, draft(a, EntryKind::Expense, 1)), Err(Error::Domain(DomainError::AccountArchived(_))));
        assert_eq!(balances(&mut m), [200], "archiving keeps the balance");
        set_account_archived(&mut m, a, false).unwrap();
        create_entry(&mut m, draft(a, EntryKind::Expense, 1)).unwrap();
        assert_matches!(set_account_archived(&mut m, Uuid::now_v7(), true), Err(Error::NotFound(_)));
    }

    #[test]
    fn deleting_a_category_unassigns_its_entries_and_children() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let food = create_category(&mut m, "Lebensmittel", None, Default::default()).unwrap();
        let bakery = create_category(&mut m, "Bäckerei", Some(food), Default::default()).unwrap();
        let other = create_category(&mut m, "Wohnen", None, Default::default()).unwrap();
        let mut d = draft(a, EntryKind::Expense, 250);
        d.category_id = Some(bakery);
        create_entry(&mut m, d).unwrap();
        delete_category(&mut m, food).unwrap();
        assert_eq!(m.categories.iter().map(|c| c.id).collect::<Vec<_>>(), [other]);
        assert_eq!(m.rows()[0].category_id, None);
    }

    #[test]
    fn rejected_input_writes_nothing() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let usd = create_account(&mut m, "USD", AccountKind::Checking, "USD".parse().unwrap(), 0, None).unwrap();
        assert_matches!(create_entry(&mut m, draft(Uuid::now_v7(), EntryKind::Income, 1)), Err(Error::NotFound(_)));
        assert_matches!(create_transfer(&mut m, transfer(a, usd, 1)), Err(Error::Domain(DomainError::CurrencyMismatch)));
        assert!(m.entries.is_empty());
    }

    #[derive(Debug, Clone)]
    enum Op {
        Record(usize, bool, i64),
        Transfer(usize, usize, i64),
        Cancel(usize),
        Edit(usize, usize, usize, i64),
        Delete(usize),
        Undo,
    }

    fn check(ops: Vec<Op>) -> std::result::Result<(), TestCaseError> {
        let mut m = Mem::default();
        let ids: Vec<Uuid> =
            (0..3).map(|i| create_account(&mut m, "K", AccountKind::Checking, Currency::EUR, i * 1000, None).unwrap()).collect();
        let opening: i64 = balances(&mut m).iter().sum();
        let mut external = 0i64; // income minus expenses that are still live
        let mut undo: Vec<crate::Command> = Vec::new();

        for op in ops {
            match op {
                Op::Record(a, income, x) => {
                    let kind = if income { EntryKind::Income } else { EntryKind::Expense };
                    create_entry(&mut m, draft(ids[a], kind, x)).unwrap();
                    external += if income { x } else { -x };
                }
                Op::Transfer(a, b, x) => {
                    let r = create_transfer(&mut m, transfer(ids[a], ids[b], x));
                    prop_assert_eq!(r.is_ok(), a != b);
                }
                Op::Cancel(_) if m.entries.is_empty() => {}
                Op::Cancel(i) => {
                    let target = m.rows()[i % m.rows().len()].clone();
                    if let Ok(inverse) = crate::Command::Cancel(target.id).run(&mut m) {
                        undo.push(inverse);
                        if target.kind != EntryKind::Transfer {
                            external -= target.amount_cents;
                        }
                    }
                }
                Op::Edit(..) | Op::Delete(_) if m.entries.is_empty() => {}
                Op::Edit(i, a, b, x) => {
                    let target = m.rows()[i % m.rows().len()].clone();
                    if target.kind == EntryKind::Transfer {
                        let r = edit_transfer(&mut m, target.id, transfer(ids[a], ids[b], x));
                        if a == b {
                            prop_assert!(r.is_err());
                        }
                    } else if edit_entry(&mut m, target.id, draft(ids[a], EntryKind::Expense, x)).is_ok() {
                        external += -x - target.amount_cents;
                    }
                }
                Op::Delete(i) => {
                    let target = m.entries[i % m.entries.len()].id;
                    delete_entry(&mut m, target).unwrap();
                    external = m.rows().iter().filter(|b| b.kind != EntryKind::Transfer).map(|b| b.amount_cents).sum();
                }
                Op::Undo => {
                    // A command whose entries were changed since may fail; it then changes nothing.
                    if let Some(cmd) = undo.pop() {
                        let before = m.entries.clone();
                        if cmd.run(&mut m).is_err() {
                            prop_assert_eq!(&m.entries, &before);
                        }
                        external = m.rows().iter().filter(|b| b.kind != EntryKind::Transfer).map(|b| b.amount_cents).sum();
                    }
                }
            }
            // Every entry stays a valid transaction.
            for e in &m.entries {
                prop_assert!(e.check().is_ok(), "{:?}", e);
            }
            // Exactly one live version per edit chain: nothing is replaced twice.
            for b in &m.entries {
                prop_assert!(m.entries.iter().filter(|x| x.replaces == Some(b.id)).count() <= 1);
                if m.entries.iter().any(|x| x.replaces == Some(b.id)) {
                    prop_assert!(m.entries.iter().any(|x| x.cancels == Some(b.id)), "a replaced version is cancelled");
                }
            }
            // References always resolve (mirrors the foreign keys).
            for b in &m.entries {
                for r in [b.cancels, b.replaces].into_iter().flatten() {
                    prop_assert!(m.entries.iter().any(|x| x.id == r));
                }
            }
            let total: i64 = balances(&mut m).iter().sum();
            prop_assert_eq!(total, opening + external, "transfers never change the total");
            let transfers: i64 = m.rows().iter().filter(|b| b.kind == EntryKind::Transfer).map(|b| b.amount_cents).sum();
            prop_assert_eq!(transfers, 0);
        }
        Ok(())
    }

    #[test]
    fn deleting_the_reversal_of_an_edit_takes_the_whole_chain() {
        // Found by the property test: deleting it alone revived the old version next to the new.
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let old = create_entry(&mut m, draft(a, EntryKind::Expense, 300)).unwrap();
        edit_entry(&mut m, old, draft(a, EntryKind::Expense, 200)).unwrap();
        let reversed = m.entries.iter().find(|b| b.cancels == Some(old)).unwrap().id;
        assert_eq!(delete_entry(&mut m, reversed).unwrap(), 3);
        assert!(m.entries.is_empty());
    }

    proptest! {
        /// Sums over all accounts stay consistent through cancellation, edit, delete and undo,
        /// for single entries and transfers alike; a transfer is always handled as a group.
        #[test]
        fn sums_consistent_through_use_cases(ops in prop::collection::vec(prop_oneof![
            (0..3usize, any::<bool>(), 1..100_000i64).prop_map(|(a, inc, x)| Op::Record(a, inc, x)),
            (0..3usize, 0..3usize, 1..100_000i64).prop_map(|(a, b, x)| Op::Transfer(a, b, x)),
            any::<usize>().prop_map(Op::Cancel),
            (any::<usize>(), 0..3usize, 0..3usize, 1..100_000i64).prop_map(|(i, a, b, x)| Op::Edit(i, a, b, x)),
            any::<usize>().prop_map(Op::Delete),
            Just(Op::Undo),
        ], 0..60)) {
            check(ops)?;
        }
    }
}
