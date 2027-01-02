// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The reports: income and expenses by month or year, spending by category, the largest
//! payees and the balance over time, for one period and currency; printed or written as CSV.

use super::chart::model;
use super::export::Wanted;
use super::german;
use super::showing;
use super::with_picked;

use folio_core::{Category, Currency};
use folio_ui::{
    App, BarPair, Main, MonthBar, Page, PayeeRow, PlainExport, RangePick, ReportPart, ReportShare, ReportSummary, ReportWords, Reports,
    ReportsState, ToastKind,
};
use folio_workflow::{self as wf, ReportCell, ReportTable};
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

mod page;

use super::dates::{Period, key, month_from, today};
use super::{Shared, State, detail, lock, open_private, transactions};
use super::{chart, dates, figures, rows};
use crate::format;
use crate::pdf::Colour;

/// How many payees the report lists.
const PAYEES: usize = 10;
/// More months than this are shown as years.
const MONTHS: usize = 24;
#[derive(Debug, Default)]
pub struct Kept {
    /// `None` is this year.
    period: Option<Period>,
    /// `None` is all accounts.
    account: Option<Uuid>,
    /// `None` is the main one.
    data: Option<Data>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

impl Kept {
    fn period(&self) -> Period {
        self.period.unwrap_or(Period::ThisYear)
    }
}

/// What the worker read.
#[derive(Debug)]
struct Data {
    from: Date,
    to: Date,
    /// What the figures of the period are compared with.
    before: (Date, Date),
    /// The picked account's, else the main one.
    currency: Currency,
    accounts: Vec<(folio_core::Account, i64)>,
    account: Option<Uuid>,
    /// Some account counts in another currency.
    converted: bool,
    categories: Vec<Category>,
    /// Per day and currency from the start of `before` on, newest first.
    days: Vec<wf::DaySum>,
    /// Net worth in `currency` at the end of each day from the one before `from` to `to`.
    worth: Vec<i64>,
    /// Currencies net worth leaves out for want of a rate.
    missing: Vec<Currency>,
    spending: Vec<wf::CategorySum>,
    payees: Vec<wf::Payee>,
    /// The expenses of the last months of the period, the oldest first.
    months: Vec<(Date, Vec<wf::CategorySum>)>,
}

/// How many months the side panel shows.
const BARS: i32 = 6;

fn load(workspace: &mut wf::Workspace, range: Period, account: Option<Uuid>) -> wf::Result<Data> {
    let (from, to) = range.days(today());
    let mut accounts = wf::account_balances(workspace)?;
    rows::by_group(&mut accounts, |(a, _)| a);
    let picked = accounts.iter().find(|(a, _)| Some(a.id) == account).map(|(a, _)| (a.id, a.currency));
    let account = picked.map(|(id, _)| id);
    let currency = match picked {
        Some((_, currency)) => currency,
        None => wf::main_currency(workspace)?,
    };
    let followed: Vec<Uuid> = account.into_iter().collect();
    // A picked range past today: up to today, so that the figure is the one the Overview shows, and level after it.
    let first_day = from.previous_day().unwrap_or(from);
    let worth = wf::net_worth(workspace, first_day, to.min(today()).max(first_day), Some(currency), &followed, to >= today())?;
    let missing = worth.missing;
    let mut worth: Vec<i64> = worth.days.iter().map(wf::DayWorth::total).collect();
    let days = usize::try_from((to - first_day).whole_days()).unwrap_or(0) + 1;
    worth.resize(days, worth.last().copied().unwrap_or(0));
    let before = range.before(today());
    let since = wf::ListFilter { from: Some(before.0), account, ..wf::ListFilter::default() };
    let within = wf::ListFilter { from: Some(from), to: Some(to), account, ..wf::ListFilter::default() };
    let last = to.min(today()).max(from);
    let month = last.replace_day(1).unwrap_or(last);
    let mut months = Vec::new();
    for back in (0..BARS).rev() {
        let Some(start) = month_from(month, -back) else { continue };
        let end = month_from(start, 1).and_then(Date::previous_day).unwrap_or(last);
        let filter = wf::ListFilter { from: Some(start), to: Some(end), account, ..wf::ListFilter::default() };
        months.push((start, wf::category_expenses(workspace, &filter)?));
    }
    Ok(Data {
        months,
        from,
        to,
        before,
        currency,
        converted: account.is_none() && figures::converted(&accounts, currency),
        days: wf::transaction_days(workspace, &since)?,
        worth,
        missing,
        spending: wf::category_expenses(workspace, &within)?,
        payees: wf::top_payees(workspace, currency, from, to, account, PAYEES)?,
        categories: wf::categories(workspace)?,
        accounts,
        account,
    })
}

/// A month or a year of the period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stretch {
    from: Date,
    to: Date,
    income: i64,
    /// Zero or negative.
    expense: i64,
}

