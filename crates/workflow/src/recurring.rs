// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Recurring entries and contracts. Planned
//! only: a due date becomes an entry when the user records it, or is ticked
//! off when it came in by import.

use folio_core::ports::{Ledger, RecurringRepository, SettingRepository, UnitOfWork};
use folio_core::recurring::{ContractStatus, contract_status};
use folio_core::subscription::Candidate;
use folio_core::{Currency, DomainError, Entry, EntryDraft, EntryKind, Recurring};
use time::{Date, OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::entry::{account_of, category_of, checked_entry, delete_all};
use crate::{Error, Notice, Result, Workspace};

/// Workspace setting with the subscription hints the user dismissed, one key per line.
const DISMISSED_KEY: &str = "dismissed_subscriptions";

/// Workspace setting with the reserve accounts, one `currency=account id` per line.
const RESERVE_KEY: &str = "reserve_accounts";

/// The account that holds what is put aside for bills paid less often than monthly, per currency.
pub fn reserve_accounts(workspace: &Workspace) -> Result<Vec<(Currency, Uuid)>> {
    Ok(reserves(workspace.db.as_ref().ok_or(Error::Closed)?.setting(RESERVE_KEY)?))
}

fn reserves(value: Option<String>) -> Vec<(Currency, Uuid)> {
    let value = value.unwrap_or_default();
    value.lines().filter_map(|l| l.split_once('=')).filter_map(|(c, id)| Some((c.parse().ok()?, id.parse().ok()?))).collect()
}

/// Names the reserve account of a currency, or none. It records nothing.
pub fn set_reserve_account(workspace: &mut Workspace, currency: Currency, account: Option<Uuid>) -> Result<Vec<(Currency, Uuid)>> {
    workspace.transaction(|tx| {
        let mut all = reserves(tx.read_setting(RESERVE_KEY)?);
        all.retain(|(c, _)| *c != currency);
        all.extend(account.map(|id| (currency, id)));
        let lines: Vec<String> = all.iter().map(|(c, id)| format!("{}={id}", c.as_str())).collect();
        tx.write_setting(RESERVE_KEY, &lines.join("\n"))?;
        Ok(all)
    })
}

/// Workspace setting with the due dates ticked off, oldest first, one per line: item, due date, how far the item
/// was settled before (`-` for nothing), the day of the tick, dates as Julian days, and the transaction if one was
/// recorded.
const TICKED_KEY: &str = "ticked_off";

/// More ticks than this drop the oldest.
const TICKS_KEPT: usize = 100;

fn dismissed(tx: &mut impl Ledger) -> Result<Vec<String>> {
    Ok(tx.read_setting(DISMISSED_KEY)?.unwrap_or_default().lines().map(str::to_owned).collect())
}

/// Hides a subscription hint, or shows it again.
pub(crate) fn hide_hint(tx: &mut impl Ledger, key: &str, hide: bool) -> Result<()> {
    // Keys are normalised: no line breaks inside.
    let key = key.replace('\n', " ");
    let mut keys = dismissed(tx)?;
    keys.retain(|k| *k != key);
    if hide {
        keys.push(key);
    }
    Ok(tx.write_setting(DISMISSED_KEY, &keys.join("\n"))?)
}

/// A settled due date that can be opened again: ticked off, or its recorded transaction is deleted or reversed, and
/// nothing later of its item is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticked {
    pub id: Uuid,
    pub due: Date,
    /// How far the item was settled before.
    pub before: Option<Date>,
    /// The day it was settled.
    pub on: Date,
    /// The transaction recorded for it; none when it was ticked off.
    pub entry: Option<Uuid>,
}

fn ticks(tx: &mut impl Ledger) -> Result<Vec<Ticked>> {
    let day = |text: &str| text.parse().ok().and_then(|n| Date::from_julian_day(n).ok());
    let line = |line: &str| {
        let mut parts = line.split(' ');
        let id = parts.next()?.parse().ok()?;
        let due = day(parts.next()?)?;
        let before = day(parts.next()?);
        let on = day(parts.next()?)?;
        Some(Ticked { id, due, before, on, entry: parts.next().and_then(|e| e.parse().ok()) })
    };
    Ok(tx.read_setting(TICKED_KEY)?.unwrap_or_default().lines().filter_map(line).collect())
}

