// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Short forms of the saves, for tests.

use folio_core::ports::{EntryRepository, UnitOfWork};
use folio_core::{Entry, EntryDraft, Posting, TransferDraft};
use time::Date;
use uuid::Uuid;

use crate::entry::{TransactionDraft, save};
use crate::recurring::settle;
use crate::{Error, NewFile, Result, SaveTransaction, Workspace, save_transaction};

fn put<U: UnitOfWork>(uow: &mut U, draft: TransactionDraft, editing: Option<Uuid>) -> Result<Uuid> {
    Ok(save(uow, draft, editing, None, &[], &[])?.0)
}

pub fn create_entry<U: UnitOfWork>(uow: &mut U, draft: EntryDraft) -> Result<Uuid> {
    put(uow, TransactionDraft::Entry(draft), None)
}

pub fn create_transfer<U: UnitOfWork>(uow: &mut U, draft: TransferDraft) -> Result<Uuid> {
    put(uow, TransactionDraft::Transfer(draft), None)
}

pub fn edit_entry<U: UnitOfWork>(uow: &mut U, id: Uuid, draft: EntryDraft) -> Result<Uuid> {
    put(uow, TransactionDraft::Entry(draft), Some(id))
}

pub fn edit_transfer<U: UnitOfWork>(uow: &mut U, id: Uuid, draft: TransferDraft) -> Result<Uuid> {
    put(uow, TransactionDraft::Transfer(draft), Some(id))
}

pub fn settle_due<U: UnitOfWork>(uow: &mut U, id: Uuid, due: Date, draft: Option<EntryDraft>) -> Result<Option<Uuid>> {
    uow.transaction(|tx| Ok(settle(tx, id, due, draft.map(crate::entry::TransactionDraft::Entry))?.0))
}

/// Records `draft` with one file on it.
pub fn create_with(workspace: &mut Workspace, draft: EntryDraft, name: &str, content: &[u8]) -> Result<Uuid> {
    let file = NewFile { name: name.into(), content: content.to_vec() };
    let save = SaveTransaction { draft: TransactionDraft::Entry(draft), editing: None, due: None, add: vec![file], remove: Vec::new() };
    Ok(save_transaction(workspace, save)?.entry)
}

/// The rows of one account, each with the id of the reversal that reversed it, if any.
pub fn entries_of<U: UnitOfWork>(uow: &mut U, account_id: Uuid) -> Result<Vec<(Posting, Option<Uuid>)>> {
    let entries = uow.transaction(|tx| Ok::<_, Error>(tx.all_entries()?))?;
    let mut list: Vec<Posting> = entries.iter().flat_map(Entry::postings).filter(|p| p.account_id == account_id).collect();
    list.sort_by_key(|p| p.date);
    let reversals: std::collections::HashMap<Uuid, Uuid> = list.iter().filter_map(|s| Some((s.cancels?, s.id))).collect();
    Ok(list.into_iter().map(|b| (b.id, b)).map(|(id, b)| (b, reversals.get(&id).copied())).collect())
}
