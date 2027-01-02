// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The month in one view: what is left to spend, what is still to come and where the money went.
//! Its month and account are the calendar's, so both views of the tab show the same.

use std::collections::HashMap;

use folio_core::{Account, AccountKind, Budget, Category, Currency, Recurring, budget};
use folio_ui::{
    App, BehindAccount, DatePoint, LinePoint, Main, MonthBar, MonthCategory, MonthState, MonthView, Page, PanelEntry, TimelineDue,
    TimelineRow,
};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::chart::{self, int, model};
use super::figures::{converted, flow, fraction, left_out, marked, sum_within, tenths};
use super::{Shared, calendar, contracts, cover, dates, detail, editor, german, lock, rows, showing, transactions};
use crate::format;

#[derive(Debug, Default)]
pub struct Kept {
    data: Data,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
    /// The recorded rows the timeline shows, the newest ones; 0 for the first few.
    shown: usize,
    /// The month they were asked for.
    of: Option<Date>,
    /// The category the side panel shows.
    picked: Option<Uuid>,
}

/// Rows the timeline starts with, and how many more each further asking adds.
const FIRST_ROWS: usize = 7;
const MORE_ROWS: usize = 50;
/// Transactions the side panel lists.
const PANEL_ROWS: usize = 4;

#[derive(Debug, Default)]
pub(super) struct Data {
    /// The first and last day of the month.
    days: Option<(Date, Date)>,
    accounts: Vec<(Account, i64)>,
    /// The currency of figures over all accounts.
    main: Option<Currency>,
    /// Payments of an account in another currency, converted by today's rate.
    due_in_main: HashMap<Uuid, i64>,
    account: Option<Uuid>,
    sums: Vec<wf::DaySum>,
    spending: Vec<wf::CategorySum>,
    categories: Vec<Category>,
    budgets: Vec<Budget>,
    recurring: Vec<Recurring>,
    newest: Option<Date>,
    pub(super) cover: Vec<wf::Cover>,
    behind: Option<wf::Behind>,
    /// The expenses of the months before, for a usual one; none for one account alone.
    usual: Vec<Vec<wf::CategorySum>>,
    /// The category the side panel shows, with its newest transactions of the month.
    picked: Option<Uuid>,
    picked_rows: Vec<wf::ListRow>,
    /// The accounts whose balance the timeline follows: the picked one, else the everyday ones.
    followed: Vec<Uuid>,
    /// Their balance at the end of each day, from the one before the month.
    balances: Vec<i64>,
    /// The month's newest transactions, and how many it has.
    rows: Vec<wf::ListRow>,
    count: usize,
}

impl Data {
    /// The currency of the figures: the picked account's, else the one most accounts have.
    fn currency(&self) -> Currency {
        let picked = self.accounts.iter().find(|(a, _)| Some(a.id) == self.account);
        picked.map_or(self.main(), |(a, _)| a.currency)
    }

    /// The due dates still open in the month: in the running one the overdue ones too.
    fn open(&self, today: Date) -> Vec<(Date, &Recurring)> {
        let Some((from, to)) = self.days else { return Vec::new() };
        let currency = self.currency();
        let counts = |r: &&Recurring| {
            let own = || self.accounts.iter().any(|(a, _)| a.id == r.account_id && a.currency == currency);
            match self.account {
                Some(a) => r.account_id == a || r.to_account_id == Some(a),
                None => own() || self.due_in_main.contains_key(&r.id),
            }
        };
        let since = if from <= today { Date::MIN } else { from };
        let mut open: Vec<(Date, &Recurring)> = (self.recurring.iter().filter(counts))
            .flat_map(|r| r.open_dates(to).into_iter().map(move |d| (d, r)))
            .filter(|(d, _)| to >= today && *d >= since)
            .collect();
        open.sort_by(|a, b| (a.0, &a.1.description).cmp(&(b.0, &b.1.description)));
        open
    }
}

/// To the nearest ten of the currency.
fn rounded(cents: i64) -> i64 {
    cents.saturating_add(500 * cents.signum()) / 1000 * 1000
}

/// The month's figures, in cents; `spent` and `coming` are positive.
#[derive(Debug, PartialEq, Eq)]
struct Figures {
    income: i64,
    spent: i64,
    coming: i64,
    left: i64,
}

/// `recorded` is what the month's transactions add up to; `open` the amounts still due, expected income
/// among them.
fn figures((income, expense): (i64, i64), open: impl IntoIterator<Item = i64>) -> Figures {
    let (mut income, spent, mut coming) = (income, expense.saturating_neg(), 0i64);
    for cents in open {
        if cents > 0 {
            income = income.saturating_add(cents);
        } else {
            coming = coming.saturating_sub(cents);
        }
    }
    Figures { income, spent, coming, left: income.saturating_sub(spent).saturating_sub(coming) }
}

/// The running month as Home shows it.
pub(super) struct Glance {
    pub left: SharedString,
    pub short: bool,
    pub days: i32,
    pub recorded: SharedString,
    /// Whether an everyday account has had nothing recorded for a while.
    pub behind: bool,
    /// Each budget that is over, with how much.
    pub over: Vec<(SharedString, SharedString)>,
}

