// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! SQLite connection, migrations and port implementations.

use folio_core::ports::{RepoError, UnitOfWork};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior};
use std::path::Path;
use std::sync::OnceLock;
use uuid::Uuid;

use crate::schema::MIGRATIONS;
use crate::{Error, Layout, version};

/// Every connection is opened here. SQLite registers the page checksums after it already counts as
/// initialised and outside its lock, so the first connection finishes that before any other opens.
pub(crate) fn connect(path: impl AsRef<Path>, flags: OpenFlags) -> rusqlite::Result<Connection> {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| drop(Connection::open_in_memory()));
    Connection::open_with_flags(path, flags)
}

/// An open workspace database.
#[derive(Debug)]
pub struct Db {
    pub(crate) conn: Connection,
    /// `total_changes` when the last version was written; tells whether a new one is due.
    pub(crate) versioned_changes: std::cell::Cell<u64>,
    path: std::path::PathBuf,
    /// Which file was opened; see [`Db::check_file`].
    file: Option<(u64, u64)>,
    rescued: std::cell::Cell<bool>,
}

impl Db {
    /// Creates a new folio.db; fails if one already exists.
    pub fn create(layout: &Layout) -> Result<Self, Error> {
        if layout.db().exists() {
            return Err(Error::Damaged("folio.db already exists".into()));
        }
        // Owner-only before SQLite opens it: the -wal and -shm files take the database's mode.
        std::fs::File::create_new(layout.db())?;
        crate::private(&layout.db(), 0o600);
        let db = Self::open_with(layout, OpenFlags::default(), MIGRATIONS)?;
        // There are pages now: a build without the checksum hook fails here, not after data was entered.
        check_checksums(&db.conn)?;
        Ok(db)
    }

    /// Opens an existing folio.db: integrity check, then pending migrations, each run
    /// after a version of the old state.
    pub fn open(layout: &Layout) -> Result<Self, Error> {
        if !layout.db().exists() {
            return Err(Error::Damaged("folio.db is missing".into()));
        }
        // SQLite takes an empty file for a new database; here it is one that lost its content.
        if std::fs::metadata(layout.db())?.len() == 0 {
            return Err(Error::Damaged("folio.db is empty".into()));
        }
        Self::open_with(layout, OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE, MIGRATIONS)
    }

    pub(crate) fn open_with(layout: &Layout, flags: OpenFlags, migrations: &[&str]) -> Result<Self, Error> {
        let conn = connect(layout.db(), flags)?;
        conn.execute_batch(&format!("PRAGMA page_size = {PAGE_SIZE};"))?;
        check_integrity(&conn)?;
        // Before anything is written: a planted trigger would run.
        version::check_schema(&conn)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL; PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON; PRAGMA busy_timeout = 5000;")?;
        migrate(&conn, layout, migrations)?;
        let path = layout.db();
        let file = file_id(&path);
        let db = Self { conn, versioned_changes: std::cell::Cell::new(0), path, file, rescued: std::cell::Cell::new(false) };
        // Changes without a version (the last session crashed) still want one; opening alone does not.
        let unversioned = db.setting(UNVERSIONED)?.is_some();
        db.versioned_changes.set(if unversioned { u64::MAX } else { db.conn.total_changes() });
        Ok(db)
    }

    /// The WAL belongs to the file that was opened. Replayed onto one that took its place (a sync
    /// tool), it would mix the two, so it is moved out of the way.
    fn unpair_wal(&self) {
        if file_id(&self.path).is_some_and(|now| Some(now) != self.file) {
            let wal = self.path.with_extension("db-wal");
            let _ = std::fs::rename(&wal, self.path.with_extension(format!("db-wal.{}", Uuid::now_v7())));
        }
    }

    /// Refuses every transaction once folio.db was deleted, emptied or swapped under the open workspace:
    /// writes would go nowhere. What the connection still reads is saved as a version first.
    pub(crate) fn check_file(&self) -> Result<(), RepoError> {
        if file_id(&self.path) == self.file {
            return Ok(());
        }
        if let Some(root) = self.path.parent()
            && !self.rescued.replace(true)
        {
            let layout = Layout::new(root);
            if let Ok(copy) = self.save_version_unrotated(&layout, version::Reason::Auto)
                && version::verify_version(&copy).is_err()
            {
                let _ = version::remove(&copy);
            }
        }
        self.unpair_wal();
        Err(RepoError::FileChanged)
    }

    /// The names of all tables, sorted.
    pub fn tables(&self) -> Result<Vec<String>, Error> {
        let mut stmt = self.conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
        let names = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(names)
    }

