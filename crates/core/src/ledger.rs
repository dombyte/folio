// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Pure entry rules: creating entries and transfers, cancellation, balances.

use uuid::Uuid;

use crate::DomainError;
use crate::model::{Account, Category, Entry, EntryDraft, EntryKind, Line, TransferDraft};

fn check_open(account: &Account) -> Result<(), DomainError> {
    if account.archived { Err(DomainError::AccountArchived(account.id)) } else { Ok(()) }
}

fn check_magnitude(amount_cents: i64) -> Result<(), DomainError> {
    // i64::MIN has no positive counterpart, so magnitudes must be strictly positive and negatable.
    if amount_cents <= 0 {
        return Err(DomainError::NonPositiveAmount(amount_cents));
    }
    crate::check_amount(amount_cents)
}

/// A new first version with these lines.
fn entry(date: time::Date, currency: crate::Currency, description: String, lines: Vec<Line>) -> Entry {
    let id = Uuid::now_v7();
    Entry {
        id,
        thread: id,
        date,
        currency,
        description,
        counterparty: None,
        counterparty_iban: None,
        cancels: None,
        replaces: None,
        import_run: None,
        recurring: None,
        lines,
    }
}

/// Builds an income or expense entry on `account` from `draft`. `category` is the category
/// named in the draft, which must not be archived.
pub fn new_entry(account: &Account, category: Option<&Category>, draft: EntryDraft) -> Result<Entry, DomainError> {
    check_open(account)?;
    check_magnitude(draft.amount_cents)?;
    if draft.account_id != account.id {
        return Err(DomainError::AccountMismatch);
    }
    if draft.category_id != category.map(|c| c.id) {
        return Err(DomainError::CategoryMismatch);
    }
    if let Some(c) = category.filter(|c| c.archived) {
        return Err(DomainError::CategoryArchived(c.id));
    }
    let sign = match draft.kind {
        EntryKind::Income => 1,
        EntryKind::Expense => -1,
        EntryKind::Transfer => return Err(DomainError::TransferNeedsGroup),
    };
    let mut lines = vec![Line::account(account.id, sign * draft.amount_cents)];
    if draft.splits.is_empty() {
        lines.push(Line::category(draft.category_id, -sign * draft.amount_cents));
    } else {
        let sum = draft.splits.iter().try_fold(0i64, |sum, p| sum.checked_add(p.amount_cents)).ok_or(DomainError::Overflow)?;
        if draft.splits.len() < 2 || draft.category_id.is_some() || sum != draft.amount_cents {
            return Err(DomainError::InvalidSplit);
        }
        for p in &draft.splits {
            check_magnitude(p.amount_cents).map_err(|_| DomainError::InvalidSplit)?;
            lines.push(Line::category(p.category_id, -sign * p.amount_cents));
        }
    }
    let new = Entry {
        counterparty: draft.counterparty,
        counterparty_iban: draft.counterparty_iban,
        ..entry(draft.date, account.currency, draft.description, lines)
    };
    new.check()?;
    Ok(new)
}

/// Builds a transfer: one entry with a line on `from` and one on `to`.
pub fn transfer(from: &Account, to: &Account, draft: TransferDraft) -> Result<Entry, DomainError> {
    check_open(from)?;
    check_open(to)?;
    check_magnitude(draft.amount_cents)?;
    if from.id == to.id {
        return Err(DomainError::TransferToSameAccount);
    }
    if (draft.from_account_id, draft.to_account_id) != (from.id, to.id) {
        return Err(DomainError::AccountMismatch);
    }
    let received = match draft.received_cents {
        None if from.currency == to.currency => draft.amount_cents,
        // An exchange takes both amounts, so no rate is needed.
        Some(received) if from.currency != to.currency || received == draft.amount_cents => received,
        _ => return Err(DomainError::CurrencyMismatch),
    };
    check_magnitude(received)?;
    let into = Line { quantity: received, ..Line::account(to.id, draft.amount_cents) };
    let lines = vec![Line::account(from.id, -draft.amount_cents), into];
    Ok(entry(draft.date, from.currency, draft.description, lines))
}

/// The reversal of `old`: the same date, so monthly sums stay correct, and every amount negated.
/// The caller must have checked that `old` is not reversed yet.
pub fn reversal(old: &Entry) -> Result<Entry, DomainError> {
    if old.cancels.is_some() {
        return Err(DomainError::CannotCancelReversal);
    }
    Ok(Entry {
        id: Uuid::now_v7(),
        cancels: Some(old.id),
        replaces: None,
        import_run: None,
        // A reversal is no payment.
        recurring: None,
        // Stored amounts are never i64::MIN: `Entry::check` refuses it.
        lines: old.lines.iter().map(|l| Line { value: -l.value, quantity: -l.quantity, import_key: None, ..l.clone() }).collect(),
        ..old.clone()
    })
}

/// An edit: the reversal of `old` plus `new`, which stays in the thread and keeps the import keys
/// so a later import still sees it. A transfer stays a transfer.
pub fn edit(old: &Entry, mut new: Entry) -> Result<(Entry, Entry), DomainError> {
    let accounts = |e: &Entry| e.lines.iter().filter(|l| l.account_id.is_some()).count();
    if accounts(old) != accounts(&new) {
        return Err(DomainError::TransferNeedsGroup);
    }
    let reversed = reversal(old)?;
    for line in new.lines.iter_mut().filter(|l| l.account_id.is_some()) {
        // Of a transfer, the key of the side that goes the same way.
        let same = |o: &&Line| o.account_id.is_some() && (accounts(old) == 1 || (o.value < 0) == (line.value < 0));
        line.import_key = old.lines.iter().find(same).and_then(|o| o.import_key.clone());
    }
    // The transfer form has no payee fields: what an import stored stays.
    if accounts(old) > 1 {
        new.counterparty.clone_from(&old.counterparty);
        new.counterparty_iban.clone_from(&old.counterparty_iban);
    }
    let new = Entry { thread: old.thread, replaces: Some(old.id), import_run: old.import_run, recurring: old.recurring, ..new };
    Ok((reversed, new))
}