impl Data {
    fn figures(&self, today: Date) -> (Figures, i64) {
        let Some((first, last)) = self.days else { return (figures((0, 0), []), 0) };
        let open = self.open(today);
        let found = figures(
            flow(&self.sums, self.currency(), first, last),
            open.iter().filter(|(_, r)| r.to_account_id.is_none()).map(|(_, r)| self.due(r)),
        );
        let days = if (first..=last).contains(&today) { (last - today).whole_days() + 1 } else { 0 };
        (found, days)
    }

    fn main(&self) -> Currency {
        self.main.unwrap_or(Currency::EUR)
    }

    /// What a payment counts in the figures' currency.
    fn due(&self, r: &Recurring) -> i64 {
        self.due_in_main.get(&r.id).copied().unwrap_or(r.amount_cents)
    }

    /// Whether the figures hold converted amounts.
    fn converted(&self) -> bool {
        self.account.is_none() && converted(&self.accounts, self.main())
    }

    pub(super) fn glance(&self, today: Date, german: bool) -> Glance {
        let (f, days) = self.figures(today);
        let currency = self.currency();
        let over = categories(self, german).into_iter().filter(|c| c.state == 2).map(|c| (c.name, c.left));
        Glance {
            // Without a sign: the words beside it say whether it is left or short.
            left: marked(format::balance(f.left.saturating_abs(), currency, german), self.converted()),
            short: f.left < 0,
            days: i32::try_from(days).unwrap_or_default(),
            recorded: self.newest.map(format::date).unwrap_or_default().into(),
            behind: self.behind.as_ref().is_some_and(|b| !b.accounts.is_empty()),
            over: over.collect(),
        }
    }
}

