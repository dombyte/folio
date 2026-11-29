// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Attachment files, named by their content: `blobs/ab/<name>`. The same content is stored once.
//! A blob is written before the row that names it and removed only by the cleanup after a version
//! is written. The name is the SHA-256 and the file is
//! the content.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use folio_fs::{sync_dir, write_atomic};

use crate::{AttachmentIssue, Error, Layout, is_real_dir, is_real_file, sha256_hex};

/// Far above the largest attachment the app accepts.
const MAX_BLOB: u64 = 256 * 1024 * 1024;

/// Whether `name` is a blob name; anything else could be a path that climbs out of the folder.
pub fn is_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Where the blob `name` lives; `None` for a name no blob has.
pub fn path(layout: &Layout, name: &str) -> Option<PathBuf> {
    is_name(name).then(|| name.get(..2).map(|prefix| layout.blobs().join(prefix).join(name)))?
}

pub fn exists(layout: &Layout, name: &str) -> bool {
    path(layout, name).is_some_and(|p| is_real_file(&p))
}

/// The folder a blob is written into, made if missing. Never through a link.
pub(crate) fn dir_for(layout: &Layout, path: &Path) -> Result<PathBuf, Error> {
    let dir = path.parent().ok_or_else(|| Error::Damaged("bad blob name".into()))?;
    for part in [layout.blobs().as_path(), dir] {
        if fs::symlink_metadata(part).is_ok() && !is_real_dir(part) {
            return Err(Error::Link(part.to_owned()));
        }
    }
    if !dir.is_dir() {
        fs::create_dir_all(dir)?;
        sync_dir(&layout.blobs())?;
    }
    Ok(dir.to_owned())
}

/// Stores `content` and returns its name. An intact blob of that name stays; a damaged one is
/// written again.
pub fn put(layout: &Layout, content: &[u8]) -> Result<String, Error> {
    let name = sha256_hex(content);
    if get(layout, &name).is_ok() {
        return Ok(name);
    }
    let path = path(layout, &name).ok_or_else(|| Error::Damaged("bad blob name".into()))?;
    dir_for(layout, &path)?;
    write_atomic(&path, content)?;
    Ok(name)
}

/// Reads a blob and checks it against its name.
pub fn get(layout: &Layout, name: &str) -> Result<Vec<u8>, AttachmentIssue> {
    let path = path(layout, name).ok_or(AttachmentIssue::Damaged)?;
    // A link or a pipe instead of the file could point anywhere or never end.
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.len() > MAX_BLOB) {
        return Err(AttachmentIssue::Damaged);
    }
    let data = fs::read(path)
        .map_err(|e| if e.kind() == io::ErrorKind::NotFound { AttachmentIssue::Missing } else { AttachmentIssue::Damaged })?;
    if sha256_hex(&data) == name { Ok(data) } else { Err(AttachmentIssue::Damaged) }
}

/// Removes files that are no blob: temp files of an interrupted write. Only safe while no write runs.
pub(crate) fn remove_strays(layout: &Layout) -> Result<(), Error> {
    if !is_real_dir(&layout.blobs()) {
        return Ok(());
    }
    for file in files(layout)? {
        // Only what `write_atomic` leaves behind: whatever else lies here is not ours to delete.
        if file.file_type()?.is_file() && file.file_name().to_str().is_some_and(|n| n.starts_with(".tmp")) {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

/// Everything in the blob folders; nothing without a `blobs` folder.
fn files(layout: &Layout) -> io::Result<Vec<fs::DirEntry>> {
    let mut found = Vec::new();
    let dirs = match fs::read_dir(layout.blobs()) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(e),
    };
    for dir in dirs {
        let dir = dir?;
        if dir.file_type()?.is_dir() {
            for file in fs::read_dir(dir.path())? {
                found.push(file?);
            }
        }
    }
    Ok(found)
}

/// The names of all blobs. Other files (leftovers of an interrupted write) are not listed.
pub fn list(layout: &Layout) -> Result<Vec<String>, Error> {
    Ok(files(layout)?.iter().filter_map(|f| f.file_name().to_str().filter(|n| is_name(n)).map(str::to_owned)).collect())
}

pub(crate) fn delete(layout: &Layout, name: &str) -> Result<(), Error> {
    match path(layout, name).map(fs::remove_file) {
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
