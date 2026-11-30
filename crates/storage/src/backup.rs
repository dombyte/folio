// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The backup folder of one workspace: `snapshots/` (written like versions), `blobs/` with what the
//! snapshots name. Incremental: a backup adds one snapshot and the missing blobs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use folio_fs::write_atomic;

use crate::version::{self, Reason, Version};
use crate::{Db, Error, Layout, blob};

/// The snapshots in `folder`, newest first.
pub fn snapshots(folder: &Path) -> Result<Vec<Version>, Error> {
    version::list(&folder.join("snapshots"))
}

/// Copies a blob file as it is.
fn copy_blob(from: &Layout, to: &Layout, name: &str) -> Result<(), Error> {
    let (Some(src), Some(dst)) = (blob::path(from, name), blob::path(to, name)) else { return Ok(()) };
    if !crate::is_real_file(&src) {
        return Ok(());
    }
    blob::dir_for(to, &dst)?;
    Ok(write_atomic(&dst, &fs::read(src)?)?)
}

impl Db {
    /// Adds a snapshot to `folder` and keeps the newest `keep`, plus one per day like the local
    /// versions, so a busy day cannot push out every older one. Blobs go first, so a snapshot
    /// never names one that is not there yet.
    pub fn back_up(&self, workspace: &Layout, folder: &Path, reason: Reason, keep: usize) -> Result<PathBuf, Error> {
        let to = Layout::new(folder);
        let dir = folder.join("snapshots");
        crate::check_links(&to)?;
        fs::create_dir_all(&dir)?;
        fs::create_dir_all(to.blobs())?;
        crate::private(folder, 0o700);
        // Leftovers of an interrupted backup.
        for file in fs::read_dir(&dir)? {
            let path = file?.path();
            if path.extension().is_some_and(|e| e == "tmp") {
                fs::remove_file(path)?;
            }
        }
        for name in version::blob_names(&self.conn)? {
            // shortcut: a blob already there is not read again; a restore checks it. A workspace blob
            // that is missing is skipped here and reported by the workspace check.
            if !blob::exists(&to, &name) && blob::exists(workspace, &name) {
                copy_blob(workspace, &to, &name)?;
            }
        }
        let path = version::new_path(&dir, reason)?;
        self.copy_to(&path)?;
        let all = snapshots(folder)?;
        let daily = version::newest_per_day(&all.iter().map(|s| s.created).collect::<Vec<_>>(), SystemTime::now());
        for (old, _) in all.iter().zip(daily).skip(keep.max(1)).filter(|(_, daily)| !daily) {
            version::remove(&old.path)?;
        }
        version::sweep_blobs(&to, &snapshots(folder)?, Default::default())?;
        Ok(path)
    }

    /// Whether `snapshot` can be restored into this workspace: it passes the version check, is not of
    /// a newer Folio, and every blob the workspace lacks or has damaged is intact in the folder.
    pub fn check_snapshot(&self, workspace: &Layout, folder: &Path, snapshot: &Path) -> Result<(), Error> {
        let invalid = || Error::VersionInvalid(snapshot.to_owned());
        version::verify_version(snapshot)?;
        if version::schema_of(snapshot)? > self.schema_version()? {
            return Err(invalid());
        }
        let from = Layout::new(folder);
        let lost = |name: &String| blob::get(workspace, name).is_err() && blob::get(&from, name).is_err();
        if version::blob_names_of(snapshot)?.iter().any(lost) {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Brings back the blobs `snapshot` names that the workspace lacks or has damaged.
pub fn restore_blobs(workspace: &Layout, folder: &Path, snapshot: &Path) -> Result<(), Error> {
    let from = Layout::new(folder);
    crate::check_links(&from)?;
    for name in version::blob_names_of(snapshot)? {
        if blob::get(workspace, &name).is_err() {
            copy_blob(&from, workspace, &name)?;
        }
    }
    Ok(())
}
