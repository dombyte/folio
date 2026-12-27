// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The overview: one job reads sums for the picked period, and they are turned into the figures and
//! chart shapes of its cards. Money stays in integers; only positions on a chart become fractions.

mod board;
mod custom;

use super::german;
use std::collections::HashMap;
use std::sync::Arc;

use folio_core::{Account, Budget, Category, Currency, SavingsGoal, budget};
use folio_ui::{
    App, ChoiceCheck, Gate, Main, Overview, OverviewBudgets, OverviewCard, OverviewDated, OverviewFlow, OverviewGoal, OverviewHidden,
    OverviewKpi, OverviewOwned, OverviewRate, OverviewSettings, OverviewShare, OverviewSpending, OverviewState, OverviewTile,
    OverviewWorth, Page, Slice, TxRow,
};
use folio_workflow as wf;
use folio_workflow::jobs::Priority;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use time::Date;
use uuid::Uuid;

use super::accounts::kind_code;
use super::chart::scale;
use super::chart::{BOX, Value, int, model, plot, worth_plot};
use super::dates::{Period, month_from, today};
use super::figures::{SHARES, change, currencies, flow, fraction, saved, shares, sum_within, tenths, tone};
use super::rows;
use super::{Shared, State, back, detail, lock, save_prefs, transactions};
use crate::format;

/// Rows of the "Recent" card, entries of a list of shares (one more than the categories named before the rest
/// is "Other"), and goals on the plan card.
const RECENT: [usize; 2] = [5, 10];
const MORE_SHARES: usize = 9;
const GOALS: usize = 3;
/// How the overview cuts a period into the columns of its charts.
impl Period {
    /// Whether the charts have a column for each month, not for each week.
    fn monthly(self) -> bool {
        matches!(self, Self::ThisYear | Self::LastYear | Self::Last2Years)
    }

    /// A column for each year.
    fn yearly(self) -> bool {
        self == Self::Last5Years
    }

    /// The columns of the charts: years, months, or weeks from the first day.
    fn buckets(self, today: Date) -> Vec<(Date, Date)> {
        let (mut from, end) = self.days(today);
        let mut out = Vec::new();
        while from <= end {
            let next = if self.yearly() {
                month_from(from, 13 - i32::from(u8::from(from.month())))
            } else if self.monthly() {
                month_from(from, 1)
            } else {
                from.checked_add(time::Duration::days(7))
            };
            let to = next.and_then(Date::previous_day).map_or(end, |d| d.min(end));
            out.push((from, to));
            let Some(next) = to.next_day() else { break };
            from = next;
        }
        out
    }

    /// Whether column `i`, from `date` on, names its year too: over two years the first and each January do.
    fn names_year(self, i: usize, date: Date) -> bool {
        self == Self::Last2Years && (i == 0 || date.month() == time::Month::January)
    }

    /// How a chart names column `i` (see `LinePoint`): its day, month, month of a named year, or year.
    fn kind(self, i: usize, date: Date) -> i32 {
        if self.yearly() {
            3
        } else if self.names_year(i, date) {
            2
        } else {
            i32::from(self.monthly())
        }
    }
}

/// The page's period as the preferences keep it; anything else is this year.
fn page_period(code: u8) -> Period {
    Period::from_code(code).unwrap_or_default()
}

/// What the worker read.
#[derive(Debug, Clone)]
pub struct Data {
    today: Date,
    period: Period,
    /// The cards as kept in the workspace, and the period each counts, in the order of their numbers.
    cards: Vec<wf::Card>,
    accounts: Vec<(Account, i64)>,
    /// The same accounts with what they are worth, which goals on them count.
    worth: Vec<(Account, i64)>,
    /// Net worth over the period of its card, and today's over all accounts, for "What you own" and the goals.
    net: Option<wf::NetWorth>,
    now: Option<wf::NetWorth>,
    categories: Vec<Category>,
    /// For each card up to the cash flow: per day and currency from the start of the previous period on, over
    /// what it counts. Cards that count the same share one.
    days: [Arc<Vec<wf::DaySum>>; 5],
    /// What the user's own cards count, by number.
    custom: HashMap<u8, custom::Sums>,
    spending: Vec<wf::CategorySum>,
    month_spending: Vec<wf::CategorySum>,
    saved: HashMap<Uuid, Vec<wf::CategorySum>>,
    goals: Vec<SavingsGoal>,
    budgets: Vec<Budget>,
    recent: Vec<wf::ListRow>,
    empty: bool,
    steps: [bool; 5],
}

/// The period a card counts: its own, else the page's.
fn counts_over(card: &wf::Card, page: Period) -> Period {
    Period::from_code(card.period).filter(|_| board::has_figures(card.card)).unwrap_or(page)
}

impl Data {
    fn period_of(&self, number: u8) -> Period {
        self.cards.iter().find(|c| c.card == number).map_or(self.period, |c| counts_over(c, self.period))
    }
}

/// Day sums already read, by what they count.
type Read = Vec<(wf::ListFilter, Arc<Vec<wf::DaySum>>)>;

fn days_of(workspace: &mut wf::Workspace, read: &mut Read, filter: wf::ListFilter) -> wf::Result<Arc<Vec<wf::DaySum>>> {
    if let Some((_, sums)) = read.iter().find(|r| r.0 == filter) {
        return Ok(Arc::clone(sums));
    }
    let sums = Arc::new(wf::transaction_days(workspace, &filter)?);
    read.push((filter, Arc::clone(&sums)));
    Ok(sums)
}

