// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Local versions: copies of folio.db through the SQLite backup API in
//! `versions/`, named `<uuidv7>-<reason>.db`, each with a `.sha256` sidecar. They are a way back
//! inside the workspace, not a backup: backups are the workspace copies at a second location.
//!
//! A version is written only when the database changed since the last one. Retention: the newest
//! 7 of the last 24 hours, the newest per day of the last 7 days, and always the newest overall.
//! A safety version before a risky step stays for 24 hours whatever else is written.
//! Versions copy the database only; a blob stays while the database or a kept version names it.

use crate::db::connect;
use folio_core::text_enum;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use folio_fs::{sync_dir, write_atomic};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::{SESSION_CACHE_KIB, full_check};
use crate::schema::MIGRATIONS;
use crate::{Db, Error, Layout, blob};

/// A version dated further ahead than this was written while the clock was wrong.
/// A day covers a hardware clock kept in local time.
pub const CLOCK_SLACK: Duration = DAY;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Versions kept from the last 24 hours.
pub const KEEP_LAST_DAY: usize = 7;
/// Days that keep their newest version.
pub const KEEP_DAYS: u64 = 7;

/// Why a version was written; part of its file name and shown in the version list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Idle maintenance or closing.
    Auto,
    /// "Save a version now" in the settings.
    Manual,
    /// Safety versions before a risky step.
    Import,
    ImportRollback,
    CategoryMerge,
    CategoryDelete,
    AccountDelete,
    Restore,
    /// Before a schema migration.
    Migration,
}

text_enum!(Reason {
    Auto => "auto",
    Manual => "manual",
    Import => "import",
    ImportRollback => "import-rollback",
    CategoryMerge => "category-merge",
    CategoryDelete => "category-delete",
    AccountDelete => "account-delete",
    Restore => "restore",
    Migration => "migration",
});

/// One version file, parsed from its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub path: PathBuf,
    pub created: SystemTime,
    pub reason: Reason,
}

impl Db {
    /// Whether anything was written since the last version (or since opening).
    pub fn changed_since_version(&self) -> bool {
        self.conn.total_changes() != self.versioned_changes.get()
    }

    /// Writes a version and applies the retention. A `Reason::Auto` one only if the database changed since
    /// the last version (`None` otherwise): a safety version must exist itself to be kept.
    pub fn save_version(&self, layout: &Layout, reason: Reason) -> Result<Option<PathBuf>, Error> {
        if reason == Reason::Auto && !self.changed_since_version() {
            return Ok(None);
        }
        // The cleanup below knows only the open database's attachments, not a replaced one's.
        self.check_file().map_err(Error::Repo)?;
        let path = self.save_version_unrotated(layout, reason)?;
        rotate(layout, SystemTime::now())?;
        sweep_blobs(layout, &versions(layout)?, blob_names(&self.conn)?)?;
        Ok(Some(path))
    }

    /// A version without rotation and whether or not anything changed: before a restore, the
    /// chosen (maybe oldest) version must not be rotated away. The next version rotates again.
    pub fn save_version_unrotated(&self, layout: &Layout, reason: Reason) -> Result<PathBuf, Error> {
        let path = new_path(&layout.versions(), reason)?;
        self.copy_to(&path)?;
        self.set_setting(crate::db::UNVERSIONED, None)?;
        self.versioned_changes.set(self.conn.total_changes());
        Ok(path)
    }

    /// A copy with its checksum, as a version has one. The backup copy reads every page, also free ones no check reads. A broken free page would
    /// stop every version, so a database that is otherwise sound is rewritten without it.
    pub(crate) fn copy_to(&self, dest: &Path) -> Result<(), Error> {
        let failed = match write_copy(&self.conn, dest) {
            Err(Error::Sqlite(e)) if e.sqlite_error().is_some_and(|c| c.extended_code.get() == rusqlite::ffi::SQLITE_IOERR_DATA) => e,
            done => return done,
        };
        let sound = full_check(&self.conn).is_ok();
        self.conn.execute_batch(&format!("PRAGMA cache_size = -{SESSION_CACHE_KIB}"))?;
        if !sound {
            return Err(failed.into());
        }
        self.conn.execute_batch("VACUUM")?;
        write_copy(&self.conn, dest)
    }
}

