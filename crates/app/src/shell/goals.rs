// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The savings goals page: a card per goal with what is saved and the monthly rate still needed, the
//! form, and the question before a goal goes. Progress is an account's balance, or what a category and the
//! ones below it hold over all time in the main currency.

use super::chart::model;
use super::german;
use super::showing;
use std::collections::HashMap;

use folio_core::{Account, Category, Currency, GoalSource, SavingsGoal, goal};
use folio_ui::{App, Goal, GoalDialog, Goals, GoalsState, Page, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::{Shared, State, detail, lock, main_window};
use super::{dates, figures, rows};
use crate::format;

#[derive(Debug, Default)]
pub struct Kept {
    data: Data,
    draft: Option<Draft>,
    /// The goal a question is about.
    doomed: Option<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

#[derive(Debug, Default)]
struct Data {
    goals: Vec<SavingsGoal>,
    accounts: Vec<(Account, i64)>,
    categories: Vec<Category>,
    /// What each category goal holds, by goal id.
    saved: HashMap<Uuid, Vec<wf::CategorySum>>,
}

/// The open form.
#[derive(Debug)]
struct Draft {
    /// None for a new goal.
    id: Option<Uuid>,
    date: Option<Date>,
    /// From when a category counts.
    start: Date,
    /// The month the date picker shows.
    month: Date,
    by_category: bool,
    /// The sources offered, and the picked one of each list.
    accounts: Vec<(Uuid, String, Currency)>,
    categories: Vec<(Uuid, String)>,
    account: usize,
    category: usize,
}

impl Draft {
    fn source(&self) -> Option<GoalSource> {
        if self.by_category {
            self.categories.get(self.category).map(|(id, _)| GoalSource::Category(*id))
        } else {
            self.accounts.get(self.account).map(|(id, ..)| GoalSource::Account(*id))
        }
    }
}

impl Kept {}

fn load(workspace: &mut wf::Workspace) -> wf::Result<Data> {
    Ok(Data {
        goals: wf::goals(workspace)?,
        accounts: wf::account_balances(workspace)?,
        categories: wf::categories(workspace)?,
        saved: wf::goal_savings(workspace)?,
    })
}

fn main_currency(data: &Data) -> Currency {
    // shortcut: a category goal counts the main currency only, like the budgets; a currency per goal if several are really used.
    figures::currencies(&data.accounts).first().copied().unwrap_or(Currency::EUR)
}

/// Saved so far, its currency, and the source's name.
fn progress(data: &Data, goal: &SavingsGoal) -> (i64, Currency, String) {
    let main = main_currency(data);
    match goal.source {
        GoalSource::Account(id) => data
            .accounts
            .iter()
            .find(|(a, _)| a.id == id)
            .map_or_else(|| (0, main, String::new()), |(a, balance)| (*balance, a.currency, a.name.clone())),
        GoalSource::Category(id) => {
            let names = rows::category_names(&data.categories);
            let name = names.into_iter().find(|(c, _)| c.id == id).map(|(_, name)| name).unwrap_or_default();
            (data.saved.get(&goal.id).map_or(0, |s| figures::sum_within(s, &data.categories, id, main)), main, name)
        }
    }
}

fn card(data: &Data, g: &SavingsGoal, today: Date, german: bool) -> Goal {
    let (saved, currency, source) = progress(data, g);
    let shown = |cents| SharedString::from(format::money(cents, currency, german).trim_start_matches('+'));
    let done = saved >= g.target_cents;
    let percent = i32::try_from(i128::from(saved.max(0)) * 100 / i128::from(g.target_cents.max(1))).unwrap_or(i32::MAX);
    #[allow(clippy::cast_precision_loss)] // an arc, not money
    let fraction = percent.min(100) as f32 / 100.0;
    let rate = g.target_date.and_then(|d| goal::monthly_rate(g.target_cents, saved, d, today));
    Goal {
        id: g.id.to_string().into(),
        name: g.name.as_str().into(),
        by_category: matches!(g.source, GoalSource::Category(_)),
        source: source.into(),
        saved: shown(saved),
        target: shown(g.target_cents),
        percent,
        fraction,
        done,
        rate: rate.map(shown).unwrap_or_default(),
        date: g.target_date.map(|d| format::date(d).into()).unwrap_or_default(),
    }
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Goals>();
    let data = &state.goals.data;
    let (today, german) = (dates::today(), german(app));
    let mut cards: Vec<Goal> = data.goals.iter().map(|g| card(data, g, today, german)).collect();
    cards.sort_by_key(|c| c.done);
    ui.set_cards(model(cards));
    publish_form(state, app);
}

fn publish_form(state: &State, app: &App) {
    let ui = app.global::<Goals>();
    let Some(draft) = &state.goals.draft else { return };
    let names = |list: Vec<&str>| model(list.into_iter().map(SharedString::from).collect());
    ui.set_accounts(names(draft.accounts.iter().map(|(_, n, _)| n.as_str()).collect()));
    ui.set_categories(names(draft.categories.iter().map(|(_, n)| n.as_str()).collect()));
    let data = &state.goals.data;
    let kinds = draft.accounts.iter().filter_map(|(id, ..)| data.accounts.iter().find(|(a, _)| a.id == *id)).map(|(a, _)| a.kind);
    ui.set_account_leads(rows::account_leads(kinds));
    ui.set_category_leads(rows::category_leads(data.categories.iter(), draft.categories.iter().map(|(c, _)| *c)));
    ui.set_account(i32::try_from(draft.account).unwrap_or(0));
    ui.set_category(i32::try_from(draft.category).unwrap_or(0));
    ui.set_by(i32::from(draft.by_category));
    let account = draft.accounts.get(draft.account).filter(|_| !draft.by_category).map(|(.., c)| *c);
    ui.set_currency(account.unwrap_or_else(|| main_currency(&state.goals.data)).to_string().into());
    ui.set_date(draft.date.map(|d| format::date(d).into()).unwrap_or_default());
    ui.set_month(dates::month_of(draft.month));
    ui.set_today(dates::key(dates::today()));
    ui.set_selected(draft.date.map_or(0, dates::key));
    ui.set_start(format::date(draft.start).into());
    ui.set_start_selected(dates::key(draft.start));
    let named = !ui.get_name().trim().is_empty();
    ui.set_valid(named && format::parse_amount(&ui.get_amount()).is_some() && draft.source().is_some());
}

/// Reads the goals again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Goals) {
        return;
    }
    detail::latest(
        shared,
        app,
        |s| &mut s.goals.query,
        load,
        move |shared, app, outcome| {
            let mut state = lock(shared);
            let ui = app.global::<Goals>();
            match outcome {
                Ok(data) => {
                    state.goals.data = data;
                    publish(&state, app);
                    ui.set_state(GoalsState::Ready);
                }
                Err(e) => {
                    drop(state);
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(GoalsState::Failed);
                }
            }
        },
    );
}