fn load(workspace: &mut wf::Workspace, period: Period, today: Date) -> wf::Result<Data> {
    let mut cards = board::normalise(&wf::overview_cards(workspace)?);
    let over = cards.iter().filter(|c| !c.removed).map(|c| counts_over(c, period)).chain([period]);
    let first = over.map(|p| p.before(today).0).min().unwrap_or(today);
    let any = wf::ListFilter::default();
    let accounts = wf::account_balances(workspace)?;
    let categories = wf::categories(workspace)?;
    board::prune(&mut cards, &accounts, &categories);
    let worth = super::accounts::values(&wf::account_values(workspace, today)?);
    let of = |card: u8| cards.iter().find(|c| c.card == card).cloned().unwrap_or_default();
    let mut read = Read::new();
    let mut days: [Arc<Vec<wf::DaySum>>; 5] = Default::default();
    // Net worth, the first card, has its own series.
    for (number, sums) in (0u8..).zip(days.iter_mut()).skip(1) {
        let card = of(number);
        let filter = wf::ListFilter {
            from: Some(first),
            accounts: board::counted(&card, &accounts),
            without: if matches!(number, board::INCOME | board::EXPENSES) { card.categories_off } else { Vec::new() },
            ..wf::ListFilter::default()
        };
        *sums = days_of(workspace, &mut read, filter)?;
    }
    let mut own = HashMap::new();
    for card in cards.iter().filter(|c| c.card >= board::COUNT && !c.removed) {
        let offered = custom::offered(&accounts, card);
        let sums = custom::load(workspace, &mut read, card, &offered, counts_over(card, period), today, first)?;
        own.insert(card.card, sums);
    }
    let spent = of(board::SPENDING);
    let (from, to) = counts_over(&spent, period).days(today);
    let spent = wf::ListFilter { from: Some(from), to: Some(to), accounts: board::counted(&spent, &accounts), ..any.clone() };
    let latest = of(board::RECENT);
    let rows = RECENT[usize::from(latest.more)];
    let latest = wf::ListFilter { accounts: board::counted(&latest, &accounts), ..any.clone() };
    let rules = !wf::global_rules(workspace)?.is_empty() || wf::bank_profiles(workspace)?.iter().any(|(_, rules)| !rules.is_empty());
    let steps = [
        !accounts.is_empty(),
        !wf::import_runs(workspace)?.is_empty(),
        !categories.is_empty(),
        rules,
        wf::backup_mirror(workspace)?.is_some(),
    ];
    let goals = wf::goals(workspace)?;
    let net_card = of(board::WORTH);
    let (start, end) = counts_over(&net_card, period).days(today);
    let counted = board::counted(&net_card, &accounts);
    let before = start.previous_day().unwrap_or(start);
    let net = wf::net_worth(workspace, before, end.min(today).max(before), None, &counted, end >= today)?;
    let now = wf::net_worth(workspace, today, today, None, &[], true)?;
    Ok(Data {
        net: Some(net),
        now: Some(now),
        today,
        period,
        days,
        custom: own,
        spending: wf::category_expenses(workspace, &spent)?,
        // The whole month, as the Budgets page counts it.
        month_spending: wf::category_spending(
            workspace,
            today.replace_day(1).unwrap_or(today),
            today.replace_day(today.month().length(today.year())).unwrap_or(today),
        )?,
        saved: wf::goal_savings(workspace)?,
        goals,
        budgets: wf::budgets(workspace)?,
        recent: wf::transaction_page(workspace, &latest, today, 0, rows)?,
        cards,
        empty: wf::transaction_page(workspace, &any, Date::MAX, 0, 1)?.is_empty(),
        accounts,
        worth,
        categories,
        steps,
    })
}

/// The tiles of the accounts the card counts, with what each is worth.
fn tiles(d: &Data, card: &wf::Card, german: bool) -> ModelRc<OverviewTile> {
    let counted = board::counted(card, &d.accounts);
    let shown = |a: &Account| !a.archived && (counted.is_empty() || counted.contains(&a.id));
    let tile = |(a, value): &(Account, i64)| OverviewTile {
        id: a.id.to_string().into(),
        name: a.name.as_str().into(),
        kind: kind_code(a.kind),
        amount: format::balance(*value, a.currency, german).into(),
        negative: *value < 0,
    };
    model(d.worth.iter().filter(|(a, _)| shown(a)).map(tile).collect())
}

/// The colours of cash, investments and assets in the ring: blue, green and purple of the category colours.
const OWNED_COLOURS: [(u8, u8, u8); 3] = [(0x1d, 0x6f, 0xd6), (0x12, 0x80, 0x5a), (0x7c, 0x5c, 0xd6)];

/// The "What you own" card, always of today and of every account: its ring by kind, and what is owed.
fn owned(d: &Data, german: bool) -> OverviewOwned {
    let Some(net) = d.now.as_ref() else { return OverviewOwned::default() };
    let c = net.currency;
    let day = net.days.last();
    let sides = day.map_or([0; 3], |x| [x.cash, x.investments, x.assets]);
    let total = sides.iter().fold(0i64, |s, v| s.saturating_add(*v));
    let debts = day.map_or(0, |x| x.debts);
    let share = |cents: i64| tenths(cents, total).map(|t| format::percent(t, german)).unwrap_or_else(|| "0".to_owned());
    // Kinds 4 to 6: cash and accounts, investments, assets.
    let rows = (4i32..).zip(sides.into_iter().zip(OWNED_COLOURS)).map(|(kind, (cents, (r, g, b)))| {
        let row = OverviewShare {
            kind,
            amount: format::balance(cents, c, german).into(),
            note: share(cents).into(),
            coloured: true,
            color: slint::Color::from_rgb_u8(r, g, b),
            ..OverviewShare::default()
        };
        (row, cents)
    });
    OverviewOwned {
        shares: ring(c, true, rows.collect(), german),
        debts: format::balance(debts, c, german).into(),
        debt_share: if debts < 0 && total > 0 { share(debts.saturating_neg()).into() } else { SharedString::default() },
        missing: model(net.missing.iter().map(|c| SharedString::from(c.as_str())).collect()),
    }
}

/// The net worth card: the figure with its change, its line, and what to know.
fn worth(d: &Data, card: &wf::Card, period: Period, german: bool) -> Option<OverviewWorth> {
    let net = d.net.as_ref()?;
    let c = net.currency;
    let shown = |cents| SharedString::from(format::balance(cents, c, german));
    let values: Vec<i64> = net.days.iter().map(wf::DayWorth::total).collect();
    let (first, last) = (values.first().copied().unwrap_or(0), values.last().copied().unwrap_or(0));
    let moved = last.saturating_sub(first);
    // A percent says something only between two figures above zero.
    let percent = change(last, first, german).filter(|_| first > 0 && last >= 0);
    let percent = percent.map(|(_, text)| format!(" ({text} %)")).unwrap_or_default();
    let dated = |name: &str, date: Date| OverviewDated { name: name.into(), date: format::date(date).into() };
    let counted = board::counted(card, &d.accounts);
    let accounts = d.accounts.iter().filter(|(a, _)| !a.archived && (counted.is_empty() || counted.contains(&a.id))).count();
    let (start, _) = period.days(d.today);
    Some(OverviewWorth {
        amount: shown(last),
        change: format!("{}{percent}", format::money(moved, c, german)).into(),
        tone: tone(moved),
        accounts: int(accounts),
        plot: worth_plot(&values, start, c, german),
        missing: model(net.missing.iter().map(|c| SharedString::from(c.as_str())).collect()),
        old_rates: model(net.old_rates.iter().map(|(c, date)| dated(c.as_str(), *date)).collect()),
        old_values: model(net.old_values.iter().map(|(name, date)| dated(name, *date)).collect()),
    })
}

/// Income (`expenses` false) or expenses of the period against the same stretch before it.
fn kpi(d: &Data, period: Period, c: Currency, expenses: bool, german: bool) -> OverviewKpi {
    let side = |(income, expense): (i64, i64)| if expenses { expense } else { income };
    let days = &d.days[usize::from(if expenses { board::EXPENSES } else { board::INCOME })];
    let (from, to) = period.days(d.today);
    let now = side(flow(days, c, from, to));
    let (from, to) = period.before(d.today);
    let before = side(flow(days, c, from, to));
    let change = change(now, before, german);
    let columns = period
        .buckets(d.today)
        .iter()
        .enumerate()
        .map(|(i, (a, b))| {
            let sum = side(flow(days, c, *a, *b));
            Value { date: *a, kind: period.kind(i, *a), value: sum.saturating_abs(), text: format::money(sum, c, german), unit: 0 }
        })
        .collect();
    OverviewKpi {
        value: format::money(now, c, german).into(),
        good: !expenses && change.as_ref().is_some_and(|(p, _)| *p > 0),
        change: change.map(|(_, text)| text).unwrap_or_default().into(),
        plot: plot(columns, 100, true, german),
    }
}

