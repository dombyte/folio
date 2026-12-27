// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The private folder for the files the system's viewer or printer reads. It goes on close and exit;
//! one left by a killed app goes at the next start. On Linux it lives in the session's runtime
//! directory, which the system also empties at logout.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

const PREFIX: &str = "folio-view-";
/// Held locked while the folder is in use, so a second instance leaves it alone.
const LOCK: &str = ".lock";

fn base() -> PathBuf {
    let runtime = if cfg!(target_os = "linux") { std::env::var_os("XDG_RUNTIME_DIR") } else { None };
    runtime.map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(std::env::temp_dir)
}

pub struct ViewDir {
    // Dropped first: Windows cannot delete a folder with an open file.
    _lock: File,
    dir: tempfile::TempDir,
}

impl ViewDir {
    pub fn new() -> io::Result<Self> {
        Self::new_in(&base())
    }

    fn new_in(base: &Path) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(PREFIX);
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let dir = builder.tempdir_in(base)?;
        let lock = File::create(dir.path().join(LOCK))?;
        lock.try_lock()?;
        Ok(Self { _lock: lock, dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Removes the folders no running instance holds.
pub fn remove_leftovers() {
    remove_in(&base());
    remove_in(&std::env::temp_dir());
}

fn remove_in(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_str().is_some_and(|n| n.starts_with(PREFIX));
        // `file_type` does not follow a link.
        if !ours || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        // Windows removes the lock first and stops at a file a viewer holds: such a folder is nobody's.
        let free = match File::open(entry.path().join(LOCK)) {
            Ok(f) => f.try_lock().is_ok(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if free {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_nobody_holds_are_removed() {
        let base = tempfile::tempdir().unwrap();
        let live = ViewDir::new_in(base.path()).unwrap();
        let dead = base.path().join("folio-view-dead");
        fs::create_dir(&dead).unwrap();
        fs::write(dead.join(LOCK), b"").unwrap();
        fs::write(dead.join("report.pdf"), b"%PDF").unwrap();
        let half = base.path().join("folio-view-half");
        fs::create_dir(&half).unwrap();
        fs::write(half.join("report.pdf"), b"%PDF").unwrap();
        remove_in(base.path());
        assert!(live.path().exists() && !dead.exists() && !half.exists());
    }
}
