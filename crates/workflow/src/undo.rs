// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Undo and redo through command objects: running a [`Command`] returns its inverse, so
//! the app keeps two stacks and moves commands between them. Covered: cancellation and category merge
//! budget changes, values and exchange rates. Every run is one transaction. A command whose entries or
//! categories were changed elsewhere in the meantime fails and changes nothing.

use folio_core::ports::{
    AttachmentRepository, BudgetRepository, CategoryRepository, CategoryUse, EntryRepository, ImportRepository, Ledger, UnitOfWork,
};
use folio_core::{Budget, Category, Currency, DomainError, Entry, EntryKind, GoalSource, ImportRule, RuleField, RuleOperator, budget};
use folio_export::cards;
use std::collections::HashSet;
use time::Date;
use uuid::Uuid;

use crate::entry::{TransactionDraft, cancel_entry, category_of, delete_all, live, store};
use crate::import::ordered;
use crate::overview::KEY;
use crate::recurring::{hide_hint, settle, unsettle};
use crate::worth::{Opening, set_rate, set_values};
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
    /// Sets the budget of a category from `month` on; 0 removes it from then on.
    Budget { category_id: Uuid, month: Date, amount_cents: i64 },
    /// Puts back all budget rows of a category, which takes a budget change back.
    Budgets { category_id: Uuid, rows: Vec<Budget> },
    /// Settles a due date of a recurring item, recording `draft` or only ticking it off.
    Settle { id: Uuid, due: Date, draft: Option<Box<TransactionDraft>> },
    /// Takes that back; `recorded` is the transaction it made and what it was made from.
    Unsettle { id: Uuid, due: Date, before: Option<Date>, recorded: Option<(Uuid, Box<TransactionDraft>)> },
    /// Values of an investment or asset by day, in this order; none removes one.
    Values { account_id: Uuid, set: Vec<(Date, Option<i64>)> },
    /// Takes that back, with the opening balance it moved, if it did.
    Revalue { account_id: Uuid, set: Vec<(Date, Option<i64>)>, opening: Option<i64> },
    /// An exchange rate of a day, per euro and whether by hand; none removes it.
    Rate { currency: Currency, date: Date, rate: Option<(i64, bool)> },
    /// Dismisses a subscription hint, or shows it again.
    Hint { key: String, hide: bool },
    /// Corrects the category of these transactions as an edit does, and adds `rule` for new imports.
    Recategorise { ids: Vec<Uuid>, category: Uuid, rule: Option<Box<ImportRule>> },
    /// Takes that back: `versions` are the ones it wrote.
    Revert { versions: Vec<Uuid>, category: Uuid, rule: Option<Box<ImportRule>> },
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
    /// Overview cards that counted `from`, and whether each counted `into` before.
    pub cards: Vec<(u8, bool)>,
}