/// The share of income not spent, and how it stood after each stretch of the period, counted from the
/// period's start. Before the first income there is no rate: the line lies on zero and says so.
fn rate(d: &Data, period: Period, c: Currency, german: bool) -> OverviewRate {
    let (start, end) = period.days(d.today);
    let days = &d.days[usize::from(board::RATE)];
    let (income, expense) = flow(days, c, start, end);
    let kept = tenths(income.saturating_add(expense), income);
    let so_far = period
        .buckets(d.today)
        .iter()
        .enumerate()
        .map(|(i, (a, b))| {
            let (income, expense) = flow(days, c, start, *b);
            let kept = tenths(income.saturating_add(expense), income);
            Value {
                date: *a,
                kind: period.kind(i, *a),
                value: kept.unwrap_or(0),
                text: kept.map(|k| format::percent(k, german)).unwrap_or_default(),
                unit: if kept.is_some() { 1 } else { 2 },
            }
        })
        .collect();
    OverviewRate {
        currency: c.to_string().into(),
        value: kept.map(|p| format::percent(p, german)).unwrap_or_default().into(),
        plot: plot(so_far, 10, true, german),
    }
}

fn cash_flow(d: &Data, period: Period, c: Currency, lines: bool, german: bool) -> OverviewFlow {
    let buckets = period.buckets(d.today);
    let sums: Vec<(i64, i64)> = buckets
        .iter()
        .map(|(a, b)| {
            let (income, expense) = flow(&d.days[usize::from(board::FLOW)], c, *a, *b);
            (income.max(0), expense.saturating_neg().max(0))
        })
        .collect();
    let values: Vec<_> = buckets.iter().zip(&sums).map(|((from, _), (income, expense))| (*from, *income, Some(*expense))).collect();
    let flow = custom::columns(period, c, &values, german);
    let top = scale(sums.iter().flat_map(|(i, e)| [*i, *e]), 100, true).1;
    // Through the middle of each stretch's column.
    let through = |values: Vec<i64>| {
        let mut out = String::new();
        let n = int(values.len()).max(1);
        for (i, v) in (0i32..).zip(values) {
            let x = BOX * i128::from(2 * i + 1) / i128::from(2 * n);
            let y = BOX - BOX * i128::from(v.max(0)) / i128::from(top).max(1);
            out.push_str(&format!("{} {x} {} ", if i == 0 { 'M' } else { 'L' }, y.max(0)));
        }
        out
    };
    let (first, second) =
        if lines { (through(sums.iter().map(|s| s.0).collect()), through(sums.iter().map(|s| s.1).collect())) } else { Default::default() };
    OverviewFlow { first_line: first.into(), second_line: second.into(), ..flow }
}

/// The "Where it goes" card.
fn spending(d: &Data, card: &wf::Card, c: Currency, german: bool) -> OverviewSpending {
    let rows = shares(&d.spending, &d.categories, c, if card.more { MORE_SHARES } else { SHARES });
    ring(c, card.other_look, share_rows(d, rows, c, true, german), german)
}

/// The rows of [`shares`] as they are shown: with their category's name and colour, and as money spent or not.
fn share_rows(d: &Data, rows: Vec<(i32, Option<Uuid>, i64)>, c: Currency, spent: bool, german: bool) -> Vec<(OverviewShare, i64)> {
    rows.into_iter()
        .map(|(kind, id, cents)| {
            let category = id.and_then(|id| d.categories.iter().find(|x| x.id == id));
            let colour = category.and_then(|x| x.color).map(rows::rgb);
            let share = OverviewShare {
                id: id.map(|id| id.to_string()).unwrap_or_default().into(),
                kind,
                name: category.map(|x| x.name.as_str()).unwrap_or_default().into(),
                amount: format::money(if spent { cents.saturating_neg() } else { cents }, c, german).into(),
                fraction: 0.,
                note: SharedString::default(),
                coloured: colour.is_some(),
                color: colour.unwrap_or_default(),
            };
            (share, cents)
        })
        .collect()
}

/// Rows with their bars against the largest, and the same as the slices of a ring around their sum.
fn ring(c: Currency, as_ring: bool, rows: Vec<(OverviewShare, i64)>, german: bool) -> OverviewSpending {
    let max = rows.iter().map(|r| r.1).max().unwrap_or(0);
    let total = rows.iter().fold(0i64, |s, r| s.saturating_add(r.1));
    let mut before = 0i64;
    let slices = rows
        .iter()
        .map(|(share, cents)| {
            let from = fraction(before, total);
            before = before.saturating_add(*cents);
            Slice { from, to: fraction(before, total), coloured: share.coloured, color: share.color }
        })
        .collect();
    let rows = rows.into_iter().map(|(share, cents)| OverviewShare { fraction: fraction(cents, max), ..share }).collect();
    OverviewSpending {
        currency: c.to_string().into(),
        rows: model(rows),
        ring: as_ring,
        slices: model(slices),
        total: format::balance(total, c, german).into(),
    }
}

fn goals(d: &Data, main: Currency, german: bool) -> Vec<OverviewGoal> {
    let mut goals: Vec<_> = d
        .goals
        .iter()
        .map(|g| {
            (
                g,
                saved(
                    g,
                    &d.worth,
                    &d.categories,
                    &d.saved,
                    main,
                    d.now.as_ref().map_or((0, main), |n| (n.days.last().map_or(0, |x| x.total()), n.currency)),
                ),
            )
        })
        .collect();
    // Open ones first, like the Goals page.
    goals.sort_by_key(|(g, (saved, _))| *saved >= g.target_cents);
    goals
        .into_iter()
        .take(GOALS)
        .map(|(g, (saved, c))| OverviewGoal {
            name: g.name.as_str().into(),
            saved: format::balance(saved, c, german).into(),
            target: format::balance(g.target_cents, c, german).into(),
            fraction: fraction(saved, g.target_cents),
        })
        .collect()
}

/// How the budgets of this month stand, in the main currency.
fn budgets(d: &Data, main: Currency, german: bool) -> OverviewBudgets {
    let (mut count, mut over) = (0usize, 0usize);
    let mut worst: Option<(i64, &str)> = None;
    for c in d.categories.iter().filter(|c| !c.archived) {
        // A parent that only adds up its sub-categories' budgets is not one more.
        let found = budget::limit_in(&d.budgets, &d.categories, c.id, d.today).filter(|l| l.own.is_some());
        let Some(limit) = found.map(budget::Limit::total) else { continue };
        count += 1;
        let spent = sum_within(&d.month_spending, &d.categories, c.id, main).saturating_neg();
        if budget::status(spent, limit) == budget::Status::Over {
            over += 1;
            if worst.is_none_or(|(most, _)| spent - limit > most) {
                worst = Some((spent.saturating_sub(limit), &c.name));
            }
        }
    }
    OverviewBudgets {
        month: u8::from(d.today.month()).into(),
        count: int(count),
        over: int(over),
        worst: worst.map(|(_, name)| name).unwrap_or_default().into(),
        excess: worst.map(|(cents, _)| format::money(cents, main, german)).unwrap_or_default().into(),
    }
}