/// Flushes `path` to disk. Windows refuses that on a handle that cannot write.
fn sync_file(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

/// The `user_version` of the database file at `path`.
pub(crate) fn schema_of(path: &Path) -> Result<i64, Error> {
    let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// The blobs the database file at `path` names.
pub(crate) fn blob_names_of(path: &Path) -> Result<HashSet<String>, Error> {
    let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    blob_names(&conn)
}

/// Removes the blobs of `layout` that neither `named` nor a database in `kept` names. One that
/// cannot be read stops the cleanup: its blobs might still be wanted.
pub(crate) fn sweep_blobs(layout: &Layout, kept: &[Version], mut named: HashSet<String>) -> Result<(), Error> {
    // A damaged database kept by `restore` may name blobs nothing else does.
    if damaged_copy(layout).is_some() {
        return Ok(());
    }
    for version in kept {
        match blob_names_of(&version.path) {
            Ok(names) => named.extend(names),
            Err(_) => return Ok(()),
        }
    }
    blob::remove_strays(layout)?;
    for name in blob::list(layout)?.iter().filter(|n| !named.contains(*n)) {
        blob::delete(layout, name)?;
    }
    Ok(())
}

pub(crate) fn blob_names(conn: &Connection) -> Result<HashSet<String>, Error> {
    let mut stmt = conn.prepare("SELECT blob FROM attachment")?;
    let names = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(names)
}

/// A version of the database behind `conn`, without rotation.
pub(crate) fn write_version(conn: &Connection, layout: &Layout, reason: Reason) -> Result<(), Error> {
    write_copy(conn, &new_path(&layout.versions(), reason)?)
}

fn write_copy(conn: &Connection, dest: &Path) -> Result<(), Error> {
    let tmp = dest.with_extension("db.tmp");
    let _ = fs::remove_file(&tmp);
    {
        let mut out = connect(&tmp, OpenFlags::default())?;
        rusqlite::backup::Backup::new(conn, &mut out)?.run_to_completion(i32::MAX, Duration::ZERO, None)?;
        // A finished copy needs no WAL: reading one would create files beside it, which read-only media refuse.
        out.execute_batch("PRAGMA journal_mode = DELETE")?;
    }
    crate::private(&tmp, 0o600);
    sync_file(&tmp)?;
    let hash = sha256_file(&tmp)?;
    fs::rename(&tmp, dest)?;
    // Written last: a version without a matching sidecar is never trusted.
    write_atomic(&sidecar(dest), hash.as_bytes())?;
    Ok(())
}

/// SHA-256 of a file, streamed so a big database is never held in memory.
fn sha256_file(path: &Path) -> Result<String, Error> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0; 1 << 16];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(folio_fs::hex(&hasher.finalize()))
}

fn sidecar(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".sha256");
    PathBuf::from(s)
}

fn uuid_time(id: &Uuid) -> Option<SystemTime> {
    let (secs, nanos) = id.get_timestamp()?.to_unix();
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

/// `<uuidv7>-<reason>.db`; anything else in the folder is not a version.
fn parse(path: PathBuf) -> Option<Version> {
    let name = path.file_name()?.to_str()?.strip_suffix(".db")?;
    let (id, reason) = (name.get(..36)?, name.get(37..)?);
    let created = uuid_time(&Uuid::try_parse(id).ok()?)?;
    let reason = reason.parse().ok()?;
    Some(Version { path, created, reason })
}

/// The name of the next version in `dir`. Names sort by time, which restore and rotation rely on,
/// so after a clock was set back a little the new one still sorts after the newest.
pub(crate) fn new_path(dir: &Path, reason: Reason) -> Result<PathBuf, Error> {
    let now = SystemTime::now();
    let after = list(dir)?.first().map(|v| v.created + Duration::from_millis(1)).filter(|t| *t <= now + CLOCK_SLACK);
    let at = after.map_or(now, |t| t.max(now)).duration_since(UNIX_EPOCH).unwrap_or_default();
    let id = Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, at.as_secs(), at.subsec_nanos()));
    Ok(dir.join(format!("{id}-{}.db", reason.as_str())))
}

