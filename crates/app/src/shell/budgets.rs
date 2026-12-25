// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The budgets page: a monthly limit per category in the main currency, what was spent of it in the month on
//! screen, and the popover that sets one. A change holds from that month on and can be undone.

use super::chart::model;
use super::dates::month_from;
use super::figures::sum_within;
use super::german;
use super::showing;

use folio_core::budget::{self, Status};
use folio_core::{Budget, Category, Currency};
use folio_ui::{App, BudgetItem, Budgets, BudgetsState, Page, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::{Shared, State, detail, lock};
use super::{dates, figures, rows};
use crate::format;

#[derive(Debug, Default)]
pub struct Kept {
    /// The first of the month on screen; none is the current one.
    month: Option<Date>,
    data: Option<Data>,
    /// The category of the open popover.
    target: Option<Uuid>,
    suggestion: Option<i64>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

#[derive(Debug)]
struct Data {
    month: Date,
    currency: Currency,
    categories: Vec<Category>,
    budgets: Vec<Budget>,
    spending: Vec<wf::CategorySum>,
}

fn this_month() -> Date {
    // shortcut: "today" is the UTC date, like every default date; use the local one once `time` can read the offset safely.
    let today = dates::today();
    today.replace_day(1).unwrap_or(today)
}

fn load(workspace: &mut wf::Workspace, month: Date) -> wf::Result<Data> {
    let last = month.replace_day(month.month().length(month.year())).unwrap_or(month);
    let accounts = wf::account_balances(workspace)?;
    // shortcut: budgets count the main currency only, as the overview does; a currency per budget if several are really used.
    let currency = figures::main_currency(&accounts);
    Ok(Data {
        month,
        currency,
        categories: wf::categories(workspace)?,
        budgets: wf::budgets(workspace)?,
        spending: wf::category_spending(workspace, month, last)?,
    })
}

struct Figures {
    rows: Vec<BudgetItem>,
    unbudgeted: Vec<BudgetItem>,
    /// The sums over the budgets, a sub-category's not counted again under a budgeted parent.
    total: i64,
    spent: i64,
}

fn figures(data: &Data, german: bool) -> Figures {
    let mut page = Figures { rows: Vec::new(), unbudgeted: Vec::new(), total: 0, spent: 0 };
    let limit = |id| budget::budget_in(&data.budgets, id, data.month);
    let mut named = rows::category_names(&data.categories);
    // Each parent right above its sub-categories.
    named.sort_by_cached_key(|(c, _)| {
        let parent = c.parent_id.and_then(|id| data.categories.iter().find(|p| p.id == id));
        (parent.unwrap_or(c).name.to_lowercase(), parent.map_or(c.id, |p| p.id), parent.is_some(), c.name.to_lowercase())
    });
    for (c, name) in named {
        if c.archived {
            continue;
        }
        let used = sum_within(&data.spending, &data.categories, c.id, data.currency).saturating_neg();
        let top = c.parent_id.and_then(|id| data.categories.iter().find(|p| p.id == id));
        let colour = top.map_or(c.color, |p| p.color);
        let mut item = BudgetItem {
            id: c.id.to_string().into(),
            name: name.into(),
            colour: colour.map(rows::rgb).unwrap_or_default(),
            coloured: colour.is_some(),
            spent: format::balance(used, data.currency, german).into(),
            ..BudgetItem::default()
        };
        // Indented only where the parent is listed in the same part of the page.
        if top.is_some_and(|p| !p.archived && limit(p.id).is_some() == limit(c.id).is_some()) {
            item.sub = c.name.as_str().into();
        }
        let Some(limit_cents) = limit(c.id) else {
            page.unbudgeted.push(item);
            continue;
        };
        item.budgeted = true;
        item.limit = format::balance(limit_cents, data.currency, german).into();
        item.rest = format::balance(limit_cents.saturating_sub(used).saturating_abs(), data.currency, german).into();
        item.state = match budget::status(used, limit_cents) {
            Status::Ok => 0,
            Status::Warning => 1,
            Status::Over => 2,
        };
        let percent = i128::from(used.max(0)) * 100 / i128::from(limit_cents);
        item.percent = i32::try_from(percent).unwrap_or(i32::MAX);
        #[allow(clippy::cast_precision_loss)] // a bar width, not money
        let fraction = item.percent as f32 / 100.0;
        item.fraction = fraction;
        // A parent's budget already holds what its sub-categories may spend.
        if !top.is_some_and(|p| !p.archived && limit(p.id).is_some()) {
            page.total = page.total.saturating_add(limit_cents);
            page.spent = page.spent.saturating_add(used);
        }
        page.rows.push(item);
    }
    page
}

fn publish_month(app: &App, month: Date) {
    let ui = app.global::<Budgets>();
    ui.set_month(u8::from(month.month()).into());
    ui.set_year(month.year());
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Budgets>();
    let Some(data) = &state.budgets.data else { return };
    let german = german(app);
    let page = figures(data, german);
    publish_month(app, data.month);
    ui.set_currency(format::symbol(&data.currency).into());
    ui.set_total(format::balance(page.total, data.currency, german).into());
    ui.set_spent(format::balance(page.spent, data.currency, german).into());
    ui.set_rest(format::balance(page.total.saturating_sub(page.spent).saturating_abs(), data.currency, german).into());
    ui.set_over(page.spent > page.total);
    ui.set_rows(model(page.rows));
    ui.set_unbudgeted(model(page.unbudgeted));
    ui.set_suggestion(state.budgets.suggestion.map(|c| format::balance(c, data.currency, german).into()).unwrap_or_default());
    ui.set_state(BudgetsState::Ready);
}

/// Reads the month again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Budgets) {
        return;
    }
    let month = {
        let state = lock(shared);
        state.budgets.month.unwrap_or_else(this_month)
    };
    publish_month(app, month);
    detail::latest(
        shared,
        app,
        |s| &mut s.budgets.query,
        move |v| load(v, month),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            match outcome {
                Ok(data) => {
                    state.budgets.data = Some(data);
                    publish(&state, app);
                }
                Err(e) => {
                    drop(state);
                    let ui = app.global::<Budgets>();
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(BudgetsState::Failed);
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
    let ui = app.global::<Budgets>();
    ui.set_state(BudgetsState::Loading);
    ui.set_rows(ModelRc::default());
    ui.set_unbudgeted(ModelRc::default());
    for set in [Budgets::set_total, Budgets::set_spent, Budgets::set_rest, Budgets::set_error] {
        set(&ui, SharedString::default());
    }
    close(app);
}

fn close(app: &App) {
    let ui = app.global::<Budgets>();
    ui.set_open(false);
    ui.set_target(SharedString::default());
    ui.set_amount(SharedString::default());
    ui.set_suggestion(SharedString::default());
}

fn typed(app: &App) {
    let ui = app.global::<Budgets>();
    ui.set_valid(format::parse_amount(&ui.get_amount()).is_some());
}

fn edit(shared: &Shared, app: &App, id: &str, x: f32, y: f32) {
    let Ok(id) = id.parse::<Uuid>() else { return };
    let ui = app.global::<Budgets>();
    let (currency, month) = {
        let mut state = lock(shared);
        let kept = &mut state.budgets;
        let Some(data) = &kept.data else { return };
        // The month stepped to is still being read: these rows are of another one.
        if kept.month.is_some_and(|m| m != data.month) {
            return;
        }
        let names = rows::category_names(&data.categories);
        let Some((_, name)) = names.iter().find(|(c, _)| c.id == id) else { return };
        let limit = budget::budget_in(&data.budgets, id, data.month);
        ui.set_target(name.as_str().into());
        ui.set_existing(limit.is_some());
        ui.set_amount(limit.map(|c| format::amount_input(c, german(app))).unwrap_or_default().into());
        let found = (data.currency, data.month);
        (kept.target, kept.suggestion) = (Some(id), None);
        found
    };
    ui.set_suggestion(SharedString::default());
    ui.set_anchor_x(x);
    ui.set_anchor_y(y);
    typed(app);
    ui.set_open(true);
    detail::run(
        shared,
        app,
        move |v| wf::budget_suggestion(v, id, currency, month),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            // The popover may be gone or about another category by now.
            if state.budgets.target != Some(id) || !app.global::<Budgets>().get_open() {
                return;
            }
            match outcome {
                Ok(found) => {
                    state.budgets.suggestion = found;
                    let text = found.map(|c| format::balance(c, currency, german(app)).into()).unwrap_or_default();
                    app.global::<Budgets>().set_suggestion(text);
                }
                Err(e) => eprintln!("folio: budget suggestion: {e}"),
            }
        },
    );
}

/// Sets or ends the target's budget from the month on screen.
fn change(shared: &Shared, app: &App, amount_cents: i64, said: ToastKind) {
    let command = {
        let state = lock(shared);
        let kept = &state.budgets;
        let (Some(category_id), Some(data)) = (kept.target, &kept.data) else { return };
        wf::Command::Budget { category_id, month: data.month, amount_cents: Some(amount_cents) }
    };
    close(app);
    detail::command(shared, app, command, said);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Budgets>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_step, |s, app, by| {
        {
            let kept = &mut lock(s).budgets;
            let Some(month) = month_from(kept.month.unwrap_or_else(this_month), by) else { return };
            kept.month = Some(month);
        }
        reload(s, &app);
    });
    on!(on_edit, |s, app, id, x, y| edit(s, &app, &id, x, y));
    on!(on_typed, |_s, app| typed(&app));
    on!(on_use_suggestion, |s, app| {
        let Some(cents) = lock(s).budgets.suggestion else { return };
        app.global::<Budgets>().set_amount(format::amount_input(cents, german(&app)).into());
        typed(&app);
    });
    on!(on_save, |s, app| {
        let Some(cents) = format::parse_amount(&app.global::<Budgets>().get_amount()) else { return };
        change(s, &app, cents, ToastKind::BudgetSaved);
    });
    on!(on_remove, |s, app| change(s, &app, 0, ToastKind::BudgetRemoved));
    on!(on_cancel, |s, app| {
        lock(s).budgets.target = None;
        close(&app);
    });
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn sums_count_a_budget_once() {
        let food = Category::new("Food", None, None).unwrap();
        let bread = Category::new("Bread", Some(&food), None).unwrap();
        let rent = Category::new("Rent", None, None).unwrap();
        let month = date!(2026 - 12 - 01);
        let set = |c: &Category, cents| Budget::new(c.id, month, cents).unwrap();
        let sum = |c: &Category, cents| wf::CategorySum { category: Some(c.id), currency: Currency::EUR, cents };
        let data = Data {
            month,
            currency: Currency::EUR,
            budgets: vec![set(&food, 1_000), set(&bread, 100)],
            spending: vec![sum(&food, -700), sum(&bread, -150), sum(&rent, -50)],
            categories: vec![food, bread, rent],
        };
        let page = figures(&data, false);
        let rows: Vec<_> = page.rows.iter().map(|r| (r.name.to_string(), r.state, r.percent)).collect();
        assert_eq!(rows, [("Food".to_owned(), 1, 85), ("Food › Bread".to_owned(), 2, 150)]);
        assert_eq!((page.total, page.spent, page.unbudgeted.len()), (1_000, 850, 1));
        assert_eq!(page.rows.iter().map(|r| r.sub.as_str()).collect::<Vec<_>>(), ["", "Bread"]);

        // A name that sorts between a parent and its children stays outside; alone in its part a child keeps both names.
        let court = Category::new("Food Court", None, None).unwrap();
        let mut data = Data { categories: data.categories.into_iter().chain([court.clone()]).collect(), ..data };
        data.budgets.push(set(&court, 100));
        let names = |p: &Figures| p.rows.iter().map(|r| r.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&figures(&data, false)), ["Food", "Food › Bread", "Food Court"]);
        data.budgets.remove(0);
        assert_eq!(figures(&data, false).rows[0].sub.as_str(), "");
    }
}
