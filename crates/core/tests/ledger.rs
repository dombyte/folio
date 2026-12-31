// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test helpers outside #[test] fns
use std::assert_matches;
use std::collections::HashSet;

use folio_core::ledger::{edit, new_entry, reversal, transfer};
use folio_core::{Account, AccountKind, Currency, DomainError, Entry, EntryDraft, EntryKind, Line, Posting, Split, TransferDraft};
use proptest::prelude::*;
use time::macros::date;
use uuid::Uuid;

/// Opening balance plus every posting, reversals included.
fn balance(account: &Account, rows: &[Posting]) -> i64 {
    account.opening_balance_cents + rows.iter().filter(|b| b.account_id == account.id).map(|b| b.amount_cents).sum::<i64>()
}

fn account(opening: i64) -> Account {
    Account::new("Giro", AccountKind::Checking, Currency::EUR, opening).unwrap()
}

fn draft(account: &Account, kind: EntryKind, amount_cents: i64) -> EntryDraft {
    EntryDraft {
        splits: Vec::new(),
        account_id: account.id,
        date: date!(2026 - 11 - 23),
        kind,
        amount_cents,
        description: "Kaffee".into(),
        category_id: None,
        counterparty: None,
        counterparty_iban: None,
    }
}

fn transfer_draft(from: &Account, to: &Account, amount_cents: i64) -> TransferDraft {
    TransferDraft {
        from_account_id: from.id,
        to_account_id: to.id,
        date: date!(2026 - 11 - 23),
        amount_cents,
        received_cents: None,
        description: "Sparen".into(),
    }
}

#[test]
fn expense_is_negative_income_positive() {
    let a = account(0);
    for (kind, sign) in [(EntryKind::Expense, -1), (EntryKind::Income, 1)] {
        let new = new_entry(&a, None, draft(&a, kind, 350)).unwrap();
        assert_eq!(new.lines, [Line::account(a.id, sign * 350), Line::category(None, -sign * 350)]);
        let row = &new.postings()[0];
        assert_eq!((row.amount_cents, row.kind), (sign * 350, kind));
        let back = &reversal(&new).unwrap().postings()[0];
        assert_eq!((back.amount_cents, back.kind), (-sign * 350, kind), "a reversal keeps the kind");
    }
}

#[test]
fn rejects_invalid_entries() {
    let mut a = account(0);
    assert_eq!(new_entry(&a, None, draft(&a, EntryKind::Expense, 0)), Err(DomainError::NonPositiveAmount(0)));
    assert_eq!(new_entry(&a, None, draft(&a, EntryKind::Transfer, 1)), Err(DomainError::TransferNeedsGroup));
    assert_eq!(transfer(&a, &a, transfer_draft(&a, &a, 1)), Err(DomainError::TransferToSameAccount));
    a.archived = true;
    assert_eq!(new_entry(&a, None, draft(&a, EntryKind::Income, 1)), Err(DomainError::AccountArchived(a.id)));
}

#[test]
fn currency_is_validated() {
    assert_eq!("USD".parse::<Currency>().unwrap().as_str(), "USD");
    assert!("usd".parse::<Currency>().is_err());
    assert!("EURO".parse::<Currency>().is_err());
}

#[test]
fn a_transfer_is_one_entry_with_two_rows() {
    let (a, b) = (account(1000), account(0));
    let new = transfer(&a, &b, transfer_draft(&a, &b, 400)).unwrap();
    let back = reversal(&new).unwrap();
    assert_eq!((back.cancels, back.thread), (Some(new.id), new.thread));
    assert_eq!(reversal(&back), Err(DomainError::CannotCancelReversal));
    let rows: Vec<Posting> = new.postings().into_iter().chain(back.postings()).collect();
    assert!(rows.iter().all(|r| r.kind == EntryKind::Transfer));
    assert_eq!((balance(&a, &rows), balance(&b, &rows)), (1000, 0));
}

#[test]
fn an_edited_transfer_keeps_payee_and_iban() {
    let (a, b) = (account(0), account(0));
    let mut old = transfer(&a, &b, transfer_draft(&a, &b, 400)).unwrap();
    (old.counterparty, old.counterparty_iban) = (Some("Toni".into()), Some("DE89".into()));
    let (_, new) = edit(&old, transfer(&a, &b, transfer_draft(&a, &b, 500)).unwrap()).unwrap();
    assert_eq!((new.counterparty, new.counterparty_iban), (old.counterparty, old.counterparty_iban));
}

