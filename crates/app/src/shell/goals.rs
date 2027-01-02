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
use folio_ui::{App, Goal, GoalDialog, Goals, GoalsState, MonthBar, Page, ToastKind};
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
    /// Net worth today and its currency, for the goals that follow it.
    net: Option<(i64, Currency)>,
    before: Option<Box<Data>>,
    /// The figures at the end of each of the months before this one, the oldest first.
    months: Vec<Data>,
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
    /// 0 an account, 1 a category, 2 net worth, as the form lists them.
    by: u8,
    /// The sources offered, and the picked one of each list.
    accounts: Vec<(Uuid, String, Currency)>,
    categories: Vec<(Uuid, String)>,
    account: usize,
    category: usize,
}

impl Draft {
    fn source(&self) -> Option<GoalSource> {
        match self.by {
            1 => self.categories.get(self.category).map(|(id, _)| GoalSource::Category(*id)),
            2 => Some(GoalSource::NetWorth),
            _ => self.accounts.get(self.account).map(|(id, ..)| GoalSource::Account(*id)),
        }
    }
}

fn form_code(source: GoalSource) -> u8 {
    match source {
        GoalSource::Account(_) => 0,
        GoalSource::Category(_) => 1,
        GoalSource::NetWorth => 2,
    }
}

fn load(workspace: &mut wf::Workspace) -> wf::Result<Data> {
    let goals = wf::goals(workspace)?;
    // The figure only where a goal follows it; the form needs its currency either way.
    let net = if goals.iter().any(|g| g.source == GoalSource::NetWorth) { net_now(workspace)? } else { (0, wf::main_currency(workspace)?) };
    Ok(Data {
        goals,
        accounts: super::accounts::values(&wf::account_values(workspace, dates::today())?),
        categories: wf::categories(workspace)?,
        saved: wf::goal_savings(workspace, None)?,
        net: Some(net),
        before: None,
        months: Vec::new(),
    })
}

/// How far back the pace of a goal is taken from.
const PACE_MONTHS: i64 = 6;

/// How many months the side panel shows, this one included.
const BARS: i32 = 5;

/// With the figures of [`PACE_MONTHS`] ago, for the pace, and of the month ends for what went in.
fn load_with_past(workspace: &mut wf::Workspace) -> wf::Result<Data> {
    let data = load(workspace)?;
    let today = dates::today();
    let month = today.replace_day(1).unwrap_or(today);
    let ends = (0..BARS).rev().filter_map(|back| dates::month_from(month, -back).and_then(Date::previous_day));
    let days: Vec<Date> = std::iter::once(today.saturating_sub(time::Duration::days(PACE_MONTHS * 30))).chain(ends).collect();
    let mut past = snapshots(workspace, &data, &days)?.into_iter();
    let before = past.next().map(Box::new);
    Ok(Data { before, months: past.collect(), ..data })
}

/// What the goals' sources held on each of `days`, reading the history of balances once.
fn snapshots(workspace: &mut wf::Workspace, data: &Data, days: &[Date]) -> wf::Result<Vec<Data>> {
    let Some(&from) = days.iter().min() else { return Ok(Vec::new()) };
    let today = dates::today();
    let currency = data.net.map_or(Currency::EUR, |n| n.1);
    let net = if data.goals.iter().any(|g| g.source == GoalSource::NetWorth) {
        wf::net_worth(workspace, from, today, Some(currency), &[], false)?.days
    } else {
        Vec::new()
    };
    let followed = |a: &Account| data.goals.iter().any(|g| g.source == GoalSource::Account(a.id));
    let ids: Vec<Uuid> = data.accounts.iter().filter(|(a, _)| followed(a)).map(|(a, _)| a.id).collect();
    // What each goal's account held then: `account_values` would count everything recorded since.
    let held = wf::value_history(workspace, from, today, &ids)?;
    let ends: Vec<Option<Date>> = days.iter().copied().map(Some).collect();
    let saved = wf::goal_savings_at(workspace, &ends)?;
    let mut out = Vec::new();
    for (&then, saved) in days.iter().zip(saved) {
        let at = usize::try_from((then - from).whole_days()).unwrap_or(0);
        let of = |(a, _): &(Account, i64)| Some((a.clone(), *held.get(&a.id)?.get(at)?));
        out.push(Data {
            accounts: data.accounts.iter().filter_map(of).collect(),
            categories: data.categories.clone(),
            saved,
            net: Some((net.get(at).map_or(0, wf::DayWorth::total), currency)),
            ..Data::default()
        });
    }
    Ok(out)
}

/// Net worth today and its currency.
pub(super) fn net_now(workspace: &mut wf::Workspace) -> wf::Result<(i64, Currency)> {
    let today = dates::today();
    let worth = wf::net_worth(workspace, today, today, None, &[], true)?;
    Ok((worth.days.last().map_or(0, |d| d.total()), worth.currency))
}

