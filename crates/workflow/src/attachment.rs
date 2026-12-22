// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Attachments: the accepted files, their blobs and the data check.

use super::*;

/// The data check: every attachment, missing or damaged ones as notices.
pub fn check_workspace(workspace: &mut Workspace) -> Result<Vec<Notice>> {
    let attachments = workspace.transaction(|tx| tx.attachments().map_err(Error::from))?;
    let mut notices = Vec::new();
    for r in attachments {
        match blob::get(&workspace.layout, &r.blob) {
            Ok(_) => {}
            Err(AttachmentIssue::Missing) => notices.push(Notice::AttachmentMissing { attachment: r.id, entry: r.entry_id }),
            Err(AttachmentIssue::Damaged) => notices.push(Notice::AttachmentDamaged { attachment: r.id, entry: r.entry_id }),
        }
    }
    Ok(notices)
}

/// Opens an attachment. A missing or damaged file is an [`AttachmentIssue`], never an error of the entry.
pub fn open_attachment(workspace: &Workspace, attachment: &Attachment) -> Result<Result<Vec<u8>, AttachmentIssue>> {
    Ok(blob::get(&workspace.layout, &attachment.blob))
}

/// The MIME type an attachment of this name and size gets; other types and bigger files are refused.
pub(crate) fn attachment_type(name: &str, size: u64) -> Result<&'static str> {
    let extension = Path::new(name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let mime = match extension.as_deref() {
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => return Err(Error::UnsupportedAttachment(AttachmentRefusal::Type)),
    };
    if size > MAX_ATTACHMENT_BYTES {
        return Err(Error::UnsupportedAttachment(AttachmentRefusal::TooLarge));
    }
    Ok(mime)
}

/// Whether the file the user picked can be attached, without reading it; returns its MIME type.
pub fn check_attachment_file(file: &Path) -> Result<&'static str> {
    attachment_type(&file.to_string_lossy(), std::fs::metadata(file)?.len())
}

/// Every attachment with whether its file is there. Damage shows on opening and in
/// the data check; reading every file here would make each refresh slow.
pub fn attachments(workspace: &mut Workspace) -> Result<Vec<(Attachment, bool)>> {
    let attachments = workspace.transaction(|tx| tx.attachments())?;
    Ok(attachments
        .into_iter()
        .map(|r| {
            let present = blob::exists(&workspace.layout, &r.blob);
            (r, present)
        })
        .collect())
}

/// Why a file cannot be attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentRefusal {
    /// Not a PDF, PNG or JPEG.
    Type,
    TooLarge,
    Unreadable,
}

/// A file to attach, as its name and content.
pub struct NewFile {
    pub name: String,
    pub content: Vec<u8>,
}

/// The content stays out of logs.
impl fmt::Debug for NewFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewFile").field("name", &self.name).finish_non_exhaustive()
    }
}

/// A file name is never a path: Linux allows a backslash or a line break in one, other systems and
/// the export do not.
pub(crate) fn plain_name(name: &str) -> String {
    name.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\') { '_' } else { c }).collect()
}

/// Writes the file of an attachment; its row, not yet on an entry, is returned.
pub(crate) fn store_blob(workspace: &Workspace, name: &str, content: &[u8]) -> Result<Attachment> {
    let size = content.len() as u64;
    let mime = attachment_type(name, size)?;
    Ok(Attachment {
        id: Uuid::now_v7(),
        entry_id: Uuid::nil(),
        file_name: plain_name(name),
        mime: mime.into(),
        size,
        blob: blob::put(&workspace.layout, content)?,
    })
}
