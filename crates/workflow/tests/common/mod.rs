// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Short forms of `save_transaction`, and reading an account's rows.

#![allow(dead_code, clippy::unwrap_used)] // each test file uses its own share
use folio_core::ports::{EntryRepository, UnitOfWork};
use folio_core::{Entry, EntryDraft, Posting, TransferDraft};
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

/// The rows of one account, each with the id of the reversal that reversed it, if any.
pub fn entries_of<U: UnitOfWork>(uow: &mut U, account_id: Uuid) -> Result<Vec<(Posting, Option<Uuid>)>> {
    let entries = uow.transaction(|tx| Ok::<_, Error>(tx.all_entries()?))?;
    let mut list: Vec<Posting> = entries.iter().flat_map(Entry::postings).filter(|p| p.account_id == account_id).collect();
    list.sort_by_key(|p| p.date);
    let reversals: std::collections::HashMap<Uuid, Uuid> = list.iter().filter_map(|s| Some((s.cancels?, s.id))).collect();
    Ok(list.into_iter().map(|b| (b.id, b)).map(|(id, b)| (b, reversals.get(&id).copied())).collect())
}