/// The line of upcoming payments and the timeline.
fn publish_timeline(d: &Data, app: &App, open: &[(Date, &Recurring)], today: Date) {
    let ui = app.global::<MonthView>();
    let Some((first, last)) = d.days else { return };
    let (german, currency) = (german(app), d.currency());
    let money = |cents| SharedString::from(format::money(cents, currency, german));
    let balance = |cents| SharedString::from(format::balance(cents, currency, german));
    // Without an account to follow there is no balance to show.
    let follows = !d.followed.is_empty();
    let running_balance = |cents| if follows { balance(cents) } else { SharedString::default() };
    let text = |date: Date| SharedString::from(format::date(date));

    let start = today.clamp(first, last);
    let dates: Vec<Date> = open.iter().map(|(date, _)| (*date).max(start)).collect();
    let point = |(at, date, range): (f32, Date, std::ops::Range<usize>)| {
        let items = &open[range];
        let name = items.first().map(|(_, r)| r.description.as_str()).unwrap_or_default();
        // Transfers are no spending: they only count in a point that holds nothing else.
        let moves = items.iter().all(|(_, r)| r.to_account_id.is_some());
        let counted = items.iter().filter(|(_, r)| moves || r.to_account_id.is_none());
        let sum = counted.fold(0i64, |s, (_, r)| s.saturating_add(d.due(r)));
        let amount = if moves { balance(sum.saturating_abs()) } else { money(sum) };
        DatePoint { fraction: at, date: text(date), name: name.into(), amount, count: int(items.len()) }
    };
    ui.set_points(model(places(&dates, start, last).into_iter().map(point).collect()));

    let closing = d.balances.last().copied().unwrap_or(0);
    let now = usize::try_from((start - first).whole_days() + 1).ok().and_then(|i| d.balances.get(i)).copied();
    ui.set_today_balance(running_balance(if today > last { closing } else { now.unwrap_or(closing) }));

    let accounts: Vec<Account> = d.accounts.iter().map(|(a, _)| a.clone()).collect();
    let names = rows::category_names(&d.categories);
    let after = balances_after(&d.rows, &d.followed, closing);
    // Oldest first: the timeline runs downwards.
    let recorded = d.rows.iter().zip(after).rev().map(|(row, after)| {
        let tx = rows::entry_row(row, &accounts, &names, wf::CategoryFilter::Any, german, false);
        TimelineRow {
            weekday: row.entry.date.weekday().number_from_monday().into(),
            day: row.entry.date.day().into(),
            coloured: tx.coloured,
            colour: tx.category_color,
            id: tx.id,
            entry_kind: tx.entry_kind,
            parts: tx.parts,
            title: tx.title,
            date: text(row.entry.date),
            account: tx.account,
            other: tx.other,
            amount: tx.amount,
            balance: running_balance(after),
        }
    });
    ui.set_rows(model(recorded.collect()));
    // As many as the button brings.
    ui.set_earlier(int(d.count.saturating_sub(d.rows.len()).min(MORE_ROWS)));

    // A later month starts after what is still open before it.
    let touched = |r: &Recurring| d.followed.contains(&r.account_id) || r.to_account_id.is_some_and(|a| d.followed.contains(&a));
    // What a payment changes in the followed accounts; a transfer between two of them changes nothing.
    let change = |r: &Recurring| moved(r.amount_cents, r.account_id, r.to_account_id.map(|to| (to, -r.amount_cents)), &d.followed);
    let before = (d.recurring.iter().filter(|r| first > today && touched(r)))
        .flat_map(|r| r.open_dates(first.previous_day().unwrap_or(first)).into_iter().map(move |_| change(r)));
    let ahead = before.fold(0i64, i64::saturating_add);
    let mut expected = closing.saturating_add(ahead);
    let mut seen = Vec::new();
    let mut planned = Vec::new();
    for (date, r) in open.iter().filter(|(_, r)| touched(r)) {
        expected = expected.saturating_add(change(r));
        let item = contracts::due_item(currency, *date, r, today, german);
        let name_of = |id: Uuid| accounts.iter().find(|a| a.id == id).map(|a| SharedString::from(a.name.as_str())).unwrap_or_default();
        // Where this payment is the one that takes its account below zero.
        // An overdue date counts as today there.
        let short = d.cover.iter().find(|c| c.account.id == r.account_id && c.short_on == Some((*date).max(today)));
        let (category, colour) = rows::category(&names, r.category_id);
        planned.push(TimelineDue {
            weekday: date.weekday().number_from_monday().into(),
            day: date.day().into(),
            month: u8::from(date.month()).into(),
            account: name_of(r.account_id),
            other: r.to_account_id.map(name_of).unwrap_or_default(),
            account_id: r.account_id.to_string().into(),
            category: category.unwrap_or_default(),
            coloured: colour.is_some(),
            colour: colour.unwrap_or_default(),
            interval: calendar::interval_code(r.interval),
            short: short.map(|c| format::balance(c.lowest.saturating_neg(), c.account.currency, german).into()).unwrap_or_default(),
            last: r.settled_until.map(text).unwrap_or_default(),
            id: item.id,
            name: item.name,
            days: item.days,
            date: item.date,
            amount: item.amount,
            positive: item.positive,
            balance: running_balance(expected),
            next: !seen.contains(&r.id),
        });
        seen.push(r.id);
    }
    ui.set_end_balance(running_balance(expected));
    ui.set_end_warns(today <= last && (follows && expected < 0 || planned.iter().any(|p| !p.short.is_empty())));
    ui.set_planned(model(planned));
    if !planned_ids(&ui).any(|id| id == ui.get_due_picked()) {
        ui.set_due_picked(SharedString::default());
    }
    let running = (first..=last).contains(&today);
    ui.set_today_weekday(today.weekday().number_from_monday().into());
    ui.set_today_day(if running { today.day().into() } else { 0 });

    // The line: recorded up to today, what is planned from there on.
    let days = usize::from(last.day());
    let now = if today < first { 0 } else { usize::from(today.clamp(first, last).day()) };
    let recorded: Vec<i64> = d.balances.iter().skip(1).take(now).copied().collect();
    let start_of_planned = now.max(1);
    let after = |day: usize| {
        let due = open.iter().filter(|(date, r)| touched(r) && usize::from((*date).max(start).day()) <= day);
        let held = d.balances.get(day).copied().unwrap_or(closing);
        due.fold(held.saturating_add(ahead), |sum, (_, r)| sum.saturating_add(change(r)))
    };
    let coming: Vec<i64> = if today > last || !follows { Vec::new() } else { (start_of_planned..=days).map(after).collect() };
    // From 10,000 on the labels count in thousands, which needs steps of at least a hundred.
    let large = recorded.iter().chain(&coming).any(|v| v.unsigned_abs() >= 1_000_000);
    let (low, high, step) = chart::scale(recorded.iter().chain(&coming).copied(), if large { 10_000 } else { 100 }, false);
    let (solid, dashed) = step_paths(&recorded, &coming, days, low, high);
    ui.set_plot_ticks(chart::ticks(low, high, step, 100, german));
    ui.set_plot_solid(solid.into());
    ui.set_plot_dashed(dashed.into());
    let at = recorded.last().filter(|_| running).map(|v| chart::height(*v, low, high));
    ui.set_plot_now(at.unwrap_or(-1.));
    // One point a day for the pointer: what was recorded, then what is planned from the day it starts on.
    let offset = recorded.len().saturating_sub(1);
    let held = |i: usize| recorded.get(i).or_else(|| coming.get(i - offset)).copied();
    let day = |i: usize| {
        let (value, date) = (held(i)?, first.replace_day(u8::try_from(i + 1).ok()?).ok()?);
        Some(LinePoint { date: dates::key(date), kind: 0, at: chart::height(value, low, high), text: balance(value), unit: 0 })
    };
    ui.set_plot_days(model((0..days).map_while(day).collect()));
    ui.set_plot_recorded(int(recorded.len()));
}

fn planned_ids(ui: &MonthView) -> impl Iterator<Item = SharedString> {
    let planned = ui.get_planned();
    (0..planned.row_count()).filter_map(move |i| planned.row_data(i)).map(|p| p.id)
}