/// The months from `from` to `to`, or the years if there are more than [`MONTHS`]; and which.
fn stretches(days: &[wf::DaySum], currency: Currency, from: Date, to: Date) -> (Vec<Stretch>, bool) {
    let index = |d: Date| d.year() * 12 + i32::from(u8::from(d.month()));
    let yearly = usize::try_from(index(to) - index(from) + 1).is_ok_and(|n| n > MONTHS);
    let mut out = Vec::new();
    let mut start = from;
    while start <= to {
        let next = if yearly { month_from(start, 13 - i32::from(u8::from(start.month()))) } else { month_from(start, 1) };
        let end = next.and_then(Date::previous_day).map_or(to, |d| d.min(to));
        let (income, expense) = figures::flow(days, currency, start, end);
        out.push(Stretch { from: start, to: end, income, expense });
        let Some(after) = end.next_day() else { break };
        start = after;
    }
    (out, yearly)
}

/// Nothing to report in the period (1); what has no rate is named above and not counted.
fn emptiness(d: &Data) -> i32 {
    i32::from(!d.days.iter().any(|x| x.date >= d.from && x.date <= d.to && x.currency == d.currency))
}

/// Tenths of a percent of `part` in `whole`, written.
fn percent(part: i64, whole: i64, german: bool) -> String {
    figures::tenths(part, whole).map(|p| format::percent(p, german)).unwrap_or_default()
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Reports>();
    let kept = &state.reports;
    let german = german(app);
    ui.set_period(kept.period().index());
    ui.set_period_at(kept.period().at(today()));
    if let Period::Custom(from, to) = kept.period() {
        ui.set_custom_from(key(from));
        ui.set_custom_to(key(to));
    }
    let Some(d) = &kept.data else { return };
    let money = |cents| SharedString::from(format::money(cents, d.currency, german));
    ui.set_accounts(model(d.accounts.iter().map(|(a, _)| SharedString::from(a.name.as_str())).collect()));
    ui.set_account_leads(rows::filter_leads(d.accounts.iter().map(|(a, b)| (a, *b)), german));
    let place = d.account.and_then(|id| d.accounts.iter().position(|(a, _)| a.id == id));
    ui.set_account(place.map_or(0, |i| chart::int(i + 1)));
    ui.set_currency(d.currency.to_string().into());
    ui.set_empty(emptiness(d));

    let (income, expense) = figures::flow(&d.days, d.currency, d.from, d.to);
    let net = income.saturating_add(expense);
    ui.set_rate(percent(net, income, german).into());
    ui.set_summary(summary(d, kept.period(), german));

    // What the sentence above the chart says, without signs.
    let bare = |cents: i64| SharedString::from(format::balance(cents.saturating_abs(), d.currency, german));
    let headline = |cents: i64| figures::marked(bare(cents).into(), d.converted);
    ui.set_earned(headline(income));
    ui.set_used(headline(expense));
    ui.set_kept(headline(net));
    ui.set_overspent(net < 0);
    ui.set_nothing_earned(income <= 0);
    let whole = d.from.ordinal() == 1 && d.to.month() == time::Month::December && d.to.day() == 31 && d.from.year() == d.to.year();
    ui.set_whole_year(if whole { d.from.year() } else { 0 });

    let (parts, yearly) = stretches(&d.days, d.currency, d.from, d.to);
    let all = parts.iter().flat_map(|s| [s.income, s.expense.saturating_neg()]);
    let (low, high, step) = chart::scale(all, 100, true);
    let span = high.saturating_sub(low);
    let with_year = parts.len() > 12;
    let columns = parts.iter().map(|s| BarPair {
        date: key(s.from),
        monthly: true,
        yearly,
        with_year,
        first: figures::fraction(s.income, span),
        second: figures::fraction(s.expense.saturating_neg(), span),
        second_text: money(s.expense),
        net_text: money(s.income.saturating_add(s.expense)),
    });
    ui.set_columns(model(columns.collect()));
    ui.set_ticks(chart::ticks(low, high, step, 100, german));

    let all = figures::all_shares(&d.spending, &d.categories, d.currency);
    let spent = all.iter().fold(0i64, |s, r| s.saturating_add(r.2));
    let shares = all.into_iter().map(|(kind, id, cents)| {
        let category = id.and_then(|id| d.categories.iter().find(|x| x.id == id));
        let colour = category.and_then(|x| x.color).map(rows::rgb);
        ReportShare {
            id: id.map(|id| id.to_string()).unwrap_or_default().into(),
            kind,
            name: category.map(|x| x.name.as_str()).unwrap_or_default().into(),
            percent: percent(cents, spent, german).into(),
            fraction: figures::fraction(cents, spent),
            amount: bare(cents),
            coloured: colour.is_some(),
            color: colour.unwrap_or_default(),
            history: model(history(d, id, german)),
            parts: model(parts_of(d, id, german)),
        }
    });
    let shares: Vec<ReportShare> = shares.collect();
    if !shares.iter().any(|s| s.id == ui.get_picked()) {
        ui.set_picked(SharedString::default());
    }
    ui.set_shares(model(shares));
    let payees = d.payees.iter().map(|p| PayeeRow { name: p.name.as_str().into(), amount: bare(p.cents) });
    ui.set_payees(model(payees.collect()));

    let period = d.days.iter().filter(|x| x.date >= d.from && x.date <= d.to).map(|x| x.currency);
    ui.set_missing(figures::left_out(d.missing.iter().copied().chain(period), d.currency));
    ui.set_from(key(d.from));
    ui.set_to(key(d.to));
}

