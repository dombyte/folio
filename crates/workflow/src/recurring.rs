// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Recurring entries and contracts. Planned
//! only: a due date becomes an entry when the user records it, or is ticked
//! off when it came in by import.

use folio_core::ports::{Ledger, RecurringRepository, UnitOfWork};
use folio_core::recurring::{ContractStatus, contract_status};
use folio_core::subscription::Candidate;
use folio_core::{Currency, DomainError, Entry, EntryDraft, EntryKind, Recurring};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::entry::{account_of, category_of, checked_entry, delete_all};
use crate::{Error, Notice, Result, Workspace};

/// Workspace setting with the subscription hints the user dismissed, one key per line.
const DISMISSED_KEY: &str = "dismissed_subscriptions";

/// Workspace setting with the reserve accounts, one `currency=account id` per line.
const RESERVE_KEY: &str = "reserve_accounts";

/// The account that holds what is put aside for bills paid less often than monthly, per currency.
pub fn reserve_accounts(workspace: &Workspace) -> Result<Vec<(Currency, Uuid)>> {
    let value = workspace.db.as_ref().ok_or(Error::Closed)?.setting(RESERVE_KEY)?.unwrap_or_default();
    Ok(value.lines().filter_map(|l| l.split_once('=')).filter_map(|(c, id)| Some((c.parse().ok()?, id.parse().ok()?))).collect())
}

/// Names the reserve account of a currency, or none. It records nothing.
pub fn set_reserve_account(workspace: &mut Workspace, currency: Currency, account: Option<Uuid>) -> Result<Vec<(Currency, Uuid)>> {
    let mut all = reserve_accounts(workspace)?;
    all.retain(|(c, _)| *c != currency);
    all.extend(account.map(|id| (currency, id)));
    let lines: Vec<String> = all.iter().map(|(c, id)| format!("{}={id}", c.as_str())).collect();
    workspace.db.as_ref().ok_or(Error::Closed)?.set_setting(RESERVE_KEY, Some(&lines.join("\n")))?;
    Ok(all)
}

/// Workspace setting with the due dates ticked off, oldest first, one per line: item, due date, how far the item
/// was settled before (`-` for nothing) and the day of the tick, dates as Julian days.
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

/// A due date that was ticked off and can be opened again: nothing later of its item is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticked {
    pub id: Uuid,
    pub due: Date,
    /// How far the item was settled before.
    pub before: Option<Date>,
    /// The day it was ticked off.
    pub on: Date,
}

fn ticks(tx: &mut impl Ledger) -> Result<Vec<Ticked>> {
    let day = |text: &str| text.parse().ok().and_then(|n| Date::from_julian_day(n).ok());
    let line = |line: &str| {
        let mut parts = line.split(' ');
        let id = parts.next()?.parse().ok()?;
        let due = day(parts.next()?)?;
        let before = day(parts.next()?);
        Some(Ticked { id, due, before, on: day(parts.next()?)? })
    };
    Ok(tx.read_setting(TICKED_KEY)?.unwrap_or_default().lines().filter_map(line).collect())
}

fn save_ticks(tx: &mut impl Ledger, all: &[Ticked]) -> Result<()> {
    let line = |t: &Ticked| {
        let before = t.before.map_or_else(|| "-".to_owned(), |d| d.to_julian_day().to_string());
        format!("{} {} {before} {}", t.id, t.due.to_julian_day(), t.on.to_julian_day())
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
        Ok(all)
    })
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
        let all = tx.payments_since(since)?.candidates(&tx.recurring()?, &[], today);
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
        if account_of(tx, r.account_id)?.archived {
            return Err(DomainError::AccountArchived(r.account_id).into());
        }
        if let Some(id) = r.category_id
            && category_of(tx, id)?.archived
        {
            return Err(DomainError::CategoryArchived(id).into());
        }
        r.settled_until = match tx.recurring()?.into_iter().find(|x| x.id == r.id) {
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
            let entry = Entry { recurring: Some(id), ..checked_entry(tx, draft)? };
            tx.insert_entry(&entry)?;
            Some(entry.id)
        }
        None => None,
    };
    let before = r.settled_until.replace(due);
    tx.save_recurring(&r)?;
    if entry.is_none() {
        let mut all = ticks(tx)?;
        all.push(Ticked { id, due, before, on: OffsetDateTime::now_utc().date() });
        save_ticks(tx, &all)?;
    }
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