    /// Current schema version.
    pub fn schema_version(&self) -> Result<i64, Error> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// A workspace setting (`setting` table), e.g. the second backup location.
    pub fn setting(&self, key: &str) -> Result<Option<String>, Error> {
        Ok(self.conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    /// Sets or, with `None`, removes a workspace setting. It counts as a change that wants a version.
    pub fn set_setting(&self, key: &str, value: Option<&str>) -> Result<(), Error> {
        if key != UNVERSIONED {
            // Not for the marker: `check_file` saves a version, which clears it through here.
            self.check_file().map_err(Error::Repo)?;
            self.conn.execute("INSERT OR IGNORE INTO setting (key, value) VALUES (?1, '1')", [UNVERSIONED])?;
        }
        match value {
            Some(v) => self
                .conn
                .execute("INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2", [key, v])?,
            None => self.conn.execute("DELETE FROM setting WHERE key = ?1", [key])?,
        };
        Ok(())
    }

    /// The settings `keys` of the database file at `path`, which may be too damaged to open.
    pub fn settings_of(path: &Path, keys: &[&str]) -> Result<Vec<Option<String>>, Error> {
        let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        // A planted view in place of the table would run, or never end.
        version::check_schema(&conn)?;
        let read = |key: &&str| conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0)).optional();
        Ok(keys.iter().map(read).collect::<Result<_, _>>()?)
    }

    /// A second, read-only connection for the full check after opening: it reads a
    /// snapshot of the database while this connection goes on writing (WAL).
    pub fn checker(layout: &Layout) -> Result<Checker, Error> {
        let conn = connect(layout.db(), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.execute_batch(&format!("PRAGMA cache_size = -{CACHE_KIB}; PRAGMA query_only = ON;"))?;
        Ok(Checker { conn })
    }
}

/// Before the connection closes: a swapped file is noticed even if nothing was done since.
impl Drop for Db {
    fn drop(&mut self) {
        self.unpair_wal();
    }
}

/// Identifies the file at `path`; `None` if it is gone or empty. Windows does not let an open
/// database be deleted or replaced, so only emptying shows there.
fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.len() > 0)?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let id = {
        let _ = meta;
        (0, 0)
    };
    Some(id)
}

/// Setting that says the database changed since the newest version.
pub(crate) const UNVERSIONED: &str = "unversioned";

/// The read-only connection of the full check, made by [`Db::checker`]. Owned by the thread that
/// runs it; [`Checker::interrupt_handle`] stops it when the workspace closes.
#[derive(Debug)]
pub struct Checker {
    conn: Connection,
}

impl Checker {
    /// Stops a running check from another thread; the check then fails with an interrupt.
    pub fn interrupt_handle(&self) -> rusqlite::InterruptHandle {
        self.conn.get_interrupt_handle()
    }

    /// Everything the quick check on opening leaves out: every index against its table.
    /// Free pages hold no data and are not read; see `Db::copy_to`. `Some` says why the database
    /// counts as damaged.
    pub fn run(&self) -> Result<Option<String>, Error> {
        match full_check(&self.conn) {
            Ok(()) => Ok(None),
            Err(Error::Damaged(reason)) => Ok(Some(reason)),
            Err(e) => Err(e),
        }
    }
}

/// Page cache of the full check in KiB. The integrity check walks every index against its
/// table and rereads pages a small cache let go: at 1M entries in scattered order it took 36 s with
/// 8 MiB and 13 s with 64 MiB (more did not help; `open_checks_at_scale`).
const CACHE_KIB: u32 = 65_536;

/// Page cache of an open workspace in KiB. The quick check fills it and it stays filled until close, so
/// it is kept small: 64 MiB held up to 57 MiB more at 250k entries and saved 40 ms of opening.
pub(crate) const SESSION_CACHE_KIB: u32 = 8_192;

/// Part of the file format. 16 KiB instead of 4 KiB: the checks were 12 to 16 % faster at 1M entries.
pub(crate) const PAGE_SIZE: u32 = 16_384;

/// The check on opening: SQLite's quick check reads every table and
/// index page, and every page read is compared with its checksum, so broken pages are found (not
/// deliberate changes); how indexes match their tables is left to [`full_check`], run after opening.
pub(crate) fn check_integrity(conn: &Connection) -> Result<(), Error> {
    let damaged = |e: rusqlite::Error| Error::Damaged(e.to_string());
    conn.execute_batch(&format!("PRAGMA cache_size = -{SESSION_CACHE_KIB}")).map_err(damaged)?;
    check_checksums(conn)?;
    let result: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0)).map_err(damaged)?;
    if result == "ok" { Ok(()) } else { Err(Error::Damaged(result)) }
}