pub fn retranslate(shared: &Shared, app: &App) {
    publish(&lock(shared), app);
}

/// Forgets what the closed workspace showed.
pub fn reset(app: &App) {
    let ui = app.global::<Goals>();
    ui.set_state(GoalsState::Loading);
    ui.set_cards(ModelRc::default());
    ui.set_error(SharedString::default());
    close(app);
}

fn close(app: &App) {
    let ui = app.global::<Goals>();
    ui.set_dialog(GoalDialog::None);
    ui.set_saving(false);
    for set in [Goals::set_name, Goals::set_amount, Goals::set_target_name, Goals::set_date, Goals::set_start] {
        set(&ui, SharedString::default());
    }
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_categories(ModelRc::default());
    ui.set_category_leads(ModelRc::default());
}

/// Opens the form for `goal`, or an empty one.
fn open(shared: &Shared, app: &App, id: Option<Uuid>) {
    let mut state = lock(shared);
    let data = &state.goals.data;
    let goal = match id {
        Some(id) => match data.goals.iter().find(|g| g.id == id) {
            Some(goal) => Some(goal),
            None => return,
        },
        None => None,
    };
    let source = goal.map(|g| g.source);
    // Open ones, and the one the goal already has.
    let accounts: Vec<_> = data
        .accounts
        .iter()
        .filter(|(a, _)| !a.archived || source == Some(GoalSource::Account(a.id)))
        .map(|(a, _)| (a.id, a.name.clone(), a.currency))
        .collect();
    let categories: Vec<_> = rows::category_names(&data.categories)
        .into_iter()
        .filter(|(c, _)| !c.archived || source == Some(GoalSource::Category(c.id)))
        .map(|(c, n)| (c.id, n))
        .collect();
    let account = match source {
        Some(GoalSource::Account(id)) => accounts.iter().position(|(a, ..)| *a == id),
        _ => None,
    };
    let category = match source {
        Some(GoalSource::Category(id)) => categories.iter().position(|(c, _)| *c == id),
        _ => None,
    };
    let date = goal.and_then(|g| g.target_date);
    let ui = app.global::<Goals>();
    let german = german(app);
    ui.set_editing(goal.is_some());
    ui.set_name(goal.map(|g| g.name.as_str().into()).unwrap_or_default());
    ui.set_amount(goal.map(|g| format::amount_input(g.target_cents, german).into()).unwrap_or_default());
    let draft = Draft {
        id,
        date,
        start: goal.map_or_else(dates::today, |g| g.start),
        month: date.unwrap_or_else(dates::today),
        by_category: matches!(source, Some(GoalSource::Category(_))),
        account: account.unwrap_or(0),
        category: category.unwrap_or(0),
        accounts,
        categories,
    };
    state.goals.draft = Some(draft);
    ui.set_saving(false);
    ui.set_dialog(GoalDialog::Form);
    publish_form(&state, app);
}

