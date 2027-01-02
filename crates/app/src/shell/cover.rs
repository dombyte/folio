// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Accounts that will not cover what is planned on them, on Home and Month.

use folio_ui::{App, Cover, Covered, Short};
use folio_workflow as wf;
use slint::{ComponentHandle, SharedString};

use super::chart::model;
use super::{Shared, editor};
use crate::format;

/// What to move so that the account is covered: the gap, rounded up to the next ten.
fn gap(lowest: i64) -> i64 {
    lowest.saturating_neg().saturating_add(999) / 1000 * 1000
}

pub(super) fn publish<'a>(app: &App, cover: impl Iterator<Item = &'a wf::Cover>, german: bool) {
    let cover: Vec<&wf::Cover> = cover.collect();
    let money = |cents, c: &wf::Cover| SharedString::from(format::balance(cents, c.account.currency, german));
    let short = cover.iter().filter_map(|c| {
        Some(Short {
            id: c.account.id.to_string().into(),
            name: c.account.name.as_str().into(),
            amount: money(c.lowest.saturating_neg(), c),
            date: format::date(c.short_on?).into(),
        })
    });
    let all = cover.iter().map(|c| Covered { name: c.account.name.as_str().into(), amount: money(c.at_end, c) });
    let ui = app.global::<Cover>();
    ui.set_short(model(short.collect()));
    ui.set_accounts(model(all.collect()));
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Cover>();
    callbacks!($ ui, shared, app);
    on!(on_transfer, |s, app, id| {
        let Ok(id) = id.parse::<uuid::Uuid>() else { return };
        let today = super::dates::today();
        let state = super::lock(s);
        let Some(session) = &state.session else { return };
        let (shared, weak, generation) = (Shared::clone(s), app.as_weak(), state.generation);
        session.runner.submit_with(
            wf::jobs::Priority::User,
            move |workspace| wf::account_cover(workspace, today),
            move |outcome| {
                super::back(&shared, &weak, generation, move |shared, app| {
                    // Read again: the figure on screen may be from before the last change.
                    let found = outcome.ok().and_then(|all| all.into_iter().find(|c| c.account.id == id && c.short_on.is_some()));
                    if let Some(c) = found {
                        editor::move_money(shared, app, id, false, Some(gap(c.lowest)));
                    }
                });
            },
        );
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_gap_is_rounded_up_to_the_next_ten() {
        assert_eq!([-1, -1000, -1001].map(super::gap), [1000, 1000, 2000]);
    }
}
