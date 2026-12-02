// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Local versions the user sees: the list with restore. The second location
//! (external drive, NAS): an incremental backup folder.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use folio_storage::backup;
use folio_storage::version::{self, Reason};
use time::OffsetDateTime;

use crate::{Error, Result, Workspace};

const MIRROR_KEY: &str = "backup_mirror";
/// The workspace folder that `backup_id` belongs to; tells a copied workspace from a moved one.
const HOME_KEY: &str = "backup_home";
const FREQUENCY_KEY: &str = "backup_frequency";
const KEEP_KEY: &str = "backup_keep";
/// Random tag in backup names, so workspaces with the same folder name keep apart in one folder.
const ID_KEY: &str = "backup_id";
/// Backups kept at the second location unless the user picks another number.
pub const BACKUP_KEEP_DEFAULT: usize = 14;

/// How often the second location gets a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupFrequency {
    /// With every automatic or manual version.
    #[default]
    EveryVersion,
    Daily,
    Weekly,
    /// Only with a version saved by hand.
    Manual,
}

impl BackupFrequency {
    fn as_str(self) -> &'static str {
        match self {
            Self::EveryVersion => "version",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Manual => "manual",
        }
    }

    fn parse(s: &str) -> Self {
        [Self::Daily, Self::Weekly, Self::Manual].into_iter().find(|f| f.as_str() == s).unwrap_or_default()
    }
}

/// The user's choices for backups at the second location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupSettings {
    pub frequency: BackupFrequency,
    /// At least 1.
    pub keep: usize,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self { frequency: BackupFrequency::default(), keep: BACKUP_KEEP_DEFAULT }
    }
}
/// One local version or backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    pub path: PathBuf,
    pub created: SystemTime,
    pub reason: Reason,
}

/// Local versions, newest first.
pub fn version_list(workspace: &Workspace) -> Result<Vec<VersionInfo>> {
    Ok(version::versions(&workspace.layout)?.into_iter().map(info).collect())
}

fn info(v: version::Version) -> VersionInfo {
    VersionInfo { path: v.path, created: v.created, reason: v.reason }
}

/// Goes back to a local version and keeps the current state as a new version first, so the step
/// can be reversed.
pub fn roll_back_to_version(workspace: &mut Workspace, chosen: &Path) -> Result<()> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    // A database too damaged to copy is kept as it is instead.
    let saved = db.save_version_unrotated(&workspace.layout, Reason::Restore).is_ok();
    // Backed up like every version, but nothing is rotated away: `chosen` may be the oldest backup.
    if backup_settings(workspace)?.frequency == BackupFrequency::EveryVersion
        && let Ok(Some(folder)) = reachable_folder(workspace)
    {
        let _ = db.back_up(&workspace.layout, &folder, Reason::Restore, usize::MAX);
    }
    crate::replace_database(workspace, Some(chosen), !saved)?;
    Ok(())
}

/// The second backup location, if one is set.
pub fn backup_mirror(workspace: &Workspace) -> Result<Option<PathBuf>> {
    Ok(workspace.db.as_ref().ok_or(Error::Closed)?.setting(MIRROR_KEY)?.map(PathBuf::from))
}

/// Sets or clears the second backup location. The folder must exist.
pub fn set_backup_mirror(workspace: &mut Workspace, dir: Option<&Path>) -> Result<Option<PathBuf>> {
    if let Some(d) = dir.filter(|d| !d.is_dir()) {
        return Err(Error::MirrorUnavailable(d.to_owned()));
    }
    let value = dir.map(|d| d.to_string_lossy().into_owned());
    workspace.db.as_ref().ok_or(Error::Closed)?.set_setting(MIRROR_KEY, value.as_deref())?;
    Ok(value.map(PathBuf::from))
}

/// This workspace's folder at the second location: `<workspace name>-<workspace id>`; makes the id on first use.
fn backup_folder(workspace: &Workspace, mirror: &Path) -> Result<PathBuf> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    let home = workspace.root().canonicalize()?.to_string_lossy().into_owned();
    let before = db.setting(HOME_KEY)?;
    // The workspace it was copied from is still there, so the copy needs a folder of its own.
    let copied = before.as_ref().is_some_and(|b| *b != home && Path::new(b).join("folio.db").is_file());
    if before.as_ref() != Some(&home) {
        db.set_setting(HOME_KEY, Some(&home))?;
    }
    let id = match db.setting(ID_KEY)?.filter(|_| !copied) {
        Some(id) => id,
        None => {
            // The last 32 bits of a UUIDv7 are random.
            let id = uuid::Uuid::now_v7().simple().to_string()[24..].to_owned();
            db.set_setting(ID_KEY, Some(&id))?;
            id
        }
    };
    let name = workspace.root().file_name().map_or_else(|| "folio".to_owned(), |n| n.to_string_lossy().into_owned());
    Ok(mirror.join(format!("{name}-{id}")))
}