/// The recorded balance as steps from the first day, and the planned one dashed from where it ends, both in a
/// square of side [`chart::BOX`]. `coming` starts on the day `recorded` ends, or on the first.
fn step_paths(recorded: &[i64], coming: &[i64], days: usize, low: i64, high: i64) -> (String, String) {
    let side = i64::try_from(chart::BOX).unwrap_or(1000);
    let across = |day: usize| i64::try_from(day).unwrap_or(0) * side / i64::try_from(days.max(2) - 1).unwrap_or(1);
    #[allow(clippy::cast_possible_truncation)] // a place in the square
    let down = |value: i64| side - (f64::from(chart::height(value, low, high)) * side as f64) as i64;
    let mut solid = String::new();
    for (day, value) in recorded.iter().enumerate() {
        let (x, y) = (across(day), down(*value));
        solid.push_str(&if day == 0 { format!("M {x} {y} ") } else { format!("L {x} {} L {x} {y} ", down(recorded[day - 1])) });
    }
    // Slint draws no dashed lines, so the line is its dashes.
    const DASH: i64 = 9;
    const GAP: i64 = 7;
    let mut dashed = String::new();
    let mut dash = |(x, y): (i64, i64), (to_x, to_y): (i64, i64)| {
        let length = (to_x - x).abs() + (to_y - y).abs();
        let mut at = 0;
        while at < length {
            let end = (at + DASH).min(length);
            let point = |at: i64| (x + (to_x - x) * at / length, y + (to_y - y) * at / length);
            let ((ax, ay), (bx, by)) = (point(at), point(end));
            dashed.push_str(&format!("M {ax} {ay} L {bx} {by} "));
            at = end + GAP;
        }
    };
    let first = recorded.len().saturating_sub(1);
    let mut from = recorded.last().or(coming.first()).map(|v| (across(first), down(*v)));
    for (i, value) in coming.iter().enumerate() {
        let Some((x, y)) = from else { break };
        let (next_x, next_y) = (across(first + i), down(*value));
        dash((x, y), (next_x, y));
        dash((next_x, y), (next_x, next_y));
        from = Some((next_x, next_y));
    }
    (solid, dashed)
}

/// The month of `today` over all accounts.
pub(super) fn this_month(workspace: &mut wf::Workspace, today: Date) -> wf::Result<Data> {
    load(workspace, today.replace_day(1).unwrap_or(today), None, 0, None)
}

/// What a row changes in the accounts `followed`. A transfer has a row for each side, so only its own counts.
fn effect(row: &wf::ListRow, followed: &[Uuid]) -> i64 {
    if followed.contains(&row.entry.account_id) { row.entry.amount_cents } else { 0 }
}

/// `amount` as it shows on `account`; a transfer's `other` side moves by its own amount.
fn moved(amount: i64, account: Uuid, other: Option<(Uuid, i64)>, followed: &[Uuid]) -> i64 {
    let own = if followed.contains(&account) { amount } else { 0 };
    own.saturating_add(other.filter(|(a, _)| followed.contains(a)).map_or(0, |(_, amount)| amount))
}

/// The balance after each row, newest first, ending at `closing`.
fn balances_after(rows: &[wf::ListRow], followed: &[Uuid], closing: i64) -> Vec<i64> {
    let back = |balance: &mut i64, row| {
        let after = *balance;
        *balance = balance.saturating_sub(effect(row, followed));
        Some(after)
    };
    rows.iter().scan(closing, back).collect()
}

/// Payments closer than this part of the line share a point: their labels would touch.
const APART: f32 = 0.14;

/// Each date's place on the line from `from` to `to`, grouped: (place, first date, index range).
fn places(dates: &[Date], from: Date, to: Date) -> Vec<(f32, Date, std::ops::Range<usize>)> {
    let span = (to - from).whole_days().max(1);
    let mut out: Vec<(f32, Date, std::ops::Range<usize>)> = Vec::new();
    for (i, date) in dates.iter().enumerate() {
        let at = fraction((*date - from).whole_days(), span);
        match out.last_mut().filter(|(start, _, _)| at - *start < APART) {
            Some((_, _, range)) => range.end = i + 1,
            None => out.push((at, *date, i..i + 1)),
        }
    }
    out
}