/// The cards in rows of six. `columns` says how much room there is: 0 one card a row, 1 halves
/// take a whole row, 2 as set.
fn arrange(cards: &[(u8, u8)], columns: i32) -> Vec<Vec<(u8, u8)>> {
    let mut rows: Vec<Vec<(u8, u8)>> = Vec::new();
    let mut used = 6;
    for &(card, span) in cards {
        let span = match columns {
            0 => 6,
            1 if span == 3 => 6,
            _ => span,
        };
        if used + span > 6 {
            rows.push(Vec::new());
            used = 0;
        }
        used += span;
        if let Some(row) = rows.last_mut() {
            row.push((card, span));
        }
    }
    rows
}

/// Whether there is anything for a card to show.
fn available(data: &Data, card: u8) -> bool {
    if data.cards.iter().any(|c| c.card == card && c.removed) {
        return false;
    }
    match (data.empty, data.accounts.is_empty()) {
        // Without a transaction there is only what the accounts opened with.
        (true, false) => card == board::WORTH || card == board::OWNED,
        (true, true) => false,
        _ => card != board::PLAN || !data.goals.is_empty() || !data.budgets.is_empty(),
    }
}

/// The cards on screen, in order.
fn shown(data: &Data, cards: &[wf::Card]) -> Vec<u8> {
    cards.iter().filter(|c| !c.hidden && available(data, c.card)).map(|c| c.card).collect()
}

/// Puts the rows under each other: each as tall as the tallest card in it. Returns how many rows there
/// are and what their heights add up to.
fn stack(places: &mut [OverviewCard], heights: &HashMap<i32, f32>) -> (i32, f32) {
    let rows = places.iter().filter(|p| p.present).map(|p| p.row + 1).max().unwrap_or(0);
    let mut top = 0.;
    for row in 0..rows {
        let here = |p: &&mut OverviewCard| p.present && p.row == row;
        let tall = places.iter_mut().filter(here).fold(0f32, |t, p| t.max(heights.get(&p.card).copied().unwrap_or(0.)));
        for place in places.iter_mut().filter(here) {
            (place.top, place.tall) = (top, tall);
        }
        top += tall;
    }
    (rows, top)
}

/// Stacks the places and puts them on the page.
fn show_places(app: &App, mut places: Vec<OverviewCard>, heights: &HashMap<i32, f32>) {
    let (rows, stacked) = stack(&mut places, heights);
    let ui = app.global::<Overview>();
    ui.set_rows(rows);
    ui.set_stacked(stacked);
    // The model is kept: a card keeps its instance on screen and can glide to where it goes.
    let shown = ui.get_places();
    let Some(shown) = shown.as_any().downcast_ref::<VecModel<OverviewCard>>() else { return ui.set_places(model(places)) };
    for row in (0..shown.row_count()).rev() {
        if shown.row_data(row).is_some_and(|old| places.iter().all(|p| p.card != old.card)) {
            shown.remove(row);
        }
    }
    // Both are in the order of the cards' numbers.
    for (row, place) in places.into_iter().enumerate() {
        match shown.row_data(row) {
            Some(old) if old.card == place.card => {
                if old != place {
                    shown.set_row_data(row, place);
                }
            }
            _ => shown.insert(row, place),
        }
    }
}

/// The user's own cards that are there, in the order of their numbers.
fn own_cards(cards: &[wf::Card]) -> Vec<&wf::Card> {
    let mut own: Vec<&wf::Card> = cards.iter().filter(|c| c.card >= board::COUNT && !c.removed).collect();
    own.sort_by_key(|c| c.card);
    own
}

fn publish_places(app: &App, data: &Data, cards: &[wf::Card], columns: i32, heights: &HashMap<i32, f32>) {
    let all = currencies(&data.accounts);
    let wide: Vec<(u8, u8)> = cards.iter().filter(|c| !c.hidden && available(data, c.card)).map(|c| (c.card, c.span)).collect();
    let own = own_cards(cards);
    // One place for every card there is, by number.
    let mut places: Vec<OverviewCard> = (0..board::COUNT)
        .map(|card| OverviewCard { card: card.into(), custom: -1, ..OverviewCard::default() })
        .chain(own.iter().enumerate().map(|(i, c)| OverviewCard {
            card: c.card.into(),
            custom: int(i),
            name: c.name.as_str().into(),
            ..OverviewCard::default()
        }))
        .collect();
    for (row, cells) in arrange(&wide, columns).into_iter().enumerate() {
        let total: u8 = cells.iter().map(|c| c.1).sum();
        let mut before = 0;
        for (index, &(card, span)) in cells.iter().enumerate() {
            let pref = cards.iter().find(|c| c.card == card).cloned().unwrap_or_default();
            // Each currency has its frame, unless the card keeps them together.
            let per_currency = card <= board::SPENDING && card != board::WORTH;
            let codes: Vec<SharedString> = if per_currency && !pref.together && all.len() > 1 {
                board::currencies(&pref, &all).iter().map(|c| c.to_string().into()).collect()
            } else {
                Vec::new()
            };
            let Some(place) = places.iter_mut().find(|p| p.card == i32::from(card)) else { continue };
            *place = OverviewCard {
                card: card.into(),
                present: true,
                row: int(row),
                index: int(index),
                count: int(cells.len()),
                before: before.into(),
                total: total.into(),
                span: span.into(),
                set_span: pref.span.into(),
                period: counts_over(&pref, data.period).index(),
                frames: int(codes.len().max(1)),
                codes: model(codes),
                plan: pref.plan.into(),
                custom: place.custom,
                name: place.name.clone(),
                ..OverviewCard::default()
            };
            before += span;
        }
    }
    show_places(app, places, heights);
    let ui = app.global::<Overview>();
    let hidden = cards.iter().filter(|c| c.hidden && available(data, c.card));
    ui.set_hidden(model(hidden.map(|c| OverviewHidden { card: c.card.into(), name: c.name.as_str().into() }).collect()));
    ui.set_full(board::next_number(cards).is_none());
}

