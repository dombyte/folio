// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The calendar: a month grid with the transactions of each day, the open due dates of
//! recurring items and the notice deadlines of contracts, and the picked day in detail.

use super::chart::int as number;
use super::chart::model;
use super::figures;
use super::german;
use super::showing;

use folio_core::recurring::{ContractStatus, contract_status};
use folio_core::{Account, Category, Currency, EntryKind, Interval, Recurring};
use folio_ui::{Agenda, App, CalendarCell, CalendarState, CalendarWeek, DayLine, Deadline, Main, Page, PlannedItem};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::{Date, Duration};
use uuid::Uuid;

use super::{Shared, State, contracts, detail, editor, lock, month, transactions};
use super::{dates, rows};
use crate::format;

/// Lines and dots a day cell shows before "+n more".
const LINES: usize = 2;
const DOTS: usize = 4;
/// Planned payments the side panel names after the picked day.
const NEXT: usize = 3;

#[derive(Debug, Default)]
pub struct Kept {
    /// The first of the month on screen and the picked day; `None` is today's.
    month: Option<Date>,
    selected: Option<Date>,
    data: Data,
    /// What the grid and the day are limited to.
    account: Option<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

impl Kept {
    fn selected(&self) -> Date {
        self.selected.unwrap_or_else(dates::today)
    }

    fn month(&self) -> Date {
        let month = self.month.unwrap_or_else(dates::today);
        month.replace_day(1).unwrap_or(month)
    }

    /// The month and account on screen, which the month's summary shows too.
    pub(super) fn picked(&self) -> (Date, Option<Uuid>) {
        (self.month(), self.account)
    }

    pub(super) fn filter_account(&mut self, account: Option<Uuid>) {
        self.account = account;
    }

    /// Shows the month `first`; today is picked in it if it holds it.
    fn turn_to(&mut self, first: Date) {
        let today = dates::today();
        self.selected = Some(if first == today.replace_day(1).unwrap_or(today) { today } else { first });
        self.month = Some(first);
    }
}

/// What the grid of one month shows.
#[derive(Debug, Default)]
pub(super) struct Data {
    /// The first and last day of the grid: whole weeks around the month.
    days: Option<(Date, Date)>,
    rows: Vec<wf::ListRow>,
    recurring: Vec<Recurring>,
    accounts: Vec<Account>,
    /// Beside `accounts`, for the filter.
    balances: Vec<i64>,
    categories: Vec<(Category, String)>,
    /// What was read for: the picks, without one that is gone.
    pub(super) account: Option<Uuid>,
}

/// The whole weeks, from Monday, that cover the month starting on `first`.
fn grid(first: Date) -> (Date, Date) {
    let from = first.saturating_sub(Duration::days(first.weekday().number_days_from_monday().into()));
    let last = first.replace_day(first.month().length(first.year())).unwrap_or(first);
    let to = last.saturating_add(Duration::days((6 - last.weekday().number_days_from_monday()).into()));
    (from, to)
}

pub(super) fn load(workspace: &mut wf::Workspace, first: Date, account: Option<Uuid>) -> wf::Result<Data> {
    let (from, to) = grid(first);
    let mut with_balances = wf::account_balances(workspace)?;
    rows::by_group(&mut with_balances, |(a, _)| a);
    let (accounts, balances): (Vec<_>, Vec<_>) = with_balances.into_iter().unzip();
    let categories = rows::category_names(&wf::categories(workspace)?);
    let account = account.filter(|id| accounts.iter().any(|a| a.id == *id));
    let filter = wf::ListFilter { from: Some(from), to: Some(to), account, ..wf::ListFilter::default() };
    // Six weeks at most, so the grid's transactions are read whole.
    let count = wf::transaction_days(workspace, &filter)?.iter().map(|d| d.count).sum();
    let mut recurring = wf::recurring(workspace)?;
    recurring.retain(|r| account.is_none_or(|a| r.account_id == a || r.to_account_id == Some(a)));
    Ok(Data {
        days: Some((from, to)),
        rows: wf::transaction_page(workspace, &filter, to, 0, count)?,
        recurring,
        accounts,
        balances,
        categories,
        account,
    })
}

/// What happens on one day.
#[derive(Default)]
struct Day<'a> {
    rows: Vec<&'a wf::ListRow>,
    planned: Vec<&'a Recurring>,
    deadlines: Vec<&'a Recurring>,
}

