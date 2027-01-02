// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The one search, opened from the top bar: pages and actions, categories, regular payments and
//! transactions of all years.

use std::rc::Rc;

use folio_ui::{App, Editor, Hit, Importer, Main, Page, Search};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode};
use uuid::Uuid;

use super::chart::{int, model};
use super::{Shared, contracts, detail, german, lock, transactions};
use crate::format;

/// The pages the panel names, in its order; "New transaction" and "Import" follow them.
const PLACES: [Page; 13] = [
    Page::Overview,
    Page::Month,
    Page::Timeline,
    Page::Calendar,
    Page::Transactions,
    Page::Budgets,
    Page::Goals,
    Page::Contracts,
    Page::Accounts,
    Page::Reports,
    Page::Settings,
    Page::Categories,
    Page::Imports,
];

#[derive(Debug, Default)]
pub struct Kept {
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
    /// The pages and actions that match what is typed.
    places: Vec<(usize, SharedString)>,
    /// Where each hit on screen leads.
    targets: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Place(usize),
    Category(Uuid),
    Payment(SharedString),
    Transaction(Uuid, String),
    All(String),
}

fn places(names: impl Iterator<Item = SharedString>, query: &str) -> Vec<(usize, SharedString)> {
    names.enumerate().filter(|(_, name)| wf::name_matches(name, query)).take(5).collect()
}

fn publish(shared: &Shared, app: &App, found: &wf::Hits) {
    let german = german(app);
    let hit = |kind, title: SharedString| Hit { kind, at: 0, title, ..Hit::default() };
    let mut hits = Vec::new();
    let mut targets = Vec::new();
    let mut state = lock(shared);
    for (at, name) in &state.search.places {
        hits.push(hit(0, name.clone()));
        targets.push(Target::Place(*at));
    }
    for (id, name) in &found.categories {
        hits.push(hit(1, name.as_str().into()));
        targets.push(Target::Category(*id));
    }
    for r in &found.recurring {
        hits.push(hit(2, r.description.as_str().into()));
        targets.push(Target::Payment(r.id.to_string().into()));
    }
    for row in &found.rows {
        let e = &row.entry;
        let name = e.counterparty.as_deref().filter(|p| !p.is_empty()).unwrap_or(&e.description);
        hits.push(Hit {
            meta: format::date(e.date).into(),
            amount: format::money(e.amount_cents, e.currency, german).into(),
            ..hit(3, name.into())
        });
        targets.push(Target::Transaction(e.id, found.term.clone()));
    }
    if !found.rows.is_empty() {
        hits.push(hit(4, found.term.as_str().into()));
        targets.push(Target::All(found.term.clone()));
    }
    state.search.targets = targets;
    drop(state);
    for (at, shown) in hits.iter_mut().enumerate() {
        shown.at = int(at);
    }
    let ui = app.global::<Search>();
    let typed = ui.get_text().trim().to_lowercase();
    let corrected = !found.term.is_empty() && found.term.to_lowercase() != typed;
    ui.set_corrected(if corrected { found.term.as_str().into() } else { SharedString::default() });
    ui.set_current(0);
    ui.set_hits(model(hits));
}

fn read(shared: &Shared, app: &App) {
    let query = String::from(app.global::<Search>().get_text());
    detail::latest(
        shared,
        app,
        |s| &mut s.search.query,
        move |workspace| wf::search(workspace, &query),
        |shared, app, outcome| match outcome {
            Ok(found) => publish(shared, app, &found),
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn choose(shared: &Shared, app: &App, at: i32) {
    let target = usize::try_from(at).ok().and_then(|i| lock(shared).search.targets.get(i).cloned());
    let Some(target) = target else { return };
    close(shared, app);
    let go = |page| app.global::<Main>().invoke_go(page);
    match target {
        Target::Place(at) => match PLACES.get(at) {
            Some(page) => go(*page),
            None if at == PLACES.len() => app.global::<Editor>().invoke_new_transaction(),
            None => {
                go(Page::Imports);
                app.global::<Importer>().invoke_pick_tab(0);
            }
        },
        Target::Category(id) => {
            transactions::pick_only(shared, app, None, Some((id, None)));
            go(Page::Transactions);
        }
        Target::Payment(id) => contracts::show(shared, app, id, false),
        Target::Transaction(id, term) => {
            transactions::pick_search(shared, app, term);
            go(Page::Transactions);
            detail::select(shared, app, id);
        }
        Target::All(term) => {
            transactions::pick_search(shared, app, term);
            go(Page::Transactions);
        }
    }
}

fn close(shared: &Shared, app: &App) {
    // The counter goes on, so that an answer still on its way stays overtaken.
    let query = lock(shared).search.query + 1;
    lock(shared).search = Kept { query, ..Kept::default() };
    reset(app);
}

/// Closes the panel and forgets what it found.
pub fn reset(app: &App) {
    let ui = app.global::<Search>();
    ui.set_open(false);
    ui.set_text(SharedString::default());
    ui.set_hits(ModelRc::default());
    ui.set_current(0);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Search>();
    callbacks!($ ui, shared, app);
    on!(on_show, |s, app| {
        close(s, &app);
        app.global::<Search>().set_open(true);
    });
    let typing = Rc::new(Timer::default());
    on!(on_typed, |s, app, names| {
        let query = app.global::<Search>().get_text();
        lock(s).search.places = places(names.iter(), &query);
        // Pages show at once; the database is asked after a short pause.
        publish(s, &app, &wf::Hits::default());
        let (s, weak) = (Shared::clone(s), app.as_weak());
        typing.start(TimerMode::SingleShot, transactions::DEBOUNCE, move || {
            if let Some(app) = weak.upgrade() {
                read(&s, &app);
            }
        });
    });
    on!(on_choose, |s, app, at| choose(s, &app, at));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_found_by_what_they_are_called() {
        let names = ["Home", "Budgets", "Saving goals"].map(SharedString::from);
        assert_eq!(places(names.clone().into_iter(), "budgts"), [(1, "Budgets".into())]);
        assert_eq!(places(names.into_iter(), "goal"), [(2, "Saving goals".into())]);
    }
}