/// Fills the page from what was read.
fn publish(shared: &Shared, app: &App) {
    let state = lock(shared);
    let Some(d) = state.overview.data.clone() else { return };
    let (columns, hidden) = (state.overview.columns, state.prefs.overview_steps_hidden);
    let (cards, heights) = (on_page(&state), state.overview.heights.clone());
    drop(state);
    let german = german(app);
    let ui = app.global::<Overview>();
    ui.set_own_cards(i32::from(board::COUNT));
    let all = currencies(&d.accounts);
    let main = all.first().copied().unwrap_or(Currency::EUR);
    // A card as set up, the currencies it shows and the period it counts.
    let of = |card: u8| {
        let pref = cards.iter().find(|c| c.card == card).cloned().unwrap_or_default();
        let shown = board::currencies(&pref, &all);
        (pref, shown, d.period_of(card))
    };
    let (card, _, period) = of(board::WORTH);
    ui.set_worth(model(worth(&d, &card, period, german).into_iter().collect()));
    ui.set_tiles(tiles(&d, &card, german));
    ui.set_owned(owned(&d, german));
    let (_, shown, period) = of(board::INCOME);
    ui.set_income(model(shown.iter().map(|c| kpi(&d, period, *c, false, german)).collect()));
    let (_, shown, period) = of(board::EXPENSES);
    ui.set_expenses(model(shown.iter().map(|c| kpi(&d, period, *c, true, german)).collect()));
    let (_, shown, period) = of(board::RATE);
    ui.set_rates(model(shown.iter().map(|c| rate(&d, period, *c, german)).collect()));
    let (card, shown, period) = of(board::FLOW);
    ui.set_flows(model(shown.iter().map(|c| cash_flow(&d, period, *c, card.other_look, german)).collect()));
    let (card, shown, _) = of(board::SPENDING);
    ui.set_spending(model(shown.iter().map(|c| spending(&d, &card, *c, german)).collect()));
    let none = custom::Sums::default();
    let own = own_cards(&cards);
    let own = own.iter().map(|c| custom::view(&d, c, d.custom.get(&c.card).unwrap_or(&none), counts_over(c, d.period), german));
    ui.set_customs(model(own.collect()));
    let accounts: Vec<Account> = d.accounts.iter().map(|(a, _)| a.clone()).collect();
    let names = rows::category_names(&d.categories);
    let recent = d
        .recent
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let row = rows::entry_row(r, &accounts, &names, wf::CategoryFilter::Any, german, i + 1 == d.recent.len());
            // The card has no day heads, so every row says its date.
            TxRow { day: r.entry.date.day().into(), month: u8::from(r.entry.date.month()).into(), ..row }
        })
        .collect();
    ui.set_recent(model(recent));
    ui.set_goals(model(goals(&d, main, german)));
    ui.set_budgets(budgets(&d, main, german));
    ui.set_steps(model(d.steps.to_vec()));
    ui.set_steps_done(int(d.steps.iter().filter(|done| **done).count()));
    ui.set_steps_hidden(hidden);
    ui.set_empty(d.empty);
    ui.set_zero(format::balance(0, main, german).into());
    ui.set_currencies(int(all.len()));
    publish_places(app, &d, &cards, columns, &heights);
    ui.set_state(OverviewState::Ready);
}

/// Changes the arrangement, shows it, keeps it in the workspace and reads the page again. `reread` when a period
/// changed: then the page waits for the new figures.
fn rearrange(shared: &Shared, app: &App, reread: bool, change: impl FnOnce(&mut Vec<wf::Card>, Option<&Data>)) {
    let mut state = lock(shared);
    let Some(data) = &mut state.overview.data else { return };
    let mut cards = data.cards.clone();
    change(&mut cards, Some(data));
    Arc::make_mut(data).cards = cards.clone();
    drop(state);
    if !reread {
        publish(shared, app);
    }
    detail::run(
        shared,
        app,
        move |workspace| wf::set_overview_cards(workspace, &cards).map(drop),
        |_, app, outcome| {
            if let Err(e) = outcome {
                detail::failed(app, &e);
            }
        },
    );
    // Also drops the answer to a read from before the change.
    read(shared, app, |_, _| {});
}

/// Fills the dialog from the card being set up.
fn show_draft(shared: &Shared, app: &App) {
    let state = lock(shared);
    let (Some(d), Some(card)) = (&state.overview.data, &state.overview.draft) else { return };
    let all = currencies(&d.accounts);
    let number = card.card;
    let own = number >= board::COUNT;
    let figures = board::has_figures(number);
    let check = |text: &str, on: bool, fixed: bool| ChoiceCheck { text: text.into(), on, fixed };
    let on = board::currencies(card, &all);
    let picks: Vec<ChoiceCheck> = if figures && !own && number != board::WORTH && all.len() > 1 {
        all.iter().map(|c| check(&c.to_string(), on.contains(c), on == [*c])).collect()
    } else {
        Vec::new()
    };
    let (accounts, categories): (Vec<ChoiceCheck>, Vec<ChoiceCheck>) = if own {
        if card.by_category {
            let named = rows::category_names(&d.categories);
            (Vec::new(), named.iter().map(|(c, name)| check(name, card.picked.contains(&c.id), false)).collect())
        } else {
            let offered = custom::offered(&d.accounts, card);
            let counted = board::counted(card, &offered);
            let counts = |a: &Account| counted.is_empty() || counted.contains(&a.id);
            let last = offered.iter().filter(|(a, _)| counts(a)).count() == 1;
            (offered.iter().map(|(a, _)| check(&a.name, counts(a), counts(a) && last)).collect(), Vec::new())
        }
    } else {
        let offered: Vec<&Account> = d.accounts.iter().map(|(a, _)| a).filter(|a| !a.archived).collect();
        let counted = board::counted(card, &d.accounts);
        let counts = |a: &Account| counted.is_empty() || counted.contains(&a.id);
        let last = offered.iter().filter(|a| counts(a)).count() == 1;
        let accounts = if figures || number == board::RECENT {
            offered.iter().map(|a| check(&a.name, counts(a), counts(a) && last)).collect()
        } else {
            Vec::new()
        };
        let categories = if matches!(number, board::INCOME | board::EXPENSES) {
            top_categories(&d.categories).iter().map(|c| check(&c.name, !card.categories_off.contains(&c.id), false)).collect()
        } else {
            Vec::new()
        };
        (accounts, categories)
    };
    let ui = app.global::<Overview>();
    let currency = all.iter().position(|c| c.to_string() == card.currency).unwrap_or(0);
    ui.set_settings(OverviewSettings {
        card: number.into(),
        // 0 is the page's period, then the menu's entries.
        own: Period::from_code(card.period).map_or(0, |p| p.index() + 1),
        together: card.together,
        other_look: card.other_look,
        more: card.more,
        plan: card.plan.into(),
        currencies: model(picks),
        accounts: model(accounts),
        categories: model(categories),
        adding: own && d.cards.iter().all(|c| c.card != number),
        name: card.name.as_str().into(),
        shows: card.shows.into(),
        by_category: card.by_category,
        style: card.style.into(),
        width: int(board::SPANS.iter().position(|s| *s == card.span).unwrap_or(0)),
        currency: int(currency),
        currency_codes: model(all.iter().map(|c| c.to_string().into()).collect()),
        valid: custom::valid(card),
        // Kept until the new one is read.
        preview: ui.get_settings().preview,
    });
    drop(state);
    if own {
        preview_draft(shared, app);
    }
}

/// Reads what the card in the dialog would show.
fn preview_draft(shared: &Shared, app: &App) {
    let state = lock(shared);
    let (Some(data), Some(card), Some(session)) = (&state.overview.data, &state.overview.draft, &state.session) else { return };
    let (data, card) = (Arc::clone(data), card.clone());
    let (generation, shared, weak) = (state.generation, Arc::clone(shared), app.as_weak());
    let (period, today, asked) = (counts_over(&card, data.period), data.today, card.clone());
    let offered = custom::offered(&data.accounts, &card);
    session.runner.submit_with(
        Priority::User,
        move |workspace| custom::load(workspace, &mut Read::new(), &asked, &offered, period, today, period.before(today).0),
        move |outcome| {
            back(&shared, &weak, generation, move |shared, app| {
                // The dialog may show another choice by now; the name changes nothing here.
                let same = |draft: &wf::Card| *draft == wf::Card { name: draft.name.clone(), ..card.clone() };
                if !lock(shared).overview.draft.as_ref().is_some_and(same) {
                    return;
                }
                match outcome {
                    Ok(sums) => {
                        let german = german(app);
                        let ui = app.global::<Overview>();
                        let mut settings = ui.get_settings();
                        settings.preview = model(vec![custom::view(&data, &card, &sums, period, german)]);
                        ui.set_settings(settings);
                    }
                    Err(e) => detail::failed(app, &e),
                }
            });
        },
    );
}

