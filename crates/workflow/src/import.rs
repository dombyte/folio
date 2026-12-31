// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Import use cases: bank profiles with rules, preview and the atomic
//! import of one statement. Each call is one transaction.

use std::collections::HashSet;

use folio_core::ports::{AccountRepository, CategoryRepository, EntryRepository, ImportRepository, RecurringRepository, UnitOfWork};
use folio_core::recurring::{Recurring, mark_paid};
use folio_core::{BankProfile, DomainError, EntryDraft, EntryKind, ImportRow, ImportRule, ImportRun, SkippedRow, ledger};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::entry::{category_of, delete_all, delete_unit};
use crate::recurring::{reopen, settle_paid};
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
    /// The regular payments the rows are matched against.
    pub recurring: Vec<Recurring>,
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
pub(crate) fn ordered(rules: Vec<ImportRule>, owner: Option<Uuid>) -> Vec<ImportRule> {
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
        pays: None,
        keep_open: false,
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
    let (mut rows, mut skipped) = folio_importer::parse(bytes, profile, rules).map_err(Error::Import)?;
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
        let account = tx.account(account_id)?.ok_or(Error::NotFound(account_id))?;
        let profile = tx.bank_profiles()?.into_iter().find(|p| p.id == profile_id).ok_or(Error::NotFound(profile_id))?;
        let rules = rules_for(tx, &profile)?;
        let (mut rows, skipped) = folio_importer::parse(bytes, &profile, &rules).map_err(Error::Import)?;
        // A payment to or from the IBAN of another own account is a transfer, unless a rule
        // already made it one.
        let own: Vec<(Uuid, String)> = tx
            .accounts()?
            .into_iter()
            // One in another currency cannot take the transfer, so a rule's category stays.
            .filter(|a| a.id != account_id && !a.archived && a.currency == account.currency)
            .filter_map(|a| a.number.as_deref().map(folio_core::normalize_number).filter(|n| !n.is_empty()).map(|n| (a.id, n)))
            .collect();
        for row in rows.iter_mut().filter(|r| r.transfer_account_id.is_none()) {
            if let Some((id, _)) = own.iter().find(|(_, n)| row.counterparty_iban.as_ref() == Some(n)) {
                row.transfer_account_id = Some(*id);
                row.category_id = None;
            }
        }
        let categories = tx.categories()?;
        // A transfer rule pointing to this very account, or to one that cannot take it, records
        // the row by its sign instead of failing the whole import.
        for row in &mut rows {
            // A rule may still name an archived category; it takes no new entries.
            row.category_id = row.category_id.filter(|id| categories.iter().any(|c| c.id == *id && !c.archived));
            if let Some(target) = row.transfer_account_id {
                let usable = target != account_id && tx.account(target)?.is_some_and(|t| !t.archived && t.currency == account.currency);
                if !usable {
                    row.transfer_account_id = None;
                }
            }
        }
        folio_importer::mark_duplicates(&mut rows, tx.import_keys(account_id)?.iter().map(String::as_str));
        // The other half of a transfer another account's import recorded carries no key of its own.
        folio_importer::mark_transfer_counterparts(&mut rows, tx.transfer_halves(account_id)?);
        // One whose transfer could not be recorded any more pays nothing.
        let closed: HashSet<Uuid> = tx.accounts()?.into_iter().filter(|a| a.archived).map(|a| a.id).collect();
        let mut recurring = tx.recurring()?;
        recurring.retain(|r| r.to_account_id.is_none_or(|to| !closed.contains(&to) && !closed.contains(&r.account_id)));
        mark_paid(&recurring, account_id, &mut rows);
        // A row no rule placed takes the category of what it pays.
        for row in rows.iter_mut().filter(|r| r.category_id.is_none()) {
            let item = row.pays.and_then(|(id, _)| recurring.iter().find(|r| r.id == id));
            row.category_id = item.and_then(|i| i.category_id).filter(|id| categories.iter().any(|c| c.id == *id && !c.archived));
        }
        let closing = match folio_importer::closing_balance(&rows) {
            Some((date, file_cents)) => {
                let held_cents = account.opening_balance_cents.saturating_add(tx.amount_until(account_id, date)?);
                Some(Closing { date, file_cents, held_cents })
            }
            None => None,
        };
        let header_differs = folio_importer::header_differs(bytes, &profile).map_err(Error::Import)?;
        Ok(Preview { file_hash, rows, skipped, closing, header_differs, recurring })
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
        // What the review showed, checked against the items as they are now: each one's dates in order.
        let mut payable = HashSet::new();
        for mut item in tx.recurring()? {
            let mut wanted: Vec<Date> = preview
                .rows
                .iter()
                .filter(|r| r.include && !r.keep_open)
                .filter_map(|r| r.pays)
                .filter(|p| p.0 == item.id)
                .map(|p| p.1)
                .collect();
            wanted.sort();
            for due in wanted {
                if item.open_dates(due).first() != Some(&due) {
                    break;
                }
                item.settled_until = Some(due);
                payable.insert((item.id, due));
            }
        }
        let mut paid = Vec::new();
        for row in preview.rows.iter().filter(|r| r.include) {
            let pays = row.pays.filter(|p| !row.keep_open && payable.contains(p));
            // A regular transfer says where the money went, also where the file does not.
            let item = pays.and_then(|(id, _)| preview.recurring.iter().find(|r| r.id == id));
            let target = row.transfer_account_id.or_else(|| {
                let item = item?;
                if item.to_account_id == Some(account_id) { Some(item.account_id) } else { item.to_account_id }
            });
            let mut entry = if let Some(target) = target {
                // A transfer: money left this account for `target`, or came from it.
                let other = tx.account(target)?.ok_or(Error::NotFound(target))?;
                let (from, to) = if row.amount_cents < 0 { (&account, &other) } else { (&other, &account) };
                let draft = folio_core::TransferDraft {
                    from_account_id: from.id,
                    to_account_id: to.id,
                    date: row.date,
                    amount_cents: row.amount_cents.checked_abs().ok_or(DomainError::Overflow)?,
                    received_cents: None,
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
            entry.recurring = pays.map(|p| p.0);
            tx.insert_entry(&entry)?;
            if let Some((id, due)) = pays {
                paid.push((id, due, entry.id));
            }
        }
        settle_paid(tx, paid)?;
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
        let gone: Vec<Uuid> = unit.iter().map(|e| e.id).collect();
        let deleted = delete_all(tx, unit)?;
        reopen(tx, &gone)?;
        tx.delete_import_run(run.id)?;
        Ok(deleted)
    })
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Columns, Currency, RuleField, RuleOperator};
    use std::assert_matches;

    use super::*;
    use crate::entry::tests::Mem;
    use crate::{create_account, create_category};

    const CSV: &str =
        "Datum;Betrag;Text\n23.11.2026;-3,50;Kaffee\n23.11.2026;-3,50;Kaffee\n24.11.2026;12,00;Rückzahlung\n25.11.2026;;kaputt\n";

    fn setup(m: &mut Mem) -> (Uuid, Uuid, Uuid) {
        let account = create_account(m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let food = create_category(m, "Lebensmittel", None, Default::default()).unwrap();
        let profile = BankProfile {
            columns: Columns { date: 0, amount: 1, description: vec![2], counterparty: vec![], ..Columns::default() },
            ..BankProfile::new(" Bank ")
        };
        let rule = ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: None,
            position: 9,
            field: RuleField::Description,
            operator: RuleOperator::Contains,
            pattern: " kaffee ".into(),
            description: None,
            category_id: Some(food),
            transfer_account_id: None,
            kind: None,
        };
        let empty = ImportRule { id: Uuid::now_v7(), pattern: " ".into(), ..rule.clone() };
        save_bank_profile(m, profile.clone(), vec![empty, rule]).unwrap();
        (account, profile.id, food)
    }

    #[test]
    fn an_import_pays_regular_payments_and_rolling_it_back_opens_them() {
        let mut m = Mem::default();
        let (account, profile, _) = setup(&mut m);
        let saving = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let start = time::macros::date!(2026 - 11 - 23);
        let coffee = Recurring {
            id: Uuid::now_v7(),
            account_id: account,
            to_account_id: Some(saving),
            amount_cents: -350,
            interval: folio_core::Interval::Monthly,
            start,
            end: None,
            category_id: None,
            description: "Saving".into(),
            payee: None,
            note: String::new(),
            settled_until: None,
            contract: None,
        };
        crate::save_recurring(&mut m, coffee.clone(), start).unwrap();
        let preview = preview_import(&mut m, account, profile, CSV.as_bytes()).unwrap();
        // One date: one of the two equal rows pays it.
        assert_eq!(preview.rows.iter().filter(|r| r.pays.is_some()).count(), 1);
        import_statement(&mut m, account, profile, &preview).unwrap();
        assert_eq!(crate::recurring(&mut m).unwrap()[0].settled_until, Some(start));
        let paid: Vec<_> = m.entries.iter().filter(|e| e.recurring == Some(coffee.id)).collect();
        assert!(paid.len() == 1 && paid[0].lines.iter().any(|l| l.account_id == Some(saving)), "recorded as the transfer");
        let run = import_runs(&mut m).unwrap()[0].id;
        roll_back_import(&mut m, run).unwrap();
        assert_eq!(crate::recurring(&mut m).unwrap()[0].settled_until, None);
    }

    #[test]
    fn global_and_transfer_rules_record_a_group_that_rolls_back_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = crate::create_workspace(&dir.path().join("t")).unwrap();
        let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let spar = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let food = create_category(&mut v, "Essen", None, Default::default()).unwrap();
        let profile = BankProfile {
            columns: Columns { date: 0, amount: 1, description: vec![2], counterparty: vec![], ..Columns::default() },
            ..BankProfile::new("Bank")
        };
        let rule = |pattern: &str, category_id, transfer_account_id| ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: None,
            position: 0,
            field: RuleField::Description,
            operator: RuleOperator::Contains,
            pattern: pattern.into(),
            description: None,
            category_id,
            transfer_account_id,
            kind: None,
        };
        save_bank_profile(&mut v, profile.clone(), vec![rule("sparplan", None, Some(spar)), rule("selbst", None, Some(giro))]).unwrap();
        save_global_rules(&mut v, vec![rule("kaffee", Some(food), None), rule("sparplan", Some(food), None)]).unwrap();
        assert_eq!(global_rules(&mut v).unwrap().len(), 2);
        assert_eq!(bank_profiles(&mut v).unwrap()[0].1.len(), 2, "global rules are not a profile's");

        let csv = "Tag;Betrag;Text\n01.11.2026;-3,50;Kaffee\n02.11.2026;-200,00;Sparplan\n03.11.2026;-1,00;an mich selbst\n";
        let preview = preview_import(&mut v, giro, profile.id, csv.as_bytes()).unwrap();
        let kinds: Vec<_> = preview.rows.iter().map(|r| (r.category_id, r.transfer_account_id)).collect();
        assert_eq!(kinds, [(Some(food), None), (None, Some(spar)), (None, None)], "global after profile; a rule to itself falls back");
        assert_eq!(import_statement(&mut v, giro, profile.id, &preview).unwrap(), 3);
        let balances = crate::account_balances(&mut v).unwrap();
        assert_eq!(balances.iter().map(|(a, b)| (a.name.as_str(), *b)).collect::<Vec<_>>(), [("Giro", -20450), ("Spar", 20000)]);
        let spar_half = &crate::testing::entries_of(&mut v, spar).unwrap()[0].0;
        assert_eq!((spar_half.kind, spar_half.import_hash.is_none(), spar_half.import_run.is_some()), (EntryKind::Transfer, true, true));

        // A budget suggestion looks at the full months before; the file's rows are all in November.
        let expense = crate::category_spending(&mut v, time::macros::date!(2026 - 11 - 01), time::macros::date!(2026 - 11 - 30)).unwrap();
        let food_spent = expense.iter().find(|s| s.category == Some(food)).map(|s| -s.cents).unwrap();
        let december = time::macros::date!(2026 - 12 - 15);
        let suggested = crate::budget_suggestion(&mut v, food, Currency::EUR, december).unwrap();
        assert_eq!(suggested, Some((food_spent + 99) / 100 * 100));
        assert_eq!(crate::budget_suggestion(&mut v, food, Currency::EUR, time::macros::date!(2026 - 11 - 15)).unwrap(), None);

        // A transfer's two halves are one imported row.
        let history = crate::import_history(&mut v).unwrap();
        assert_eq!(history.iter().map(|h| (h.profile.as_str(), h.rows, h.live)).collect::<Vec<_>>(), [("Bank", 3, 3)]);

        // Rollback takes both halves of the transfer.
        let run = import_runs(&mut v).unwrap()[0].id;
        assert_eq!(crate::roll_back_import(&mut v, run).unwrap(), 3);
        assert!(crate::account_balances(&mut v).unwrap().iter().all(|(_, b)| *b == 0));

        // Without the global rules the coffee stays without category; deleting the target
        // account turns the transfer rule back into "by sign".
        let own = bank_profiles(&mut v).unwrap()[0].1.clone();
        save_bank_profile(&mut v, BankProfile { global_rules: false, ..profile.clone() }, own).unwrap();
        let preview = preview_import(&mut v, giro, profile.id, csv.as_bytes()).unwrap();
        assert_eq!(preview.rows[0].category_id, None);
        crate::delete_account(&mut v, spar).unwrap();
        assert_eq!(bank_profiles(&mut v).unwrap()[0].1[0].transfer_account_id, None);
        assert_eq!(rule_test("SPARPLAN 11", &bank_profiles(&mut v).unwrap()[0].1).map(|r| r.pattern.as_str()), Some("sparplan"));
    }

    #[test]
    fn a_stored_workspace_knows_earlier_rows_and_drops_archived_categories() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = crate::create_workspace(&dir.path().join("t")).unwrap();
        let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
        let spar = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let food = create_category(&mut v, "Essen", None, Default::default()).unwrap();
        let profile = BankProfile {
            columns: Columns { date: 0, amount: 1, description: vec![2], balance: vec![3], counterparty: vec![], ..Columns::default() },
            ..BankProfile::new("Bank")
        };
        let rule = |pattern: &str, category_id, transfer_account_id| ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: None,
            position: 0,
            field: RuleField::Description,
            operator: RuleOperator::Contains,
            pattern: pattern.into(),
            description: None,
            category_id,
            transfer_account_id,
            kind: None,
        };
        save_bank_profile(&mut v, profile.clone(), vec![rule("kaffee", Some(food), None), rule("sparplan", None, Some(spar))]).unwrap();
        crate::set_category_archived(&mut v, food, true).unwrap();

        let first = "Tag;Betrag;Text;Saldo\n01.11.2026;-3,50;Kaffee;6,50\n02.11.2026;-2,00;Sparplan;4,50\n";
        let preview = preview_import(&mut v, giro, profile.id, first.as_bytes()).unwrap();
        assert_eq!(preview.rows[0].category_id, None);
        assert_eq!(import_statement(&mut v, giro, profile.id, &preview).unwrap(), 2);

        let longer = format!("{first}03.11.2026;-1,00;Brot;3,50\n");
        let again = preview_import(&mut v, giro, profile.id, longer.as_bytes()).unwrap();
        assert_eq!(again.rows.iter().map(|r| r.include).collect::<Vec<_>>(), [false, false, true]);
        let closing = again.closing.unwrap();
        assert_eq!((closing.file_cents, closing.held_cents), (350, 450));

        // The savings side of the transfer carries no key: it is found by date and amount.
        let other = "Tag;Betrag;Text;Saldo\n02.11.2026;2,00;Eingang;2,00\n";
        assert!(!preview_import(&mut v, spar, profile.id, other.as_bytes()).unwrap().rows[0].include);
    }

    #[test]
    fn a_payment_to_an_own_iban_becomes_a_transfer() {
        let mut m = Mem::default();
        let giro = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, Some("DE11 1111")).unwrap();
        let spar = create_account(&mut m, "Spar", AccountKind::Savings, Currency::EUR, 0, Some(" de22 2222 ")).unwrap();
        let cash = create_account(&mut m, "Bar", AccountKind::Cash, Currency::EUR, 0, Some("DE33 3333")).unwrap();
        assert_eq!(m.accounts.iter().find(|a| a.id == cash).unwrap().number, None, "cash has no number");
        let profile = BankProfile {
            columns: Columns { date: 0, amount: 1, description: vec![2], counterparty_iban: vec![3], ..Columns::default() },
            ..BankProfile::new("Bank")
        };
        save_bank_profile(&mut m, profile.clone(), vec![]).unwrap();
        let csv = "Tag;Betrag;Text;IBAN\n01.11.2026;-200,00;Sparen;DE22 2222\n02.11.2026;-3,00;Kaffee;DE44 4444\n03.11.2026;-1,00;Ich;DE11 1111\n";
        assert_eq!(account_in_file(b"Auftragskonto DE11 1111", &m.accounts), Some(giro));
        let preview = preview_import(&mut m, giro, profile.id, csv.as_bytes()).unwrap();
        let targets: Vec<_> = preview.rows.iter().map(|r| r.transfer_account_id).collect();
        assert_eq!(targets, [Some(spar), None, None], "own IBAN is a transfer; the importing account itself is not");
        import_statement(&mut m, giro, profile.id, &preview).unwrap();
        let coffee = m.entries.iter().find(|e| e.description == "Kaffee").unwrap();
        assert_eq!(coffee.counterparty_iban.as_deref(), Some("DE444444"), "the IBAN is kept with the entry");
        crate::edit_account(&mut m, spar, "Spar", AccountKind::Savings, 0, Some(" "), None).unwrap();
        assert_eq!(m.accounts.iter().find(|a| a.id == spar).unwrap().number, None, "an empty number clears it");
    }

    #[test]
    fn a_statement_that_does_not_add_up_is_found() {
        let mut m = Mem::default();
        let (account, id, _) = setup(&mut m);
        let (mut profile, rules) = bank_profiles(&mut m).unwrap().remove(0);
        profile.columns.balance = vec![3];
        save_bank_profile(&mut m, profile, rules).unwrap();
        // The account opens at nothing; the statement says it held 100,00 before these two.
        let csv = "Datum;Betrag;Text;Saldo\n24.11.2026;12,00;Rückzahlung;108,50\n23.11.2026;-3,50;Kaffee;96,50\n";
        let mut preview = preview_import(&mut m, account, id, csv.as_bytes()).unwrap();
        let day = time::macros::date!(2026 - 11 - 24);
        assert_eq!(preview.balance_gap(), Some((day, 10_850, 850)));
        preview.closing = preview.closing.map(|c| Closing { held_cents: 10_000, ..c });
        assert_eq!(preview.balance_gap(), None, "with what was there before, it adds up");
        preview.rows[1].include = false;
        assert_eq!(preview.balance_gap(), Some((day, 10_850, 11_200)));
    }

    #[test]
    fn import_is_atomic_and_a_file_only_goes_in_once() {
        let mut m = Mem::default();
        let (account, profile, food) = setup(&mut m);
        let saved = &bank_profiles(&mut m).unwrap()[0];
        assert_eq!((saved.0.name.as_str(), saved.1.len(), saved.1[0].position, saved.1[0].pattern.as_str()), ("Bank", 1, 0, "kaffee"));

        let preview = preview_import(&mut m, account, profile, CSV.as_bytes()).unwrap();
        assert_eq!(preview.rows.len(), 3);
        assert_eq!(preview.skipped.len(), 1);
        assert_eq!(preview.rows[0].category_id, Some(food), "rule applied");
        assert!(preview.rows.iter().all(|r| r.include && !r.duplicate));

        // A failing row rolls the whole statement back.
        let mut broken = preview.clone();
        broken.rows[2].category_id = Some(Uuid::now_v7());
        assert_matches!(import_statement(&mut m, account, profile, &broken), Err(Error::NotFound(_)));
        assert!(m.entries.is_empty() && m.runs.is_empty());

        let mut chosen = preview.clone();
        chosen.rows[2].include = false;
        assert_eq!(import_statement(&mut m, account, profile, &chosen).unwrap(), 2);
        assert_eq!(m.rows().iter().map(|b| b.amount_cents).sum::<i64>(), -700);
        assert!(m.rows().iter().all(|b| b.import_hash.is_some() && b.kind == EntryKind::Expense));
        assert_eq!(m.accounts[0].bank_profile_id, Some(profile), "account remembers the profile");

        assert_matches!(preview_import(&mut m, account, profile, CSV.as_bytes()), Err(Error::AlreadyImported));
        assert_matches!(import_statement(&mut m, account, profile, &preview), Err(Error::AlreadyImported));
        assert_eq!(m.entries.len(), 2, "a second import of the same file changes nothing");

        // An overlapping later export: the recorded coffees are candidates, the refund is new.
        let next = format!("{CSV}26.11.2026;-1,00;Brötchen\n");
        let preview = preview_import(&mut m, account, profile, next.as_bytes()).unwrap();
        assert_eq!(preview.rows.iter().map(|r| r.duplicate).collect::<Vec<_>>(), [true, true, false, false]);

        // Rollback: an edited and a cancelled row go with their whole history; the file
        // can be imported again afterwards.
        let manual = crate::testing::create_entry(
            &mut m,
            EntryDraft {
                splits: Vec::new(),
                account_id: account,
                date: time::macros::date!(2026 - 11 - 01),
                kind: EntryKind::Income,
                amount_cents: 5000,
                description: "Gehalt".into(),
                category_id: None,
                counterparty: None,
                counterparty_iban: None,
            },
        )
        .unwrap();
        let imported: Vec<Uuid> = m.entries.iter().filter(|b| b.import_run.is_some()).map(|b| b.id).collect();
        let edit = EntryDraft {
            splits: Vec::new(),
            account_id: account,
            date: time::macros::date!(2026 - 11 - 02),
            kind: EntryKind::Expense,
            amount_cents: 1,
            description: "korrigiert".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
        };
        crate::testing::edit_entry(&mut m, imported[0], edit).unwrap();
        crate::cancel_entry(&mut m, imported[1]).unwrap();
        let run = import_runs(&mut m).unwrap()[0].id;
        assert_eq!(roll_back_import(&mut m, run).unwrap(), 5, "2 rows, 2 reversals and the new version");
        assert_eq!(m.entries.iter().map(|b| b.id).collect::<Vec<_>>(), [manual], "only the manual entry stays");
        assert!(import_runs(&mut m).unwrap().is_empty());
        assert_eq!(import_statement(&mut m, account, profile, &chosen).unwrap(), 2, "the same file goes in again");

        delete_bank_profile(&mut m, profile).unwrap();
        assert!(bank_profiles(&mut m).unwrap().is_empty() && m.rules.is_empty());
        assert_eq!(m.accounts[0].bank_profile_id, None);
    }
}
