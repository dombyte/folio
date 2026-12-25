// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Local versions the user sees: the list with restore. The second location
//! (external drive, NAS): an incremental backup folder.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use folio_core::ports::{SettingRepository, UnitOfWork};
use folio_storage::version::{self, Reason};
use folio_storage::{Db, backup};
use time::OffsetDateTime;

use crate::{Error, Notice, Result, Workspace};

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
/// What says where and how this workspace is backed up. Going back keeps it as it is now.
const KEPT_KEYS: [&str; 5] = [MIRROR_KEY, ID_KEY, HOME_KEY, FREQUENCY_KEY, KEEP_KEY];

/// The [`KEPT_KEYS`] of the database about to be replaced; `None` if it cannot be read.
pub(crate) fn kept_settings(workspace: &Workspace) -> Option<Vec<Option<String>>> {
    match &workspace.db {
        Some(db) => KEPT_KEYS.iter().map(|k| db.setting(k)).collect::<Result<_, _>>().ok(),
        None => Db::settings_of(&workspace.layout.db(), &KEPT_KEYS).ok(),
    }
}

/// Writes `kept` into the database that took its place. A notice if there was nothing to read and
/// the new one names no backup folder.
pub(crate) fn keep_settings(workspace: &mut Workspace, kept: Option<Vec<Option<String>>>) -> Result<Vec<Notice>> {
    let Some(kept) = kept else {
        let lost = backup_mirror(workspace)?.is_none();
        return Ok(lost.then_some(Notice::BackupSettingsLost).into_iter().collect());
    };
    workspace.transaction(|tx| {
        for (key, value) in KEPT_KEYS.iter().zip(kept) {
            if tx.read_setting(key)? != value {
                match value {
                    Some(value) => tx.write_setting(key, &value)?,
                    None => tx.delete_setting(key)?,
                }
            }
        }
        Ok::<_, Error>(())
    })?;
    Ok(Vec::new())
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
pub fn roll_back_to_version(workspace: &mut Workspace, chosen: &Path) -> Result<Vec<Notice>> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    // A database too damaged to copy is kept as it is instead.
    let saved = db.save_version_unrotated(&workspace.layout, Reason::Restore).is_ok();
    // Backed up like every version, but nothing is rotated away: `chosen` may be the oldest backup.
    if backup_settings(workspace).is_ok_and(|s| s.frequency == BackupFrequency::EveryVersion)
        && let Ok(Some(folder)) = reachable_folder(workspace)
    {
        let _ = db.back_up(&workspace.layout, &folder, Reason::Restore, usize::MAX);
    }
    crate::replace_database(workspace, Some(chosen), !saved)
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
    // Made now and required from then on: an unmounted mount point is an empty folder, and a
    // backup into it would land on this computer's own disk.
    if let Some(d) = dir {
        std::fs::create_dir_all(backup_folder(workspace, d)?)?;
    }
    workspace.db.as_ref().ok_or(Error::Closed)?.set_setting(MIRROR_KEY, value.as_deref())?;
    Ok(value.map(PathBuf::from))
}

/// This workspace's folder at the second location: `<workspace name>-<workspace id>`; makes the id on first use.
/// A renamed workspace keeps the folder it had.
fn backup_folder(workspace: &Workspace, mirror: &Path) -> Result<PathBuf> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    let home = workspace.root().canonicalize()?.to_string_lossy().into_owned();
    let before = db.setting(HOME_KEY)?;
    // The workspace it was copied from is still there, so the copy needs a folder of its own.
    let copied = before.as_ref().is_some_and(|b| *b != home && Path::new(b).join("folio.db").is_file());
    if before.as_ref() != Some(&home) {
        db.set_setting(HOME_KEY, Some(&home))?;
    }
    let old = db.setting(ID_KEY)?;
    let id = match old.clone().filter(|_| !copied) {
        Some(id) => id,
        None => {
            // The last 32 bits of a UUIDv7 are random.
            let id = uuid::Uuid::now_v7().simple().to_string()[24..].to_owned();
            db.set_setting(ID_KEY, Some(&id))?;
            id
        }
    };
    let name = workspace.root().file_name().map_or_else(|| "folio".to_owned(), |n| n.to_string_lossy().into_owned());
    let named = mirror.join(format!("{name}-{id}"));
    // A copy has a new id, so no folder yet. The original's one shows that the drive is there.
    if copied && old.is_some_and(|old| folder_of(mirror, &old).is_some()) {
        std::fs::create_dir_all(&named)?;
    }
    if named.is_dir() {
        return Ok(named);
    }
    Ok(folder_of(mirror, &id).unwrap_or(named))
}

