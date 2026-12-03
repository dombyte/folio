// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Import use cases: bank profiles with rules, preview and the atomic
//! import of one statement. Each call is one transaction.

use folio_core::ports::{AccountRepository, EntryRepository, ImportRepository, UnitOfWork};
use folio_core::{BankProfile, DomainError, EntryDraft, EntryKind, ImportRow, ImportRule, ImportRun, SkippedRow, ledger};
use std::collections::HashSet;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::entry::{category_of, delete_all, delete_unit};
use crate::{Error, Result};

pub use folio_importer::detect_columns;

/// What the review step shows: the rows with rules applied and duplicates marked.
#[derive(Debug, Clone)]
pub struct Preview {
    pub file_hash: String,
    pub rows: Vec<ImportRow>,
    pub skipped: Vec<SkippedRow>,
    /// What the statement ends on, if it says.
    pub closing: Option<Closing>,
    /// The file's columns are not the ones the profile was made with.
    pub header_differs: bool,
}

/// The statement's last balance beside what the account holds on that day before the import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closing {
    pub date: Date,
    pub file_cents: i64,
    pub held_cents: i64,
}

impl Preview {
    /// What the account would hold on the closing day with the ticked rows, if that differs from the
    /// statement: the day, the statement's balance and the account's.
    pub fn balance_gap(&self) -> Option<(Date, i64, i64)> {
        let c = self.closing?;
        let added = self.rows.iter().filter(|r| r.include && r.date <= c.date).fold(0i64, |s, r| s.saturating_add(r.amount_cents));
        let held = c.held_cents.saturating_add(added);
        (held != c.file_cents).then_some((c.date, c.file_cents, held))
    }
}

/// All bank profiles, ordered by name, each with its rules ordered by position.
pub fn bank_profiles<U: UnitOfWork>(uow: &mut U) -> Result<Vec<(BankProfile, Vec<ImportRule>)>> {
    uow.transaction(|tx| {
        let mut out = Vec::new();
        for p in tx.bank_profiles()? {
            let rules = tx.import_rules(Some(p.id))?;
            out.push((p, rules));
        }
        Ok(out)
    })
}

/// The list order becomes the rule order; rules without a pattern are dropped.
fn ordered(rules: Vec<ImportRule>, owner: Option<Uuid>) -> Vec<ImportRule> {
    rules
        .into_iter()
        .filter(|r| !r.pattern.trim().is_empty())
        .zip(0..)
        .map(|(r, position)| ImportRule { bank_profile_id: owner, position, pattern: r.pattern.trim().to_owned(), ..r })
        .collect()
}

/// Creates or updates a profile together with its rules.
pub fn save_bank_profile<U: UnitOfWork>(uow: &mut U, mut profile: BankProfile, rules: Vec<ImportRule>) -> Result<Uuid> {
    profile.name = profile.name.trim().to_owned();
    if profile.name.is_empty() {
        return Err(DomainError::EmptyName.into());
    }
    let rules = ordered(rules, Some(profile.id));
    uow.transaction(|tx| {
        tx.save_bank_profile(&profile)?;
        tx.replace_import_rules(Some(profile.id), &rules)?;
        Ok(profile.id)
    })
}

/// The global rules, by position.
pub fn global_rules<U: UnitOfWork>(uow: &mut U) -> Result<Vec<ImportRule>> {
    uow.transaction(|tx| Ok(tx.import_rules(None)?))
}

/// Replaces the global rules.
pub fn save_global_rules<U: UnitOfWork>(uow: &mut U, rules: Vec<ImportRule>) -> Result<Vec<Uuid>> {
    let rules = ordered(rules, None);
    uow.transaction(|tx| {
        tx.replace_import_rules(None, &rules)?;
        Ok(rules.iter().map(|r| r.id).collect())
    })
}

/// The rules a profile reads with: its own, then the global ones if it uses them.
fn rules_for(tx: &mut impl folio_core::ports::Ledger, profile: &BankProfile) -> Result<Vec<ImportRule>> {
    let mut rules = tx.import_rules(Some(profile.id))?;
    if profile.global_rules {
        rules.extend(tx.import_rules(None)?);
    }
    Ok(rules)
}

/// Deletes a profile with its rules; accounts and the import history forget it.
pub fn delete_bank_profile<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<Uuid> {
    uow.transaction(|tx| {
        tx.delete_bank_profile(id)?;
        Ok(id)
    })
}

/// The account whose number (IBAN, account or card number) the file names most often, so the
/// import can pick it. `None` when none or several tie.
pub fn account_in_file<'a>(bytes: &[u8], accounts: impl IntoIterator<Item = &'a folio_core::Account>) -> Option<Uuid> {
    folio_importer::account_in_file(bytes, accounts.into_iter().filter(|a| !a.archived).filter_map(|a| Some((a.id, a.number.as_deref()?))))
}

