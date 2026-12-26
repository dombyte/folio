// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Repository ports. `storage` implements them; `workflow` drives them inside transactions.

use std::error::Error;
use std::fmt;

use uuid::Uuid;

use crate::budget::Budget;
use crate::goal::SavingsGoal;
use crate::import::{BankProfile, ImportRule, ImportRun};
use crate::model::{Account, Attachment, Category, Currency, Entry, Posting};
use crate::recurring::Recurring;
use crate::worth::{Rate, Valuation};

/// Failure of a repository backend.
#[derive(Debug)]
pub enum RepoError {
    /// The workspace is closed; no data access.
    Closed,
    /// A uniqueness or foreign-key rule rejected the write.
    Conflict(String),
    /// The database file was deleted, emptied or replaced while the workspace was open.
    FileChanged,
    /// Any other backend failure.
    Backend(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for RepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("workspace is closed"),
            Self::FileChanged => f.write_str("folio.db was removed or replaced while open"),
            Self::Conflict(m) => write!(f, "conflict: {m}"),
            Self::Backend(e) => write!(f, "storage backend: {e}"),
        }
    }
}

impl Error for RepoError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

/// Result alias for repository calls.
pub type RepoResult<T> = Result<T, RepoError>;

/// Accounts (Konten). Name, type, opening balance, the archived flag and the bank profile change;
/// id and currency never do.
pub trait AccountRepository {
    fn insert_account(&mut self, account: &Account) -> RepoResult<()>;
    fn update_account(&mut self, account: &Account) -> RepoResult<()>;
    fn account(&mut self, id: Uuid) -> RepoResult<Option<Account>>;
    fn accounts(&mut self) -> RepoResult<Vec<Account>>;
    /// Removes the account row; its entries must be gone already.
    fn delete_account(&mut self, id: Uuid) -> RepoResult<()>;
}

/// Categories (Kategorien). Mutable: name, colour and the archived flag change.
pub trait CategoryRepository {
    fn insert_category(&mut self, category: &Category) -> RepoResult<()>;
    /// Replaces name, colour, archived flag and parent.
    fn update_category(&mut self, category: &Category) -> RepoResult<()>;
    fn category(&mut self, id: Uuid) -> RepoResult<Option<Category>>;
    /// All categories, archived ones included.
    fn categories(&mut self) -> RepoResult<Vec<Category>>;
    /// Removes the category row; nothing may reference it any more.
    fn delete_category(&mut self, id: Uuid) -> RepoResult<()>;
}

/// One line that names a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CategoryUse {
    pub entry_id: Uuid,
    /// The line's position in the entry.
    pub position: u32,
}

/// Entries. Immutable except that a deleted category is unassigned; an entry
/// is either reversed or deleted as a whole, never edited.
pub trait EntryRepository {
    fn insert_entry(&mut self, entry: &Entry) -> RepoResult<()>;
    fn entry(&mut self, id: Uuid) -> RepoResult<Option<Entry>>;
    /// Every entry, by id; only for reading the whole workspace.
    fn all_entries(&mut self) -> RepoResult<Vec<Entry>>;
    /// All entries of a thread, by date.
    fn thread(&mut self, thread: Uuid) -> RepoResult<Vec<Entry>>;
    /// Every entry of every thread that has a line on the account.
    fn account_threads(&mut self, account_id: Uuid) -> RepoResult<Vec<Entry>>;
    /// The id of the reversal that reverses `id`, if any.
    fn cancelled_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>>;
    /// The entry an edit put in place of `id`, if any.
    fn replaced_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>>;
    /// The postings of an account, ordered by date.
    fn postings_of(&mut self, account_id: Uuid) -> RepoResult<Vec<Posting>>;
    /// Sum of every quantity in the account, reversals and old versions included; 0 without any.
    fn amount_total(&mut self, account_id: Uuid) -> RepoResult<i64>;
    /// [`Self::amount_total`] of the quantities dated `until` or before.
    fn amount_until(&mut self, account_id: Uuid, until: time::Date) -> RepoResult<i64>;
    /// What moved in each account on each day up to `until`, by account and then date.
    fn account_days(&mut self, until: time::Date) -> RepoResult<Vec<(Uuid, time::Date, i64)>>;
    /// Removes one entry. Its attachments and any reversal of it must be gone already.
    fn delete_entry(&mut self, id: Uuid) -> RepoResult<()>;
    /// Removes the category from every line in `category_id`; returns how many.
    fn unassign_category(&mut self, category_id: Uuid) -> RepoResult<usize>;
    /// The lines in exactly this category.
    fn entries_in_category(&mut self, category_id: Uuid) -> RepoResult<Vec<CategoryUse>>;
    /// Moves one line to another category: the only change an entry allows.
    fn set_entry_category(&mut self, at: CategoryUse, category_id: Option<Uuid>) -> RepoResult<()>;
}

/// Attachment metadata. The file itself is handled outside the transaction.
pub trait AttachmentRepository {
    fn insert_attachment(&mut self, attachment: &Attachment) -> RepoResult<()>;
    fn attachments(&mut self) -> RepoResult<Vec<Attachment>>;
    fn delete_attachment(&mut self, id: Uuid) -> RepoResult<()>;
    /// Hangs every attachment of the entry `from` on the entry `to`.
    fn move_attachments(&mut self, from: Uuid, to: Uuid) -> RepoResult<()>;
}