#[test]
fn unbalanced_or_mixed_lines_are_refused() {
    let a = account(0);
    let good = new_entry(&a, None, draft(&a, EntryKind::Expense, 100)).unwrap();
    good.check().unwrap();
    let with = |lines: Vec<Line>| Entry { lines, ..good.clone() }.check();
    let bad = Err(DomainError::Unbalanced);
    assert_eq!(with(vec![Line::account(a.id, -100)]), bad);
    assert_eq!(with(vec![Line::account(a.id, -100), Line::category(None, 90)]), bad);
    assert_eq!(with(vec![Line::account(a.id, 0), Line::category(None, 0)]), bad);
    assert_eq!(with(vec![Line::account(a.id, -100), Line::account(a.id, 100)]), bad);
    assert_eq!(with(vec![Line::category(None, -100), Line::category(None, 100)]), bad);
    let other = Uuid::now_v7();
    assert_eq!(with(vec![Line::account(a.id, -100), Line::account(other, 80), Line::category(None, 20)]), bad);
}

#[test]
fn split_parts_add_up_and_an_edit_keeps_thread_and_import_key() {
    let a = account(0);
    let mut d = draft(&a, EntryKind::Expense, 100);
    let part = |cents| Split { category_id: None, amount_cents: cents };
    d.splits = vec![part(60), part(30)];
    assert_eq!(new_entry(&a, None, d.clone()), Err(DomainError::InvalidSplit));
    d.splits = vec![part(60), part(40)];
    let mut old = new_entry(&a, None, d).unwrap();
    assert_eq!(old.postings()[0].splits.iter().map(|p| p.amount_cents).collect::<Vec<_>>(), [-60, -40]);

    old.lines[0].import_key = Some("k".into());
    let (back, new) = edit(&old, new_entry(&a, None, draft(&a, EntryKind::Income, 5)).unwrap()).unwrap();
    assert_eq!((back.cancels, new.replaces, new.thread), (Some(old.id), Some(old.id), old.thread));
    assert_eq!(new.lines[0].import_key.as_deref(), Some("k"));
}

#[test]
fn an_opening_balance_has_the_limit_of_an_amount() {
    assert_eq!(Account::new("Giro", AccountKind::Checking, Currency::EUR, i64::MAX), Err(DomainError::AmountTooLarge));
}