/// All versions, newest first; ones dated ahead of the clock come last.
pub fn versions(layout: &Layout) -> Result<Vec<Version>, Error> {
    list(&layout.versions())
}

pub(crate) fn list(dir: &Path) -> Result<Vec<Version>, Error> {
    let mut found: Vec<Version> = match fs::read_dir(dir) {
        Ok(dir) => {
            dir.filter_map(|e| e.ok()).filter(|e| e.file_type().is_ok_and(|t| t.is_file())).filter_map(|e| parse(e.path())).collect()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let limit = SystemTime::now() + CLOCK_SLACK;
    found.sort_by(|a, b| (a.created > limit).cmp(&(b.created > limit)).then_with(|| b.path.cmp(&a.path)));
    Ok(found)
}

/// Which of `created` (newest first) are the newest of their day, within the days kept.
pub(crate) fn newest_per_day(created: &[SystemTime], now: SystemTime) -> Vec<bool> {
    // shortcut: days are UTC days, so "per day" may split at 01:00 local time; use local days if users notice.
    let day = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or_default(|d| d.as_secs() / DAY.as_secs());
    let mut days = HashSet::new();
    let within = DAY * u32::try_from(KEEP_DAYS).unwrap_or(7);
    created.iter().map(|&t| now.duration_since(t).unwrap_or_default() < within && days.insert(day(t))).collect()
}

/// Which of `created` (newest first) the retention keeps at `now`.
fn kept(created: &[SystemTime], now: SystemTime) -> Vec<bool> {
    let mut last_day = 0;
    created
        .iter()
        .zip(newest_per_day(created, now))
        .enumerate()
        .map(|(i, (&t, newest_of_day))| {
            let recent = now.duration_since(t).unwrap_or_default() < DAY && {
                last_day += 1;
                last_day <= KEEP_LAST_DAY
            };
            i == 0 || recent || newest_of_day
        })
        .collect()
}

pub(crate) fn remove(path: &Path) -> Result<(), Error> {
    fs::remove_file(path)?;
    let _ = fs::remove_file(sidecar(path));
    // Left by reading it: a WAL database opened read-only does not delete them.
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let _ = fs::remove_file(side);
    }
    Ok(())
}

/// Written before a risky step less than a day ago: the way back from a mistake, which later
/// versions of the same day must not push out.
fn safety_of_today(v: &Version, now: SystemTime) -> bool {
    !matches!(v.reason, Reason::Auto | Reason::Manual) && now.duration_since(v.created).unwrap_or_default() < DAY
}

fn rotate(layout: &Layout, now: SystemTime) -> Result<(), Error> {
    let all = versions(layout)?;
    let keep = kept(&all.iter().map(|v| v.created).collect::<Vec<_>>(), now);
    for (v, _) in all.iter().zip(&keep).filter(|(v, k)| !**k && !safety_of_today(v, now)) {
        remove(&v.path)?;
    }
    Ok(())
}

/// Checksum (taken at creation) matches and the database opens and passes the integrity check.
pub fn verify_version(path: &Path) -> Result<(), Error> {
    let invalid = || Error::VersionInvalid(path.to_owned());
    let expected = fs::read_to_string(sidecar(path)).map_err(|_| invalid())?;
    if sha256_file(path)? != expected.trim() {
        return Err(invalid());
    }
    let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // The schema first: a planted view must not run.
    check_schema(&conn).map_err(|_| invalid())?;
    full_check(&conn).map_err(|_| invalid())
}

/// Refuses a database whose tables, indexes, views and triggers are not the ones Folio makes: a
/// planted view or trigger would run when it is read.
pub fn verify_schema(path: &Path) -> Result<(), Error> {
    let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    check_schema(&conn)
}

/// Type, name, table and, where it matters, text of one schema object.
type Object = (String, String, String, Option<String>);

pub(crate) fn check_schema(conn: &Connection) -> Result<(), Error> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    // Folio writes no negative one.
    let version = usize::try_from(version).map_err(|_| Error::Damaged("unknown schema version".into()))?;
    // A newer one is refused by the caller, with its own message.
    let Some(migrations) = MIGRATIONS.get(..version) else { return Ok(()) };
    let reference = connect(":memory:", OpenFlags::default())?;
    for migration in migrations {
        reference.execute_batch(migration)?;
    }
    let schema = |conn: &Connection| -> Result<Vec<Object>, Error> {
        // SQLite's own names are skipped, but not for code: a doctored file can give a trigger such a name.
        let sql = "SELECT type, name, tbl_name, sql FROM sqlite_master \
                   WHERE type IN ('trigger', 'view') OR name NOT LIKE 'sqlite~_%' ESCAPE '~' ORDER BY type, name";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            let kind: String = r.get(0)?;
            // Only triggers and views run code. A table's text may differ by a comment or an SQLite version.
            let code = matches!(kind.as_str(), "trigger" | "view");
            let text: Option<String> = r.get(3)?;
            Ok((kind, r.get(1)?, r.get(2)?, text.filter(|_| code).map(|t| normalize(&t))))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    if schema(conn)? == schema(&reference)? { Ok(()) } else { Err(Error::Damaged("unexpected schema".into())) }
}

/// SQL without `--` comments and with single spaces.
fn normalize(sql: &str) -> String {
    sql.lines().flat_map(|line| line.split("--").next().unwrap_or_default().split_whitespace()).collect::<Vec<_>>().join(" ")
}

/// Gives a version changed by a test the checksum that matches it, and verifies it.
#[cfg(test)]
pub(crate) fn adopt(path: &Path) -> Result<(), Error> {
    write_atomic(&sidecar(path), sha256_file(path)?.as_bytes())?;
    verify_version(path)
}

/// The newest version that passes [`verify_version`].
pub fn latest_valid_version(layout: &Layout) -> Result<Option<PathBuf>, Error> {
    Ok(versions(layout)?.into_iter().map(|v| v.path).find(|p| verify_version(p).is_ok()))
}

/// Name prefix of a damaged folio.db that [`restore`] kept.
const DAMAGED: &str = "damaged-";

/// The file name of the newest damaged database [`restore`] kept, if one is still there.
pub fn damaged_copy(layout: &Layout) -> Option<String> {
    let names = fs::read_dir(layout.root()).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok());
    names.filter(|n| n.starts_with(DAMAGED) && n.ends_with(".db")).max()
}