impl Data {
    fn day(&self, date: Date) -> Day<'_> {
        if !self.days.is_some_and(|(from, to)| (from..=to).contains(&date)) {
            return Day::default();
        }
        // The first deadline from this day on is this day; a grid can hold several of a short renewal.
        let deadline = |r: &&Recurring| {
            r.contract.as_ref().is_some_and(
                |c| matches!(contract_status(c, r.end, date), ContractStatus::Cancellable { deadline, .. } if deadline == date),
            )
        };
        Day {
            rows: self.rows.iter().filter(|r| r.entry.date == date).collect(),
            planned: self.recurring.iter().filter(|r| r.open_dates(date).last() == Some(&date)).collect(),
            deadlines: self.recurring.iter().filter(deadline).collect(),
        }
    }

    fn currency(&self, account: Uuid) -> Currency {
        self.accounts.iter().find(|a| a.id == account).map_or(Currency::EUR, |a| a.currency)
    }
}

/// What the day's transactions in force add up to, transfers aside, by currency.
fn net(rows: &[&wf::ListRow]) -> Vec<(Currency, i64)> {
    let live = rows.iter().filter(|r| r.cancelled_by.is_none() && r.entry.cancels.is_none() && r.entry.kind != EntryKind::Transfer);
    let mut sums: Vec<(Currency, i64)> = Vec::new();
    for row in live {
        figures::add(&mut sums, row.entry.currency, row.entry.amount_cents);
    }
    sums
}

fn net_text(sums: &[(Currency, i64)], german: bool) -> SharedString {
    let text: Vec<String> = sums.iter().map(|(c, v)| format::money(*v, *c, german)).collect();
    text.join(" · ").into()
}

pub(super) fn interval_code(interval: Interval) -> i32 {
    Interval::ALL.iter().position(|i| *i == interval).map_or(0, number)
}

fn cell(data: &Data, date: Date, month: Date, selected: Date, german: bool) -> CalendarCell {
    let day = data.day(date);
    let title = |r: &wf::ListRow| {
        let e = &r.entry;
        e.counterparty.as_deref().filter(|p| !p.is_empty()).unwrap_or(&e.description).to_owned()
    };
    let line = |kind, text: String, amount: String, positive| DayLine { kind, text: text.into(), amount: amount.into(), positive };
    let recorded = day.rows.iter().map(|r| {
        let (e, own) = (&r.entry, data.currency(r.entry.account_id));
        let amount = match e.kind {
            EntryKind::Transfer => format::balance(e.amount_cents.saturating_abs(), own, german),
            _ => format::money(e.amount_cents, e.currency, german),
        };
        line(0, title(r), amount, e.kind == EntryKind::Income)
    });
    let due = |kind, r: &&Recurring| {
        let amount = contracts::planned_amount(r, data.currency(r.account_id), german);
        line(kind, r.description.clone(), amount, r.amount_cents > 0 && r.to_account_id.is_none())
    };
    let planned = day.planned.iter().map(|r| due(1, r));
    let deadlines = day.deadlines.iter().map(|r| line(2, r.description.clone(), String::new(), false));
    let all: Vec<DayLine> = recorded.chain(planned).chain(deadlines).collect();
    CalendarCell {
        key: dates::key(date),
        day: date.day().to_string().into(),
        date: format::date(date).into(),
        today: date == dates::today(),
        selected: date == selected,
        outside: date.month() != month.month(),
        lines: model(all.iter().take(LINES).cloned().collect()),
        more: number(all.len().saturating_sub(LINES)),
        dots: model(all.iter().take(DOTS).map(|l| l.kind).collect()),
        count: number(all.len()),
    }
}

