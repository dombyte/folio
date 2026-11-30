// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Persistence for one workspace: SQLite database, migrations, local versions, attachment
//! files. Implements the repository ports from `folio-core`; knows no use cases.
//!
//! On-disk layout:
//! ```text
//! <workspace>/folio.db  blobs/ab/<name>  versions/  lock
//! ```

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use folio_core::ports::RepoError;
use folio_fs::sha256_hex;

pub mod backup;
pub mod blob;
mod db;
mod list;
mod repos;
mod schema;
pub mod version;

pub use db::{Checker, Db, Tx};
pub use list::{Categories, CategoryCount, CategorySum, DaySum, ImportSummary, ListRow, Selection};
pub use rusqlite::InterruptHandle;

/// Storage errors.
#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(io::Error),
    Repo(RepoError),
    /// folio.db is missing, unreadable or fails the integrity check.
    Damaged(String),
    /// The database was written by a newer app version.
    SchemaTooNew {
        found: i64,
        supported: i64,
    },
    /// A version failed its checksum or integrity check.
    VersionInvalid(PathBuf),
    /// A link, pipe or similar where only plain files and folders belong.
    Link(PathBuf),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "database error: {e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Repo(e) => write!(f, "{e}"),
            Self::Damaged(m) => write!(f, "database damaged: {m}"),
            Self::SchemaTooNew { found, supported } => write!(f, "schema version {found} is newer than supported {supported}"),
            Self::VersionInvalid(p) => write!(f, "version {} failed verification", p.display()),
            Self::Link(p) => write!(f, "{} is a link or not a plain file", p.display()),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<RepoError> for Error {
    fn from(e: RepoError) -> Self {
        Self::Repo(e)
    }
}

/// Paths inside one workspace folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn db(&self) -> PathBuf {
        self.root.join("folio.db")
    }
    pub fn blobs(&self) -> PathBuf {
        self.root.join("blobs")
    }
    /// Local versions of folio.db; not a backup.
    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }
    /// Lock file preventing two app instances on one workspace.
    pub fn lock_file(&self) -> PathBuf {
        self.root.join("lock")
    }
    pub fn create_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(self.blobs())?;
        fs::create_dir_all(self.versions())
    }
}

/// A folder itself, not a link to one. Nothing Folio writes is a link, so a link was planted.
pub fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// A file itself: not a link, a pipe or a device.
pub fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Refuses a workspace or backup folder with a link, pipe or device where Folio reads, writes and
/// deletes: following one would reach files outside the folder. Real folders that a NAS or sync
/// tool adds are fine.
pub fn check_links(layout: &Layout) -> Result<(), Error> {
    let db = layout.db();
    for file in [db.with_extension("db-wal"), db.with_extension("db-shm"), db, layout.lock_file()] {
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            // A pipe would hang the open, a link reaches outside the folder.
            Ok(m) if !m.is_file() => return Err(Error::Link(file)),
            Ok(_) => {}
        }
    }
    let mut todo = vec![layout.blobs(), layout.versions(), layout.root().join("snapshots")];
    while let Some(dir) = todo.pop() {
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(m) if !m.is_dir() => return Err(Error::Link(dir)),
            Ok(_) => {}
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                todo.push(entry.path());
            } else if !kind.is_file() {
                return Err(Error::Link(entry.path()));
            }
        }
    }
    Ok(())
}

/// Owner-only access, as far as it goes: some file systems (FAT sticks, network shares) store no
/// Unix modes and refuse the change, which must not stop a workspace from opening.
pub fn private(path: &Path, mode: u32) {
    #[cfg(unix)]
    let _ = fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// Why an attachment cannot be opened. The entry stays valid either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentIssue {
    Missing,
    Damaged,
}

#[cfg(test)]
mod tests;