/// The folder in `mirror` of the workspace with this id, whatever its name was then.
fn folder_of(mirror: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}");
    let mut entries = std::fs::read_dir(mirror).ok()?.flatten();
    let found = entries.find(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name().to_string_lossy().ends_with(&suffix));
    found.map(|e| e.path())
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
    let keep = settings.keep.max(1);
    workspace.transaction(|tx| {
        tx.write_setting(FREQUENCY_KEY, settings.frequency.as_str())?;
        Ok::<_, Error>(tx.write_setting(KEEP_KEY, &keep.to_string())?)
    })?;
    Ok(BackupSettings { keep, ..settings })
}

/// This workspace's folder at the second location, if one is set; it must be there.
fn reachable_folder(workspace: &Workspace) -> Result<Option<PathBuf>> {
    let Some(dir) = backup_mirror(workspace)? else { return Ok(None) };
    if !dir.is_dir() {
        return Err(Error::MirrorUnavailable(dir));
    }
    let folder = backup_folder(workspace, &dir)?;
    if !folder.is_dir() {
        return Err(Error::MirrorUnavailable(dir));
    }
    Ok(Some(folder))
}

/// After a version: a backup to the second location when the settings say one is due. A version
/// saved by hand always gets one.
pub(crate) fn backup_after_version(workspace: &Workspace, reason: Reason) -> Result<()> {
    backup_if_due(workspace, reason, None)
}

/// Makes up a backup that was missed (drive away, not yet due, session killed): one is written
/// when the newest version is newer than the newest backup and the settings say one is due.
pub fn catch_up_backup(workspace: &Workspace) -> Result<()> {
    match version::versions(&workspace.layout)?.first() {
        Some(newest) => backup_if_due(workspace, Reason::Auto, Some(newest.created)),
        None => Ok(()),
    }
}