/// The category `id` stands under, and whether the sum is the top one's own.
fn top_of(d: &Data, category: Option<Uuid>) -> Option<Uuid> {
    let own = category.and_then(|id| d.categories.iter().find(|x| x.id == id));
    own.map(|x| x.parent_id.unwrap_or(x.id))
}

/// What a category and those below it took in each of the last months.
fn history(d: &Data, top: Option<Uuid>, german: bool) -> Vec<MonthBar> {
    let spent = |sums: &[wf::CategorySum]| {
        let own = sums.iter().filter(|s| s.currency == d.currency && top_of(d, s.category) == top);
        own.fold(0i64, |sum, s| sum.saturating_sub(s.cents))
    };
    let values: Vec<(Date, i64)> = d.months.iter().map(|(month, sums)| (*month, spent(sums))).collect();
    let most = values.iter().map(|v| v.1).max().unwrap_or(0).max(1);
    let bar = |(month, cents): (Date, i64)| MonthBar {
        month: u8::from(month.month()).into(),
        fraction: figures::fraction(cents, most),
        value: format::balance(cents, d.currency, german).into(),
    };
    values.into_iter().map(bar).collect()
}

/// What a category's sub-categories took in the period, largest first; its own entries without a name.
/// Empty without sub-categories.
fn parts_of(d: &Data, top: Option<Uuid>, german: bool) -> Vec<ReportPart> {
    let mut parts: Vec<(Option<Uuid>, i64)> = Vec::new();
    for s in d.spending.iter().filter(|s| top.is_some() && s.currency == d.currency && top_of(d, s.category) == top) {
        parts.push((s.category.filter(|c| Some(*c) != top), s.cents.saturating_neg()));
    }
    if parts.iter().all(|p| p.0.is_none()) {
        return Vec::new();
    }
    // Those with a name first, then the rest of the category's own.
    parts.sort_by(|a, b| (a.0.is_none(), b.1).cmp(&(b.0.is_none(), a.1)));
    let part = |(id, cents): (Option<Uuid>, i64)| {
        let name = id.and_then(|id| d.categories.iter().find(|x| x.id == id)).map(|x| x.name.as_str());
        ReportPart { name: name.unwrap_or_default().into(), amount: format::balance(cents, d.currency, german).into() }
    };
    parts.into_iter().map(part).collect()
}