impl Command {
    /// Runs the command; returns its inverse.
    pub(crate) fn run<U: UnitOfWork>(&self, uow: &mut U) -> Result<Command> {
        match self {
            Self::Cancel(id) => Ok(Self::Uncancel(cancel_entry(uow, *id)?)),
            Self::Recategorise { ids, category, rule } => {
                let versions = recategorise(uow, ids, *category, rule.as_deref())?;
                Ok(Self::Revert { versions, category: *category, rule: rule.clone() })
            }
            Self::Revert { versions, category, rule } => {
                let ids = revert(uow, versions, rule.as_deref())?;
                Ok(Self::Recategorise { ids, category: *category, rule: rule.clone() })
            }
            Self::Uncancel(id) => uncancel(uow, *id),
            Self::Merge { from, into } => Ok(Self::Unmerge(Box::new(merge_categories(uow, *from, *into)?))),
            Self::Unmerge(m) => {
                unmerge(uow, m)?;
                Ok(Self::Merge { from: m.from.id, into: m.into })
            }
            Self::Budget { category_id, month, amount_cents } => set_budget(uow, *category_id, *month, *amount_cents),
            Self::Budgets { category_id, rows } => {
                let before = uow.transaction(|tx| put_budgets(tx, *category_id, rows))?;
                Ok(Self::Budgets { category_id: *category_id, rows: before })
            }
            Self::Settle { id, due, draft } => {
                let (entry, before) = uow.transaction(|tx| settle(tx, *id, *due, draft.as_deref().cloned()))?;
                Ok(Self::Unsettle { id: *id, due: *due, before, recorded: entry.zip(draft.clone()) })
            }
            Self::Unsettle { id, due, before, recorded } => {
                uow.transaction(|tx| unsettle(tx, *id, *due, *before, recorded.as_ref().map(|(entry, _)| *entry)))?;
                Ok(Self::Settle { id: *id, due: *due, draft: recorded.as_ref().map(|(_, draft)| draft.clone()) })
            }
            Self::Values { account_id, set } => set_values(uow, *account_id, set, Opening::Follows),
            Self::Revalue { account_id, set, opening } => set_values(uow, *account_id, set, Opening::PutBack(*opening)),
            Self::Rate { currency, date, rate } => set_rate(uow, *currency, *date, *rate),
            Self::Hint { key, hide } => {
                uow.transaction(|tx| hide_hint(tx, key, *hide))?;
                Ok(Self::Hint { key: key.clone(), hide: !hide })
            }
        }
    }
}

/// Changes the budget of `category_id` from the month of `month` on; returns the command that puts back
/// what was there.
fn set_budget<U: UnitOfWork>(uow: &mut U, category_id: Uuid, month: Date, amount_cents: i64) -> Result<Command> {
    uow.transaction(|tx| {
        if category_of(tx, category_id)?.archived {
            return Err(DomainError::CategoryArchived(category_id).into());
        }
        let rows = budget::changed(&tx.budgets()?, category_id, month, amount_cents)?;
        Ok(Command::Budgets { category_id, rows: put_budgets(tx, category_id, &rows)? })
    })
}

/// Replaces the budget rows of `category_id` with `rows`; returns those it had.
fn put_budgets(tx: &mut impl Ledger, category_id: Uuid, rows: &[Budget]) -> Result<Vec<Budget>> {
    let mut before = tx.budgets()?;
    before.retain(|b| b.category_id == category_id);
    for b in &before {
        tx.delete_budget(category_id, b.valid_from)?;
    }
    for b in rows {
        tx.save_budget(b)?;
    }
    Ok(before)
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
        // The reversal an edit made: without it both versions would count.
        if tx.replaced_by(original)?.is_some() {
            return Err(DomainError::RecordedChanged.into());
        }
        delete_all(tx, vec![reversed])?;
        Ok(Command::Cancel(original))
    })
}

/// A global rule that files what `payee` sends or gets under `category`.
pub fn payee_rule(payee: &str, kind: EntryKind, category: Uuid) -> ImportRule {
    ImportRule {
        id: Uuid::now_v7(),
        bank_profile_id: None,
        position: 0,
        field: RuleField::Counterparty,
        operator: RuleOperator::Equals,
        pattern: payee.to_owned(),
        description: None,
        category_id: Some(category),
        transfer_account_id: None,
        kind: Some(kind),
    }
}

/// The ids of the new versions.
fn recategorise<U: UnitOfWork>(uow: &mut U, ids: &[Uuid], category: Uuid, rule: Option<&ImportRule>) -> Result<Vec<Uuid>> {
    uow.transaction(|tx| {
        if category_of(tx, category)?.archived {
            return Err(DomainError::CategoryArchived(category).into());
        }
        let mut versions = Vec::with_capacity(ids.len());
        for id in ids {
            let old = live(tx, *id)?;
            let mut new = Entry { id: Uuid::now_v7(), cancels: None, replaces: None, ..old.clone() };
            // Only an income or expense with one category: a split or a transfer has none to correct.
            let [_, line] = new.lines.as_mut_slice() else { return Err(Error::Invalid("category")) };
            if line.account_id.is_some() {
                return Err(Error::Invalid("category"));
            }
            line.category_id = Some(category);
            versions.push(store(tx, Some(old), new)?);
        }
        if let Some(rule) = rule {
            // First, so that it wins over an older one.
            // shortcut: a bank profile's own rules still come before it.
            let mut rules = vec![rule.clone()];
            rules.extend(tx.import_rules(None)?);
            tx.replace_import_rules(None, &ordered(rules, None))?;
        }
        Ok(versions)
    })
}