pub(super) fn publish_month(app: &App, month: Date) {
    let ui = app.global::<Agenda>();
    ui.set_month(u8::from(month.month()).into());
    ui.set_year(month.year());
    let today = super::dates::today();
    ui.set_current((month.year(), month.month()) == (today.year(), today.month()));
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Agenda>();
    let kept = &state.calendar;
    let (data, month, selected) = (&kept.data, kept.month(), kept.selected());
    let german = german(app);
    publish_month(app, month);
    publish_accounts(kept, app, german);
    publish_next(kept, app, german);
    let Some((from, to)) = data.days else { return };
    let dates: Vec<Date> = std::iter::successors(Some(from), |d| d.next_day()).take_while(|d| *d <= to).collect();
    let weeks =
        dates.chunks(7).map(|week| CalendarWeek { cells: model(week.iter().map(|d| cell(data, *d, month, selected, german)).collect()) });
    ui.set_weeks(model(weeks.collect()));

    let day = data.day(selected);
    ui.set_today(selected == dates::today());
    ui.set_weekday(i32::from(selected.weekday().number_from_monday()));
    ui.set_day(selected.day().into());
    ui.set_day_month(u8::from(selected.month()).into());
    let rows = day.rows.iter().map(|r| rows::entry_row(r, &data.accounts, &data.categories, wf::CategoryFilter::Any, german, false));
    ui.set_recorded(model(rows.collect()));
    let planned = day.planned.iter().map(|r| PlannedItem {
        id: r.id.to_string().into(),
        name: r.description.as_str().into(),
        interval: interval_code(r.interval),
        amount: contracts::planned_amount(r, data.currency(r.account_id), german).into(),
        positive: r.amount_cents > 0,
        // Due dates are handled in order.
        next: r.open_dates(selected).first() == Some(&selected),
    });
    ui.set_planned(model(planned.collect()));
    let deadlines = day.deadlines.iter().map(|r| Deadline {
        name: r.description.as_str().into(),
        interval: interval_code(r.interval),
        amount: contracts::planned_amount(r, data.currency(r.account_id), german).into(),
    });
    ui.set_deadlines(model(deadlines.collect()));
    ui.set_net(net_text(&net(&day.rows), german));
}

fn publish_accounts(kept: &Kept, app: &App, german: bool) {
    let ui = app.global::<Agenda>();
    let data = &kept.data;
    ui.set_accounts(model(data.accounts.iter().map(|a| SharedString::from(a.name.as_str())).collect()));
    ui.set_account_leads(rows::filter_leads(data.accounts.iter().zip(data.balances.iter().copied()), german));
    let account = kept.account.and_then(|id| data.accounts.iter().position(|a| a.id == id));
    ui.set_account(account.map_or(0, |i| number(i + 1)));
}

/// The first planned payments after the picked day.
fn publish_next(kept: &Kept, app: &App, german: bool) {
    let (today, selected) = (dates::today(), kept.selected());
    let soon = today.max(selected).checked_add(contracts::AHEAD).map(|to| contracts::due(&kept.data.recurring, to)).unwrap_or_default();
    let item = |(date, r): (Date, &Recurring)| contracts::due_item(kept.data.currency(r.account_id), date, r, today, german);
    let next = soon.into_iter().filter(|(date, _)| *date > selected).take(NEXT).map(item);
    app.global::<Agenda>().set_upcoming(model(next.collect()));
}

/// An item with the due date an answer on the picked day is about: its next open one.
fn open_due(shared: &Shared, id: &str) -> Option<(Recurring, Date)> {
    let state = lock(shared);
    let kept = &state.calendar;
    let r = id.parse::<Uuid>().ok().and_then(|id| kept.data.recurring.iter().find(|r| r.id == id))?;
    let to = kept.selected();
    let date = *r.open_dates(to).first()?;
    // On a later day of the item an earlier date is still open: those are handled in order.
    (date == to).then(|| (r.clone(), date))
}

/// Reads the month again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Calendar) {
        return;
    }
    let (month, account) = {
        let state = lock(shared);
        (state.calendar.month(), state.calendar.account)
    };
    publish_month(app, month);
    detail::latest(
        shared,
        app,
        |s| &mut s.calendar.query,
        move |workspace| load(workspace, month, account),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            let ui = app.global::<Agenda>();
            match outcome {
                Ok(data) => {
                    state.calendar.account = data.account;
                    state.calendar.data = data;
                    publish(&state, app);
                    ui.set_state(CalendarState::Ready);
                }
                Err(e) => {
                    drop(state);
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(CalendarState::Failed);
                }
            }
        },
    );
}