fn remove_if_there(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Replaces folio.db with a verified version. No connection to folio.db may be open. With
/// `keep_old` the replaced database and its WAL stay as `damaged-<uuidv7>.db`: it may still
/// hold entries that no version has.
pub fn restore(layout: &Layout, version: &Path, keep_old: bool) -> Result<(), Error> {
    verify_version(version)?;
    let db = layout.db();
    let tmp = db.with_extension("db.restore");
    // A link put there would be followed by the copy.
    remove_if_there(&tmp)?;
    fs::copy(version, &tmp)?;
    // The copy takes the version's mode, which another drive may have changed.
    crate::private(&tmp, 0o600);
    sync_file(&tmp)?;
    if keep_old && fs::metadata(&db).is_ok_and(|m| m.len() > 0) {
        let aside = layout.root().join(format!("{DAMAGED}{}.db", Uuid::now_v7()));
        fs::rename(&db, &aside)?;
        match fs::rename(db.with_extension("db-wal"), aside.with_extension("db-wal")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    // A WAL left over from the damaged database must never be replayed onto the restored one.
    for ext in ["db-wal", "db-shm"] {
        remove_if_there(&db.with_extension(ext))?;
    }
    fs::rename(&tmp, &db)?;
    Ok(sync_dir(layout.root())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_version_takes_its_side_files_along() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["v.db", "v.db.sha256", "v.db-wal", "v.db-shm"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        remove(&dir.path().join("v.db")).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_reasons_in_version_file_names_stay() {
        let names =
            ["auto", "manual", "import", "import-rollback", "category-merge", "category-delete", "account-delete", "restore", "migration"];
        let all = [
            Reason::Auto,
            Reason::Manual,
            Reason::Import,
            Reason::ImportRollback,
            Reason::CategoryMerge,
            Reason::CategoryDelete,
            Reason::AccountDelete,
            Reason::Restore,
            Reason::Migration,
        ];
        assert_eq!(all.map(Reason::as_str), names);
    }

    #[test]
    fn a_safety_version_outlives_a_busy_day() {
        let now = UNIX_EPOCH + DAY * 100;
        let at = |reason, age| Version { path: PathBuf::new(), created: now - Duration::from_secs(age), reason };
        assert!(safety_of_today(&at(Reason::AccountDelete, 3600), now));
        assert!(!safety_of_today(&at(Reason::AccountDelete, DAY.as_secs()), now));
        assert!(!safety_of_today(&at(Reason::Auto, 3600), now));
    }

    #[test]
    fn a_planted_view_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.db");
        // Under a known, a newer and an impossible version number: none may read from the endless view.
        for user_version in [MIGRATIONS.len() as i64, 99, -1] {
            let _ = fs::remove_file(&path);
            let conn = connect(&path, OpenFlags::default()).unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE entry (id, date, currency);
                 CREATE VIEW line AS WITH RECURSIVE r(entry_id, value, date, currency) AS
                 (SELECT 1, 0, 0, '' UNION ALL SELECT 1, 0, 0, '' FROM r) SELECT * FROM r;
                 PRAGMA user_version = {user_version};"
            ))
            .unwrap();
            drop(conn);
            write_atomic(&sidecar(&path), sha256_file(&path).unwrap().as_bytes()).unwrap();
            let (done, result) = std::sync::mpsc::channel();
            let file = path.clone();
            std::thread::spawn(move || done.send(verify_version(&file).is_ok()));
            let ok = result.recv_timeout(Duration::from_secs(20)).expect("the check ends");
            // A newer one passes here and is refused by the caller.
            assert_eq!(ok, user_version == 99);
        }
    }

    #[test]
    fn a_planted_trigger_is_not_the_schema_folio_makes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        let conn = connect(&path, OpenFlags::default()).unwrap();
        for migration in MIGRATIONS {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64).unwrap();
        verify_schema(&path).unwrap();
        conn.execute_batch("CREATE TRIGGER planted AFTER INSERT ON account BEGIN SELECT 1; END;").unwrap();
        assert!(verify_schema(&path).is_err());
    }

    #[test]
    fn retention_keeps_seven_of_the_last_day_and_one_per_day_for_a_week() {
        let now = UNIX_EPOCH + DAY * 100 + Duration::from_secs(12 * 3600);
        let hour = Duration::from_secs(3600);
        // Ten in the last 10 hours, then two per day for 9 more days; newest first.
        let mut created: Vec<SystemTime> = (0..10).map(|h| now - hour * h).collect();
        created.extend((1..10).flat_map(|d| [now - DAY * d - hour, now - DAY * d - hour * 2]));
        let keep = kept(&created, now);
        assert_eq!(keep[..10].iter().filter(|k| **k).count(), KEEP_LAST_DAY, "7 of the last 24 hours");
        let older: Vec<bool> = keep[10..].to_vec();
        // Days 1..6 keep their newest (and drop the second); day 7 onward is gone.
        let expected: Vec<bool> = (1..10).flat_map(|d| [d < KEEP_DAYS, false]).collect();
        assert_eq!(older, expected);
        assert_eq!(kept(&[now - DAY * 30], now), [true], "the newest always stays");
    }
}