/// Removes the versions and their reversals, which brings the originals back; their ids.
fn revert<U: UnitOfWork>(uow: &mut U, versions: &[Uuid], rule: Option<&ImportRule>) -> Result<Vec<Uuid>> {
    uow.transaction(|tx| {
        let mut originals = Vec::with_capacity(versions.len());
        for id in versions {
            // Edited or reversed since: it stays.
            let new = live(tx, *id).map_err(|_| Error::from(DomainError::RecordedChanged))?;
            let original = new.replaces.ok_or(DomainError::RecordedChanged)?;
            let reversal = tx.cancelled_by(original)?.ok_or(Error::NotFound(original))?;
            let reversal = tx.entry(reversal)?.ok_or(Error::NotFound(reversal))?;
            tx.move_attachments(new.id, original)?;
            delete_all(tx, vec![reversal, new])?;
            originals.push(original);
        }
        if let Some(rule) = rule {
            let mut rules = tx.import_rules(None)?;
            rules.retain(|r| r.id != rule.id);
            tx.replace_import_rules(None, &ordered(rules, None))?;
        }
        Ok(originals)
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
        let cards = move_cards(tx, from, into)?;
        tx.delete_category(from)?;
        Ok(Merged {
            from: source,
            into,
            children: children.iter().map(|c| c.id).collect(),
            entries,
            rules,
            budgets,
            goals,
            recurring,
            cards,
        })
    })
}

/// Lets the overview cards that count category `from` count `to`. A left-out one needs nothing: `to` keeps its own say.
fn move_cards(tx: &mut impl Ledger, from: Uuid, to: Uuid) -> Result<Vec<(u8, bool)>> {
    let mut all = cards::decode(&tx.read_setting(KEY)?.unwrap_or_default());
    let mut moved = Vec::new();
    for card in all.iter_mut().filter(|c| c.picked.contains(&from)) {
        let had = card.picked.contains(&to);
        card.picked.retain(|c| *c != from);
        if !had {
            card.picked.push(to);
        }
        moved.push((card.card, had));
    }
    if !moved.is_empty() {
        tx.write_setting(KEY, &cards::encode(&all).map_err(Error::Export)?)?;
    }
    Ok(moved)
}