fn load(workspace: &mut wf::Workspace, first: Date, account: Option<Uuid>, take: usize, picked: Option<Uuid>) -> wf::Result<Data> {
    let last = first.replace_day(first.month().length(first.year())).unwrap_or(first);
    let mut accounts = wf::account_balances(workspace)?;
    rows::by_group(&mut accounts, |(a, _)| a);
    let account = account.filter(|id| accounts.iter().any(|(a, _)| a.id == *id));
    let filter = wf::ListFilter { from: Some(first), to: Some(last), account, ..wf::ListFilter::default() };
    let all = wf::ListFilter { account, ..wf::ListFilter::default() };
    let today = dates::today();
    // The months before, for a usual one; none for one account alone.
    let usual = if account.is_some() { Vec::new() } else { wf::monthly_expenses(workspace, first)? };
    // The same months as the guess about unrecorded days needs, in the running month.
    let months = (account.is_none() && (first..=last).contains(&today)).then_some(usual.as_slice());
    let behind = wf::records_behind(workspace, today, months)?;
    let mut data = Data {
        days: Some((first, last)),
        sums: wf::transaction_days(workspace, &filter)?,
        spending: wf::category_expenses(workspace, &filter)?,
        categories: wf::categories(workspace)?,
        // Budgets count all accounts, so one account alone has none to compare with.
        budgets: if account.is_some() { Vec::new() } else { wf::budgets(workspace)? },
        recurring: wf::recurring(workspace)?,
        cover: wf::account_cover(workspace, dates::today())?,
        behind,
        usual,
        newest: wf::transaction_page(workspace, &all, dates::today(), 0, 1)?.first().map(|r| r.entry.date),
        main: Some(wf::main_currency(workspace)?),
        accounts,
        account,
        ..Data::default()
    };
    if account.is_none() {
        let currency_of = |id: Uuid| data.accounts.iter().find(|(a, _)| a.id == id).map(|(a, _)| a.currency);
        let foreign: Vec<(Uuid, (Currency, i64))> = (data.recurring.iter())
            .filter_map(|r| currency_of(r.account_id).filter(|c| *c != data.main()).map(|c| (r.id, (c, r.amount_cents))))
            .collect();
        let amounts: Vec<(Currency, i64)> = foreign.iter().map(|(_, amount)| *amount).collect();
        let converted = wf::in_main(workspace, &amounts, dates::today())?;
        let kept = foreign.iter().zip(converted).filter(|(_, (c, _))| *c == data.main());
        data.due_in_main = kept.map(|((id, _), (_, cents))| (*id, cents)).collect();
    }
    if let Some(id) = picked.filter(|id| data.categories.iter().any(|c| c.id == *id)) {
        let within = wf::ListFilter { category: wf::CategoryFilter::Only(id), ..filter.clone() };
        data.picked = Some(id);
        data.picked_rows = wf::transaction_page(workspace, &within, Date::MAX, 0, PANEL_ROWS)?;
    }
    let currency = data.currency();
    // shortcut: the timeline's balance follows the everyday accounts in this currency only; convert every step
    // if people keep daily money in another one.
    let everyday = |a: &Account| {
        !a.archived && a.currency == currency && matches!(a.kind, AccountKind::Checking | AccountKind::Cash | AccountKind::CreditCard)
    };
    data.followed = data.accounts.iter().filter(|(a, _)| account.map_or_else(|| everyday(a), |id| a.id == id)).map(|(a, _)| a.id).collect();
    // No account to follow would read as all of them.
    if !data.followed.is_empty() {
        let before = first.previous_day().unwrap_or(first);
        // Not `now`: what is dated after the month is no part of it, and the rows end with the month.
        let series = wf::net_worth(workspace, before, last, Some(currency), &data.followed, false)?;
        data.balances = series.days.iter().map(wf::DayWorth::total).collect();
    }
    data.rows = wf::transaction_page(workspace, &filter, Date::MAX, 0, take)?;
    data.count = data.sums.iter().map(|d| d.count).sum();
    Ok(data)
}