/// How often and how many backups the second location gets.
pub fn backup_settings(workspace: &Workspace) -> Result<BackupSettings> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    let frequency = db.setting(FREQUENCY_KEY)?.map_or_default(|f| BackupFrequency::parse(&f));
    let keep = db.setting(KEEP_KEY)?.and_then(|k| k.parse().ok()).filter(|k| *k > 0).unwrap_or(BACKUP_KEEP_DEFAULT);
    Ok(BackupSettings { frequency, keep })
}

/// Stores the backup settings; `keep` below 1 counts as 1. Fewer kept takes effect with the next backup.
pub fn set_backup_settings(workspace: &mut Workspace, settings: BackupSettings) -> Result<BackupSettings> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    db.set_setting(FREQUENCY_KEY, Some(settings.frequency.as_str()))?;
    let keep = settings.keep.max(1);
    db.set_setting(KEEP_KEY, Some(&keep.to_string()))?;
    Ok(BackupSettings { keep, ..settings })
}

/// The folder of the second location, if one is set; it must be there.
fn reachable_folder(workspace: &Workspace) -> Result<Option<PathBuf>> {
    let Some(dir) = backup_mirror(workspace)? else { return Ok(None) };
    if !dir.is_dir() {
        return Err(Error::MirrorUnavailable(dir));
    }
    backup_folder(workspace, &dir).map(Some)
}

/// After a version: a backup to the second location when the settings say one is due. A version
/// saved by hand always gets one.
pub(crate) fn backup_after_version(workspace: &Workspace, reason: Reason) -> Result<()> {
    let min_age = match (reason, backup_settings(workspace)?.frequency) {
        (Reason::Manual, _) | (_, BackupFrequency::EveryVersion) => time::Duration::ZERO,
        (_, BackupFrequency::Manual) => return Ok(()),
        (_, BackupFrequency::Daily) => time::Duration::DAY,
        (_, BackupFrequency::Weekly) => time::Duration::WEEK,
    };
    let Some(folder) = reachable_folder(workspace)? else { return Ok(()) };
    let last = backup::snapshots(&folder)?.first().map(|s| OffsetDateTime::from(s.created));
    // Dated far ahead means the clock was wrong when that backup was made: one is due.
    let due = |age: time::Duration| min_age.is_zero() || age >= min_age || age.is_negative() && age.unsigned_abs() > version::CLOCK_SLACK;
    if last.map(|t| OffsetDateTime::now_utc() - t).is_none_or(due) {
        back_up(workspace, &folder, reason)?;
    }
    Ok(())
}

fn back_up(workspace: &Workspace, folder: &Path, reason: Reason) -> Result<PathBuf> {
    let keep = backup_settings(workspace)?.keep;
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    Ok(db.back_up(&workspace.layout, folder, reason, keep)?)
}

/// Writes a backup to the second location now, if one is set.
pub fn save_backup(workspace: &Workspace) -> Result<Option<PathBuf>> {
    reachable_folder(workspace)?.map(|folder| back_up(workspace, &folder, Reason::Manual)).transpose()
}

/// This workspace's backups at the second location, newest first.
pub fn backup_list(workspace: &Workspace) -> Result<Vec<VersionInfo>> {
    let Some(folder) = reachable_folder(workspace)? else { return Ok(Vec::new()) };
    Ok(backup::snapshots(&folder)?.into_iter().map(info).collect())
}

/// The check half of restoring a backup: its database and attachments are complete. Changes nothing.
pub fn check_backup(workspace: &Workspace, snapshot: &Path) -> Result<()> {
    let folder = reachable_folder(workspace)?.ok_or(Error::Closed)?;
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    db.check_snapshot(&workspace.layout, &folder, snapshot).map_err(|_| Error::Invalid("backup"))
}

/// [`roll_back_to_version`] to a backup: the missing attachments come with it.
pub fn restore_backup(workspace: &mut Workspace, snapshot: &Path) -> Result<()> {
    check_backup(workspace, snapshot)?;
    let folder = reachable_folder(workspace)?.ok_or(Error::Closed)?;
    backup::restore_blobs(&workspace.layout, &folder, snapshot)?;
    roll_back_to_version(workspace, snapshot)
}
