// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The entry list as CSV and the whole workspace as a checked plain ZIP. Reading it back, like every
//! other source of a new workspace, is in [`crate::source`].

use folio_storage::blob;
use std::collections::HashMap;
use std::path::Path;

use folio_core::ports::{
    AccountRepository, AttachmentRepository, BudgetRepository, CategoryRepository, EntryRepository, GoalRepository, ImportRepository,
    RateRepository, RecurringRepository, SettingRepository, UnitOfWork, ValuationRepository,
};
use folio_core::{Category, Entry, Posting};
use folio_export::archive::{self, CsvRow, CsvStyle, WorkspaceData};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::list::resolve;
use crate::{Error, ListFilter, Result, Workspace};

pub(crate) fn export_error(e: folio_export::Error) -> Error {
    Error::Export(e)
}

/// Writes report tables as one CSV, atomically.
pub fn write_report_csv(path: &Path, tables: &[archive::ReportTable], style: &CsvStyle) -> Result<()> {
    let bytes = archive::report_csv(tables, style).map_err(export_error)?;
    Ok(folio_fs::write_atomic(path, &bytes)?)
}

/// Writes `rows` (entry, account name, category name) as CSV, atomically.
pub fn write_entries_csv(path: &Path, rows: &[(Posting, String, String)], style: &CsvStyle) -> Result<()> {
    let rows: Vec<CsvRow<'_>> = rows.iter().map(|(b, a, c)| CsvRow { entry: b, account: a, category: c }).collect();
    let bytes = archive::entries_csv(&rows, style).map_err(export_error)?;
    Ok(folio_fs::write_atomic(path, &bytes)?)
}

/// Writes every transaction the filter matches as CSV, in the order listed. Returns the lines.
pub fn export_transactions_csv(workspace: &mut Workspace, filter: &ListFilter, path: &Path, style: &CsvStyle) -> Result<usize> {
    let rows = transaction_lines(workspace, filter)?;
    write_entries_csv(path, &rows, style)?;
    Ok(rows.len())
}

/// Every transaction the filter matches as lines of (entry, account name, category name), newest
/// first: one line per part of a split, under a category filter only the parts in it.
pub fn transaction_lines(workspace: &mut Workspace, filter: &ListFilter) -> Result<Vec<(Posting, String, String)>> {
    let (found, categories, accounts) = workspace.transaction(|tx| -> Result<_> {
        let categories = tx.categories()?;
        let found = tx.entry_page(&resolve(filter, &categories), Date::MAX, 0, usize::MAX)?;
        Ok((found, categories, tx.accounts()?))
    })?;
    let accounts: HashMap<_, _> = accounts.into_iter().map(|a| (a.id, a.name)).collect();
    Ok(found
        .iter()
        .flat_map(|row| csv_lines(&row.entry))
        .filter(|line| filter.category.matches(&categories, line.category_id))
        .map(|line| {
            let account = accounts.get(&line.account_id).cloned().unwrap_or_default();
            let category = line.category_id.map(|id| qualified(&categories, id)).unwrap_or_default();
            (line, account, category)
        })
        .collect())
}

/// `Parent / Child`, as the CSV names a category.
fn qualified(all: &[Category], id: Uuid) -> String {
    let find = |id| all.iter().find(|c| c.id == id);
    let Some(c) = find(id) else { return String::new() };
    c.parent_id.and_then(find).map_or_else(|| c.name.clone(), |p| format!("{} / {}", p.name, c.name))
}

/// `e` as one entry per part, each with that part's amount and category.
pub fn csv_lines(e: &Posting) -> impl Iterator<Item = Posting> + '_ {
    e.parts().map(|p| Posting { amount_cents: p.amount_cents, category_id: p.category_id, splits: Default::default(), ..e.clone() })
}

/// Settings that belong to this workspace on this computer and never go into another one.
pub(crate) const LOCAL_SETTINGS: [&str; 3] = ["backup_mirror", "backup_id", "backup_home"];

/// Everything in the workspace, read in one transaction so the export is consistent.
pub(crate) fn workspace_data<U: UnitOfWork>(uow: &mut U) -> Result<WorkspaceData> {
    uow.transaction(|tx| -> Result<WorkspaceData> {
        let accounts = tx.accounts()?;
        let entries = tx.all_entries()?;
        let bank_profiles = tx.bank_profiles()?;
        let mut import_rules = Vec::new();
        for p in &bank_profiles {
            import_rules.extend(tx.import_rules(Some(p.id))?);
        }
        import_rules.extend(tx.import_rules(None)?);
        Ok(WorkspaceData {
            accounts,
            categories: tx.categories()?,
            entries,
            bank_profiles,
            import_rules,
            import_runs: tx.import_runs()?,
            attachments: tx.attachments()?,
            budgets: tx.budgets()?,
            goals: tx.goals()?,
            recurring: tx.recurring()?,
            valuations: tx.valuations()?,
            rates: tx.rates()?,
            settings: tx.settings()?.into_iter().filter(|(k, _)| !LOCAL_SETTINGS.contains(&k.as_str())).collect(),
        })
    })
}

/// Writes the whole workspace as an unencrypted ZIP with manifest. Attachments whose file is
/// missing or damaged are listed in the manifest instead. Returns that number.
pub fn export_workspace(workspace: &mut Workspace, path: &Path, style: &CsvStyle) -> Result<usize> {
    let data = workspace_data(workspace)?;
    let schema = workspace.db.as_ref().ok_or(Error::Closed)?.schema_version()?;
    let names: HashMap<_, _> = data.accounts.iter().map(|a| (a.id, a.name.as_str())).collect();
    let qualified: HashMap<_, String> = data.categories.iter().map(|c| (c.id, qualified(&data.categories, c.id))).collect();
    // A split entry is one CSV row per part, so sums by category come out right.
    let currencies: HashMap<_, _> = data.accounts.iter().map(|a| (a.id, a.currency)).collect();
    // Each side of an exchange in its account's own currency, not the entry's.
    let own = |mut p: Posting| {
        p.currency = currencies.get(&p.account_id).copied().unwrap_or(p.currency);
        p
    };
    let postings: Vec<Posting> = data.entries.iter().flat_map(Entry::postings).map(own).collect();
    let lines: Vec<Posting> = postings.iter().flat_map(csv_lines).collect();
    let rows: Vec<CsvRow<'_>> = lines
        .iter()
        .map(|b| CsvRow {
            entry: b,
            account: names.get(&b.account_id).copied().unwrap_or(""),
            category: b.category_id.and_then(|id| qualified.get(&id)).map_or("", String::as_str),
        })
        .collect();
    let mut missing = 0;
    let created_at = OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default();
    archive::write_export(path, &data, &rows, style, &created_at, u32::try_from(schema).unwrap_or(0), |r| {
        let plain = blob::get(&workspace.layout, &r.blob).ok();
        missing += usize::from(plain.is_none());
        plain
    })
    .map_err(export_error)?;
    Ok(missing)
}