fn categories(d: &Data, german: bool) -> Vec<MonthCategory> {
    let Some((first, _)) = d.days else { return Vec::new() };
    let currency = d.currency();
    let money = |cents| SharedString::from(format::balance(cents, currency, german));
    let top = d.categories.iter().filter(|c| c.parent_id.is_none());
    let mut out: Vec<(i64, MonthCategory)> = top
        .filter_map(|c| {
            let spent = sum_within(&d.spending, &d.categories, c.id, currency).saturating_neg();
            let limit = budget::limit_in(&d.budgets, &d.categories, c.id, first).map(budget::Limit::total);
            if spent == 0 && limit.is_none() {
                return None;
            }
            let colour = c.color.map(rows::rgb);
            let state = limit.map_or(0, |limit| match budget::status(spent, limit) {
                budget::Status::Ok => 0,
                budget::Status::Warning => 1,
                budget::Status::Over => 2,
            });
            let months: Vec<i64> = d.usual.iter().map(|m| sum_within(m, &d.categories, c.id, currency).saturating_neg()).collect();
            let row = MonthCategory {
                usual: budget::suggestion(&months).filter(|u| *u > 0).map(money).unwrap_or_default(),
                id: c.id.to_string().into(),
                name: c.name.as_str().into(),
                color: colour.unwrap_or_default(),
                coloured: colour.is_some(),
                spent: money(spent),
                limit: limit.map(money).unwrap_or_default(),
                // Without its sign: a row that is over says so in words.
                left: limit.map(|l| money(l.saturating_sub(spent).saturating_abs())).unwrap_or_default(),
                percent: i32::try_from(limit.and_then(|l| tenths(spent, l)).unwrap_or(0) / 10).unwrap_or(i32::MAX),
                fraction: limit.map_or(0., |l| fraction(spent, l)),
                state,
            };
            Some((spent, row))
        })
        .collect();
    let without: i64 = d.spending.iter().filter(|s| s.category.is_none() && s.currency == currency).map(|s| s.cents).sum();
    if without != 0 {
        let row = MonthCategory { id: "none".into(), spent: money(without.saturating_neg()), ..MonthCategory::default() };
        out.push((without.saturating_neg(), row));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    out.into_iter().map(|(_, row)| row).collect()
}

/// The side panel: the month's newest transactions, and the picked category.
fn publish_side(d: &Data, app: &App, listed: &[MonthCategory]) {
    let ui = app.global::<MonthView>();
    let (german, currency) = (german(app), d.currency());
    let money = |cents| SharedString::from(format::balance(cents, currency, german));
    let accounts: Vec<Account> = d.accounts.iter().map(|(a, _)| a.clone()).collect();
    let names = rows::category_names(&d.categories);
    let entry = |row: &wf::ListRow| {
        let tx = rows::entry_row(row, &accounts, &names, wf::CategoryFilter::Any, german, false);
        PanelEntry { id: tx.id, date: format::date(row.entry.date).into(), title: tx.title, amount: tx.amount }
    };
    ui.set_latest(model(d.rows.iter().take(PANEL_ROWS).map(entry).collect()));
    ui.set_picked_latest(model(d.picked_rows.iter().map(entry).collect()));
    let found = d.picked.and_then(|id| listed.iter().find(|c| c.id == id.to_string().as_str()));
    ui.set_picked(found.cloned().unwrap_or_default());
    let (Some(id), Some((first, _))) = (d.picked.filter(|_| found.is_some()), d.days) else {
        return ui.set_picked_bars(ModelRc::default());
    };
    // Oldest first, the month on screen last.
    let spent = |sums: &[wf::CategorySum]| sum_within(sums, &d.categories, id, currency).saturating_neg();
    let mut months: Vec<i64> = d.usual.iter().rev().map(|m| spent(m)).collect();
    months.push(spent(&d.spending));
    let most = months.iter().copied().max().unwrap_or(0).max(1);
    let back = i32::try_from(months.len()).unwrap_or(1) - 1;
    let bar = |(i, cents): (usize, &i64)| {
        let month = dates::month_from(first, int(i) - back).unwrap_or(first).month();
        MonthBar { month: i32::from(u8::from(month)), fraction: fraction(*cents, most), value: money(*cents) }
    };
    ui.set_picked_bars(model(months.iter().enumerate().map(bar).collect()));
}

fn publish(data: &Data, app: &App) {
    let ui = app.global::<MonthView>();
    let Some((first, last)) = data.days else { return };
    let (german, today, currency) = (german(app), dates::today(), data.currency());
    let balance = |cents| SharedString::from(format::balance(cents, currency, german));
    let open = data.open(today);
    publish_timeline(data, app, &open, today);
    let (f, days) = data.figures(today);
    ui.set_current((first..=last).contains(&today));
    ui.set_month(u8::from(first.month()).into());
    ui.set_end_day(last.day().into());
    let planned: i64 = open.iter().filter(|(_, r)| r.to_account_id.is_none()).map(|(_, r)| data.due(r).max(0)).fold(0, i64::saturating_add);
    let written = |cents: i64| if planned > 0 { balance(cents) } else { SharedString::default() };
    ui.set_income_recorded(written(f.income.saturating_sub(planned)));
    ui.set_income_planned(written(planned));
    ui.set_past(last < today);
    ui.set_days_left(i32::try_from(days).unwrap_or_default());
    ui.set_recorded(data.newest.map(format::date).unwrap_or_default().into());
    let mixed = data.converted();
    let total = |cents| marked(format::balance(cents, currency, german), mixed);
    ui.set_left(total(f.left.saturating_abs()));
    ui.set_short(f.left < 0);
    ui.set_daily(if days > 0 && f.left > 0 { balance(f.left / days) } else { SharedString::default() });
    ui.set_income(total(f.income));
    ui.set_spent(total(f.spent));
    ui.set_coming(total(f.coming));
    // A payment in a currency without a rate is named too.
    let unrated = data.recurring.iter().filter(|r| data.account.is_none() && !data.due_in_main.contains_key(&r.id));
    let unrated = unrated.filter(|r| data.days.is_some_and(|(_, to)| !r.open_dates(to).is_empty()));
    let unrated = unrated.filter_map(|r| data.accounts.iter().find(|(a, _)| a.id == r.account_id).map(|(a, _)| a.currency));
    ui.set_left_out(left_out(data.sums.iter().map(|s| s.currency).chain(unrated), currency));
    // The bar is the income; a month that spends more is as long as what it spends.
    let used = f.spent.saturating_add(f.coming);
    let whole = f.income.max(used).max(1);
    ui.set_spent_part(fraction(f.spent, whole));
    ui.set_coming_part(fraction(f.coming, whole));
    ui.set_over_part(fraction(used.saturating_sub(f.income).max(0), whole));
    // A payment reads in its account's own currency.
    let own = |r: &Recurring| data.accounts.iter().find(|(a, _)| a.id == r.account_id).map_or(currency, |(a, _)| a.currency);
    let item = |(date, r): &(Date, &Recurring)| contracts::due_item(own(r), *date, r, today, german);
    ui.set_upcoming(model(open.iter().map(item).collect()));
    let listed = categories(data, german);
    publish_side(data, app, &listed);
    ui.set_categories(model(listed));
    ui.set_accounts(model(data.accounts.iter().map(|(a, _)| SharedString::from(a.name.as_str())).collect()));
    // It looks ahead from today, so another month has nothing to say about it.
    let current = data.days.is_some_and(|(from, to)| (from..=to).contains(&today));
    let cover = data.cover.iter().filter(|c| current && data.account.is_none_or(|a| c.account.id == a));
    cover::publish(app, cover, german);
    let behind = data.behind.as_ref().filter(|_| current && data.account.is_none());
    let stale = behind.map_or(&[][..], |b| &b.accounts);
    let line = |(name, date): &(String, Date)| BehindAccount { name: name.as_str().into(), date: format::date(*date).into() };
    ui.set_behind(model(stale.iter().map(line).collect()));
    // To the nearest ten: it is a guess.
    let usual = behind.and_then(|b| b.missing).filter(|m| *m > 0);
    let written = |cents: i64| SharedString::from(format::balance(cents, currency, german));
    ui.set_usual_missing(usual.map(|m| written(rounded(m))).unwrap_or_default());
    ui.set_usual_left(usual.map(|m| written(rounded(f.left.saturating_sub(m)))).unwrap_or_default());
    ui.set_account_leads(rows::filter_leads(data.accounts.iter().map(|(a, b)| (a, *b)), german));
    let place = data.account.and_then(|id| data.accounts.iter().position(|(a, _)| a.id == id));
    ui.set_account(place.map_or(0, |i| int(i + 1)));
}

/// Reads the month again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Month) && !showing(app, Page::Timeline) {
        return;
    }
    let (month, account) = lock(shared).calendar.picked();
    calendar::publish_month(app, month);
    let (take, picked) = {
        let kept = &mut lock(shared).month;
        // Another month starts with its newest few again.
        if kept.of != Some(month) {
            kept.of = Some(month);
            kept.shown = FIRST_ROWS;
        }
        (kept.shown, kept.picked)
    };
    detail::latest(
        shared,
        app,
        |s| &mut s.month.query,
        move |workspace| load(workspace, month, account, take, picked),
        |shared, app, outcome| {
            let ui = app.global::<MonthView>();
            match outcome {
                Ok(data) => {
                    let mut state = lock(shared);
                    state.calendar.filter_account(data.account);
                    publish(&data, app);
                    state.month.data = data;
                    ui.set_state(MonthState::Ready);
                }
                Err(e) => {
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(MonthState::Failed);
                }
            }
        },
    );
}