fn save_ticks(tx: &mut impl Ledger, all: &[Ticked]) -> Result<()> {
    let line = |t: &Ticked| {
        let before = t.before.map_or_else(|| "-".to_owned(), |d| d.to_julian_day().to_string());
        let entry = t.entry.map_or_else(String::new, |e| format!(" {e}"));
        format!("{} {} {before} {}{entry}", t.id, t.due.to_julian_day(), t.on.to_julian_day())
    };
    let kept = all.get(all.len().saturating_sub(TICKS_KEPT)..).unwrap_or_default();
    Ok(tx.write_setting(TICKED_KEY, &kept.iter().map(line).collect::<Vec<_>>().join("\n"))?)
}

/// The ticks that can be taken back, the latest first.
pub fn ticked_off<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Ticked>> {
    uow.transaction(|tx| {
        let items = tx.recurring()?;
        let mut all = ticks(tx)?;
        all.retain(|t| items.iter().any(|r| r.id == t.id && r.settled_until == Some(t.due)));
        all.reverse();
        let mut open = Vec::with_capacity(all.len());
        for t in all {
            if match t.entry {
                Some(entry) => !stands(tx, entry)?,
                None => true,
            } {
                open.push(t);
            }
        }
        Ok(open)
    })
}

/// Whether the recorded transaction is still there, as it is or edited: not deleted and not reversed.
/// It started its thread, and a later version can outlive it (its account was deleted).
fn stands(tx: &mut impl Ledger, entry: Uuid) -> Result<bool> {
    let thread = tx.thread(entry)?;
    Ok(thread.iter().any(|e| e.cancels.is_none() && !thread.iter().any(|c| c.cancels == Some(e.id))))
}

/// How far back the subscription hints look.
// shortcut: a run older than this counts as shorter; enough for two yearly payments and the beat before them.
const HINT_MONTHS: i64 = 36;

/// Steady payments without a recurring entry, the longest runs first.
#[derive(Debug, Default)]
pub struct Hints {
    pub open: Vec<Candidate>,
    /// Those the user dismissed that would still show.
    pub dismissed: Vec<Candidate>,
}

pub fn subscription_hints(workspace: &mut Workspace, today: Date) -> Result<Hints> {
    let since = folio_core::recurring::add_months(today, -HINT_MONTHS).unwrap_or(Date::MIN);
    workspace.transaction(|tx| {
        let hidden = dismissed(tx)?;
        let all = tx.payments_since(since)?.candidates(&tx.recurring()?, today);
        let (dismissed, open) = all.into_iter().partition(|c| hidden.contains(&c.key));
        Ok(Hints { open, dismissed })
    })
}

/// All recurring entries with their contract terms, ordered by description.
pub fn recurring<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Recurring>> {
    uow.transaction(|tx| Ok(tx.recurring()?))
}

/// Creates or replaces a recurring entry. What was recorded or ticked off stays as stored; a new
/// one counts its due dates before `today` as history (they came by import), so planning starts now.
pub fn save_recurring<U: UnitOfWork>(uow: &mut U, mut r: Recurring, today: Date) -> Result<Uuid> {
    r.description = r.description.trim().to_owned();
    r.payee = r.payee.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
    r.note = r.note.trim().to_owned();
    r.check()?;
    uow.transaction(|tx| {
        let stored = tx.recurring()?.into_iter().find(|x| x.id == r.id);
        // An item may keep an archived account or category, not pick one.
        if account_of(tx, r.account_id)?.archived && stored.as_ref().is_none_or(|s| s.account_id != r.account_id) {
            return Err(DomainError::AccountArchived(r.account_id).into());
        }
        if let Some(id) = r.category_id
            && category_of(tx, id)?.archived
            && stored.as_ref().is_none_or(|s| s.category_id != r.category_id)
        {
            return Err(DomainError::CategoryArchived(id).into());
        }
        r.settled_until = match stored {
            Some(stored) => stored.settled_until,
            None => today.previous_day().and_then(|d| r.due_dates(r.start, d).last().copied()),
        };
        tx.save_recurring(&r)?;
        Ok(r.id)
    })
}