/// SQLite's full structure check, then whether the entries add up. Any failure means "damaged". For
/// versions before they are used, and after opening in the background.
pub(crate) fn full_check(conn: &Connection) -> Result<(), Error> {
    let damaged = |e: rusqlite::Error| match e.sqlite_error_code() {
        Some(ErrorCode::OperationInterrupted) => Error::Sqlite(e),
        _ => Error::Damaged(e.to_string()),
    };
    conn.execute_batch(&format!("PRAGMA cache_size = -{CACHE_KIB}")).map_err(damaged)?;
    check_checksums(conn)?;
    let result: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(damaged)?;
    if result != "ok" {
        return Err(Error::Damaged(result));
    }
    // A newer schema is unknown here and was not compared: nothing reads its tables.
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(damaged)?;
    if usize::try_from(version).is_ok_and(|v| v > crate::schema::MIGRATIONS.len()) {
        return Ok(());
    }
    // What a checksum cannot know: whether the values make sense together.
    for (sql, what) in [(UNBALANCED, "an entry does not add up to zero"), (DRIFTED, "a line differs from its entry")] {
        let found = conn.prepare(sql).and_then(|mut s| s.exists([])).map_err(damaged)?;
        if found {
            return Err(Error::Damaged(what.into()));
        }
    }
    Ok(())
}

const UNBALANCED: &str = "SELECT 1 FROM line GROUP BY entry_id HAVING sum(value) <> 0 OR count(*) < 2 LIMIT 1";
const DRIFTED: &str = "SELECT 1 FROM line l JOIN entry e ON e.id = l.entry_id WHERE l.date <> e.date OR l.currency <> coalesce((SELECT currency FROM account WHERE id = l.account_id), e.currency) LIMIT 1";

/// Page checksums are switched on by one header byte (8 reserved bytes per page). A database
/// without it is damaged or not Folio's; a new, still empty one has no page to tell.
fn check_checksums(conn: &Connection) -> Result<(), Error> {
    let damaged = |e: rusqlite::Error| Error::Damaged(e.to_string());
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0)).map_err(damaged)?;
    let on: Option<String> = conn.query_row("PRAGMA checksum_verification", [], |r| r.get(0)).optional().map_err(damaged)?;
    if pages == 0 || on.as_deref() == Some("1") { Ok(()) } else { Err(Error::Damaged("page checksums are off".into())) }
}

fn migrate(conn: &Connection, layout: &Layout, migrations: &[&str]) -> Result<(), Error> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let supported = i64::try_from(migrations.len()).unwrap_or(i64::MAX);
    if current > supported {
        return Err(Error::SchemaTooNew { found: current, supported });
    }
    for (from, sql) in (current..).zip(migrations.iter().skip(usize::try_from(current).unwrap_or(usize::MAX))) {
        // One version of the existing data; later steps of the same run hold nothing new.
        if from > 0 && from == current {
            version::write_version(conn, layout, version::Reason::Migration)?;
        }
        conn.execute_batch(&format!("BEGIN IMMEDIATE; {sql} PRAGMA user_version = {}; COMMIT", from + 1)).inspect_err(|_| {
            let _ = conn.execute_batch("ROLLBACK");
        })?;
    }
    Ok(())
}

/// One open transaction; implements the repository ports.
#[derive(Debug)]
pub struct Tx<'a> {
    pub(crate) tx: rusqlite::Transaction<'a>,
}

impl UnitOfWork for Db {
    type Tx<'a> = Tx<'a>;

    fn transaction<R, E: From<RepoError>>(&mut self, f: impl FnOnce(&mut Tx<'_>) -> Result<R, E>) -> Result<R, E> {
        self.check_file()?;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(repo)?;
        // References are checked at commit: rows may go in or out in any order. Ids follow the clock,
        // so a clock that was ahead can leave an original with a later id than its edit.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON").map_err(repo)?;
        let before = tx.total_changes();
        let mut tx = Tx { tx };
        let result = f(&mut tx)?; // dropping `tx` on error rolls back
        if tx.tx.total_changes() != before {
            tx.tx.execute("INSERT OR IGNORE INTO setting (key, value) VALUES (?1, '1')", [UNVERSIONED]).map_err(repo)?;
        }
        tx.tx.commit().map_err(repo)?;
        Ok(result)
    }
}

pub(crate) fn repo(e: rusqlite::Error) -> RepoError {
    match e.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => RepoError::Conflict(e.to_string()),
        _ => RepoError::Backend(Box::new(e)),
    }
}