/// Every record of a file as the profile splits it, for mapping columns.
pub fn read_records(bytes: &[u8], profile: &BankProfile) -> Result<Vec<Vec<String>>> {
    folio_importer::records(bytes, profile).map_err(Error::Import)
}

/// The rule test: which rule decides a row whose every text field (description,
/// counterparty, IBAN, bank category) is `text`.
pub fn rule_test<'a>(text: &str, rules: &'a [ImportRule]) -> Option<&'a ImportRule> {
    let row = ImportRow {
        line: 0,
        date: time::Date::MIN,
        amount_cents: 0,
        description: text.to_owned(),
        counterparty: Some(text.to_owned()),
        counterparty_iban: Some(folio_core::normalize_number(text)),
        bank_category: Some(text.to_owned()),
        category_id: None,
        transfer_account_id: None,
        import_hash: String::new(),
        text_hash: None,
        balance_cents: None,
        duplicate: false,
        include: true,
    };
    folio_importer::first_match(&row, rules)
}

/// Whether `rule` matches `row` on its own, without the rules before it (match counts).
pub fn rule_matches(rule: &ImportRule, row: &ImportRow) -> bool {
    folio_importer::matches(rule, row)
}

/// The first `n` data rows as `profile` and `rules` would read them, for the profile editor.
pub fn sample_rows(bytes: &[u8], profile: &BankProfile, rules: &[ImportRule], n: usize) -> Result<(Vec<ImportRow>, Vec<SkippedRow>)> {
    let (mut rows, mut skipped) = folio_importer::parse(bytes, profile, Uuid::nil(), rules).map_err(Error::Import)?;
    rows.truncate(n);
    skipped.truncate(n);
    Ok((rows, skipped))
}

/// Reads `bytes` for `account_id` with the profile's rules and marks earlier imports as duplicate
/// candidates. A file imported before is rejected by its hash.
pub fn preview_import<U: UnitOfWork>(uow: &mut U, account_id: Uuid, profile_id: Uuid, bytes: &[u8]) -> Result<Preview> {
    let file_hash = folio_fs::sha256_hex(bytes);
    uow.transaction(|tx| {
        if tx.file_imported(&file_hash)? {
            return Err(Error::AlreadyImported);
        }
        tx.account(account_id)?.ok_or(Error::NotFound(account_id))?;
        let profile = tx.bank_profiles()?.into_iter().find(|p| p.id == profile_id).ok_or(Error::NotFound(profile_id))?;
        let rules = rules_for(tx, &profile)?;
        let (mut rows, skipped) = folio_importer::parse(bytes, &profile, account_id, &rules).map_err(Error::Import)?;
        // A transfer rule pointing to this very account, or to one that cannot take it, records
        // the row by its sign instead of failing the whole import.
        let account = tx.account(account_id)?.ok_or(Error::NotFound(account_id))?;
        // A payment to or from the IBAN of another own account is a transfer, unless a rule
        // already made it one.
        let own: Vec<(Uuid, String)> = tx
            .accounts()?
            .into_iter()
            .filter(|a| a.id != account_id && !a.archived)
            .filter_map(|a| a.number.as_deref().map(folio_core::normalize_number).filter(|n| !n.is_empty()).map(|n| (a.id, n)))
            .collect();
        for row in rows.iter_mut().filter(|r| r.transfer_account_id.is_none()) {
            if let Some((id, _)) = own.iter().find(|(_, n)| row.counterparty_iban.as_ref() == Some(n)) {
                row.transfer_account_id = Some(*id);
                row.category_id = None;
            }
        }
        for row in &mut rows {
            if let Some(target) = row.transfer_account_id {
                let usable = target != account_id && tx.account(target)?.is_some_and(|t| !t.archived && t.currency == account.currency);
                if !usable {
                    row.transfer_account_id = None;
                }
            }
        }
        let recorded = tx.postings_of(account_id)?;
        let replaced: HashSet<Uuid> = recorded.iter().filter_map(|b| b.replaces).collect();
        let reversed: HashSet<Uuid> = recorded.iter().filter_map(|b| b.cancels).collect();
        // An edit keeps the import key; the version it replaced must not count a second time.
        let live: Vec<_> = recorded.iter().filter(|b| !replaced.contains(&b.id)).collect();
        folio_importer::mark_duplicates(&mut rows, live.iter().filter_map(|b| b.import_hash.as_deref()));
        // The other half of a transfer another account's import recorded carries no key of its own.
        let halves = live
            .iter()
            .filter(|b| b.kind == EntryKind::Transfer && b.import_run.is_some() && b.import_hash.is_none())
            .filter(|b| b.cancels.is_none() && !reversed.contains(&b.id));
        folio_importer::mark_transfer_counterparts(&mut rows, halves.map(|b| (b.date, b.amount_cents)));
        let closing = folio_importer::closing_balance(&rows).map(|(date, file_cents)| {
            let opening = account.opening_balance_cents;
            let held_cents = recorded.iter().filter(|b| b.date <= date).fold(opening, |s, b| s.saturating_add(b.amount_cents));
            Closing { date, file_cents, held_cents }
        });
        let header_differs = folio_importer::header_differs(bytes, &profile).map_err(Error::Import)?;
        Ok(Preview { file_hash, rows, skipped, closing, header_differs })
    })
}

