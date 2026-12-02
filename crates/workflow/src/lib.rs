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
    /// A contract's notice deadline is near.
    ContractDeadline {
        recurring: Uuid,
        name: String,
        deadline: time::Date,
    },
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
use attachment::{attachment_type, store_blob};
pub use copies::{
    BACKUP_KEEP_DEFAULT, BackupFrequency, BackupSettings, VersionInfo, backup_list, backup_mirror, backup_settings, check_backup,
    restore_backup, roll_back_to_version, save_backup, set_backup_mirror, set_backup_settings, version_list,
};
pub use folio_export::archive::{CsvStyle, ReportCell, ReportTable};
pub use folio_export::cards::Card;
pub use folio_export::profile::{AppProfile, Settings};
pub use folio_storage::version::Reason;
pub use folio_storage::{CategoryCount, CategorySum, DaySum, ImportSummary, ListRow};
pub use workspace::{
    Workspace, close_workspace, create_workspace, full_check_notices, kept_database, load_workspace, open_workspace, restore_version,
    save_version, version_info,
};
use workspace::{replace_database, safety_version};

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

pub use folio_fs::write_atomic;
/// Returned by [`open_attachment`]; re-exported so the app needs no storage dependency.
pub use folio_storage::AttachmentIssue;
