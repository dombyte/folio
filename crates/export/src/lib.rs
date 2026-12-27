// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Ways out of and back into a workspace: [`archive`] holds the CSV list export and the full plain ZIP
//! export, [`profile`] the shareable app profile.

use std::fmt;

pub mod archive;
pub mod cards;
pub mod profile;

/// Export errors.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Unknown format or damaged file.
    Damaged,
    /// Written by a newer version of Folio.
    TooNew,
    /// More data than an export can be imported from.
    TooLarge,
    Json(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Damaged => f.write_str("damaged file or unknown format"),
            Self::TooNew => f.write_str("written by a newer version"),
            Self::TooLarge => f.write_str("too much data for one export"),
            Self::Json(e) => write!(f, "JSON: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A new file only its owner can read (0600 on Unix); whatever had the name before goes.
fn create_private(path: &std::path::Path) -> Result<std::fs::File, Error> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Io(e)),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(Error::Io)
}

/// Renames a finished and synced file to its name.
fn put_in_place(part: &std::path::Path, path: &std::path::Path) -> Result<(), Error> {
    std::fs::rename(part, path).map_err(Error::Io)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        // Makes the rename durable; not every file system allows it, and the file is written by then.
        let _ = folio_fs::sync_dir(dir);
    }
    Ok(())
}