pub fn delete_recurring<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<Uuid> {
    uow.transaction(|tx| {
        find(tx, id)?;
        tx.delete_recurring(id)?;
        Ok(id)
    })
}

fn find(tx: &mut impl RecurringRepository, id: Uuid) -> Result<Recurring> {
    tx.recurring()?.into_iter().find(|r| r.id == id).ok_or(Error::NotFound(id))
}

/// The transaction a due date suggests: the item's account, amount, category, payee and text.
pub fn due_draft(r: &Recurring, date: Date) -> EntryDraft {
    EntryDraft {
        splits: Vec::new(),
        account_id: r.account_id,
        date,
        kind: if r.amount_cents < 0 { EntryKind::Expense } else { EntryKind::Income },
        amount_cents: r.amount_cents.saturating_abs(),
        counterparty: r.payee.clone(),
        description: if r.note.is_empty() { r.description.clone() } else { r.note.clone() },
        category_id: r.category_id,
        counterparty_iban: None,
    }
}

/// Today on this computer's calendar; UTC where the system does not say.
pub fn today() -> Date {
    let now = OffsetDateTime::now_utc();
    UtcOffset::local_offset_at(now).map_or(now, |offset| now.to_offset(offset)).date()
}

/// Settles the due date `due` of an item, which goes in order: with a `draft` (as suggested by
/// [`due_draft`], possibly changed) records it and returns its id; without, only ticks the date off
/// because it was recorded already (by import). Also returns how far the item was settled before.
pub(crate) fn settle(tx: &mut impl Ledger, id: Uuid, due: Date, draft: Option<EntryDraft>) -> Result<(Option<Uuid>, Option<Date>)> {
    let mut r = find(tx, id)?;
    if r.open_dates(due).first() != Some(&due) {
        return Err(DomainError::NotDue(due).into());
    }
    let entry = match draft {
        Some(draft) => {
            let entry = Entry { recurring: Some(id), ..checked_entry(tx, draft, None)? };
            tx.insert_entry(&entry)?;
            Some(entry.id)
        }
        None => None,
    };
    let before = r.settled_until.replace(due);
    tx.save_recurring(&r)?;
    let mut all = ticks(tx)?;
    all.push(Ticked { id, due, before, on: today(), entry });
    save_ticks(tx, &all)?;
    Ok((entry, before))
}

/// Takes [`settle`] back: the date is open again and the transaction it recorded is gone. Refused once
/// a later date was settled, or the transaction was reversed, edited or got a file.
pub(crate) fn unsettle(tx: &mut impl Ledger, id: Uuid, due: Date, before: Option<Date>, entry: Option<Uuid>) -> Result<()> {
    let mut r = find(tx, id)?;
    if r.settled_until != Some(due) {
        return Err(DomainError::NotDue(due).into());
    }
    if let Some(entry) = entry {
        let stored = tx.entry(entry)?.ok_or(Error::NotFound(entry))?;
        if tx.cancelled_by(entry)?.is_some() || tx.attachments()?.iter().any(|a| a.entry_id == entry) {
            return Err(DomainError::RecordedChanged.into());
        }
        delete_all(tx, vec![stored])?;
    }
    r.settled_until = before;
    tx.save_recurring(&r)?;
    let mut all = ticks(tx)?;
    all.retain(|t| (t.id, t.due) != (id, due));
    save_ticks(tx, &all)
}