/// What the printed report says beyond the page: comparisons with the period before and the facts of
/// its few sentences. The page writes them.
fn summary(d: &Data, range: Period, german: bool) -> ReportSummary {
    let money = |cents: i64| SharedString::from(format::money(cents, d.currency, german));
    let bare = |cents: i64| SharedString::from(format::money(cents, d.currency, german).trim_start_matches(['+', '−']));
    let (income, expense) = figures::flow(&d.days, d.currency, d.from, d.to);
    let (was_income, was_expense) = figures::flow(&d.days, d.currency, d.before.0, d.before.1);
    let change = |now: i64, was: i64| -> SharedString {
        figures::change(now, was, german).map(|(_, text)| format!("{text} %")).unwrap_or_default().into()
    };
    let rate = |income: i64, expense: i64| figures::tenths(income.saturating_add(expense), income);
    let (parts, yearly) = stretches(&d.days, d.currency, d.from, d.to);
    let months = (d.to.year() - d.from.year()) * 12 + i32::from(u8::from(d.to.month())) - i32::from(u8::from(d.from.month())) + 1;
    // The most and the least spent, if there is more than one to compare. A month or year still
    // running is not compared with whole ones.
    // Nor one the period starts or ends in the middle of.
    let starts = |d: Date| d.day() == 1 && (!yearly || d.month() == time::Month::January);
    let whole = |s: &&Stretch| starts(s.from) && s.to <= today() && s.to.next_day().is_some_and(starts);
    let compared: Vec<&Stretch> = parts.iter().filter(whole).collect();
    let high = compared.iter().copied().min_by_key(|s| s.expense).filter(|_| compared.len() > 1);
    let low = compared.iter().copied().max_by_key(|s| s.expense).filter(|s| high.is_some_and(|h| h.expense != s.expense));
    let high = high.filter(|_| low.is_some());
    let all = figures::all_shares(&d.spending, &d.categories, d.currency);
    let spent = all.iter().fold(0i64, |s, r| s.saturating_add(r.2));
    // "No category" is none to name.
    let top = all.iter().find(|r| r.0 == 0);
    let values = d.worth.clone();
    let (start, end) = (values.first().copied().unwrap_or(0), values.last().copied().unwrap_or(0));
    let whole_year = matches!(range, Period::Year(_));
    ReportSummary {
        today: key(today()),
        year: if whole_year { d.from.year() } else { 0 },
        full_year: matches!(range, Period::Year(n) if n < 0),
        spans_years: d.from.year() != d.to.year(),
        yearly,
        income_change: change(income, was_income),
        expense_change: change(expense, was_expense),
        per_month: money(income.saturating_add(expense) / i64::from(months.max(1))),
        rate_before: rate(was_income, was_expense).map(|p| format!("{} %", format::percent(p, german))).unwrap_or_default().into(),
        high_date: high.map(|s| key(s.from)).unwrap_or(0),
        high: high.map(|s| bare(s.expense)).unwrap_or_default(),
        low_date: low.map(|s| key(s.from)).unwrap_or(0),
        low: low.map(|s| bare(s.expense)).unwrap_or_default(),
        top_name: top
            .and_then(|t| t.1)
            .and_then(|id| d.categories.iter().find(|x| x.id == id))
            .map(|x| x.name.as_str())
            .unwrap_or_default()
            .into(),
        top_share: top.map(|t| percent(t.2, spent, german)).unwrap_or_default().into(),
        worth_way: figures::tone(end.saturating_sub(start)),
        worth_change: bare(end.saturating_sub(start)),
        worth: format::balance(end, d.currency, german).into(),
    }
}