/// Takes [`move_cards`] back.
fn restore_cards(tx: &mut impl Ledger, from: Uuid, to: Uuid, moved: &[(u8, bool)]) -> Result<()> {
    if moved.is_empty() {
        return Ok(());
    }
    let mut all = cards::decode(&tx.read_setting(KEY)?.unwrap_or_default());
    for card in &mut all {
        let Some(&(_, had)) = moved.iter().find(|(number, _)| *number == card.card) else { continue };
        card.picked.retain(|c| (had || *c != to) && *c != from);
        card.picked.push(from);
    }
    Ok(tx.write_setting(KEY, &cards::encode(&all).map_err(Error::Export)?)?)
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
        restore_cards(tx, m.from.id, m.into, &m.cards)
    })
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, BankProfile, Currency, EntryDraft, EntryKind, ImportRule, RuleField, RuleOperator};
    use std::assert_matches;
    use time::macros::date;

    use super::*;
    use crate::entry::tests::Mem;
    use crate::testing::{create_entry, edit_entry};
    use crate::{create_account, create_category, save_bank_profile, set_category_archived};
    use folio_core::ports::SettingRepository;

    fn balance(m: &Mem) -> i64 {
        m.rows().iter().map(|b| b.amount_cents).sum()
    }

    #[test]
    fn an_overview_card_follows_a_merged_category_and_back() {
        let mut m = Mem::default();
        let food = create_category(&mut m, "Food", None, Default::default()).unwrap();
        let groceries = create_category(&mut m, "Groceries", None, Default::default()).unwrap();
        let card = cards::Card { card: 9, picked: vec![food], ..cards::Card::default() };
        m.transaction(|tx| Ok::<_, Error>(tx.write_setting(KEY, &cards::encode(&[card]).unwrap())?)).unwrap();
        let picked = |m: &mut Mem| {
            let text = m.transaction(|tx| Ok::<_, Error>(tx.read_setting(KEY)?)).unwrap().unwrap();
            cards::decode(&text)[0].picked.clone()
        };
        let undo = Command::Merge { from: food, into: groceries }.run(&mut m).unwrap();
        assert_eq!(picked(&mut m), [groceries]);
        undo.run(&mut m).unwrap();
        assert_eq!(picked(&mut m), [food]);
    }

    #[test]
    fn the_reversal_an_edit_made_stays() {
        let mut m = Mem::default();
        let account_id = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let draft = EntryDraft {
            account_id,
            date: date!(2026 - 11 - 02),
            kind: EntryKind::Expense,
            amount_cents: 5,
            description: String::new(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
            splits: Vec::new(),
        };
        let old = create_entry(&mut m, draft.clone()).unwrap();
        edit_entry(&mut m, old, EntryDraft { amount_cents: 6, ..draft }).unwrap();
        let undo = uncancel_command(&mut m, old).unwrap();
        assert_matches!(undo.run(&mut m), Err(Error::Domain(DomainError::RecordedChanged)));
        assert_eq!(balance(&m), -6);
    }

    /// Cancellation and merge undo and redo, any number of times.
    #[test]
    fn reversal_and_merge_undo_and_redo() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let food = create_category(&mut m, "Essen", None, Default::default()).unwrap();
        let bakery = create_category(&mut m, "Bäcker", Some(food), Default::default()).unwrap();
        let groceries = create_category(&mut m, "Lebensmittel", None, Default::default()).unwrap();
        let draft = |category_id| EntryDraft {
            splits: Vec::new(),
            account_id: a,
            date: date!(2026 - 11 - 01),
            kind: EntryKind::Expense,
            amount_cents: 500,
            description: "x".into(),
            category_id,
            counterparty: None,
            counterparty_iban: None,
        };
        let b1 = create_entry(&mut m, draft(Some(food))).unwrap();
        let b2 = create_entry(&mut m, draft(Some(bakery))).unwrap();
        let profile = BankProfile::new("Bank");
        let rule = ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: Some(profile.id),
            position: 0,
            field: RuleField::Description,
            operator: RuleOperator::Contains,
            pattern: "nordmarkt".into(),
            description: None,
            category_id: Some(food),
            transfer_account_id: None,
            kind: None,
        };
        save_bank_profile(&mut m, profile, vec![rule]).unwrap();

        // Cancellation: undo brings the entry back, redo cancels it again.
        let undo = Command::Cancel(b1).run(&mut m).unwrap();
        assert_eq!(balance(&m), -500);
        let redo = undo.run(&mut m).unwrap();
        assert_eq!((balance(&m), &redo), (-1000, &Command::Cancel(b1)));
        let undo = redo.run(&mut m).unwrap();
        assert_eq!(balance(&m), -500);
        undo.run(&mut m).unwrap();
        assert_eq!(balance(&m), -1000);

        let before = (m.categories.clone(), m.entries.clone(), m.rules.clone());
        let undo = Command::Merge { from: food, into: groceries }.run(&mut m).unwrap();
        assert!(m.categories.iter().all(|c| c.id != food));
        assert_eq!(m.rows().iter().find(|b| b.id == b1).unwrap().category_id, Some(groceries));
        assert_eq!(m.rows().iter().find(|b| b.id == b2).unwrap().category_id, Some(bakery), "sub-category keeps its entries");
        assert_eq!(m.categories.iter().find(|c| c.id == bakery).unwrap().parent_id, Some(groceries));
        assert_eq!(m.rules[0].category_id, Some(groceries));
        let redo = undo.run(&mut m).unwrap();
        let mut now = (m.categories.clone(), m.entries.clone(), m.rules.clone());
        now.0.sort_by_key(|c| c.id);
        let mut was = before.clone();
        was.0.sort_by_key(|c| c.id);
        assert_eq!(now, was, "undo restores the exact state");
        redo.run(&mut m).unwrap();
        assert!(m.categories.iter().all(|c| c.id != food), "redo merges again");

        // A merge takes the budgets of the merged category along, undo brings them back.
        let rent = create_category(&mut m, "Miete", None, Default::default()).unwrap();
        Command::Budget { category_id: rent, month: date!(2026 - 11 - 01), amount_cents: 900 }.run(&mut m).unwrap();
        let goal =
            folio_core::SavingsGoal::new(Uuid::now_v7(), "Kaution", 100, None, GoalSource::Category(rent), date!(2026 - 01 - 01)).unwrap();
        crate::save_goal(&mut m, goal).unwrap();
        let undo = Command::Merge { from: rent, into: groceries }.run(&mut m).unwrap();
        assert!(m.budgets.is_empty());
        assert_eq!(m.goals[0].source, GoalSource::Category(groceries), "the goal follows the merge");
        undo.run(&mut m).unwrap();
        assert_eq!(m.budgets.len(), 1);
        assert_eq!(m.goals[0].source, GoalSource::Category(rent));
        let r = folio_core::Recurring {
            to_account_id: None,
            payee: None,
            note: String::new(),
            id: Uuid::now_v7(),
            account_id: a,
            amount_cents: -90_000,
            interval: folio_core::Interval::Monthly,
            start: date!(2026 - 11 - 01),
            end: None,
            category_id: Some(rent),
            description: "Miete".into(),
            settled_until: None,
            contract: None,
        };
        crate::save_recurring(&mut m, r, date!(2026 - 11 - 01)).unwrap();
        let undo = Command::Merge { from: rent, into: groceries }.run(&mut m).unwrap();
        assert_eq!(m.recurring[0].category_id, Some(groceries), "recurring entries follow the merge");
        undo.run(&mut m).unwrap();
        assert_eq!(m.recurring[0].category_id, Some(rent));

        assert_matches!(merge_categories(&mut m, groceries, bakery), Err(Error::Domain(DomainError::MergeIntoItself)));
        assert_matches!(merge_categories(&mut m, groceries, groceries), Err(Error::Domain(DomainError::MergeIntoItself)));
    }

    /// A budget change undoes to the rows before, also the later ones a removal dropped.
    #[test]
    fn budget_change_undo_and_redo() {
        let mut m = Mem::default();
        let food = create_category(&mut m, "Essen", None, Default::default()).unwrap();
        let set = |month, amount_cents| Command::Budget { category_id: food, month, amount_cents };
        let amounts = |m: &mut Mem| budgets(m).unwrap().iter().map(|b| (b.valid_from, b.amount_cents)).collect::<Vec<_>>();
        let (nov, jan) = (date!(2026 - 11 - 01), date!(2027 - 01 - 01));

        let undo_first = set(date!(2026 - 11 - 20), 300).run(&mut m).unwrap();
        assert_eq!(undo_first, Command::Budgets { category_id: food, rows: Vec::new() });
        set(jan, 450).run(&mut m).unwrap();
        let undo_removal = set(nov, 0).run(&mut m).unwrap();
        assert!(amounts(&mut m).is_empty());
        let redo = undo_removal.run(&mut m).unwrap();
        assert_eq!(amounts(&mut m), vec![(nov, 300), (jan, 450)]);
        redo.run(&mut m).unwrap();
        assert!(amounts(&mut m).is_empty());
        undo_first.run(&mut m).unwrap();
        assert!(amounts(&mut m).is_empty());

        assert!(set(nov, -1).run(&mut m).is_err());
        set_category_archived(&mut m, food, true).unwrap();
        assert_matches!(set(nov, 1).run(&mut m), Err(Error::Domain(DomainError::CategoryArchived(_))));
    }
}