fn top_categories(categories: &[Category]) -> Vec<&Category> {
    categories.iter().filter(|c| c.parent_id.is_none()).collect()
}

/// Changes the card in the dialog; nothing is kept before "Done".
fn edit(shared: &Shared, app: &App, change: impl FnOnce(&mut wf::Card, &Data)) {
    let mut state = lock(shared);
    let Kept { data: Some(data), draft: Some(draft), .. } = &mut state.overview else { return };
    change(draft, data);
    drop(state);
    show_draft(shared, app);
}

/// The arrangement on screen: a dragged one, else the kept one.
fn on_page(state: &State) -> Vec<wf::Card> {
    let kept = || state.overview.data.as_ref().map(|d| d.cards.as_slice()).unwrap_or_default();
    board::normalise(state.overview.preview.as_deref().unwrap_or_else(kept))
}

/// Shows what dragging a card would give, without keeping it. The cards are only laid out again when it differs.
fn preview(shared: &Shared, app: &App, change: impl FnOnce(&mut Vec<wf::Card>)) {
    let mut state = lock(shared);
    let before = on_page(&state);
    let mut cards = before.clone();
    change(&mut cards);
    if cards == before {
        return;
    }
    state.overview.preview = Some(cards.clone());
    let (data, columns, heights) = (state.overview.data.clone(), state.overview.columns, state.overview.heights.clone());
    drop(state);
    if let Some(data) = data {
        publish_places(app, &data, &cards, columns, &heights);
    }
}

/// What the page keeps between reads.
#[derive(Debug, Default)]
pub struct Kept {
    data: Option<Arc<Data>>,
    columns: i32,
    /// How tall each card would be on its own, as it last told.
    heights: HashMap<i32, f32>,
    /// The arrangement while a card is dragged; kept only when it is dropped.
    preview: Option<Vec<wf::Card>>,
    /// The card in the settings dialog.
    draft: Option<wf::Card>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

impl Kept {
    /// The cards as the workspace keeps them.
    #[cfg(test)]
    pub fn cards(&self) -> Vec<wf::Card> {
        self.data.as_ref().map(|d| d.cards.clone()).unwrap_or_default()
    }