/// Records the included rows in one transaction and records the run, so the same file is
/// refused next time. The account remembers the profile. Returns the number recorded.
pub(crate) fn import_statement<U: UnitOfWork>(uow: &mut U, account_id: Uuid, profile_id: Uuid, preview: &Preview) -> Result<usize> {
    uow.transaction(|tx| {
        if tx.file_imported(&preview.file_hash)? {
            return Err(Error::AlreadyImported);
        }
        let account = tx.account(account_id)?.ok_or(Error::NotFound(account_id))?;
        // The run goes first: its entries point to it.
        let run = ImportRun {
            id: Uuid::now_v7(),
            file_hash: preview.file_hash.clone(),
            bank_profile_id: Some(profile_id),
            imported_at: OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default(),
            row_count: preview.rows.iter().filter(|r| r.include).count() as u64,
        };
        tx.insert_import_run(&run)?;
        for row in preview.rows.iter().filter(|r| r.include) {
            let mut entry = if let Some(target) = row.transfer_account_id {
                // A transfer: money left this account for `target`, or came from it.
                let other = tx.account(target)?.ok_or(Error::NotFound(target))?;
                let (from, to) = if row.amount_cents < 0 { (&account, &other) } else { (&other, &account) };
                let draft = folio_core::TransferDraft {
                    from_account_id: from.id,
                    to_account_id: to.id,
                    date: row.date,
                    amount_cents: row.amount_cents.checked_abs().ok_or(DomainError::Overflow)?,
                    description: row.description.clone(),
                };
                let mut entry = ledger::transfer(from, to, draft)?;
                // Only the side from this file carries the key; the other one is not imported yet.
                for line in entry.lines.iter_mut().filter(|l| l.account_id == Some(account_id)) {
                    line.import_key = Some(row.import_hash.clone());
                }
                entry.counterparty.clone_from(&row.counterparty);
                entry.counterparty_iban.clone_from(&row.counterparty_iban);
                entry
            } else {
                let category = row.category_id.map(|id| category_of(tx, id)).transpose()?;
                let draft = EntryDraft {
                    splits: Vec::new(),
                    account_id,
                    date: row.date,
                    kind: if row.amount_cents > 0 { EntryKind::Income } else { EntryKind::Expense },
                    amount_cents: row.amount_cents.checked_abs().ok_or(DomainError::Overflow)?,
                    description: row.description.clone(),
                    category_id: row.category_id,
                    counterparty: row.counterparty.clone(),
                    counterparty_iban: row.counterparty_iban.clone(),
                };
                let mut entry = ledger::new_entry(&account, category.as_ref(), draft)?;
                entry.lines[0].import_key = Some(row.import_hash.clone());
                entry
            };
            entry.import_run = Some(run.id);
            tx.insert_entry(&entry)?;
        }
        if account.bank_profile_id != Some(profile_id) {
            tx.update_account(&folio_core::Account { bank_profile_id: Some(profile_id), ..account })?;
        }
        Ok(usize::try_from(run.row_count).unwrap_or(usize::MAX))
    })
}

/// The import history, newest first.
pub fn import_runs<U: UnitOfWork>(uow: &mut U) -> Result<Vec<ImportRun>> {
    uow.transaction(|tx| Ok(tx.import_runs()?))
}

/// Rolls a whole import run back: its entries go with their cancellations and every
/// later edit, then the run itself, so the file can be imported again. One transaction.
pub(crate) fn roll_back_import<U: UnitOfWork>(uow: &mut U, run_id: Uuid) -> Result<usize> {
    uow.transaction(|tx| {
        let run = tx.import_runs()?.into_iter().find(|r| r.id == run_id).ok_or(Error::NotFound(run_id))?;
        let entries = tx.entries_of_run(run.id)?;
        let mut unit = Vec::new();
        for b in entries {
            unit.extend(delete_unit(tx, b)?);
        }
        let deleted = delete_all(tx, unit)?;
        tx.delete_import_run(run.id)?;
        Ok(deleted)
    })
}