/// Saved so far, its currency, and the source's name; net worth has none.
fn progress(data: &Data, goal: &SavingsGoal) -> (i64, Currency, String) {
    // Net worth is read in the main currency, whether or not a goal follows it.
    let net = data.net.unwrap_or((0, Currency::EUR));
    let main = net.1;
    let (saved, currency) = figures::saved(goal, &data.accounts, &data.categories, &data.saved, main, net);
    let source = match goal.source {
        GoalSource::Account(id) => data.accounts.iter().find(|(a, _)| a.id == id).map(|(a, _)| a.name.clone()),
        GoalSource::Category(id) => rows::category_names(&data.categories).into_iter().find(|(c, _)| c.id == id).map(|(_, name)| name),
        GoalSource::NetWorth => None,
    };
    (saved, currency, source.unwrap_or_default())
}

fn card(data: &Data, g: &SavingsGoal, today: Date, german: bool) -> Goal {
    let (saved, currency, source) = progress(data, g);
    let shown = |cents| SharedString::from(format::balance(cents, currency, german));
    let done = saved >= g.target_cents;
    let percent = i32::try_from(i128::from(saved.max(0)) * 100 / i128::from(g.target_cents.max(1))).unwrap_or(i32::MAX);
    #[allow(clippy::cast_precision_loss)] // an arc, not money
    let fraction = percent.min(100) as f32 / 100.0;
    let rate = g.target_date.and_then(|d| goal::monthly_rate(g.target_cents, saved, d, today));
    let reached = data.before.as_ref().and_then(|past| {
        // A category goal has only grown since it started.
        let months = match g.source {
            GoalSource::Category(_) => ((today - g.start).whole_days() / 30).clamp(1, PACE_MONTHS),
            _ => PACE_MONTHS,
        };
        goal::reached_by(g.target_cents, saved, progress(past, g).0, months, today)
    });
    // What went in month by month: the difference between the month ends.
    let held: Vec<i64> = data.months.iter().map(|past| progress(past, g).0).chain([saved]).collect();
    let paid: Vec<i64> = held.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
    let most = paid.iter().copied().max().unwrap_or(0).max(1);
    let first = today.replace_day(1).unwrap_or(today);
    let history: Vec<MonthBar> = paid
        .iter()
        .enumerate()
        .map(|(i, cents)| {
            let back = i32::try_from(paid.len() - 1 - i).unwrap_or(0);
            #[allow(clippy::cast_precision_loss)] // a bar height, not money
            let fraction = (*cents).max(0) as f32 / most as f32;
            let month = dates::month_from(first, -back).unwrap_or(first).month();
            MonthBar { month: u8::from(month).into(), fraction, value: shown(*cents) }
        })
        .collect();
    Goal {
        history: model(history),
        needed: if done { SharedString::new() } else { shown(g.target_cents.saturating_sub(saved)) },
        id: g.id.to_string().into(),
        name: g.name.as_str().into(),
        by: i32::from(form_code(g.source)),
        source: source.into(),
        saved: shown(saved),
        target: shown(g.target_cents),
        percent,
        fraction,
        done,
        rate: rate.map(shown).unwrap_or_default(),
        date: g.target_date.map(|d| format::date(d).into()).unwrap_or_default(),
        reached: reached.map_or(0, dates::key),
        fundable: match g.source {
            GoalSource::Account(id) => data.accounts.iter().any(|(a, _)| a.id != id && !a.archived && super::editor::spends(a.kind)),
            _ => false,
        },
    }
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Goals>();
    let data = &state.goals.data;
    let (today, german) = (dates::today(), german(app));
    let mut cards: Vec<Goal> = data.goals.iter().map(|g| card(data, g, today, german)).collect();
    cards.sort_by_key(|c| c.done);
    ui.set_reached(i32::try_from(cards.iter().filter(|c| c.done).count()).unwrap_or(0));
    if !cards.iter().any(|c| c.id == ui.get_picked()) {
        ui.set_picked(SharedString::default());
    }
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
    ui.set_by(i32::from(draft.by));
    let account = draft.accounts.get(draft.account).filter(|_| draft.by == 0).map(|(.., c)| *c);
    let other = data.net.filter(|_| draft.by == 2).map(|(_, c)| c);
    let main = data.net.map_or(Currency::EUR, |(_, c)| c);
    ui.set_currency(format::symbol(&account.or(other).unwrap_or(main)).into());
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
        load_with_past,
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
        by: source.map_or(0, form_code),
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
    on!(on_pick_by, |s, app, by| change(s, &app, |d| d.by = u8::try_from(by).unwrap_or(0)));
    on!(on_pick_account, |s, app, at| change(s, &app, |d| d.account = usize::try_from(at).unwrap_or(0)));
    on!(on_pick_category, |s, app, at| change(s, &app, |d| d.category = usize::try_from(at).unwrap_or(0)));
    on!(on_save, |s, app| save(s, &app));
    on!(on_add_money, |s, app, id| {
        let source = lock(s).goals.data.goals.iter().find(|g| g.id.to_string() == id.as_str()).map(|g| g.source);
        if let Some(GoalSource::Account(account)) = source {
            super::editor::move_money(s, &app, account, false, None);
        }
    });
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