/// Forgets what the closed workspace showed.
pub fn reset(app: &App) {
    let ui = app.global::<MonthView>();
    ui.set_state(MonthState::Loading);
    ui.set_upcoming(ModelRc::default());
    ui.set_categories(ModelRc::default());
    ui.set_points(ModelRc::default());
    ui.set_plot_days(ModelRc::default());
    ui.set_rows(ModelRc::default());
    ui.set_planned(ModelRc::default());
    ui.set_earlier(0);
    ui.set_today_balance(SharedString::default());
    ui.set_end_balance(SharedString::default());
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_account(0);
    for empty in [MonthView::set_left, MonthView::set_daily, MonthView::set_income, MonthView::set_spent] {
        empty(&ui, SharedString::default());
    }
    ui.set_coming(SharedString::default());
    ui.set_recorded(SharedString::default());
    ui.set_left_out(SharedString::default());
    ui.set_error(SharedString::default());
}

/// The open due date of an item that "Record" and "Already recorded" are about: its first one.
fn open_due(shared: &Shared, id: &str) -> Option<(Recurring, Date)> {
    let id: Uuid = id.parse().ok()?;
    let state = lock(shared);
    let open = state.month.data.open(dates::today());
    open.iter().find(|(_, r)| r.id == id).map(|(date, r)| ((*r).clone(), *date))
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<MonthView>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_pick, |s, app, id| {
        lock(s).month.picked = id.parse().ok();
        reload(s, &app);
    });
    on!(on_pick_account, |s, app, index| {
        {
            let mut state = lock(s);
            let at = usize::try_from(index - 1).ok().and_then(|i| state.month.data.accounts.get(i));
            let account = at.map(|(a, _)| a.id);
            state.calendar.filter_account(account);
        }
        reload(s, &app);
    });
    on!(on_show_earlier, |s, app| {
        {
            let mut state = lock(s);
            state.month.shown = state.month.shown.saturating_add(MORE_ROWS);
        }
        reload(s, &app);
    });
    on!(on_open_entry, |s, app, id| {
        let found = {
            let state = lock(s);
            state.month.data.rows.iter().find(|r| r.entry.id.to_string() == id.as_str()).map(|r| (r.entry.id, r.entry.date))
        };
        let Some((entry, date)) = found else { return };
        transactions::pick_days(s, &app, date, date);
        app.global::<Main>().invoke_go(Page::Transactions);
        detail::select(s, &app, entry);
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
    on!(on_open, |s, app, id| {
        let (days, account) = {
            let state = lock(s);
            (state.month.data.days, state.month.data.account)
        };
        let Some((from, to)) = days else { return };
        // Empty is all of the month, anything else that is no id the row without a category.
        let category = match id.parse() {
            Ok(category) => wf::CategoryFilter::Only(category),
            Err(_) if id.is_empty() => wf::CategoryFilter::Any,
            Err(_) => wf::CategoryFilter::None,
        };
        transactions::pick_within(s, &app, account, category, from, to);
        app.global::<Main>().invoke_go(Page::Transactions);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transfer_counts_once_on_the_side_followed() {
        let (giro, savings) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(moved(-500, giro, None, &[giro]), -500);
        assert_eq!(moved(-500, giro, Some((savings, 500)), &[giro]), -500, "money leaves");
        assert_eq!(moved(-500, giro, Some((savings, 540)), &[savings]), 540, "and arrives");
        assert_eq!(moved(-500, giro, Some((savings, 500)), &[giro, savings]), 0, "between followed ones");
        assert_eq!(moved(-500, savings, None, &[giro]), 0);
    }

    #[test]
    fn a_month_ends_with_its_own_balance_and_a_transfer_moves_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = wf::create_workspace(&dir.path().join("Month")).unwrap();
        let giro = wf::create_account(&mut w, "Giro", AccountKind::Checking, Currency::EUR, 151_000, None).unwrap();
        let savings = wf::create_account(&mut w, "Savings", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let today = dates::today();
        let month = today.replace_day(1).unwrap();
        let before = dates::month_from(month, -1).unwrap();
        let save = |w: &mut wf::Workspace, draft| {
            let save = wf::SaveTransaction { draft, editing: None, due: None, add: Vec::new(), remove: Vec::new() };
            wf::save_transaction(w, save).unwrap();
        };
        for (date, amount_cents) in [(before, 20_000), (today, 30_000)] {
            let draft = folio_core::TransferDraft {
                from_account_id: giro,
                to_account_id: savings,
                date,
                amount_cents,
                received_cents: None,
                description: "aside".into(),
            };
            save(&mut w, wf::TransactionDraft::Transfer(draft));
        }
        let data = load(&mut w, before, None, 10, None).unwrap();
        assert_eq!(data.balances.last(), Some(&131_000), "what came later is not in it");
        // Both sides are listed; the money leaves once, so no row shows a third balance.
        assert_eq!((data.rows.len(), balances_after(&data.rows, &data.followed, 131_000)), (2, vec![131_000, 131_000]));
        assert_eq!(data.rows.iter().map(|r| effect(r, &data.followed)).sum::<i64>(), -20_000);
        // Without an everyday account there is no balance, but still the rows.
        let data = load(&mut w, before, Some(savings), 10, None).unwrap();
        assert_eq!(data.rows.len(), 1);
        let interest = folio_core::EntryDraft {
            account_id: savings,
            date: before,
            kind: folio_core::EntryKind::Income,
            amount_cents: 100,
            description: "interest".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
            splits: Vec::new(),
        };
        save(&mut w, wf::TransactionDraft::Entry(interest));
        wf::delete_account(&mut w, giro).unwrap();
        let data = load(&mut w, before, None, 10, None).unwrap();
        assert!(data.followed.is_empty() && !data.rows.is_empty());
    }

    #[test]
    fn close_payments_share_a_point() {
        use time::macros::date;
        let dates = [date!(2026 - 01 - 01), date!(2026 - 01 - 02), date!(2026 - 01 - 16), date!(2026 - 01 - 31)];
        let found = places(&dates, date!(2026 - 01 - 01), date!(2026 - 01 - 31));
        assert_eq!(found.iter().map(|p| p.2.clone()).collect::<Vec<_>>(), [0..2, 2..3, 3..4]);
        assert!(found[0].0 < APART && (found[2].0 - 1.).abs() < f32::EPSILON);
        // One day alone has no length and still a place.
        assert_eq!(places(&dates[..1], dates[0], dates[0]).len(), 1);
    }

    #[test]
    fn a_short_month_shows_what_is_missing_without_a_sign() {
        use time::macros::date;
        let day = date!(2026 - 03 - 10);
        let spent = wf::DaySum { date: day, currency: Currency::EUR, count: 1, income_cents: 0, expense_cents: -500, transfer_cents: 0 };
        let data = Data { days: Some((date!(2026 - 03 - 01), date!(2026 - 03 - 31))), sums: vec![spent], ..Data::default() };
        let glance = data.glance(day, false);
        assert!(glance.short && glance.left.starts_with('5'), "{}", glance.left);
    }

    #[test]
    fn what_is_due_counts_against_what_is_left() {
        let f = figures((300_000, -100_000), [-20_000, 5_000, -10_000]);
        assert_eq!(f, Figures { income: 305_000, spent: 100_000, coming: 30_000, left: 175_000 });
        // More than came in is a negative rest, and no overflow at the ends.
        assert_eq!(figures((0, -500), []).left, -500);
        assert_eq!(figures((i64::MAX, i64::MIN), [i64::MIN]).coming, i64::MAX);
    }
}
