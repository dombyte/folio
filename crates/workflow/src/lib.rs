// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Use cases with explicit transaction boundaries. Every change to entry
//! data goes through a function in this crate; `storage` only provides the ports.
//!
//! Entry use cases are generic over [`UnitOfWork`], so they run against the real [`Workspace`] and
//! against test substitutes alike.

use folio_storage::blob;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use folio_core::ports::{AttachmentRepository, RepoError, UnitOfWork};
use folio_core::{Attachment, DomainError};
use folio_storage::version;
use folio_storage::{Db, Layout};
use time::Date;
use uuid::Uuid;

/// Largest accepted attachment; protects memory, since files are read in one piece.
pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

/// Use-case errors.
#[derive(Debug)]
pub enum Error {
    Closed,
    /// folio.db was deleted, emptied or replaced under the open workspace; it has to be opened again.
    FileChanged,
    /// Another process holds the workspace's lock file.
    AlreadyOpen,
    NotAWorkspace(PathBuf),
    AlreadyExists(PathBuf),
    /// A link, pipe or similar lies where only the workspace's own files belong.
    LinkFound(PathBuf),
    /// folio.db cannot be used; `version` is the newest verified version, if any.
    DatabaseDamaged {
        reason: String,
        version: Option<PathBuf>,
    },
    NoValidVersion,
    NotFound(Uuid),
    AlreadyCancelled(Uuid),
    /// This file was imported before.
    AlreadyImported,
    /// The file cannot be read with the chosen bank profile.
    Import(folio_importer::Error),
    /// The app profile cannot be read or written.
    Profile(folio_export::Error),
    /// A date format no app profile may hold.
    DateFormat(String),
    UnsupportedAttachment(AttachmentRefusal),
    /// The second backup location is not reachable (drive unplugged, folder gone). The local
    /// version was written.
    MirrorUnavailable(PathBuf),
    /// A full export cannot be written, or a file is not a valid export.
    Export(folio_export::Error),
    /// A source to import from, or a backup, that does not hold together; names the part.
    Invalid(&'static str),
    Domain(DomainError),
    /// A job panicked; the worker goes on.
    Panicked,
    Repo(RepoError),
    Storage(folio_storage::Error),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("workspace is closed"),
            Self::FileChanged => RepoError::FileChanged.fmt(f),
            Self::AlreadyOpen => f.write_str("workspace is already open in another process"),
            Self::NotAWorkspace(p) => write!(f, "{} is not a workspace", p.display()),
            Self::AlreadyExists(p) => write!(f, "{} already contains a workspace", p.display()),
            Self::LinkFound(p) => write!(f, "{} is a link or not a plain file", p.display()),
            Self::DatabaseDamaged { reason, .. } => write!(f, "folio.db is damaged: {reason}"),
            Self::NoValidVersion => f.write_str("no verified version available"),
            Self::NotFound(id) => write!(f, "{id} not found"),
            Self::AlreadyCancelled(id) => write!(f, "entry {id} is already cancelled"),
            Self::AlreadyImported => f.write_str("this file was imported before"),
            Self::Import(m) => write!(f, "import: {m}"),
            Self::UnsupportedAttachment(why) => write!(f, "unsupported attachment: {why:?}"),
            Self::Export(e) => write!(f, "export: {e}"),
            Self::Invalid(part) => write!(f, "not valid: {part}"),
            Self::Profile(e) => write!(f, "app profile: {e}"),
            Self::DateFormat(format) => write!(f, "date format {format:?}"),
            Self::MirrorUnavailable(p) => write!(f, "second backup location not reachable: {}", p.display()),
            Self::Domain(e) => e.fmt(f),
            Self::Panicked => f.write_str("the job failed unexpectedly"),
            Self::Repo(e) => e.fmt(f),
            Self::Storage(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

/// What went wrong below the use cases, as a code the UI can put into words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Disk,
    Database,
    Damaged,
    VersionDamaged,
    TooNew,
    BadExport,
    ExportTooLarge,
    AppProfile,
}

impl Error {
    pub fn fault(&self) -> Option<Fault> {
        use folio_export::Error as Export;
        use folio_storage::Error as Storage;
        Some(match self {
            Self::Io(_) | Self::Export(Export::Io(_)) | Self::Profile(Export::Io(_)) | Self::Storage(Storage::Io(_)) => Fault::Disk,
            Self::Export(Export::TooLarge) => Fault::ExportTooLarge,
            Self::Export(Export::TooNew) => Fault::TooNew,
            Self::Export(_) | Self::Invalid(_) => Fault::BadExport,
            Self::Profile(_) => Fault::AppProfile,
            Self::DatabaseDamaged { .. } | Self::Storage(Storage::Damaged(_)) => Fault::Damaged,
            Self::Storage(Storage::VersionInvalid(_)) => Fault::VersionDamaged,
            Self::Storage(Storage::SchemaTooNew { .. }) => Fault::TooNew,
            Self::Storage(_) | Self::Repo(RepoError::Backend(_)) => Fault::Database,
            _ => return None,
        })
    }
}

impl From<DomainError> for Error {
    fn from(e: DomainError) -> Self {
        Self::Domain(e)
    }
}
impl From<RepoError> for Error {
    fn from(e: RepoError) -> Self {
        match e {
            RepoError::Closed => Self::Closed,
            RepoError::FileChanged => Self::FileChanged,
            e => Self::Repo(e),
        }
    }
}
impl From<folio_storage::Error> for Error {
    fn from(e: folio_storage::Error) -> Self {
        match e {
            folio_storage::Error::Link(path) => Self::LinkFound(path),
            folio_storage::Error::Repo(e) => e.into(),
            e => Self::Storage(e),
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Result alias for use cases.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Non-fatal findings shown to the user as hints, never as failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The full check after opening found folio.db damaged: go back to a version.
    DatabaseDamaged {
        reason: String,
    },
    AttachmentMissing {
        attachment: Uuid,
        entry: Uuid,
    },
    AttachmentDamaged {
        attachment: Uuid,
        entry: Uuid,
    },
    /// Going back kept a damaged database in the workspace folder; `file` is its name.
    DamagedKept {
        file: String,
    },
    /// Going back could not read where the workspace was backed up to.
    BackupSettingsLost,
    /// A contract's notice deadline is near.
    ContractDeadline {
        recurring: Uuid,
        name: String,
        deadline: time::Date,
    },
}

/// One save of a transaction dialog.
#[derive(Debug)]
pub struct SaveTransaction {
    pub draft: TransactionDraft,
    /// The transaction the draft replaces.
    pub editing: Option<Uuid>,
    /// The recurring item and due date the draft records.
    pub due: Option<(Uuid, Date)>,
    pub add: Vec<NewFile>,
    /// Attachments of the edited transaction.
    pub remove: Vec<Uuid>,
}

/// What a save did: the transaction it wrote, and what takes a recorded due date back.
#[derive(Debug)]
pub struct Saved {
    pub entry: Uuid,
    pub undo: Option<Command>,
}

/// Records or edits a transaction with its attachments, all or nothing.
pub fn save_transaction(workspace: &mut Workspace, save: SaveTransaction) -> Result<Saved> {
    let SaveTransaction { draft, editing, due, add, remove } = save;
    // Blobs go first; one that ends up without a row goes with the next cleanup.
    let added = add.iter().map(|f| store_blob(workspace, &f.name, &f.content)).collect::<Result<Vec<_>>>()?;
    let recorded = due.map(|due| (due, draft.clone()));
    let (entry, before) = entry::save(workspace, draft, editing, due, &added, &remove)?;
    // With files on it the recording cannot be taken back, so that is not offered.
    let undo = match (recorded, before) {
        (Some(((id, due), draft)), Some(before)) if added.is_empty() => {
            Some(Command::Unsettle { id, due, before, recorded: Some((entry, Box::new(draft))) })
        }
        _ => None,
    };
    if !added.is_empty() || !remove.is_empty() {
        version_of_files(workspace);
    }
    Ok(Saved { entry, undo })
}

/// A version, and with it a backup, after attachments came or went. The change is made by then, so
/// a failure here does not fail it; the next version reports what is wrong.
fn version_of_files(workspace: &mut Workspace) {
    let _ = save_version(workspace, Reason::Auto);
}

mod attachment;
mod copies;
mod workspace;
pub use attachment::{AttachmentRefusal, NewFile, attachments, check_attachment_file, check_workspace, open_attachment};
use attachment::{attachment_type, plain_name, store_blob};
pub use workspace::{
    Workspace, close_workspace, create_workspace, full_check_notices, kept_database, load_workspace, open_workspace, restore_version,
    save_version, version_info,
};
use workspace::{replace_database, safety_version};
mod source;
#[cfg(test)]
mod testing;
pub use source::{Imported, SourceInfo, SourceKind, check_source, import_workspace};
mod entry;
mod exchange;
mod export;
mod goal;
mod import;
pub mod jobs;
mod list;
mod overview;
mod profile;
mod recurring;
mod search;
mod undo;
mod worth;
pub use copies::{
    BACKUP_KEEP_DEFAULT, BackupFrequency, BackupSettings, backup_list, backup_mirror, backup_settings, catch_up_backup, check_backup,
    check_version, restore_backup, roll_back_to_version, save_backup, set_backup_mirror, set_backup_settings, version_list,
};
pub use entry::{
    Look, TransactionDraft, account_balances, accounts, cancel_entry, categories, create_account, create_categories, create_category,
    delete_entry, edit_account, edit_category, set_account_archived, set_balance, set_category_archived,
};
pub use exchange::in_main;
pub use export::{export_transactions_csv, export_workspace, transaction_lines, write_report_csv};
pub use folio_core::worth::DayWorth;
pub use folio_export::archive::{CsvStyle, ReportCell, ReportTable};
pub use folio_export::cards::Card;
pub use folio_export::profile::{AppProfile, Settings};
pub use folio_storage::version::{Reason, Version as VersionInfo};
pub use folio_storage::{CategoryCount, CategorySum, DaySum, ImportSummary, ListRow};
pub use goal::{delete_goal, goals, save_goal};
pub use import::{
    Closing, Preview, account_in_file, bank_profiles, delete_bank_profile, detect_columns, global_rules, import_runs, preview_import,
    read_records, rule_matches, rule_test, sample_rows, save_bank_profile, save_global_rules,
};
pub use list::{
    Behind, CategoryFilter, Detail, ListFilter, Payee, budget_suggestion, category_counts, category_expenses, category_income,
    category_spending, goal_savings, import_history, largest_expenses, monthly_expenses, records_behind, same_payee, top_payees,
    transaction_days, transaction_detail, transaction_page,
};
pub use overview::{overview_cards, set_overview_cards};
pub use profile::{OWN_CARDS, Parts, export_app_profile, import_app_profile, read_app_profile, write_app_profile};
pub use recurring::{
    COVER_DAYS, Cover, Hints, Ticked, account_cover, contract_reminders, delete_recurring, due_draft, due_transaction, recurring,
    reserve_accounts, save_recurring, set_reserve_account, subscription_hints, ticked_off, today,
};
pub use search::{Hits, name_matches, search};
pub use undo::{Command, budgets, payee_rule, uncancel_command};
pub use worth::{
    FirstValue, NetWorth, OLD_VALUE, Worth, account_values, create_valued_account, edit_valued_account, main_currency, net_worth, rates,
    save_downloaded_rates, set_main_currency, valuations, value_history, wanted_rates,
};

/// Deletes an account with all its entries and their attachments after a safety version;
/// returns the entry count.
pub fn delete_account(workspace: &mut Workspace, id: Uuid) -> Result<usize> {
    safety_version(workspace, Reason::AccountDelete)?;
    entry::delete_account(workspace, id)
}

/// Deletes a category and its sub-categories after a safety version; returns how many lines lost theirs.
pub fn delete_category(workspace: &mut Workspace, id: Uuid) -> Result<usize> {
    safety_version(workspace, Reason::CategoryDelete)?;
    entry::delete_category(workspace, id)
}

/// Deletes one attachment; the entry stays as it is and its id is returned.
pub fn delete_attachment(workspace: &mut Workspace, id: Uuid) -> Result<Uuid> {
    let entry = workspace.transaction(|tx| -> Result<Uuid> {
        let found = tx.attachments()?.into_iter().find(|r| r.id == id).ok_or(Error::NotFound(id))?;
        tx.delete_attachment(id)?;
        Ok(found.entry_id)
    })?;
    version_of_files(workspace);
    Ok(entry)
}

/// Runs an undo or redo command and returns its inverse. A category merge gets a safety
/// version first.
pub fn run_command(workspace: &mut Workspace, command: &Command) -> Result<Command> {
    if matches!(command, Command::Merge { .. }) {
        safety_version(workspace, Reason::CategoryMerge)?;
    }
    command.run(workspace)
}

/// Rolls back an import run with its attachment files after a safety version; returns the
/// entry count.
pub fn roll_back_import(workspace: &mut Workspace, run_id: Uuid) -> Result<usize> {
    safety_version(workspace, Reason::ImportRollback)?;
    import::roll_back_import(workspace, run_id)
}

/// Imports the chosen rows of a statement after a safety version.
pub fn import_statement(workspace: &mut Workspace, account_id: Uuid, profile_id: Uuid, preview: &Preview) -> Result<usize> {
    safety_version(workspace, Reason::Import)?;
    import::import_statement(workspace, account_id, profile_id, preview)
}

pub use folio_fs::write_atomic;
/// Returned by [`open_attachment`]; re-exported so the app needs no storage dependency.
pub use folio_storage::AttachmentIssue;
