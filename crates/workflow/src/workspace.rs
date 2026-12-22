// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The workspace itself: create, open, close, and its versions.

use super::*;

/// One workspace held by this process. Closed until [`load_workspace`] succeeds.
#[derive(Debug)]
pub struct Workspace {
    pub(crate) layout: Layout,
    pub(crate) db: Option<Db>,
    pub(crate) _lock: Lock,
}

/// The lock file and, on Unix, the folder itself, which still holds if the file is deleted.
#[derive(Debug)]
pub(crate) struct Lock(File, Option<File>);

/// Unlocked by hand: a child process being started holds a copy of the file handle for a moment, so closing
/// ours alone would leave the workspace locked.
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
        let _ = self.1.as_ref().map(File::unlock);
    }
}

impl Workspace {
    pub fn is_closed(&self) -> bool {
        self.db.is_none()
    }

    pub fn root(&self) -> &Path {
        self.layout.root()
    }
}

impl UnitOfWork for Workspace {
    type Tx<'a> = folio_storage::Tx<'a>;

    fn transaction<R, E: From<RepoError>>(&mut self, f: impl FnOnce(&mut Self::Tx<'_>) -> Result<R, E>) -> Result<R, E> {
        self.db.as_mut().ok_or(RepoError::Closed)?.transaction(f)
    }
}

fn take_lock(layout: &Layout) -> Result<Lock> {
    let file = File::options().create(true).truncate(false).write(true).open(layout.lock_file())?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(Error::AlreadyOpen),
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let folder = if cfg!(unix) { Some(File::open(layout.root())?) } else { None };
    // Some network file systems cannot lock a folder; the lock file counts there.
    if let Some(Err(std::fs::TryLockError::WouldBlock)) = folder.as_ref().map(File::try_lock) {
        return Err(Error::AlreadyOpen);
    }
    Ok(Lock(file, folder))
}

/// Creates a new workspace in `root` and returns it open.
pub fn create_workspace(root: &Path) -> Result<Workspace> {
    let layout = Layout::new(root);
    // Old versions and attachments of a lost folio.db would be rotated away by the new one.
    refuse_occupied(root)?;
    folio_storage::check_links(&layout)?;
    layout.create_dirs()?;
    folio_storage::private(root, 0o700);
    let lock = take_lock(&layout)?;
    let db = Db::create(&layout)?;
    Ok(Workspace { layout, db: Some(db), _lock: lock })
}

/// A new workspace goes into a folder that is absent or empty.
pub(crate) fn refuse_occupied(root: &Path) -> Result<()> {
    if root.exists() && std::fs::read_dir(root)?.next().is_some() {
        return Err(Error::AlreadyExists(root.to_owned()));
    }
    Ok(())
}

/// Takes an existing workspace without reading it yet; holds its lock file until dropped.
pub fn open_workspace(root: &Path) -> Result<Workspace> {
    let layout = Layout::new(root);
    if !layout.db().exists() && version::versions(&layout)?.is_empty() {
        return Err(Error::NotAWorkspace(root.to_owned()));
    }
    folio_storage::check_links(&layout)?;
    let lock = take_lock(&layout)?;
    // One whose versions/ was tidied away still opens.
    layout.create_dirs()?;
    Ok(Workspace { layout, db: None, _lock: lock })
}

/// Opens the database and runs the quick integrity check. A damaged one is reported with
/// the newest verified version. The full check follows in the background
/// ([`jobs::FullCheckRun`]).
pub fn load_workspace(workspace: &mut Workspace) -> Result<()> {
    if !workspace.is_closed() {
        return Ok(());
    }
    open_database(workspace)?;
    // The last session ended without its version (killed, logout, power). Nothing is rotated
    // before the full check had its turn; a failure is reported by the next version.
    if let Some(db) = workspace.db.as_ref().filter(|db| db.changed_since_version()) {
        let _ = db.save_version_unrotated(&workspace.layout, Reason::Auto);
    }
    Ok(())
}

pub(crate) fn open_database(workspace: &mut Workspace) -> Result<()> {
    let db = match Db::open(&workspace.layout) {
        Ok(db) => db,
        Err(folio_storage::Error::Damaged(reason)) => {
            return Err(Error::DatabaseDamaged { reason, version: version::latest_valid_version(&workspace.layout)? });
        }
        Err(e) => return Err(e.into()),
    };
    workspace.db = Some(db);
    remove_leftovers(&workspace.layout)
}

/// Temporary files a crash can leave behind.
fn remove_leftovers(layout: &Layout) -> Result<()> {
    let versions = std::fs::read_dir(layout.versions())?.filter_map(|e| e.ok().map(|e| e.path()));
    let stale = versions.filter(|p| p.extension().is_some_and(|x| x == "tmp"));
    for path in stale.chain([layout.db().with_extension("db.restore")]) {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// Closes the database.
pub fn close_workspace(workspace: &mut Workspace) {
    workspace.db = None;
}

/// When the version at `path` (as [`Error::DatabaseDamaged`] names it) was written, and why.
pub fn version_info(root: &Path, path: &Path) -> Result<Option<(std::time::SystemTime, Reason)>> {
    Ok(version::versions(&Layout::new(root))?.into_iter().find(|v| v.path == path).map(|v| (v.created, v.reason)))
}

/// Replaces folio.db with `version` (or the newest verified one) and opens the result. Its
/// blobs are still there: they stay while a kept version names them.
pub fn restore_version(workspace: &mut Workspace, chosen: Option<&Path>) -> Result<Vec<Notice>> {
    replace_database(workspace, chosen, true)
}

/// `keep_old` keeps the replaced database beside the new one, for when no version holds it.
pub(crate) fn replace_database(workspace: &mut Workspace, chosen: Option<&Path>, keep_old: bool) -> Result<Vec<Notice>> {
    let kept = copies::kept_settings(workspace);
    close_workspace(workspace);
    let chosen = match chosen {
        Some(p) => p.to_owned(),
        None => version::latest_valid_version(&workspace.layout)?.ok_or(Error::NoValidVersion)?,
    };
    version::restore(&workspace.layout, &chosen, keep_old)?;
    open_database(workspace)?;
    copies::keep_settings(workspace, kept)
}

/// Writes a version if the database changed since the last one (`Reason::Manual` always). Every
/// version goes to the second location too when [`BackupSettings`] say one is due.
pub fn save_version(workspace: &mut Workspace, reason: Reason) -> Result<Option<PathBuf>> {
    let Some(path) = write_version(workspace, reason)? else {
        copies::catch_up_backup(workspace)?;
        return Ok(None);
    };
    copies::backup_after_version(workspace, reason)?;
    Ok(Some(path))
}

/// The local half of [`save_version`].
pub(crate) fn write_version(workspace: &mut Workspace, reason: Reason) -> Result<Option<PathBuf>> {
    Ok(workspace.db.as_ref().ok_or(Error::Closed)?.save_version(&workspace.layout, reason)?)
}

/// A safety version before a risky step; a closed workspace has nothing to protect.
pub(crate) fn safety_version(workspace: &mut Workspace, reason: Reason) -> Result<()> {
    match write_version(workspace, reason) {
        Ok(None) | Err(Error::Closed) => Ok(()),
        Ok(Some(_)) => {
            // A second location out of reach must not stop the step; the next version reports it.
            let _ = copies::backup_after_version(workspace, reason);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// What the full check after opening found, as notices.
pub fn full_check_notices(damaged: Option<String>) -> Vec<Notice> {
    damaged.map(|reason| Notice::DatabaseDamaged { reason }).into_iter().collect()
}

/// The newest damaged database the workspace still keeps, as a notice for opening.
pub fn kept_database(workspace: &Workspace) -> Option<Notice> {
    version::damaged_copy(&workspace.layout).map(|file| Notice::DamagedKept { file })
}
