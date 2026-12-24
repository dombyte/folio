// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! How the overview is arranged. Kept in the workspace: cards name its accounts and categories.

use folio_core::ports::{SettingRepository, UnitOfWork};
use folio_export::cards::{self, Card};

use crate::{Error, Result, Workspace};

/// Workspace setting with the overview's cards.
pub(crate) const KEY: &str = "overview_cards";

/// The cards in their order; none for the standard arrangement.
pub fn overview_cards(workspace: &Workspace) -> Result<Vec<Card>> {
    Ok(cards::decode(&workspace.db.as_ref().ok_or(Error::Closed)?.setting(KEY)?.unwrap_or_default()))
}

pub fn set_overview_cards(workspace: &mut Workspace, all: &[Card]) -> Result<Vec<Card>> {
    let text = cards::encode(all).map_err(Error::Export)?;
    workspace.transaction(|tx| Ok::<_, Error>(tx.write_setting(KEY, &text)?))?;
    Ok(cards::decode(&text))
}