/// The printed report, with the texts as the page words them.
fn page(d: &Data, words: &ReportWords, german: bool) -> page::Page {
    let money = |cents: i64| format::money(cents, d.currency, german);
    let (income, expense) = figures::flow(&d.days, d.currency, d.from, d.to);
    let net = income.saturating_add(expense);
    let (parts, yearly) = stretches(&d.days, d.currency, d.from, d.to);
    let months: Vec<String> = words.months.iter().map(Into::into).collect();
    let month = |date: Date| months.get(usize::from(u8::from(date.month())) - 1).cloned().unwrap_or_default();
    let spans_years = d.from.year() != d.to.year();
    // Under a chart: the month, with its year where the period has more than one.
    let short = |date: Date| match (yearly, spans_years) {
        (true, _) => date.year().to_string(),
        (false, true) => format!("{} {:02}", month(date), date.year() % 100),
        (false, false) => month(date),
    };
    let long = |date: Date| if yearly { date.year().to_string() } else { format!("{} {}", month(date), date.year()) };
    let figure = |label: &SharedString, value: String, tone, note: &SharedString| page::Figure {
        label: label.into(),
        value,
        tone,
        note: note.into(),
    };
    let values = d.worth.clone();
    // The first value is the day before the period.
    let first = d.from.previous_day().unwrap_or(d.from);
    let at = |date: Date| usize::try_from((date - first).whole_days()).ok().and_then(|i| values.get(i).copied()).unwrap_or(0);
    // A balance at the end of each month or year; of a month or two, of each day.
    let worth = if parts.len() > 2 {
        parts.iter().map(|s| (short(s.from), at(s.to))).collect()
    } else {
        let days = std::iter::successors(Some(d.from), |day| day.next_day().filter(|n| *n <= d.to));
        days.map(|day| (if day == d.from || day == d.to { format::date(day) } else { String::new() }, at(day))).collect()
    };
    let all = figures::all_shares(&d.spending, &d.categories, d.currency);
    let spent = all.iter().fold(0i64, |s, r| s.saturating_add(r.2));
    let category = |id: Option<Uuid>| id.and_then(|id| d.categories.iter().find(|x| x.id == id));
    let colour = |id| match category(id).and_then(|x| x.color) {
        Some(c) => Colour(c.0[0], c.0[1], c.0[2]),
        None => Colour(0x9A, 0x9A, 0xA3),
    };
    let name = |kind: i32, id| match kind {
        1 => words.no_category.to_string(),
        2 => words.other.to_string(),
        _ => category(id).map(|x| x.name.clone()).unwrap_or_default(),
    };
    let line = |first: String, income: i64, expense: i64| [first, money(income), money(expense), money(income.saturating_add(expense))];
    let mut table = vec![[
        if yearly { &words.year } else { &words.month }.to_string(),
        words.income.to_string(),
        words.expenses.to_string(),
        words.net.to_string(),
    ]];
    table.extend(parts.iter().map(|s| line(long(s.from), s.income, s.expense)));
    table.push(line(words.total.to_string(), income, expense));
    page::Page {
        font: String::new(),
        german,
        title: words.title.to_string(),
        subtitle: account_name(d).map_or_else(|| words.subtitle.to_string(), |name| format!("{} · {name}", words.subtitle)),
        footer: words.footer.to_string(),
        figures: vec![
            figure(&words.income, money(income), 1, &words.income_note),
            figure(&words.expenses, money(expense), 0, &words.expense_note),
            figure(&words.net, money(net), figures::tone(net), &words.net_note),
            figure(
                &words.savings,
                Some(percent(net, income, german)).filter(|p| !p.is_empty()).map_or("–".into(), |p| format!("{p} %")),
                0,
                &words.rate_note,
            ),
        ],
        sections: [&words.cash_flow, &words.net_worth, &words.short, &words.categories, &words.payees, &words.months_title].map(Into::into),
        legend: [&words.income, &words.expenses, &words.net].map(Into::into),
        units: [&words.thousands, &words.millions].map(Into::into),
        columns: parts
            .iter()
            .map(|s| page::Column { label: short(s.from), income: s.income, expense: s.expense.saturating_neg() })
            .collect(),
        worth,
        sentences: words.sentences.iter().map(Into::into).collect(),
        spent: (format::balance(spent, d.currency, german), words.spent.to_string()),
        slices: figures::largest(all.clone(), figures::SHARES).into_iter().map(|(_, id, cents)| (colour(id), cents)).collect(),
        categories: all
            .iter()
            .map(|(kind, id, cents)| page::Part {
                colour: colour(*id),
                name: name(*kind, *id),
                percent: format!("{} %", percent(*cents, spent, german)),
                amount: money(cents.saturating_neg()),
            })
            .collect(),
        payees: d.payees.iter().map(|p| (p.name.clone(), p.cents.saturating_neg(), money(p.cents))).collect(),
        table,
    }
}