/// Contracts whose notice deadline lies within their reminder days of `today`.
pub fn contract_reminders<U: UnitOfWork>(uow: &mut U, today: Date) -> Result<Vec<Notice>> {
    Ok(recurring(uow)?
        .into_iter()
        .filter_map(|r| match contract_status(r.contract.as_ref()?, r.end, today) {
            ContractStatus::Cancellable { deadline, remind: true, .. } => {
                Some(Notice::ContractDeadline { recurring: r.id, name: r.description, deadline })
            }
            _ => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Contract, Currency, Interval, NoticeUnit};
    use std::assert_matches;
    use time::macros::date;

    use super::*;
    use crate::entry::tests::Mem;
    use crate::testing::settle_due;
    use crate::undo::Command;
    use crate::{account_balances, create_account, create_category};

    #[test]
    fn due_dates_are_recorded_or_ticked_off_in_order() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let c = create_category(&mut m, "Sport", None, Default::default()).unwrap();
        let gym = Recurring {
            payee: None,
            note: String::new(),
            id: Uuid::now_v7(),
            account_id: a,
            amount_cents: -2990,
            interval: Interval::Monthly,
            start: date!(2026 - 09 - 15),
            end: None,
            category_id: Some(c),
            description: " Fitnessstudio ".into(),
            settled_until: Some(date!(2030 - 01 - 01)),
            contract: Some(Contract {
                term_until: date!(2026 - 12 - 31),
                notice: Some((1, NoticeUnit::Month)),
                renewal_months: Some(12),
                reminder_days: 14,
            }),
        };
        save_recurring(&mut m, gym.clone(), date!(2026 - 09 - 01)).unwrap();
        let stored = recurring(&mut m).unwrap().remove(0);
        assert_eq!((stored.description.as_str(), stored.settled_until), ("Fitnessstudio", None), "a new one starts unsettled");

        let stored = recurring(&mut m).unwrap().remove(0);
        let later = due_draft(&stored, date!(2026 - 10 - 15));
        assert_matches!(settle_due(&mut m, gym.id, date!(2026 - 10 - 15), Some(later)), Err(Error::Domain(DomainError::NotDue(_))));
        // Paid two days late and a little more: the transaction keeps what the user entered.
        let paid = EntryDraft { date: date!(2026 - 09 - 17), amount_cents: 3100, ..due_draft(&stored, date!(2026 - 09 - 15)) };
        assert!(settle_due(&mut m, gym.id, date!(2026 - 09 - 15), Some(paid)).unwrap().is_some());
        assert_eq!(account_balances(&mut m).unwrap()[0].1, -3100);
        assert_eq!((m.rows()[0].category_id, m.entries[0].date), (Some(c), date!(2026 - 09 - 17)));
        // The payment names its item; an edit keeps that, the reversal is no payment.
        assert_eq!(m.entries[0].recurring, Some(gym.id));
        let mut edited = m.clone();
        let first = edited.entries[0].clone();
        let new =
            crate::testing::edit_entry(&mut edited, first.id, EntryDraft { amount_cents: 3200, ..due_draft(&stored, first.date) }).unwrap();
        let marks: Vec<_> = edited.entries.iter().map(|e| (e.cancels.is_some(), e.id == new, e.recurring)).collect();
        assert_eq!(marks, [(false, false, Some(gym.id)), (true, false, None), (false, true, Some(gym.id))]);
        assert_eq!(settle_due(&mut m, gym.id, date!(2026 - 10 - 15), None).unwrap(), None, "ticked off, nothing recorded");
        assert_eq!(account_balances(&mut m).unwrap()[0].1, -3100);
        // Both are taken back, newest first, and done again.
        let tick = Command::Unsettle { id: gym.id, due: date!(2026 - 10 - 15), before: Some(date!(2026 - 09 - 15)), recorded: None };
        let redo = tick.run(&mut m).unwrap();
        assert_eq!(recurring(&mut m).unwrap()[0].settled_until, Some(date!(2026 - 09 - 15)));
        redo.run(&mut m).unwrap();
        save_recurring(&mut m, Recurring { amount_cents: -3490, ..gym.clone() }, date!(2027 - 01 - 01)).unwrap();
        assert_eq!(recurring(&mut m).unwrap()[0].settled_until, Some(date!(2026 - 10 - 15)), "an edit keeps the marker");

        let reminders = contract_reminders(&mut m, date!(2026 - 11 - 20)).unwrap();
        assert_eq!(
            reminders,
            vec![Notice::ContractDeadline { recurring: gym.id, name: "Fitnessstudio".into(), deadline: date!(2026 - 11 - 30) }]
        );
        assert!(contract_reminders(&mut m, date!(2026 - 11 - 01)).unwrap().is_empty());
        assert!(save_recurring(&mut m, Recurring { description: " ".into(), ..gym.clone() }, date!(2026 - 09 - 01)).is_err());

        let next = due_draft(&recurring(&mut m).unwrap()[0], date!(2026 - 11 - 15));
        let undo = Command::Settle { id: gym.id, due: date!(2026 - 11 - 15), draft: Some(Box::new(next)) }.run(&mut m).unwrap();
        let count = m.entries.len();
        // Reversed since: it stays.
        let mut changed = m.clone();
        let recorded = changed.entries[count - 1].id;
        crate::cancel_entry(&mut changed, recorded).unwrap();
        assert_matches!(undo.run(&mut changed), Err(Error::Domain(DomainError::RecordedChanged)));
        let redo = undo.run(&mut m).unwrap();
        assert_eq!((m.entries.len(), recurring(&mut m).unwrap()[0].settled_until), (count - 1, Some(date!(2026 - 10 - 15))));
        redo.run(&mut m).unwrap();
        assert_eq!(m.entries.len(), count);
        let old = Recurring { id: Uuid::now_v7(), start: date!(2026 - 01 - 15), contract: None, ..gym.clone() };
        save_recurring(&mut m, old.clone(), date!(2026 - 09 - 20)).unwrap();
        let old = recurring(&mut m).unwrap().into_iter().find(|r| r.id == old.id).unwrap();
        assert_eq!(old.open_dates(date!(2026 - 10 - 31)), [date!(2026 - 10 - 15)], "past due dates of a new item are history");
        delete_recurring(&mut m, gym.id).unwrap();
        assert_eq!(recurring(&mut m).unwrap(), [old]);
    }

    #[test]
    fn a_recorded_date_opens_again_only_once_its_transaction_is_gone() {
        let mut m = Mem::default();
        let account_id = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let start = date!(2026 - 09 - 15);
        let gym = Recurring {
            id: Uuid::now_v7(),
            account_id,
            amount_cents: -500,
            interval: Interval::Monthly,
            start,
            end: None,
            category_id: None,
            description: "Gym".into(),
            payee: None,
            note: String::new(),
            settled_until: None,
            contract: None,
        };
        save_recurring(&mut m, gym.clone(), start).unwrap();
        let entry = settle_due(&mut m, gym.id, start, Some(due_draft(&gym, start))).unwrap().unwrap();
        assert!(ticked_off(&mut m).unwrap().is_empty());
        let edit = EntryDraft { amount_cents: 600, ..due_draft(&gym, start) };
        let edited = crate::testing::edit_entry(&mut m, entry, edit).unwrap();
        assert!(ticked_off(&mut m).unwrap().is_empty(), "an edit is still the payment");
        let other = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let mut moved = m.clone();
        let to = EntryDraft { account_id: other, ..due_draft(&gym, start) };
        crate::testing::edit_entry(&mut moved, edited, to).unwrap();
        crate::entry::delete_account(&mut moved, account_id).unwrap();
        assert!(ticked_off(&mut moved).unwrap().is_empty(), "the moved payment is still there");
        let mut deleted = m.clone();
        crate::delete_entry(&mut deleted, edited).unwrap();
        crate::cancel_entry(&mut m, edited).unwrap();
        for mut gone in [deleted, m] {
            let open = ticked_off(&mut gone).unwrap();
            assert_eq!(open.iter().map(|t| (t.id, t.due, t.before)).collect::<Vec<_>>(), [(gym.id, start, None)]);
            // What "Reopen" runs.
            Command::Unsettle { id: gym.id, due: start, before: None, recorded: None }.run(&mut gone).unwrap();
            assert_eq!(recurring(&mut gone).unwrap()[0].settled_until, None);
            assert!(settle_due(&mut gone, gym.id, start, Some(due_draft(&gym, start))).unwrap().is_some());
        }
    }

    #[test]
    fn hints_see_live_payments_without_an_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = crate::create_workspace(&dir.path().join("t")).unwrap();
        let a = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let pay = |v: &mut Workspace, date| {
            let draft = EntryDraft {
                splits: Vec::new(),
                account_id: a,
                date,
                kind: EntryKind::Expense,
                amount_cents: 899,
                description: "Disney".into(),
                category_id: None,
                counterparty: None,
                counterparty_iban: None,
            };
            crate::testing::create_entry(v, draft).unwrap()
        };
        pay(&mut v, date!(2026 - 09 - 03));
        pay(&mut v, date!(2026 - 10 - 03));
        let last = pay(&mut v, date!(2026 - 11 - 03));
        let today = date!(2026 - 11 - 10);
        let found = subscription_hints(&mut v, today).unwrap().open;
        assert_eq!(found.iter().map(|c| (c.name.as_str(), c.count)).collect::<Vec<_>>(), [("Disney", 3)]);
        let dismiss = crate::Command::Hint { key: found[0].key.clone(), hide: true };
        let undo = crate::run_command(&mut v, &dismiss).unwrap();
        let hints = subscription_hints(&mut v, today).unwrap();
        assert_eq!((hints.open.len(), hints.dismissed.len()), (0, 1));
        assert_eq!(crate::run_command(&mut v, &undo).unwrap(), dismiss);
        assert_eq!(subscription_hints(&mut v, today).unwrap().open.len(), 1);
        crate::run_command(&mut v, &dismiss).unwrap();
        // A reversed payment is not one: two are too few.
        crate::run_command(&mut v, &crate::Command::Cancel(last)).unwrap();
        v.db.as_ref().unwrap().set_setting(DISMISSED_KEY, None).unwrap();
        assert!(subscription_hints(&mut v, today).unwrap().open.is_empty());
    }

    #[test]
    fn a_tick_is_listed_until_it_is_taken_back_or_overtaken() {
        let mut m = crate::entry::tests::Mem::default();
        let a = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let r = Recurring {
            payee: None,
            note: String::new(),
            id: Uuid::now_v7(),
            account_id: a,
            amount_cents: -2990,
            interval: Interval::Monthly,
            start: date!(2026 - 09 - 15),
            end: None,
            category_id: None,
            description: "Fitnessstudio".into(),
            settled_until: None,
            contract: Some(Contract {
                term_until: date!(2026 - 12 - 31),
                notice: Some((1, NoticeUnit::Month)),
                renewal_months: Some(12),
                reminder_days: 14,
            }),
        };
        save_recurring(&mut m, r.clone(), date!(2026 - 09 - 01)).unwrap();
        let first = recurring(&mut m).unwrap()[0].open_dates(date!(2026 - 12 - 31))[0];
        assert_eq!(settle_due(&mut m, r.id, first, None).unwrap(), None);
        let listed = ticked_off(&mut m).unwrap();
        assert_eq!(listed.iter().map(|t| (t.id, t.due)).collect::<Vec<_>>(), [(r.id, first)]);
        // A later date recorded as a transaction hides the tick: it can no longer be opened alone.
        let next = recurring(&mut m).unwrap()[0].open_dates(date!(2026 - 12 - 31))[0];
        let draft = due_draft(&recurring(&mut m).unwrap()[0], next);
        settle_due(&mut m, r.id, next, Some(draft)).unwrap();
        assert!(ticked_off(&mut m).unwrap().is_empty());
        let t = listed[0];
        let mut tx = m.clone();
        assert!(unsettle(&mut tx, t.id, t.due, t.before, None).is_err());
        unsettle(&mut m, r.id, next, Some(first), None).unwrap();
        unsettle(&mut m, t.id, t.due, t.before, None).unwrap();
        assert!(ticked_off(&mut m).unwrap().is_empty());
        assert_eq!(recurring(&mut m).unwrap()[0].open_dates(first).first(), Some(&first));
    }
}