/// Forgets what the closed workspace showed.
pub fn reset(app: &App) {
    let ui = app.global::<Agenda>();
    ui.set_state(CalendarState::Loading);
    ui.set_weeks(ModelRc::default());
    ui.set_recorded(ModelRc::default());
    ui.set_planned(ModelRc::default());
    ui.set_deadlines(ModelRc::default());
    ui.set_net(SharedString::default());
    ui.set_upcoming(ModelRc::default());
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_account(0);
    ui.set_error(SharedString::default());
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Agenda>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_step, |s, app, by| {
        {
            let kept = &mut lock(s).calendar;
            let Some(first) = dates::month_from(kept.month(), by) else { return };
            kept.turn_to(first);
        }
        reload(s, &app);
        month::reload(s, &app);
    });
    on!(on_go_today, |s, app| {
        {
            let today = dates::today();
            lock(s).calendar.turn_to(today.replace_day(1).unwrap_or(today));
        }
        reload(s, &app);
        month::reload(s, &app);
    });
    on!(on_pick, |s, app, key| {
        let mut state = lock(s);
        if let Some(day) = dates::day(key) {
            // A day of a neighbouring month is picked without turning to it.
            state.calendar.month = Some(state.calendar.month());
            state.calendar.selected = Some(day);
            publish(&state, &app);
        }
    });
    on!(on_add, |s, app| {
        let day = lock(s).calendar.selected();
        editor::new_on(s, &app, day);
    });
    on!(on_record, |s, app, id| {
        if let Some((item, date)) = open_due(s, &id) {
            editor::record(s, &app, item, date);
        }
    });
    on!(on_tick, |s, app, id| {
        if let Some((item, date)) = open_due(s, &id) {
            contracts::tick(s, &app, item.id, date);
        }
    });
    on!(on_pick_account, |s, app, index| {
        {
            let kept = &mut lock(s).calendar;
            kept.account = usize::try_from(index - 1).ok().and_then(|i| kept.data.accounts.get(i)).map(|a| a.id);
        }
        reload(s, &app);
    });
    on!(on_open, |s, app, id| {
        let day = lock(s).calendar.selected();
        transactions::pick_days(s, &app, day, day);
        app.global::<Main>().invoke_go(Page::Transactions);
        if let Ok(id) = id.parse::<Uuid>() {
            detail::select(s, &app, id);
        }
    });
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn the_grid_is_whole_weeks_and_a_due_date_shows_once_on_its_day() {
        assert_eq!(grid(date!(2026 - 12 - 01)), (date!(2026 - 11 - 30), date!(2027 - 01 - 03)));
        assert_eq!(grid(date!(2027 - 02 - 01)), (date!(2027 - 02 - 01), date!(2027 - 02 - 28)));
        let rent = Recurring {
            to_account_id: None,
            payee: None,
            note: String::new(),
            id: Uuid::now_v7(),
            account_id: Uuid::nil(),
            amount_cents: -90_000,
            interval: Interval::Monthly,
            start: date!(2026 - 12 - 03),
            end: None,
            category_id: None,
            description: "Rent".into(),
            settled_until: None,
            contract: None,
        };
        let data = Data { days: Some(grid(date!(2027 - 01 - 01))), recurring: vec![rent], ..Data::default() };
        assert_eq!(data.day(date!(2027 - 01 - 03)).planned.len(), 1);
        assert!(data.day(date!(2027 - 01 - 04)).planned.is_empty());
        // Outside the grid nothing was read.
        assert!(data.day(date!(2027 - 03 - 03)).planned.is_empty());
    }

    #[test]
    fn every_notice_deadline_in_the_grid_shows() {
        let contract = folio_core::Contract {
            term_until: date!(2026 - 12 - 31),
            notice: Some((1, folio_core::NoticeUnit::Month)),
            renewal_months: Some(1),
            reminder_days: 14,
        };
        let gym = Recurring {
            to_account_id: None,
            payee: None,
            note: String::new(),
            id: Uuid::now_v7(),
            account_id: Uuid::nil(),
            amount_cents: -3_000,
            interval: Interval::Monthly,
            start: date!(2026 - 01 - 01),
            end: None,
            category_id: None,
            description: "Gym".into(),
            settled_until: None,
            contract: Some(contract),
        };
        let data = Data { days: Some(grid(date!(2026 - 12 - 01))), recurring: vec![gym], ..Data::default() };
        let marked: Vec<_> = [date!(2026 - 11 - 30), date!(2026 - 12 - 30), date!(2026 - 12 - 31)]
            .into_iter()
            .filter(|d| !data.day(*d).deadlines.is_empty())
            .collect();
        assert_eq!(marked, [date!(2026 - 11 - 30), date!(2026 - 12 - 31)]);
    }
}