/// The report as tables to write, with `words` as the page lists them. Periods are written
/// as `2026-12` or `2026`.
fn tables(d: &Data, words: &[SharedString], german: bool) -> [ReportTable; 4] {
    let word = |i: usize| words.get(i).map(ToString::to_string).unwrap_or_default();
    let text = |s: String| ReportCell::Text(s);
    let table =
        |title: usize, heads: &[usize], rows| ReportTable { title: word(title), headers: heads.iter().map(|i| word(*i)).collect(), rows };
    let (parts, yearly) = stretches(&d.days, d.currency, d.from, d.to);
    let period = |date: Date| text(if yearly { date.year().to_string() } else { format!("{}-{:02}", date.year(), u8::from(date.month())) });
    let line = |first, income: i64, expense: i64| {
        vec![first, ReportCell::Cents(income), ReportCell::Cents(expense), ReportCell::Cents(income.saturating_add(expense))]
    };
    let mut months: Vec<Vec<ReportCell>> = parts.iter().map(|s| line(period(s.from), s.income, s.expense)).collect();
    let (income, expense) = figures::flow(&d.days, d.currency, d.from, d.to);
    months.push(line(text(word(9)), income, expense));

    let shares = figures::all_shares(&d.spending, &d.categories, d.currency);
    let spent = shares.iter().fold(0i64, |s, r| s.saturating_add(r.2));
    let categories = shares
        .into_iter()
        .map(|(kind, id, cents)| {
            let name = match kind {
                1 => word(15),
                2 => word(16),
                _ => id.and_then(|id| d.categories.iter().find(|x| x.id == id)).map(|x| x.name.clone()).unwrap_or_default(),
            };
            vec![text(name), ReportCell::Cents(cents.saturating_neg()), text(format!("{} %", percent(cents, spent, german)))]
        })
        .collect();
    let payees = d.payees.iter().map(|p| vec![text(p.name.clone()), ReportCell::Count(p.payments), ReportCell::Cents(p.cents)]).collect();
    let values = d.worth.clone();
    // The first value is the day before the period.
    let first = d.from.previous_day().unwrap_or(d.from);
    let balance = parts
        .iter()
        .filter_map(|s| {
            let at = usize::try_from((s.to - first).whole_days()).ok()?;
            Some(vec![period(s.from), ReportCell::Cents(*values.get(at)?)])
        })
        .collect();
    [table(1, &[5, 6, 7, 8], months), table(2, &[10, 7, 11], categories), table(3, &[12, 13, 7], payees), table(4, &[5, 14], balance)]
}

/// The one account the report is about, if it is.
fn account_name(d: &Data) -> Option<&str> {
    d.accounts.iter().find(|(a, _)| Some(a.id) == d.account).map(|(a, _)| a.name.as_str())
}

/// The tables of the report on screen, each title naming the period and currency.
fn shown(state: &State, words: &[SharedString], german: bool) -> Option<[ReportTable; 4]> {
    let d = state.reports.data.as_ref()?;
    let mut named = format!("{} – {} · {}", format::date(d.from), format::date(d.to), d.currency);
    if let Some(name) = account_name(d) {
        named = format!("{named} · {name}");
    }
    let mut tables = tables(d, words, german);
    for t in &mut tables {
        t.title = format!("{} · {named}", t.title);
    }
    Some(tables)
}

fn print(shared: &Shared, app: &App, words: &ReportWords) {
    let german = german(app);
    let mut state = lock(shared);
    let Some(d) = state.reports.data.as_ref() else { return };
    let mut printed = page(d, words, german);
    printed.font = state.prefs.pdf_family().to_owned();
    let opened = page::pdf(&printed).and_then(|pdf| open_private(app, &mut state, &format!("{}.pdf", Uuid::now_v7()), &pdf));
    drop(state);
    if let Err(e) = opened {
        detail::failed(app, &wf::Error::Io(e));
    }
}

fn export(shared: &Shared, app: &App, words: &[SharedString]) {
    let german = german(app);
    let state = lock(shared);
    let Some(tables) = shown(&state, words, german) else { return };
    drop(state);
    let name = format!("{} {}.csv", words.first().map(SharedString::as_str).unwrap_or_default(), today());
    let dialog = async move { rfd::AsyncFileDialog::new().add_filter("CSV", &["csv"]).set_file_name(name).save_file().await };
    with_picked(shared, app, dialog, move |shared, app, picked| {
        let path = picked.path().to_owned();
        detail::run(
            shared,
            app,
            move |_| {
                Wanted { german, headers: Vec::new(), kinds: Vec::new() }.with_style(|style| wf::write_report_csv(&path, &tables, style))
            },
            |_, app, outcome| match outcome {
                Ok(()) => detail::toast(app, ToastKind::Exported, 0, false, ""),
                Err(e) => detail::failed(app, &e),
            },
        );
    });
}