/// Bank profiles, their rules and the import history.
pub trait ImportRepository {
    /// All profiles, ordered by name.
    fn bank_profiles(&mut self) -> RepoResult<Vec<BankProfile>>;
    /// Inserts or replaces the profile with this id.
    fn save_bank_profile(&mut self, profile: &BankProfile) -> RepoResult<()>;
    /// Removes the profile with its rules; accounts and import runs forget it.
    fn delete_bank_profile(&mut self, id: Uuid) -> RepoResult<()>;
    /// The rules of a profile by position; `None` gives the global rules.
    fn import_rules(&mut self, profile_id: Option<Uuid>) -> RepoResult<Vec<ImportRule>>;
    /// Replaces all rules of one profile.
    fn replace_import_rules(&mut self, profile_id: Option<Uuid>, rules: &[ImportRule]) -> RepoResult<()>;
    /// The import keys on the account, without those of versions an edit replaced.
    fn import_keys(&mut self, account_id: Uuid) -> RepoResult<Vec<String>>;
    /// Date and amount of the live transfers an import recorded whose side on this account has no
    /// key: the other account's file made them.
    fn transfer_halves(&mut self, account_id: Uuid) -> RepoResult<Vec<(time::Date, i64)>>;
    /// Whether a file with this SHA-256 was imported before.
    fn file_imported(&mut self, file_hash: &str) -> RepoResult<bool>;
    /// Records an import run before its entries; the file hash is unique.
    fn insert_import_run(&mut self, run: &ImportRun) -> RepoResult<()>;
    /// All runs, newest first.
    fn import_runs(&mut self) -> RepoResult<Vec<ImportRun>>;
    /// Entries that point to the run (all versions).
    fn entries_of_run(&mut self, run_id: Uuid) -> RepoResult<Vec<Entry>>;
    /// Removes the run; no entry may point to it any more. The file can be imported again.
    fn delete_import_run(&mut self, run_id: Uuid) -> RepoResult<()>;
}

/// Budgets: one row per change, unique per category and month.
pub trait BudgetRepository {
    fn budgets(&mut self) -> RepoResult<Vec<Budget>>;
    /// Inserts the row, replacing the one of the same category and month.
    fn save_budget(&mut self, budget: &Budget) -> RepoResult<()>;
    /// Removes the row of this category and month, if any.
    fn delete_budget(&mut self, category_id: Uuid, valid_from: time::Date) -> RepoResult<()>;
}

/// What investments and assets were worth, one per account and day.
pub trait ValuationRepository {
    /// All, by account and then date.
    fn valuations(&mut self) -> RepoResult<Vec<Valuation>>;
    /// Inserts the value, replacing the one of the same account and day.
    fn save_valuation(&mut self, valuation: &Valuation) -> RepoResult<()>;
    fn delete_valuation(&mut self, account_id: Uuid, date: time::Date) -> RepoResult<()>;
}

/// Exchange rates against the euro, one per currency and day.
pub trait RateRepository {
    /// All, by currency and then date.
    fn rates(&mut self) -> RepoResult<Vec<Rate>>;
    /// Inserts or replaces the rate of this currency and day; a downloaded one never replaces one by hand.
    fn save_rate(&mut self, rate: &Rate) -> RepoResult<()>;
    fn delete_rate(&mut self, currency: Currency, date: time::Date) -> RepoResult<()>;
}

/// Savings goals.
pub trait GoalRepository {
    /// All goals, ordered by name.
    fn goals(&mut self) -> RepoResult<Vec<SavingsGoal>>;
    /// Inserts or replaces the goal with this id.
    fn save_goal(&mut self, goal: &SavingsGoal) -> RepoResult<()>;
    fn delete_goal(&mut self, id: Uuid) -> RepoResult<()>;
}

/// Recurring entries with their contract terms.
pub trait RecurringRepository {
    /// All, ordered by description.
    fn recurring(&mut self) -> RepoResult<Vec<Recurring>>;
    /// Inserts or replaces the recurring entry with this id, contract terms included.
    fn save_recurring(&mut self, recurring: &Recurring) -> RepoResult<()>;
    fn delete_recurring(&mut self, id: Uuid) -> RepoResult<()>;
}

/// Settings kept in the workspace, as text by key.
pub trait SettingRepository {
    /// Every workspace setting.
    fn settings(&mut self) -> RepoResult<Vec<(String, String)>>;
    fn read_setting(&mut self, key: &str) -> RepoResult<Option<String>>;
    fn write_setting(&mut self, key: &str, value: &str) -> RepoResult<()>;
    fn delete_setting(&mut self, key: &str) -> RepoResult<()>;
}

/// Everything a use case may touch inside one transaction.
pub trait Ledger:
    AccountRepository
    + EntryRepository
    + CategoryRepository
    + AttachmentRepository
    + ImportRepository
    + BudgetRepository
    + GoalRepository
    + RecurringRepository
    + SettingRepository
    + ValuationRepository
    + RateRepository
{
}
impl<
    T: AccountRepository
        + EntryRepository
        + CategoryRepository
        + AttachmentRepository
        + ImportRepository
        + BudgetRepository
        + GoalRepository
        + RecurringRepository
        + SettingRepository
        + ValuationRepository
        + RateRepository,
> Ledger for T
{
}

/// Opens transactions. The transaction boundary is chosen by the caller (workflow), never by storage.
pub trait UnitOfWork {
    type Tx<'a>: Ledger
    where
        Self: 'a;

    /// Runs `f` in one transaction: commit on `Ok`, roll back on `Err`.
    fn transaction<R, E: From<RepoError>>(&mut self, f: impl FnOnce(&mut Self::Tx<'_>) -> Result<R, E>) -> Result<R, E>;
}
