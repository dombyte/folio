// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Home: everything as it stands today. Net worth with its twelve months, where the money is, the goals,
//! what is left of this month and the budgets that are over.

use std::collections::HashMap;

use folio_core::{Account, AccountKind, Category, Currency, SavingsGoal};
use folio_ui::{App, Gate, Home, HomeDated, HomeGoal, HomeGroup, HomeOver, HomeState, Main, Page};
use folio_workflow as wf;
use folio_workflow::jobs::Priority;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::chart::{model, worth_plot};
use super::dates::today;
use super::figures::{converted, fraction, marked, saved, tone};
use super::{Shared, back, cover, detail, lock, month};
use crate::format;

/// Goals shown, the open ones first.
const GOALS: usize = 5;

#[derive(Debug, Default)]
pub struct Kept {
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

#[derive(Debug)]
struct Data {
    today: Date,
    /// Each account with what it is worth today.
    accounts: Vec<(Account, i64)>,
    /// What each account is worth in the main currency, or as it is without a rate.
    worth_in_main: Vec<(Currency, i64)>,
    net: wf::NetWorth,
    goals: Vec<SavingsGoal>,
    categories: Vec<Category>,
    saved: HashMap<Uuid, Vec<wf::CategorySum>>,
    month: month::Data,
    empty: bool,
}

fn load(workspace: &mut wf::Workspace, today: Date) -> wf::Result<Data> {
    let accounts = super::accounts::values(&wf::account_values(workspace, today)?);
    let year_ago = today.saturating_sub(time::Duration::days(365));
    let categories = wf::categories(workspace)?;
    let amounts: Vec<(Currency, i64)> = accounts.iter().map(|(a, value)| (a.currency, *value)).collect();
    Ok(Data {
        worth_in_main: wf::in_main(workspace, &amounts, today)?,
        net: wf::net_worth(workspace, year_ago, today, None, &[], true)?,
        goals: wf::goals(workspace)?,
        saved: wf::goal_savings(workspace, None)?,
        month: month::this_month(workspace, today)?,
        empty: wf::transaction_page(workspace, &wf::ListFilter::default(), Date::MAX, 0, 1)?.is_empty(),
        today,
        accounts,
        categories,
    })
}

/// Which line of "Where it is" an account adds to.
fn group(kind: AccountKind) -> i32 {
    match kind {
        AccountKind::Checking | AccountKind::Cash | AccountKind::CreditCard => 0,
        AccountKind::Savings => 1,
        AccountKind::Investment => 2,
        AccountKind::Asset => 3,
        AccountKind::Loan => 4,
    }
}

/// The groups that have an account, each with its sum in `currency`; `values` is each account's worth in it,
/// or in its own currency without a rate, which leaves it out as net worth does.
fn groups(accounts: &[(Account, i64)], values: &[(Currency, i64)], currency: Currency) -> Vec<(i32, i64)> {
    (0..5)
        .filter_map(|line| {
            let of = accounts.iter().zip(values).filter(|((a, _), (c, _))| !a.archived && *c == currency && group(a.kind) == line);
            of.map(|(_, (_, v))| *v).reduce(i64::saturating_add).map(|sum| (line, sum))
        })
        .collect()
}

fn publish(data: &Data, app: &App, german: bool) {
    let ui = app.global::<Home>();
    let currency = data.net.currency;
    let balance = |cents| SharedString::from(format::balance(cents, currency, german));
    let values: Vec<i64> = data.net.days.iter().map(wf::DayWorth::total).collect();
    let (first, last) = (values.first().copied().unwrap_or(0), values.last().copied().unwrap_or(0));
    let moved = last.saturating_sub(first);
    ui.set_no_accounts(data.accounts.iter().all(|(a, _)| a.archived));
    let mixed = converted(&data.accounts, currency);
    ui.set_worth(marked(format::balance(last, currency, german), mixed));
    ui.set_change(if data.empty { SharedString::default() } else { format::balance(moved.saturating_abs(), currency, german).into() });
    ui.set_tone(tone(moved));
    let from = data.today.saturating_sub(time::Duration::days(365));
    ui.set_plot(worth_plot(&values, from, currency, german));
    ui.set_missing(model(data.net.missing.iter().map(|c| SharedString::from(c.as_str())).collect()));
    let dated = |name: &str, date: Date| HomeDated { name: name.into(), date: format::date(date).into() };
    ui.set_old_rates(model(data.net.old_rates.iter().map(|(c, date)| dated(c.as_str(), *date)).collect()));
    ui.set_old_values(model(data.net.old_values.iter().map(|(name, date)| dated(name, *date)).collect()));
    let line = |(kind, cents): (i32, i64)| HomeGroup { kind, amount: balance(cents), negative: cents < 0 };
    ui.set_groups(model(groups(&data.accounts, &data.worth_in_main, currency).into_iter().map(line).collect()));

    let main = currency;
    let mut goals: Vec<(&SavingsGoal, (i64, Currency))> =
        data.goals.iter().map(|g| (g, saved(g, &data.accounts, &data.categories, &data.saved, main, (last, currency)))).collect();
    goals.sort_by_key(|(g, (saved, _))| *saved >= g.target_cents);
    let goal = |(g, (saved, c)): (&SavingsGoal, (i64, Currency))| HomeGoal {
        name: g.name.as_str().into(),
        saved: format::balance(saved, c, german).into(),
        target: format::balance(g.target_cents, c, german).into(),
        fraction: fraction(saved, g.target_cents),
    };
    ui.set_goals(model(goals.into_iter().take(GOALS).map(goal).collect()));

    let summary = data.month.glance(data.today, german);
    ui.set_left(summary.left);
    ui.set_short(summary.short);
    ui.set_days_left(summary.days);
    ui.set_recorded(summary.recorded);
    ui.set_behind(summary.behind);
    ui.set_weekday(i32::from(data.today.weekday().number_from_monday()));
    ui.set_day(data.today.day().into());
    ui.set_month(u8::from(data.today.month()).into());
    let over = summary.over.into_iter().map(|(name, over)| HomeOver { name, over });
    ui.set_over(model(over.collect()));
    cover::publish(app, data.month.cover.iter(), german);

    ui.set_state(HomeState::Ready);
}

/// Reads Home again. `then` runs once the answer is on screen, also after a failure.
pub fn read(shared: &Shared, app: &App, then: impl FnOnce(&Shared, &App) + Send + 'static) {
    let mut state = lock(shared);
    state.home.query += 1;
    let (query, generation) = (state.home.query, state.generation);
    let Some(session) = &state.session else {
        drop(state);
        return then(shared, app);
    };
    let (shared, weak) = (Shared::clone(shared), app.as_weak());
    let today = today();
    session.runner.submit_with(
        Priority::User,
        move |workspace| load(workspace, today),
        move |outcome| {
            back(&shared, &weak, generation, move |shared, app| {
                let current = lock(shared).home.query == query;
                if current {
                    match outcome {
                        Ok(data) => publish(&data, app, super::german(app)),
                        Err(e) => {
                            let ui = app.global::<Home>();
                            ui.set_error(detail::error_text(app, &e));
                            ui.set_state(HomeState::Failed);
                        }
                    }
                }
                then(shared, app);
            });
        },
    );
}

/// Reads the page again if it is the one on screen.
pub fn reload(shared: &Shared, app: &App) {
    if app.global::<Gate>().get_screen() == folio_ui::Screen::Open && app.global::<Main>().get_page() == Page::Overview {
        read(shared, app, |_, _| {});
    }
}

/// Forgets what the closed workspace was showing.
pub fn reset(app: &App) {
    let ui = app.global::<Home>();
    ui.set_state(HomeState::Loading);
    ui.set_plot(folio_ui::LinePlot::default());
    ui.set_groups(ModelRc::default());
    ui.set_goals(ModelRc::default());
    ui.set_over(ModelRc::default());
    ui.set_missing(ModelRc::default());
    ui.set_old_rates(ModelRc::default());
    ui.set_old_values(ModelRc::default());
    for empty in [Home::set_worth, Home::set_change, Home::set_left, Home::set_recorded, Home::set_error] {
        empty(&ui, SharedString::default());
    }
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Home>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_is_grouped_by_what_it_is_for() {
        let account = |kind, value, archived| {
            let mut a = Account::new("a", kind, Currency::EUR, 0).expect("an account");
            a.archived = archived;
            (a, value)
        };
        let accounts = [
            account(AccountKind::Checking, 100, false),
            account(AccountKind::CreditCard, -30, false),
            account(AccountKind::Loan, -500, false),
            account(AccountKind::Savings, 900, true),
        ];
        let as_is: Vec<(Currency, i64)> = accounts.iter().map(|(a, v)| (a.currency, *v)).collect();
        assert_eq!(groups(&accounts, &as_is, Currency::EUR), [(0, 70), (4, -500)]);
        assert!(groups(&accounts, &as_is, "USD".parse().expect("a code")).is_empty());
    }
}