/// Reads the report again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Reports) {
        return;
    }
    let (range, account) = {
        let kept = &lock(shared).reports;
        (kept.period(), kept.account)
    };
    detail::latest(
        shared,
        app,
        |s| &mut s.reports.query,
        move |workspace| load(workspace, range, account),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            let ui = app.global::<Reports>();
            match outcome {
                Ok(data) => {
                    state.reports.data = Some(data);
                    publish(&state, app);
                    ui.set_state(ReportsState::Ready);
                }
                Err(e) => {
                    drop(state);
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(ReportsState::Failed);
                }
            }
        },
    );
}

/// Forgets what the closed workspace showed.
pub fn reset(app: &App) {
    let ui = app.global::<Reports>();
    ui.set_state(ReportsState::Loading);
    ui.set_period(Period::ThisYear.index());
    ui.set_period_at(Period::ThisYear.at(today()));
    ui.set_columns(ModelRc::default());
    ui.set_ticks(ModelRc::default());
    ui.set_shares(ModelRc::default());
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_payees(ModelRc::default());
    ui.set_rate(SharedString::default());
    ui.set_error(SharedString::default());
    ui.set_asked(PlainExport::None);
}

fn pick(shared: &Shared, app: &App, edit: impl FnOnce(&mut Kept)) {
    {
        let mut state = lock(shared);
        edit(&mut state.reports);
        app.global::<Reports>().set_period(state.reports.period().index());
        publish(&state, app);
    }
    reload(shared, app);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Reports>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_pick_period, |s, app, index| {
        if let Some(period) = usize::try_from(index).ok().and_then(|i| Period::ALL.get(i).copied()) {
            pick(s, &app, |k| k.period = Some(period));
        }
    });
    on!(on_step_period, |s, app, by| {
        let period = lock(s).reports.period().step(by);
        pick(s, &app, |k| k.period = Some(period));
    });
    on!(on_reset, |s, app| pick(s, &app, |k| k.period = None));
    on!(on_apply_range, |s, app| {
        let range = app.global::<RangePick>();
        let (from, to) = (range.get_from(), range.get_to());
        // One click alone means that day.
        if let (Some(from), Some(to)) = (dates::day(from), dates::day(if to == 0 { from } else { to })) {
            pick(s, &app, |k| k.period = Some(Period::Custom(from, to)));
        }
    });
    on!(on_pick_account, |s, app, at| {
        {
            let kept = &mut lock(s).reports;
            let picked = usize::try_from(at - 1).ok().and_then(|i| kept.data.as_ref()?.accounts.get(i));
            kept.account = picked.map(|(a, _)| a.id);
        }
        reload(s, &app);
    });
    on!(on_open_category, |s, app, id| {
        let Ok(id) = Uuid::parse_str(&id) else { return };
        let Some(days) = lock(s).reports.data.as_ref().map(|d| (d.from, d.to)) else { return };
        transactions::pick_only(s, &app, None, Some((id, Some(days))));
        app.global::<Main>().invoke_go(Page::Transactions);
    });
    on!(on_print, |s, app, words| print(s, &app, &words));
    on!(on_export, |s, app, words| export(s, &app, &words.iter().collect::<Vec<_>>()));
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn long_periods_become_years_and_tables_add_up() {
        let sum = |date, income_cents, expense_cents| wf::DaySum {
            date,
            currency: Currency::EUR,
            count: 1,
            income_cents,
            expense_cents,
            transfer_cents: 0,
        };
        let days = vec![sum(date!(2026 - 02 - 10), 0, -300), sum(date!(2026 - 01 - 31), 1000, 0), sum(date!(2024 - 06 - 01), 0, -50)];
        let (months, yearly) = stretches(&days, Currency::EUR, date!(2026 - 01 - 15), date!(2026 - 03 - 10));
        assert!(!yearly);
        assert_eq!(months.iter().map(|s| (s.income, s.expense)).collect::<Vec<_>>(), [(1000, 0), (0, -300), (0, 0)]);
        assert_eq!((months[0].from, months[2].to), (date!(2026 - 01 - 15), date!(2026 - 03 - 10)));
        let (years, yearly) = stretches(&days, Currency::EUR, date!(2024 - 03 - 01), date!(2026 - 03 - 10));
        assert!(yearly);
        assert_eq!(years.iter().map(|s| (s.from.year(), s.expense)).collect::<Vec<_>>(), [(2024, -50), (2025, 0), (2026, -300)]);
        let d = Data {
            months: Vec::new(),
            accounts: Vec::new(),
            account: None,
            from: date!(2026 - 01 - 01),
            to: date!(2026 - 02 - 28),
            before: (date!(2025 - 01 - 01), date!(2025 - 02 - 28)),
            currency: Currency::EUR,
            converted: false,
            categories: Vec::new(),
            days,
            // The day before the period, January, February.
            worth: (0..60)
                .map(|i| match i {
                    0 => -700,
                    1..=31 => 300,
                    _ => 0,
                })
                .collect(),
            spending: Vec::new(),
            missing: Vec::new(),
            payees: Vec::new(),
        };
        let words: Vec<SharedString> = (0..17).map(|i| i.to_string().into()).collect();
        let [months, .., balance] = tables(&d, &words, false);
        assert_eq!(months.rows.last().unwrap()[3], ReportCell::Cents(700));
        // Today there is nothing: a month earlier there was what has gone out since.
        assert_eq!(balance.rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>(), [ReportCell::Cents(300), ReportCell::Cents(0)]);
        assert_eq!(balance.rows[1][0], ReportCell::Text("2026-02".into()));

        // The printed page: the same figures, a line of daily balances for two months.
        let words = ReportWords { months: model((1..=12).map(|m| m.to_string().into()).collect()), ..ReportWords::default() };
        let page = page(&d, &words, false);
        assert_eq!(page.table.len(), 4, "head, two months, total");
        assert_eq!((page.worth.len(), page.worth.last().unwrap().1, page.columns[0].income), (59, 0, 1000));
        let facts = summary(&d, Period::ThisYear, false);
        assert_eq!((facts.year, facts.high.as_str(), facts.low.as_str(), facts.worth_way), (2026, "3.00 €", "0.00 €", 1));
        // A month still running is not set against the whole ones, however much it spent.
        let now = today();
        let from = month_from(now, -2).unwrap();
        let spent = |date, cents: i64| wf::DaySum {
            date,
            currency: Currency::EUR,
            count: 1,
            income_cents: 0,
            expense_cents: -cents,
            transfer_cents: 0,
        };
        let days = vec![spent(now, 900), spent(month_from(now, -1).unwrap(), 200), spent(from, 500)];
        let facts = summary(&Data { from, to: now, days, ..d }, Period::ThisYear, false);
        if now.next_day().unwrap().day() != 1 {
            assert_eq!((facts.high.as_str(), facts.low.as_str()), ("5.00 €", "2.00 €"));
        }
    }

    #[test]
    fn figures_are_compared_with_the_stretch_before() {
        let before = |p: Period| p.before(date!(2026 - 03 - 10));
        assert_eq!(before(Period::ThisMonth), (date!(2026 - 02 - 01), date!(2026 - 02 - 10)));
        assert_eq!(before(Period::ThisYear), (date!(2025 - 01 - 01), date!(2025 - 03 - 10)));
        assert_eq!(before(Period::Year(-1)), (date!(2024 - 01 - 01), date!(2024 - 12 - 31)));
        assert_eq!(before(Period::ThisQuarter), (date!(2025 - 10 - 01), date!(2025 - 12 - 08)));
        assert_eq!(before(Period::Month(-1)), (date!(2026 - 01 - 01), date!(2026 - 01 - 31)));
        // As many days, so a leap day moves the end.
        assert_eq!(before(Period::Last2Years), (date!(2022 - 04 - 01), date!(2024 - 03 - 09)));
        assert_eq!(before(Period::Custom(date!(2026 - 03 - 01), date!(2026 - 03 - 07))), (date!(2026 - 02 - 22), date!(2026 - 02 - 28)));
    }

    #[test]
    fn converted_figures_above_the_chart_are_marked() {
        i_slint_backend_testing::init_no_event_loop();
        let app = App::new().unwrap();
        let mut state = State::default();
        let day = date!(2026 - 01 - 01);
        state.reports.data = Some(Data {
            months: Vec::new(),
            accounts: Vec::new(),
            account: None,
            from: day,
            to: day,
            before: (day, day),
            currency: Currency::EUR,
            converted: true,
            categories: Vec::new(),
            days: Vec::new(),
            worth: vec![0, 0],
            spending: Vec::new(),
            missing: Vec::new(),
            payees: Vec::new(),
        });
        publish(&state, &app);
        let ui = app.global::<Reports>();
        for figure in [ui.get_earned(), ui.get_used(), ui.get_kept()] {
            assert!(figure.starts_with('\u{2248}'), "{figure}");
        }
    }
}
