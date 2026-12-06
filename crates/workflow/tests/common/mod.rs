// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Short forms of `save_transaction`.

#![allow(dead_code, clippy::unwrap_used)] // each test file uses its own share
use folio_core::{EntryDraft, TransferDraft};
use folio_workflow::*;
use uuid::Uuid;

/// Saves `draft`, in place of `editing` if given, with `files` as names and contents.
pub fn save(workspace: &mut Workspace, draft: TransactionDraft, editing: Option<Uuid>, files: &[(&str, &[u8])]) -> Result<Uuid> {
    let add = files.iter().map(|(name, content)| NewFile { name: (*name).into(), content: content.to_vec() }).collect();
    Ok(save_transaction(workspace, SaveTransaction { draft, editing, due: None, add, remove: Vec::new() })?.entry)
}

pub fn create_entry(workspace: &mut Workspace, draft: EntryDraft) -> Result<Uuid> {
    save(workspace, TransactionDraft::Entry(draft), None, &[])
}

pub fn create_transfer(workspace: &mut Workspace, draft: TransferDraft) -> Result<Uuid> {
    save(workspace, TransactionDraft::Transfer(draft), None, &[])
}

pub fn edit_entry(workspace: &mut Workspace, id: Uuid, draft: EntryDraft) -> Result<Uuid> {
    save(workspace, TransactionDraft::Entry(draft), Some(id), &[])
}

/// Records `draft` with one file on it.
pub fn create_with(workspace: &mut Workspace, draft: EntryDraft, name: &str, content: &[u8]) -> Result<Uuid> {
    save(workspace, TransactionDraft::Entry(draft), None, &[(name, content)])
}