    /// Drops what was read; the page's width stays.
    pub fn forget(&mut self) {
        self.data = None;
        self.preview = None;
        self.draft = None;
        self.query += 1;
    }
}

/// Reads the overview again. `then` runs once the answer is on screen, also after a failure.
pub fn read(shared: &Shared, app: &App, then: impl FnOnce(&Shared, &App) + Send + 'static) {
    let mut state = lock(shared);
    state.overview.query += 1;
    let (query, generation) = (state.overview.query, state.generation);
    let period = page_period(state.prefs.overview_period);
    app.global::<Overview>().set_period(period.index());
    let Some(session) = &state.session else {
        drop(state);
        return then(shared, app);
    };
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    let today = today();
    session.runner.submit_with(
        Priority::User,
        move |workspace| load(workspace, period, today),
        move |outcome| {
            back(&shared, &weak, generation, move |shared, app| {
                if lock(shared).overview.query == query {
                    match outcome {
                        Ok(data) => {
                            lock(shared).overview.data = Some(Arc::new(data));
                            publish(shared, app);
                        }
                        Err(e) => {
                            let ui = app.global::<Overview>();
                            ui.set_error(detail::error_text(app, &e));
                            ui.set_state(OverviewState::Failed);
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

pub fn retranslate(shared: &Shared, app: &App) {
    publish(shared, app);
}

/// Forgets what the closed workspace was showing.
pub fn reset(app: &App) {
    let ui = app.global::<Overview>();
    ui.set_state(OverviewState::Loading);
    ui.set_worth(ModelRc::default());
    ui.set_income(ModelRc::default());
    ui.set_expenses(ModelRc::default());
    ui.set_rates(ModelRc::default());
    ui.set_flows(ModelRc::default());
    ui.set_spending(ModelRc::default());
    ui.set_tiles(ModelRc::default());
    ui.set_recent(ModelRc::default());
    ui.set_goals(ModelRc::default());
    ui.set_budgets(OverviewBudgets::default());
    ui.set_places(ModelRc::default());
    ui.set_customs(ModelRc::default());
    ui.set_rows(0);
    ui.set_stacked(0.);
    ui.set_hidden(ModelRc::default());
    ui.set_customizing(false);
    ui.set_configuring(-1);
    ui.set_settings(OverviewSettings::default());
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Overview>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_pick_period, |s, app, index| {
        let Some(period) = usize::try_from(index).ok().and_then(|i| Period::ALL.get(i)) else { return };
        let mut state = lock(s);
        state.prefs.overview_period = period.code();
        save_prefs(&state);
        drop(state);
        reload(s, &app);
    });
    on!(on_set_columns, |s, app, columns| {
        let (data, cards, heights) = {
            let mut state = lock(s);
            state.overview.columns = columns;
            (state.overview.data.clone(), on_page(&state), state.overview.heights.clone())
        };
        if let Some(data) = data {
            publish_places(&app, &data, &cards, columns, &heights);
        }
    });
    on!(on_measured, |s, app, card, height| {
        let mut state = lock(s);
        if state.overview.heights.insert(card, height) == Some(height) {
            return;
        }
        let heights = state.overview.heights.clone();
        drop(state);
        let places = app.global::<Overview>().get_places().iter().collect();
        show_places(&app, places, &heights);
    });
    let number = |card: i32| u8::try_from(card).unwrap_or(u8::MAX);
    on!(on_drag_card, |s, app, card, target| preview(s, &app, |cards| board::place(cards, number(card), number(target))));
    on!(on_drag_width, |s, app, card, sixths| preview(s, &app, |cards| board::resize(cards, number(card), sixths)));
    on!(on_drop_card, |s, app, keep| {
        let Some(dragged) = lock(s).overview.preview.take() else { return };
        if keep {
            rearrange(s, &app, false, |cards, _| *cards = dragged);
        } else {
            publish(s, &app);
        }
    });
    on!(on_shift_card, |s, app, card, by| rearrange(s, &app, false, |cards, data| {
        if let Some(data) = data {
            let on_screen = shown(data, cards);
            board::shift(cards, number(card), by, &on_screen);
        }
    }));
    on!(on_step_card, |s, app, card, by| rearrange(s, &app, false, |cards, _| board::step(cards, number(card), by)));
    on!(on_hide_card, |s, app, card, hide| rearrange(s, &app, false, |cards, _| {
        if let Some(c) = board::card(cards, number(card)) {
            c.hidden = hide;
        }
    }));
    on!(on_configure, |s, app, card| {
        let mut state = lock(s);
        let cards = on_page(&state);
        state.overview.draft = cards.into_iter().find(|c| c.card == number(card));
        drop(state);
        show_draft(s, &app);
        app.global::<Overview>().set_configuring(card);
    });
    on!(on_set_option, |s, app, option, value| edit(s, &app, |card, data| {
        // Another currency has other accounts.
        if option == 8
            && let Some(currency) = usize::try_from(value).ok().and_then(|i| currencies(&data.accounts).get(i).copied())
        {
            card.currency = currency.to_string();
        }
        let on = value != 0;
        match option {
            0 => {
                card.period =
                    usize::try_from(value).ok().and_then(|i| i.checked_sub(1)).and_then(|i| Period::ALL.get(i)).map_or(0, |p| p.code())
            }
            1 => card.together = on,
            2 => card.other_look = on,
            3 => card.more = on,
            4 => card.plan = u8::try_from(value).unwrap_or(0),
            // The rest is for the user's own cards.
            5 => {
                card.shows = u8::try_from(value).unwrap_or(0);
                if card.shows == board::BALANCE && card.by_category {
                    (card.by_category, card.picked) = (false, Vec::new());
                }
                if card.shows == board::NET && card.style == custom::RING {
                    card.style = 0;
                }
            }
            6 if card.by_category != on => (card.by_category, card.picked) = (on, Vec::new()),
            7 => card.style = u8::try_from(value).unwrap_or(0),
            9 => card.span = usize::try_from(value).ok().and_then(|i| board::SPANS.get(i).copied()).unwrap_or(card.span),
            _ => {}
        }
    }));
    on!(on_toggle_choice, |s, app, group, index| edit(s, &app, |card, data| {
        let Ok(index) = usize::try_from(index) else { return };
        if card.card >= board::COUNT && group != 1 {
            if let Some((c, _)) = rows::category_names(&data.categories).get(index) {
                board::flip(&mut card.picked, c.id);
            }
            return;
        }
        match group {
            0 => {
                let all = currencies(&data.accounts);
                if let Some(currency) = all.get(index) {
                    board::toggle(card, *currency, &all);
                }
            }
            1 => {
                let offered: Vec<Uuid> = if card.card >= board::COUNT {
                    custom::offered(&data.accounts, card).iter().map(|(a, _)| a.id).collect()
                } else {
                    data.accounts.iter().filter(|(a, _)| !a.archived).map(|(a, _)| a.id).collect()
                };
                if let Some(id) = offered.get(index) {
                    board::toggle_account(card, *id, &offered);
                }
            }
            _ => {
                if let Some(id) = top_categories(&data.categories).get(index).map(|c| c.id) {
                    board::flip(&mut card.categories_off, id);
                }
            }
        }
    }));
    on!(on_save_card, |s, app| {
        let Some(draft) = lock(s).overview.draft.take() else { return };
        app.global::<Overview>().set_configuring(-1);
        app.global::<Main>().set_keys_wanted(app.global::<Main>().get_keys_wanted() + 1);
        rearrange(s, &app, true, |cards, _| match board::card(cards, draft.card) {
            Some(c) => *c = draft,
            None => cards.push(draft),
        });
    });
    on!(on_add_card, |s, app| {
        let mut state = lock(s);
        let cards = on_page(&state);
        let main = state.overview.data.as_ref().and_then(|d| currencies(&d.accounts).first().copied());
        let (Some(number), Some(main)) = (board::next_number(&cards), main) else { return };
        // The default: expenses with their line, narrow.
        let card = wf::Card { card: number, span: board::SPANS[0], shows: 2, style: 1, currency: main.to_string(), ..wf::Card::default() };
        state.overview.draft = Some(card);
        drop(state);
        app.global::<Overview>().set_settings(OverviewSettings::default());
        show_draft(s, &app);
        app.global::<Overview>().set_configuring(number.into());
    });
    on!(on_set_name, |s, app, name| {
        let mut state = lock(s);
        let Some(draft) = &mut state.overview.draft else { return };
        draft.name = name.trim().to_owned();
        let valid = custom::valid(draft);
        drop(state);
        let ui = app.global::<Overview>();
        let mut settings = ui.get_settings();
        (settings.name, settings.valid) = (name, valid);
        ui.set_settings(settings);
    });
    on!(on_remove_card, |s, app| {
        let Some(draft) = lock(s).overview.draft.take() else { return };
        app.global::<Overview>().set_configuring(-1);
        app.global::<Main>().set_keys_wanted(app.global::<Main>().get_keys_wanted() + 1);
        rearrange(s, &app, false, |cards, _| {
            if let Some(c) = board::card(cards, draft.card) {
                c.removed = true;
            }
        });
    });
    on!(on_standard_cards, |s, app| rearrange(s, &app, true, |cards, _| *cards = board::reset(cards)));
    on!(on_dismiss_steps, |s, app| {
        let mut state = lock(s);
        state.prefs.overview_steps_hidden = true;
        save_prefs(&state);
        drop(state);
        app.global::<Overview>().set_steps_hidden(true);
    });
    on!(on_show_steps, |s, app| {
        let mut state = lock(s);
        state.prefs.overview_steps_hidden = false;
        save_prefs(&state);
        drop(state);
        app.global::<Overview>().set_steps_hidden(false);
    });
    on!(on_open_account, |s, app, id| {
        if let Ok(id) = Uuid::parse_str(&id) {
            transactions::pick_only(s, &app, Some(id), None);
            app.global::<Main>().invoke_go(Page::Transactions);
        }
    });
    // A category of the "Where it goes" card, over the days that card counts.
    on!(on_open_category, |s, app, id| {
        let Ok(id) = Uuid::parse_str(&id) else { return };
        let counted = |d: &Arc<Data>| d.period_of(board::SPENDING).days(d.today);
        let Some(days) = lock(s).overview.data.as_ref().map(counted) else { return };
        transactions::pick_only(s, &app, None, Some((id, Some(days))));
        app.global::<Main>().invoke_go(Page::Transactions);
    });
    on!(on_open_transaction, |s, app, id| {
        let Ok(id) = Uuid::parse_str(&id) else { return };
        let found = |d: &Arc<Data>| d.recent.iter().find(|r| r.entry.id == id).map(|r| r.entry.date);
        // Its own day: whatever period and filters the list had, the row is in it.
        let day = lock(s).overview.data.as_ref().and_then(found);
        if let Some(day) = day {
            transactions::pick_days(s, &app, day, day);
        }
        app.global::<Main>().invoke_go(Page::Transactions);
        detail::select(s, &app, id);
    });
}

#[cfg(test)]
mod tests {
    use folio_core::AccountKind;
    use time::macros::date;

    use super::*;

    #[test]
    fn rows_are_as_tall_as_their_tallest_card() {
        let place = |card, row| OverviewCard { card, row, present: true, ..OverviewCard::default() };
        let mut places = vec![place(0, 1), place(1, 0), place(2, 1), OverviewCard { card: 3, ..OverviewCard::default() }];
        let heights = HashMap::from([(0, 100.), (1, 40.), (2, 120.), (3, 500.)]);
        assert_eq!(stack(&mut places, &heights), (2, 160.));
        let at: Vec<(f32, f32)> = places.iter().map(|p| (p.top, p.tall)).collect();
        assert_eq!(at, [(40., 120.), (0., 40.), (40., 120.), (0., 0.)]);
    }

    #[test]
    fn periods_cut_into_columns() {
        let today = date!(2026 - 11 - 17);
        let weeks = Period::ThisMonth.buckets(today);
        assert_eq!(weeks.last(), Some(&(date!(2026 - 11 - 15), today)));
        // A period that is over ends where it ended.
        assert_eq!(Period::LastMonth.buckets(today).last().map(|b| b.1), Some(date!(2026 - 10 - 31)));
        let months = Period::LastYear.buckets(today);
        assert_eq!((months.len(), months[11]), (12, (date!(2025 - 12 - 01), date!(2025 - 12 - 31))));
        assert_eq!(Period::Last2Years.buckets(today).len(), 24);
        let years = Period::Last5Years.buckets(today);
        assert_eq!((years.len(), years[0], years[5].1), (6, (date!(2021 - 12 - 01), date!(2021 - 12 - 31)), today));
        assert_eq!(page_period(4), Period::ThisYear, "a period that is gone");
    }

    #[test]
    fn a_card_counts_its_own_period() {
        let own = |card, period| counts_over(&wf::Card { card, period, ..wf::Card::default() }, Period::ThisQuarter);
        // The recent card has no period; a card of the user's own has.
        assert_eq!(
            (own(2, 3), own(4, 0), own(6, 1), own(board::COUNT, 3)),
            (Period::ThisYear, Period::ThisQuarter, Period::ThisQuarter, Period::ThisYear)
        );
    }

    #[test]
    fn net_worth_in_debt_moves_without_a_percent() {
        let text = |first, last| {
            let day = |date, debts| wf::DayWorth { date, cash: 0, investments: 0, assets: 0, debts };
            let days = vec![day(date!(2026 - 01 - 01), first), day(date!(2026 - 01 - 02), last)];
            let net = wf::NetWorth {
                currency: Currency::EUR,
                days,
                missing: Vec::new(),
                used: Vec::new(),
                old_rates: Vec::new(),
                old_values: Vec::new(),
            };
            let d = Data {
                today: date!(2026 - 01 - 02),
                period: Period::ThisMonth,
                cards: Vec::new(),
                accounts: Vec::new(),
                worth: Vec::new(),
                net: Some(net),
                now: None,
                categories: Vec::new(),
                days: Default::default(),
                custom: HashMap::new(),
                spending: Vec::new(),
                month_spending: Vec::new(),
                saved: HashMap::new(),
                goals: Vec::new(),
                budgets: Vec::new(),
                recent: Vec::new(),
                empty: false,
                steps: [false; 5],
            };
            worth(&d, &wf::Card::default(), Period::ThisMonth, false).unwrap().change.to_string()
        };
        assert_eq!(text(-1_000, -500), "+5.00 €");
    }

    #[test]
    fn the_plan_card_adds_up_goals_and_budgets() {
        use folio_core::GoalSource;
        let today = date!(2026 - 11 - 17);
        let food = Category::new("Food", None, None).unwrap();
        let bakery = Category::new("Bakery", Some(&food), None).unwrap();
        let rent = Category::new("Rent", None, None).unwrap();
        let old = Category { archived: true, ..Category::new("Old", None, None).unwrap() };
        let giro = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
        let spent = |category: &Category, cents| wf::CategorySum { category: Some(category.id), currency: Currency::EUR, cents };
        let goal = |name, source| SavingsGoal::new(Uuid::now_v7(), name, 10_000, None, source, today).unwrap();
        // Stored first and reached: it goes behind the open ones.
        let reached = SavingsGoal { target_cents: 1_000, ..goal("Done", GoalSource::Account(giro.id)) };
        let kept = vec![reached, goal("A", GoalSource::Account(giro.id)), goal("B", GoalSource::Category(food.id))];
        let d = Data {
            today,
            period: Period::ThisMonth,
            cards: Vec::new(),
            accounts: vec![(giro.clone(), 2_500)],
            worth: vec![(giro.clone(), 2_500)],
            net: None,
            now: None,
            categories: vec![food.clone(), bakery.clone(), rent.clone(), old.clone()],
            days: Default::default(),
            custom: HashMap::new(),
            spending: vec![spent(&bakery, -700), spent(&rent, -900), spent(&food, -100)],
            month_spending: vec![spent(&bakery, -700), spent(&rent, -900), spent(&food, -100)],
            saved: HashMap::from([(kept[2].id, vec![spent(&bakery, 4_000)])]),
            goals: kept,
            budgets: vec![
                Budget::new(food.id, today, 500).unwrap(),
                Budget::new(rent.id, today, 1_000).unwrap(),
                Budget::new(old.id, today, 1).unwrap(),
            ],
            recent: Vec::new(),
            empty: false,
            steps: [false; 5],
        };
        let found = goals(&d, Currency::EUR, false);
        assert_eq!(found.iter().map(|g| g.fraction).collect::<Vec<_>>(), [0.25, 0.4, 1.0]);
        let b = budgets(&d, Currency::EUR, false);
        assert_eq!((b.count, b.over, b.worst.as_str(), b.excess.as_str()), (2, 1, "Food", "+3.00 €"));
        // A parent counts at least its parts; one that only adds them up is not a budget of its own.
        let part = Budget::new(bakery.id, today, 800).unwrap();
        let raised = Data { budgets: d.budgets.iter().cloned().chain([part.clone()]).collect(), ..d.clone() };
        let b = budgets(&raised, Currency::EUR, false);
        assert_eq!((b.count, b.over, b.worst.as_str()), (3, 0, ""));
        let only = Data { budgets: vec![part], ..d.clone() };
        assert_eq!(budgets(&only, Currency::EUR, false).count, 1);
        // "What you own" is today's, whatever period the net worth card shows.
        let net = |cash| wf::NetWorth {
            currency: Currency::EUR,
            days: vec![wf::DayWorth { date: today, cash, investments: 0, assets: 0, debts: 0 }],
            missing: Vec::new(),
            used: Vec::new(),
            old_rates: Vec::new(),
            old_values: Vec::new(),
        };
        let both = Data { net: Some(net(100)), now: Some(net(700)), ..d.clone() };
        assert_eq!(owned(&both, false).shares.total, "7.00 €");
        // Subcategories count with their parent.
        let rows = spending(&d, &wf::Card::default(), Currency::EUR, false).rows;
        let rows: Vec<(String, f32)> = slint::Model::iter(&rows).map(|r| (r.name.into(), r.fraction)).collect();
        assert_eq!(rows, [("Rent".to_owned(), 1.0), ("Food".to_owned(), 0.888)]);
    }

    #[test]
    fn cards_fill_rows_as_far_as_there_is_room() {
        let cards: Vec<(u8, u8)> = board::standard().iter().map(|c| (c.card, c.span)).collect();
        let shape = |columns| arrange(&cards, columns).iter().map(|r| r.iter().map(|c| c.1).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(shape(2), [vec![6], vec![2, 2, 2], vec![3, 3], vec![3, 3], vec![3]]);
        assert_eq!(shape(1), [vec![6], vec![2, 2, 2], vec![6], vec![6], vec![6], vec![6], vec![6]]);
        assert_eq!(shape(0).len(), cards.len());
    }
}