/// With `behind`, only if the newest backup is older than that.
fn backup_if_due(workspace: &Workspace, reason: Reason, behind: Option<SystemTime>) -> Result<()> {
    let min_age = match (reason, backup_settings(workspace)?.frequency) {
        (Reason::Manual, _) | (_, BackupFrequency::EveryVersion) => time::Duration::ZERO,
        (_, BackupFrequency::Manual) => return Ok(()),
        (_, BackupFrequency::Daily) => time::Duration::DAY,
        (_, BackupFrequency::Weekly) => time::Duration::WEEK,
    };
    let Some(folder) = reachable_folder(workspace)? else { return Ok(()) };
    let last = backup::snapshots(&folder)?.first().map(|s| s.created);
    if behind.is_some_and(|version| last.is_some_and(|backup| backup >= version)) {
        return Ok(());
    }
    let last = last.map(OffsetDateTime::from);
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

/// Whether a local version can be gone back to. Changes nothing.
pub fn check_version(workspace: &Workspace, chosen: &Path) -> Result<()> {
    workspace.db.as_ref().ok_or(Error::Closed)?;
    Ok(version::verify_version(chosen)?)
}

/// The check half of restoring a backup: its database and attachments are complete. Changes nothing.
pub fn check_backup(workspace: &Workspace, snapshot: &Path) -> Result<()> {
    let db = workspace.db.as_ref().ok_or(Error::Closed)?;
    db.check_snapshot(snapshot).map_err(|_| Error::Invalid("backup"))
}

/// [`roll_back_to_version`] to a backup: the missing attachments come with it. Returns notices for
/// the ones that are lost or damaged even so.
pub fn restore_backup(workspace: &mut Workspace, snapshot: &Path) -> Result<Vec<Notice>> {
    check_backup(workspace, snapshot)?;
    let folder = reachable_folder(workspace)?.ok_or(Error::Closed)?;
    backup::restore_blobs(&workspace.layout, &folder, snapshot)?;
    roll_back_to_version(workspace, snapshot)?;
    crate::check_workspace(workspace)
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Currency};
    use std::assert_matches;

    use super::*;
    use crate::{account_balances, create_account, create_workspace, save_version};

    #[test]
    fn second_location_restore_and_roll_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = create_workspace(&dir.path().join("Haushalt")).unwrap();
        create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();

        // Mirror: unreachable folder is refused, a real one gets a snapshot per version, max 14.
        let usb = dir.path().join("usb");
        assert_matches!(set_backup_mirror(&mut v, Some(&usb)), Err(Error::MirrorUnavailable(_)));
        std::fs::create_dir(&usb).unwrap();
        set_backup_mirror(&mut v, Some(&usb)).unwrap();
        let folder = backup_folder(&v, &usb).unwrap();
        assert_eq!(backup_folder(&v, &usb).unwrap(), folder, "the id is made once");
        for n in 0..=BACKUP_KEEP_DEFAULT {
            create_account(&mut v, &format!("K{n}"), AccountKind::Cash, Currency::EUR, 0, None).unwrap();
            save_version(&mut v, Reason::Auto).unwrap().unwrap();
        }
        assert_eq!(backup_list(&v).unwrap().len(), BACKUP_KEEP_DEFAULT);
        // The version before a risky step is backed up too, and a lost folder does not stop the step.
        let newest = |v: &Workspace| backup_list(v).unwrap()[0].reason;
        let doomed = create_account(&mut v, "Weg", AccountKind::Cash, Currency::EUR, 0, None).unwrap();
        crate::delete_account(&mut v, doomed).unwrap();
        assert_eq!(newest(&v), Reason::AccountDelete);
        let away = dir.path().join("away");
        std::fs::rename(&usb, &away).unwrap();
        let doomed = create_account(&mut v, "Weg", AccountKind::Cash, Currency::EUR, 0, None).unwrap();
        crate::delete_account(&mut v, doomed).unwrap();
        std::fs::rename(&away, &usb).unwrap();
        save_version(&mut v, Reason::Auto).unwrap().unwrap(); // the deletion itself
        assert_eq!(save_version(&mut v, Reason::Auto).unwrap(), None, "no change, no version and no backup");

        std::fs::remove_dir_all(&usb).unwrap();
        create_account(&mut v, "Bar", AccountKind::Cash, Currency::EUR, 0, None).unwrap();
        assert_matches!(save_version(&mut v, Reason::Auto), Err(Error::MirrorUnavailable(_)), "a missing drive is reported");
        set_backup_mirror(&mut v, None).unwrap();

        let giro2 = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 500, None).unwrap();
        crate::testing::create_entry(
            &mut v,
            folio_core::EntryDraft {
                splits: Vec::new(),
                account_id: giro2,
                date: time::macros::date!(2026 - 11 - 25),
                kind: folio_core::EntryKind::Expense,
                amount_cents: 100,
                description: "x".into(),
                category_id: None,
                counterparty: None,
                counterparty_iban: None,
            },
        )
        .unwrap();
        // Roll back: restores and keeps a version of now.
        let old = version_list(&v).unwrap().last().unwrap().path.clone();
        let count = version_list(&v).unwrap().len();
        roll_back_to_version(&mut v, &old).unwrap();
        assert!(!v.is_closed());
        assert_eq!(backup_mirror(&v).unwrap(), None, "the version still named the folder; it stays cleared");
        let after = version_list(&v).unwrap();
        assert_eq!(after.len(), count + 1, "state before the restore kept");
        assert_eq!(after[0].reason, Reason::Restore);
    }

    #[test]
    fn a_backup_takes_the_workspace_back_like_a_version() {
        let dir = tempfile::tempdir().unwrap();
        {
            let root = dir.path().join("workspace");
            let usb = root.with_extension("usb");
            std::fs::create_dir(&usb).unwrap();
            let mut v = create_workspace(&root).unwrap();
            let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 1000, None).unwrap();
            let entry = crate::testing::create_with(
                &mut v,
                folio_core::EntryDraft {
                    splits: Vec::new(),
                    account_id: giro,
                    date: time::macros::date!(2026 - 11 - 25),
                    kind: folio_core::EntryKind::Expense,
                    amount_cents: 100,
                    description: "x".into(),
                    category_id: None,
                    counterparty: None,
                    counterparty_iban: None,
                },
                "anhang.pdf",
                b"%PDF",
            )
            .unwrap();
            set_backup_mirror(&mut v, Some(&usb)).unwrap();
            let snapshot = save_backup(&v).unwrap().unwrap();
            let before = account_balances(&mut v).unwrap();
            let folder = backup_folder(&v, &usb).unwrap();
            let blobs = folio_storage::Layout::new(&folder);
            let name = folio_storage::blob::list(&blobs).unwrap().pop().unwrap();

            // Afterwards: the entry and its file gone for good, another account.
            crate::delete_entry(&mut v, entry).unwrap();
            std::fs::remove_dir_all(v.layout.blobs()).unwrap();
            std::fs::create_dir(v.layout.blobs()).unwrap();
            create_account(&mut v, "Bar", AccountKind::Cash, Currency::EUR, 5, None).unwrap();
            let now = account_balances(&mut v).unwrap();

            // A damaged attachment in the backup does not stop the restore; it is reported.
            let file = folio_storage::blob::path(&blobs, &name).unwrap();
            let good = std::fs::read(&file).unwrap();
            std::fs::write(&file, b"torn").unwrap();
            assert_matches!(restore_backup(&mut v, &snapshot).unwrap()[..], [Notice::AttachmentDamaged { .. }]);
            std::fs::write(&file, good).unwrap();
            assert_eq!(account_balances(&mut v).unwrap(), before);
            assert_ne!(before, now);

            assert!(restore_backup(&mut v, &snapshot).unwrap().is_empty());
            assert_eq!(account_balances(&mut v).unwrap(), before);
            assert!(crate::check_workspace(&mut v).unwrap().is_empty(), "the file came back from the folder");
            assert_eq!(version_list(&v).unwrap()[0].reason, Reason::Restore);

            // A blob goes from the folder once no kept backup names it.
            set_backup_settings(&mut v, BackupSettings { keep: 1, ..Default::default() }).unwrap();
            crate::delete_entry(&mut v, entry).unwrap();
            save_backup(&v).unwrap().unwrap();
            assert!(folio_storage::blob::list(&blobs).unwrap().is_empty());
        }
    }

    fn workspace_with_drive(dir: &Path) -> (Workspace, PathBuf) {
        let mut v = create_workspace(&dir.join("Haushalt")).unwrap();
        let usb = dir.join("usb");
        std::fs::create_dir(&usb).unwrap();
        set_backup_mirror(&mut v, Some(&usb)).unwrap();
        (v, usb)
    }

    #[test]
    fn a_missed_backup_is_made_up_later() {
        let dir = tempfile::tempdir().unwrap();
        let (mut v, usb) = workspace_with_drive(dir.path());
        let away = dir.path().join("away");
        std::fs::rename(&usb, &away).unwrap();
        create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 1, None).unwrap();
        assert_matches!(save_version(&mut v, Reason::Auto), Err(Error::MirrorUnavailable(_)));
        // An unmounted mount point is an empty folder: nothing is written into it.
        std::fs::create_dir(&usb).unwrap();
        assert_matches!(save_version(&mut v, Reason::Auto), Err(Error::MirrorUnavailable(_)));
        assert_eq!(std::fs::read_dir(&usb).unwrap().count(), 0);

        std::fs::remove_dir(&usb).unwrap();
        std::fs::rename(&away, &usb).unwrap();
        assert_eq!(save_version(&mut v, Reason::Auto).unwrap(), None, "no new version");
        assert_eq!(backup_list(&v).unwrap().len(), 1, "but the backup that was missed");
        save_version(&mut v, Reason::Auto).unwrap();
        assert_eq!(backup_list(&v).unwrap().len(), 1, "and no more once it is up to date");
    }

    #[test]
    fn a_renamed_workspace_keeps_its_backups_and_a_lost_attachment_can_be_restored_around() {
        let dir = tempfile::tempdir().unwrap();
        let (mut v, _usb) = workspace_with_drive(dir.path());
        let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let draft = folio_core::EntryDraft {
            splits: Vec::new(),
            account_id: giro,
            date: time::macros::date!(2026 - 11 - 25),
            kind: folio_core::EntryKind::Expense,
            amount_cents: 100,
            description: "x".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
        };
        crate::testing::create_with(&mut v, draft, "a.pdf", b"%PDF").unwrap();
        // Lost before any backup holds it.
        let folder = backup_folder(&v, &dir.path().join("usb")).unwrap();
        std::fs::remove_dir_all(folder.join("blobs")).unwrap();
        std::fs::remove_dir_all(v.layout.blobs()).unwrap();
        std::fs::create_dir(v.layout.blobs()).unwrap();
        let snapshot = save_backup(&v).unwrap().unwrap();
        assert_matches!(restore_backup(&mut v, &snapshot).unwrap()[..], [Notice::AttachmentMissing { .. }]);

        let count = backup_list(&v).unwrap().len();
        drop(v);
        std::fs::rename(dir.path().join("Haushalt"), dir.path().join("Neu")).unwrap();
        let mut v = crate::open_workspace(&dir.path().join("Neu")).unwrap();
        crate::load_workspace(&mut v).unwrap();
        assert_eq!(backup_list(&v).unwrap().len(), count);
    }

    #[test]
    fn backup_frequency_and_count_follow_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = create_workspace(&dir.path().join("Haushalt")).unwrap();
        let usb = dir.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        set_backup_mirror(&mut v, Some(&usb)).unwrap();
        assert_eq!(backup_settings(&v).unwrap(), BackupSettings::default());
        let folder = backup_folder(&v, &usb).unwrap();
        let count = || folio_storage::backup::snapshots(&folder).unwrap().len();
        let change = |v: &mut Workspace, n: i64| {
            create_account(v, &format!("K{n}"), AccountKind::Cash, Currency::EUR, n, None).unwrap();
        };

        // Only by hand: automatic versions leave the second location alone.
        set_backup_settings(&mut v, BackupSettings { frequency: BackupFrequency::Manual, keep: 2 }).unwrap();
        change(&mut v, 1);
        save_version(&mut v, Reason::Auto).unwrap().unwrap();
        assert_eq!(count(), 0);
        for _ in 0..3 {
            save_version(&mut v, Reason::Manual).unwrap();
        }
        assert_eq!(count(), 2, "keeps the newest 2");

        // Daily: a backup from today is enough.
        set_backup_settings(&mut v, BackupSettings { frequency: BackupFrequency::Daily, keep: 0 }).unwrap();
        assert_eq!(backup_settings(&v).unwrap().keep, 1, "at least one");
        change(&mut v, 2);
        save_version(&mut v, Reason::Auto).unwrap().unwrap();
        assert_eq!(count(), 2, "no new backup, nothing rotated");
    }
}