#[derive(Debug, Clone)]
enum Op {
    Income(usize, i64),
    Expense(usize, i64),
    Transfer(usize, usize, i64),
    Cancel(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let amount = 1..1_000_000i64;
    prop_oneof![
        (0..3usize, amount.clone()).prop_map(|(a, x)| Op::Income(a, x)),
        (0..3usize, amount.clone()).prop_map(|(a, x)| Op::Expense(a, x)),
        (0..3usize, 0..3usize, amount).prop_map(|(a, b, x)| Op::Transfer(a, b, x)),
        any::<usize>().prop_map(Op::Cancel),
    ]
}

proptest! {
    /// Sum consistency after cancellation and transfer cancellation.
    #[test]
    fn sums_stay_consistent(openings in prop::array::uniform3(-1_000_000..1_000_000i64), ops in prop::collection::vec(op(), 0..60)) {
        let accounts = openings.map(account);
        let mut all: Vec<Posting> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut cancelled: HashSet<usize> = HashSet::new();

        for op in ops {
            let new = match op {
                Op::Income(a, x) => new_entry(&accounts[a], None, draft(&accounts[a], EntryKind::Income, x)).unwrap(),
                Op::Expense(a, x) => new_entry(&accounts[a], None, draft(&accounts[a], EntryKind::Expense, x)).unwrap(),
                Op::Transfer(a, b, _) if a == b => continue,
                Op::Transfer(a, b, x) => transfer(&accounts[a], &accounts[b], transfer_draft(&accounts[a], &accounts[b], x)).unwrap(),
                Op::Cancel(_) if entries.is_empty() => continue,
                Op::Cancel(i) => {
                    let i = i % entries.len();
                    if cancelled.insert(i) {
                        all.extend(reversal(&entries[i]).unwrap().postings());
                    }
                    continue;
                }
            };
            new.check().unwrap();
            all.extend(new.postings());
            entries.push(new);
        }

        let transfer_sum: i64 = all.iter().filter(|b| b.kind == EntryKind::Transfer).map(|b| b.amount_cents).sum();
        prop_assert_eq!(transfer_sum, 0, "transfers and their reversals net to zero across accounts");

        for acc in &accounts {
            let live: i64 = entries.iter().enumerate()
                .filter(|(i, _)| !cancelled.contains(i))
                .flat_map(|(_, e)| e.postings())
                .filter(|b| b.account_id == acc.id)
                .map(|b| b.amount_cents)
                .sum();
            prop_assert_eq!(balance(acc, &all), acc.opening_balance_cents + live);
        }

        for (i, e) in entries.iter().enumerate() {
            if !cancelled.contains(&i) {
                all.extend(reversal(e).unwrap().postings());
            }
        }
        for acc in &accounts {
            prop_assert_eq!(balance(acc, &all), acc.opening_balance_cents);
        }
    }
}

#[test]
fn categories_have_two_levels_and_archived_ones_take_no_entries() {
    use folio_core::{Category, Color};
    let food = Category::new("Lebensmittel", None, Some("#16A34A".parse().unwrap())).unwrap();
    let bakery = Category::new(" Bäckerei ", Some(&food), None).unwrap();
    assert_eq!((bakery.name.as_str(), bakery.parent_id), ("Bäckerei", Some(food.id)));
    assert_eq!(Category::new("Brot", Some(&bakery), None), Err(DomainError::CategoryTooDeep));
    assert_eq!(Category::new("  ", None, None), Err(DomainError::EmptyName));
    assert_eq!(food.color.unwrap().to_string(), "#16A34A");
    assert_matches!("16A34A".parse::<Color>(), Err(DomainError::InvalidColor(_)));
    assert_matches!("#16A34G".parse::<Color>(), Err(DomainError::InvalidColor(_)));

    let a = account(0);
    let mut d = draft(&a, EntryKind::Expense, 250);
    d.category_id = Some(bakery.id);
    assert_eq!(new_entry(&a, Some(&bakery), d.clone()).unwrap().postings()[0].category_id, Some(bakery.id));
    assert_eq!(new_entry(&a, None, d.clone()), Err(DomainError::CategoryMismatch));
    let archived = Category { archived: true, ..bakery.clone() };
    assert_eq!(new_entry(&a, Some(&archived), d), Err(DomainError::CategoryArchived(bakery.id)));
    let mut archived_parent = food.clone();
    archived_parent.archived = true;
    assert_eq!(Category::new("Obst", Some(&archived_parent), None), Err(DomainError::CategoryArchived(food.id)));
}

#[test]
fn errors_say_what_went_wrong() {
    use folio_core::ports::RepoError;
    let id = uuid::Uuid::nil();
    let all = [
        DomainError::InvalidCurrency("x".into()),
        "x".parse::<AccountKind>().unwrap_err(),
        DomainError::Unbalanced,
        DomainError::EmptyName,
        DomainError::NotDue(time::Date::MIN),
        DomainError::RecordedChanged,
        DomainError::EndBeforeStart,
        DomainError::MergeIntoItself,
        DomainError::NonPositiveAmount(0),
        DomainError::AccountArchived(id),
        DomainError::AccountMismatch,
        DomainError::CurrencyMismatch,
        DomainError::TransferNeedsGroup,
        DomainError::TransferToSameAccount,
        DomainError::CannotCancelReversal,
        DomainError::Overflow,
        DomainError::AmountTooLarge,
        DomainError::InvalidColor("x".into()),
        DomainError::CategoryTooDeep,
        DomainError::CategoryArchived(id),
        DomainError::CategoryMismatch,
        DomainError::InvalidSplit,
    ];
    let mut said: Vec<String> = all.iter().map(ToString::to_string).collect();
    said.sort();
    said.dedup();
    assert_eq!(said.len(), all.len());

    let backend = RepoError::Backend("disk".into());
    assert_eq!(backend.to_string(), "storage backend: disk");
    assert!(std::error::Error::source(&backend).is_some());
    for other in [RepoError::Closed, RepoError::FileChanged, RepoError::Conflict("name".into())] {
        assert!(!other.to_string().is_empty() && std::error::Error::source(&other).is_none());
    }
}