fn change(shared: &Shared, app: &App, edit: impl FnOnce(&mut Draft)) {
    let mut state = lock(shared);
    if let Some(draft) = &mut state.goals.draft {
        edit(draft);
        publish_form(&state, app);
    }
}

/// Runs a change of the goals from an open dialog, which stays on an error.
fn run(shared: &Shared, app: &App, said: ToastKind, job: impl FnOnce(&mut wf::Workspace) -> wf::Result<()> + Send + 'static) {
    let ui = app.global::<Goals>();
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    detail::run(shared, app, job, move |shared, app, outcome| {
        app.global::<Goals>().set_saving(false);
        if let Err(e) = outcome {
            return detail::failed(app, &e);
        }
        {
            let kept = &mut lock(shared).goals;
            (kept.draft, kept.doomed) = (None, None);
        }
        close(app);
        detail::toast(app, said, 0, false, "");
        main_window::changed(shared, app);
    });
}

fn save(shared: &Shared, app: &App) {
    let ui = app.global::<Goals>();
    let goal = {
        let kept = &lock(shared).goals;
        let Some(draft) = &kept.draft else { return };
        let (Some(source), Some(target_cents)) = (draft.source(), format::parse_amount(&ui.get_amount())) else { return };
        let name = ui.get_name().trim().to_owned();
        if name.is_empty() {
            return;
        }
        SavingsGoal { id: draft.id.unwrap_or_else(Uuid::now_v7), name, target_cents, target_date: draft.date, source, start: draft.start }
    };
    run(shared, app, ToastKind::GoalSaved, move |v| wf::save_goal(v, goal).map(drop));
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Goals>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_add, |s, app| open(s, &app, None));
    on!(on_edit, |s, app, id| {
        if let Ok(id) = id.parse() {
            open(s, &app, Some(id));
        }
    });
    on!(on_typed, |s, app| publish_form(&lock(s), &app));
    on!(on_open_date, |s, app| change(s, &app, |d| d.month = d.date.unwrap_or_else(dates::today)));
    on!(on_page_date, |s, app, by| change(s, &app, |d| d.month = dates::month_from(d.month, by).unwrap_or(d.month)));
    on!(on_pick_date, |s, app, key| change(s, &app, |d| d.date = dates::day(key).or(d.date)));
    on!(on_clear_date, |s, app| change(s, &app, |d| d.date = None));
    on!(on_open_start, |s, app| change(s, &app, |d| d.month = d.start));
    on!(on_pick_start, |s, app, key| change(s, &app, |d| d.start = dates::day(key).unwrap_or(d.start)));
    on!(on_pick_by, |s, app, by| change(s, &app, |d| d.by_category = by == 1));
    on!(on_pick_account, |s, app, at| change(s, &app, |d| d.account = usize::try_from(at).unwrap_or(0)));
    on!(on_pick_category, |s, app, at| change(s, &app, |d| d.category = usize::try_from(at).unwrap_or(0)));
    on!(on_save, |s, app| save(s, &app));
    on!(on_ask_delete, |s, app, id| {
        let mut state = lock(s);
        let kept = &mut state.goals;
        let Some(goal) = id.parse::<Uuid>().ok().and_then(|id| kept.data.goals.iter().find(|g| g.id == id)) else { return };
        let ui = app.global::<Goals>();
        ui.set_target_name(goal.name.as_str().into());
        kept.doomed = Some(goal.id);
        ui.set_saving(false);
        ui.set_dialog(GoalDialog::Delete);
    });
    on!(on_delete, |s, app| {
        let Some(id) = lock(s).goals.doomed else { return };
        run(s, &app, ToastKind::GoalDeleted, move |v| wf::delete_goal(v, id).map(drop));
    });
    on!(on_cancel, |s, app| {
        {
            let kept = &mut lock(s).goals;
            (kept.draft, kept.doomed) = (None, None);
        }
        close(&app);
    });
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn a_card_says_what_is_saved_and_what_a_month_takes() {
        let food = Category::new("Holiday", None, None).unwrap();
        let data = Data {
            saved: HashMap::from([(
                Uuid::nil(),
                vec![wf::CategorySum { category: Some(food.id), currency: Currency::EUR, cents: 40_000 }],
            )]),
            categories: vec![food.clone()],
            ..Data::default()
        };
        let today = date!(2026 - 12 - 04);
        let goal = |target, date| {
            SavingsGoal::new(Uuid::nil(), "Trip", target, date, GoalSource::Category(food.id), time::macros::date!(2026 - 01 - 01)).unwrap()
        };
        let open = card(&data, &goal(100_000, Some(date!(2027 - 02 - 01))), today, false);
        assert_eq!((open.percent, open.done, open.rate.as_str(), open.source.as_str()), (40, false, "200.00 €", "Holiday"));
        let done = card(&data, &goal(30_000, None), today, false);
        assert_eq!((done.percent, done.fraction, done.done, done.rate.as_str()), (133, 1.0, true, ""));
    }
}
