// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The accounts page: its rows and totals, the form, and archiving and deleting.

use super::chart::{self, model};
use super::german;
use super::showing;

use folio_core::{Account, AccountKind, Currency, Rate, Valuation, worth};
use folio_ui::{AccountDialog, AccountRow, Accounts, AccountsState, App, Converted, Main, Page, ToastKind, ValueRow};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::{Shared, dates, detail, lock, main_window, transactions};
use crate::format;

/// The currencies a new account can have, in the order of the form's list: the named ones, then the codes of
/// `MORE`. Together those of the European Central Bank's rates; none has three decimals, which cents cannot hold.
const NAMED: [&str; 2] = ["EUR", "USD"];
const MORE: [&str; 28] = [
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "GBP", "HKD", "HUF", "IDR", "ILS", "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK",
    "NZD", "PHP", "PLN", "RON", "SEK", "SGD", "THB", "TRY", "ZAR",
];
// In the order of the form's tiles.
const KINDS: [AccountKind; 7] = [
    AccountKind::Checking,
    AccountKind::CreditCard,
    AccountKind::Savings,
    AccountKind::Cash,
    AccountKind::Investment,
    AccountKind::Asset,
    AccountKind::Loan,
];

pub(super) fn kind_code(kind: AccountKind) -> i32 {
    match kind {
        AccountKind::Checking => 0,
        AccountKind::CreditCard => 1,
        AccountKind::Savings => 2,
        AccountKind::Cash => 3,
        AccountKind::Investment => 4,
        AccountKind::Asset => 5,
        AccountKind::Loan => 6,
    }
}

/// What the page keeps between reads.
#[derive(Debug, Default)]
pub struct Kept {
    rows: Vec<wf::Worth>,
    rates: Vec<Rate>,
    /// The sums of the page, as everywhere else net worth is shown.
    net: Option<wf::NetWorth>,
    /// The account of the open form or question; none for a new one.
    target: Option<Uuid>,
    form: Form,
    /// The values of the account whose dialog is open, oldest first.
    history: Vec<Valuation>,
    /// The day of the value being changed.
    changing: Option<Date>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

/// The dates of the open form or value dialog, and what the form opened with.
#[derive(Debug)]
struct Form {
    date: Date,
    month: Date,
    /// The day the form opened with: that of the first value, else today.
    opened: Date,
    /// The first value of an investment or asset being edited; none without one.
    first: Option<i64>,
    /// The account was a money account: whatever the form shows is its first value.
    was_money: bool,
}

impl Default for Form {
    fn default() -> Self {
        Form { date: Date::MIN, month: Date::MIN, opened: Date::MIN, first: None, was_money: false }
    }
}

/// The last four characters of a number.
fn tail(number: &str) -> String {
    let digits: Vec<char> = number.chars().filter(|c| !c.is_whitespace()).collect();
    digits[digits.len().saturating_sub(4)..].iter().collect()
}

/// A yearly rate in basis points as percent: "+2.0", "−15.0", "+2.25".
fn rate_text(bp: i32, german: bool) -> String {
    let text = format::amount_input(i64::from(bp), german);
    let text = text.strip_suffix('0').unwrap_or(&text);
    let sign = match bp.signum() {
        1 => "+",
        -1 => "−",
        _ => "",
    };
    format!("{sign}{text}")
}

/// The yearly rate as typed, in basis points; nothing is none.
fn parse_rate(text: &str) -> Option<i32> {
    let bp = format::parse_balance(text.trim().trim_end_matches('%'))?;
    i32::try_from(bp).ok().filter(|r| r.unsigned_abs() <= worth::MAX_YEARLY_RATE_BP.unsigned_abs())
}

/// `cents` of `from` in `to`, by the last rates up to `today`, and the day of the oldest one used.
fn converted(cents: i64, from: Currency, to: Currency, rates: &[Rate], today: Date) -> Option<(i64, Date)> {
    let of = |currency| worth::rate_on(rates, currency, today);
    let ((from, a), (to, b)) = (of(from)?, of(to)?);
    Some((worth::convert(cents, from, to)?, a.min(b)))
}

/// The other currencies counted in `main`: how many accounts have each, and the day of the rate used.
fn converted_from(rows: &[wf::Worth], main: Currency, rates: &[Rate], today: Date) -> Vec<(Currency, usize, Date)> {
    let mut found: Vec<(Currency, usize, Date)> = Vec::new();
    for currency in rows.iter().filter(|w| !w.account.archived && w.account.currency != main).map(|w| w.account.currency) {
        if let Some(c) = found.iter_mut().find(|c| c.0 == currency) {
            c.1 += 1;
        } else if let Some((_, date)) = converted(0, currency, main, rates, today) {
            found.push((currency, 1, date));
        }
    }
    found
}

fn row(w: &wf::Worth, main: Currency, rates: &[Rate], today: Date, german: bool) -> AccountRow {
    let (a, currency) = (&w.account, w.account.currency);
    let shown = |cents, currency| format::balance(cents, currency, german);
    let rate = a.yearly_rate_bp.filter(|_| a.kind == AccountKind::Asset);
    let gain = w.value.saturating_sub(w.balance);
    let (note, figure) = if a.kind == AccountKind::Investment && gain != 0 {
        (if gain > 0 { 1 } else { 2 }, format::money(gain, currency, german))
    } else if rate.is_some() && w.valued_on.is_some_and(|d| d < today) {
        (4, String::new())
    } else if currency != main {
        converted(w.value, currency, main, rates, today).map_or((0, String::new()), |(v, _)| (3, shown(v, main)))
    } else {
        (0, String::new())
    };
    let note = if a.kind.is_valued() && w.valued_on.is_none() { 5 } else { note };
    AccountRow {
        id: a.id.to_string().into(),
        name: a.name.as_str().into(),
        kind: kind_code(a.kind),
        currency: currency.to_string().into(),
        tail: a.number.as_deref().map(tail).unwrap_or_default().into(),
        balance: shown(w.value, currency).into(),
        negative: w.value < 0,
        valued_on: w.valued_on.map(format::date).unwrap_or_default().into(),
        rate: rate.map(|r| rate_text(r, german)).unwrap_or_default().into(),
        note,
        figure: figure.into(),
    }
}

/// Accounts with what they are worth, for what reads them as balances.
pub(super) fn values(rows: &[wf::Worth]) -> Vec<(Account, i64)> {
    rows.iter().map(|w| (w.account.clone(), w.value)).collect()
}

/// What the value dialog shows: the figures, the line through the entered values and the history.
fn publish_values(kept: &Kept, app: &App) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    let today = dates::today();
    let Some(w) = kept.target.and_then(|id| kept.rows.iter().find(|w| w.account.id == id)) else { return };
    let currency = w.account.currency;
    let shown = |cents| SharedString::from(format::balance(cents, currency, german));
    let gain = w.value.saturating_sub(w.balance);
    let rate = w.account.yearly_rate_bp.filter(|_| w.account.kind == AccountKind::Asset);
    let estimated = rate.is_some() && w.valued_on.is_some_and(|d| d < today);
    ui.set_kind(kind_code(w.account.kind));
    ui.set_target(w.account.name.as_str().into());
    ui.set_value_now(shown(w.value));
    ui.set_paid_in(shown(w.balance));
    ui.set_gain(format::money(gain, currency, german).into());
    ui.set_gain_tone(match gain.signum() {
        1 => 1,
        -1 => 2,
        _ => 0,
    });
    ui.set_yearly(rate.map(|r| rate_text(r, german)).unwrap_or_default().into());
    ui.set_estimated(estimated);
    // shortcut: the entered values evenly spaced, not to scale in time; sample by month if that misleads.
    let point = |date, value| chart::Value { date, kind: 4, value, text: format::balance(value, currency, german), unit: 0 };
    let mut points: Vec<_> = kept.history.iter().map(|v| point(v.date, v.value_cents)).collect();
    if kept.history.last().is_some_and(|v| v.date < today && v.value_cents != w.value) {
        points.push(point(today, w.value));
    }
    ui.set_value_plot(chart::plot(points, 100, false, german));
    let rows = kept.history.iter().enumerate().rev().map(|(i, v)| ValueRow {
        key: dates::key(v.date),
        date: format::date(v.date).into(),
        value: shown(v.value_cents),
        // The value it opened with: changed here or in the form, not removed.
        first: i == 0 && v.value_cents == w.account.opening_balance_cents,
    });
    ui.set_history(model(rows.collect()));
}

fn publish(shared: &Shared, app: &App) {
    let state = lock(shared);
    let (rows, rates) = (&state.accounts.rows, &state.accounts.rates);
    let german = german(app);
    let today = dates::today();
    let Some(net) = &state.accounts.net else { return };
    let main = net.currency;
    let ui = app.global::<Accounts>();
    let of = |archived: bool, kinds: &[AccountKind]| {
        let listed = rows.iter().filter(|w| w.account.archived == archived && kinds.contains(&w.account.kind));
        model(listed.map(|w| row(w, main, rates, today, german)).collect())
    };
    ui.set_cards(of(false, &KINDS[..2]));
    ui.set_savings(of(false, &KINDS[2..4]));
    ui.set_investments(of(false, &KINDS[4..5]));
    ui.set_assets_held(of(false, &KINDS[5..6]));
    ui.set_loans(of(false, &KINDS[6..]));
    ui.set_archived(of(true, &KINDS));
    let day = net.days.last();
    let assets = day.map_or(0, |d| d.cash.saturating_add(d.investments).saturating_add(d.assets));
    let debts = day.map_or(0, |d| d.debts);
    let total = day.map_or(0, wf::DayWorth::total);
    ui.set_main_currency(main.to_string().into());
    ui.set_assets(format::balance(assets, main, german).into());
    ui.set_debts(format::balance(debts, main, german).into());
    ui.set_net_worth(format::balance(total, main, german).into());
    ui.set_in_debt(debts < 0);
    ui.set_below_zero(total < 0);
    let used = converted_from(rows, main, rates, today).into_iter().map(|(c, n, date)| Converted {
        currency: c.to_string().into(),
        count: i32::try_from(n).unwrap_or(i32::MAX),
        date: format::date(date).into(),
    });
    ui.set_converted(model(used.collect()));
    ui.set_missing(model(net.missing.iter().map(|c| c.to_string().into()).collect::<Vec<SharedString>>()));
    ui.set_state(AccountsState::Ready);
    if ui.get_dialog() == AccountDialog::Values {
        publish_values(&state.accounts, app);
    }
}

/// Reads the page again if it is the one on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Accounts) {
        return;
    }
    let open = app.global::<Accounts>().get_dialog() == AccountDialog::Values;
    let valued = lock(shared).accounts.target.filter(|_| open);
    detail::latest(
        shared,
        app,
        |s| &mut s.accounts.query,
        move |v| {
            let history = valued.map(|id| wf::valuations(v, id)).transpose()?.unwrap_or_default();
            let today = dates::today();
            let net = wf::net_worth(v, today, today, None, &[], true)?;
            Ok((wf::account_values(v, today)?, wf::rates(v)?, net, history))
        },
        move |shared, app, outcome| match outcome {
            Ok((rows, rates, net, history)) => {
                let mut state = lock(shared);
                state.accounts.net = Some(net);
                (state.accounts.rows, state.accounts.rates, state.accounts.history) = (rows, rates, history);
                drop(state);
                publish(shared, app);
            }
            Err(e) => {
                let ui = app.global::<Accounts>();
                ui.set_error(detail::error_text(app, &e));
                ui.set_state(AccountsState::Failed);
            }
        },
    );
}

pub fn retranslate(shared: &Shared, app: &App) {
    if app.global::<Accounts>().get_state() == AccountsState::Ready {
        publish(shared, app);
        if app.global::<Accounts>().get_dialog() == AccountDialog::Form {
            check(shared, app);
        }
    }
}

/// Forgets what the closed workspace was showing.
pub fn reset(app: &App) {
    let ui = app.global::<Accounts>();
    ui.set_dialog(AccountDialog::None);
    ui.set_state(AccountsState::Loading);
    ui.set_cards(ModelRc::default());
    ui.set_savings(ModelRc::default());
    ui.set_investments(ModelRc::default());
    ui.set_assets_held(ModelRc::default());
    ui.set_loans(ModelRc::default());
    ui.set_converted(ModelRc::default());
    ui.set_missing(ModelRc::default());
    ui.set_history(ModelRc::default());
    ui.set_value_plot(Default::default());
    ui.set_archived(ModelRc::default());
    ui.set_archive_open(false);
    let texts = [
        Accounts::set_assets,
        Accounts::set_debts,
        Accounts::set_net_worth,
        Accounts::set_name,
        Accounts::set_change,
        Accounts::set_date,
        Accounts::set_value_now,
        Accounts::set_paid_in,
        Accounts::set_gain,
    ];
    let form = [Accounts::set_number, Accounts::set_opening, Accounts::set_target, Accounts::set_typed_name, Accounts::set_preview_balance];
    for clear in texts.into_iter().chain(form) {
        clear(&ui, SharedString::default());
    }
}

fn code(ui: &Accounts) -> String {
    let i = usize::try_from(ui.get_currency()).unwrap_or(0);
    match i.checked_sub(NAMED.len()) {
        None => NAMED[i].into(),
        Some(rest) => ui.get_other_currencies().row_data(rest).map(Into::into).unwrap_or_default(),
    }
}

fn picked_kind(ui: &Accounts) -> AccountKind {
    usize::try_from(ui.get_kind()).ok().and_then(|i| KINDS.get(i).copied()).unwrap_or(AccountKind::Checking)
}

/// The typed amount as the account keeps it: a loan's amount owed is below zero, a value is not.
fn typed_amount(ui: &Accounts) -> Option<i64> {
    let cents = format::parse_balance(&ui.get_opening())?;
    match picked_kind(ui) {
        // Owed with or without the minus sign, which a type changed from a credit card brings along.
        AccountKind::Loan => Some(-cents.saturating_abs()),
        kind if kind.is_valued() => Some(cents).filter(|c| *c >= 0),
        _ => Some(cents),
    }
}

/// What the amount field holds when an existing account is edited as `kind`: the first value of an investment
/// or asset, the balance of a money account that becomes one, the amount owed of a loan, else the opening balance.
fn figure(kind: AccountKind, account: &Account, balance: i64, first: Option<i64>) -> i64 {
    match kind {
        k if k.is_valued() && account.kind.is_valued() => first.unwrap_or(account.opening_balance_cents),
        k if k.is_valued() => balance,
        AccountKind::Loan => -account.opening_balance_cents,
        _ => account.opening_balance_cents,
    }
}

/// [`figure`] of the account being edited.
fn edited_figure(shared: &Shared, kind: AccountKind) -> Option<i64> {
    let state = lock(shared);
    let kept = &state.accounts;
    let w = kept.rows.iter().find(|w| Some(w.account.id) == kept.target)?;
    Some(figure(kind, &w.account, w.balance, kept.form.first))
}

fn set_amount(app: &App, cents: i64) {
    let sign = if cents < 0 { "-" } else { "" };
    let text = format!("{sign}{}", format::amount_input(cents, german(app)));
    app.global::<Accounts>().set_opening(text.into());
}

/// Fills in what follows from the typed texts: whether the form can be saved, and the preview.
fn check(shared: &Shared, app: &App) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    let currency: Currency = code(&ui).parse().unwrap_or(Currency::EUR);
    let (kind, amount) = (picked_kind(&ui), typed_amount(&ui));
    let rate = kind != AccountKind::Asset || parse_rate(&ui.get_change()).is_some();
    ui.set_currency_code(currency.to_string().into());
    ui.set_valid(!ui.get_name().trim().is_empty() && amount.is_some() && rate);
    let state = lock(shared);
    publish_date(&state.accounts.form, &ui);
    // The balance the row will show: the opening one moved by what is already recorded.
    let recorded = state
        .accounts
        .target
        .and_then(|id| state.accounts.rows.iter().find(|w| w.account.id == id))
        .map_or(0, |w| w.balance.saturating_sub(w.account.opening_balance_cents));
    let shown = amount.unwrap_or(0).saturating_add(if kind.is_valued() { 0 } else { recorded });
    ui.set_preview_balance(format::balance(shown, currency, german).into());
    ui.set_preview_negative(shown < 0);
}

fn publish_date(form: &Form, ui: &Accounts) {
    ui.set_date(format::date(form.date).into());
    ui.set_month(dates::month_of(form.month));
    ui.set_today(dates::key(dates::today()));
    ui.set_selected(dates::key(form.date));
}

/// Changes a date of the open dialog and shows it. The value dialog has no preview to work out.
fn change_date(shared: &Shared, app: &App, change: impl FnOnce(&mut Form)) {
    change(&mut lock(shared).accounts.form);
    let ui = app.global::<Accounts>();
    if ui.get_dialog() == AccountDialog::Values {
        publish_date(&lock(shared).accounts.form, &ui);
    } else {
        check(shared, app);
    }
}

/// An empty entry line of the value dialog, or one filled with the value being changed.
fn entry_line(shared: &Shared, app: &App, changing: Option<(Date, i64)>) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    ui.set_opening(changing.map(|(_, cents)| format::amount_input(cents, german)).unwrap_or_default().into());
    ui.set_changing(changing.is_some());
    ui.set_valid(changing.is_some());
    let date = changing.map_or_else(dates::today, |(date, _)| date);
    let mut state = lock(shared);
    state.accounts.changing = changing.map(|(date, _)| date);
    state.accounts.form = Form { date, month: date, opened: date, first: None, was_money: false };
    publish_date(&state.accounts.form, &ui);
}

/// The typed value of the entry line; nothing typed is none, not zero.
fn typed_value(ui: &Accounts) -> Option<i64> {
    let text = ui.get_opening();
    format::parse_balance(&text).filter(|c| *c >= 0 && !text.trim().is_empty())
}

fn show_values(shared: &Shared, app: &App, account: Account) {
    let ui = app.global::<Accounts>();
    ui.set_history(ModelRc::default());
    entry_line(shared, app, None);
    let mut state = lock(shared);
    state.accounts.target = Some(account.id);
    state.accounts.history.clear();
    drop(state);
    ui.set_dialog(AccountDialog::Values);
    reload(shared, app);
}

fn add_value(shared: &Shared, app: &App) {
    let Some(cents) = typed_value(&app.global::<Accounts>()) else { return };
    let state = lock(shared);
    let (target, date, changing) = (state.accounts.target, state.accounts.form.date, state.accounts.changing);
    drop(state);
    let Some(account_id) = target else { return };
    // A value moved to another day leaves its old one, in the same step.
    let mut set: Vec<_> = changing.filter(|old| *old != date).map(|old| (old, None)).into_iter().collect();
    set.push((date, Some(cents)));
    detail::command(shared, app, wf::Command::Values { account_id, set }, ToastKind::ValueSaved);
    entry_line(shared, app, None);
}

/// Where `own` is in the form's list, and the codes after the named ones. An account made with a currency
/// that is not offered keeps it, listed last.
fn currency_list(own: &str) -> (usize, Vec<&str>) {
    let mut others = MORE.to_vec();
    if !NAMED.contains(&own) && !MORE.contains(&own) {
        others.push(own);
    }
    let index = NAMED.iter().chain(&others).position(|c| *c == own).unwrap_or(0);
    (index, others)
}

/// Opens the form; `first` is the first value of an investment or asset and its day.
fn open_form(shared: &Shared, app: &App, account: Option<Account>, first: Option<(Date, i64)>) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    let own = account.as_ref().map_or_else(|| Currency::EUR.to_string(), |a| a.currency.to_string());
    let (index, others) = currency_list(&own);
    ui.set_currency(i32::try_from(index).unwrap_or(0));
    ui.set_other_currencies(model(others.into_iter().map(SharedString::from).collect()));
    ui.set_editing(account.is_some());
    ui.set_kind(account.as_ref().map_or(0, |a| kind_code(a.kind)));
    let name = account.as_ref().map(|a| a.name.as_str()).unwrap_or_default();
    ui.set_name(name.into());
    ui.set_target(name.into());
    ui.set_number(account.as_ref().and_then(|a| a.number.as_deref()).unwrap_or_default().into());
    let rate = account.as_ref().and_then(|a| a.yearly_rate_bp);
    ui.set_change(rate.map(|r| rate_text(r, german)).unwrap_or_default().into());
    ui.set_saving(false);
    let mut state = lock(shared);
    let date = first.map_or_else(dates::today, |(date, _)| date);
    let was_money = account.as_ref().is_some_and(|a| !a.kind.is_valued());
    state.accounts.form = Form { date, month: date, opened: date, first: first.map(|(_, value)| value), was_money };
    state.accounts.target = account.as_ref().map(|a| a.id);
    drop(state);
    match account.as_ref().and_then(|a| edited_figure(shared, a.kind)) {
        Some(cents) => set_amount(app, cents),
        None => ui.set_opening(SharedString::default()),
    }
    check(shared, app);
    ui.set_dialog(AccountDialog::Form);
}

/// Reads the day of the first value, then opens the form.
fn edit(shared: &Shared, app: &App, account: Account) {
    if !account.kind.is_valued() {
        return open_form(shared, app, Some(account), None);
    }
    let id = account.id;
    detail::run(
        shared,
        app,
        move |v| wf::valuations(v, id),
        move |shared, app, outcome| match outcome {
            Ok(values) => open_form(shared, app, Some(account), values.first().map(|v| (v.date, v.value_cents))),
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn find(shared: &Shared, id: &str) -> Option<Account> {
    let id = Uuid::parse_str(id).ok()?;
    lock(shared).accounts.rows.iter().find(|w| w.account.id == id).map(|w| w.account.clone())
}

fn close(app: &App) {
    let ui = app.global::<Accounts>();
    ui.set_saving(false);
    ui.set_dialog(AccountDialog::None);
}

/// Runs a change, then closes the dialog, says so and reads the page again.
fn change<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    said: ToastKind,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<T> + Send + 'static,
    after: impl FnOnce(&Shared, &App) + Send + 'static,
) {
    app.global::<Accounts>().set_saving(true);
    detail::run(shared, app, job, move |shared, app, outcome| match outcome {
        Ok(_) => {
            close(app);
            after(shared, app);
            detail::toast(app, said, 0, false, "");
            main_window::changed(shared, app);
        }
        Err(e) => {
            app.global::<Accounts>().set_saving(false);
            detail::failed(app, &e);
        }
    });
}

fn save(shared: &Shared, app: &App) {
    let ui = app.global::<Accounts>();
    let Some(amount) = typed_amount(&ui) else { return };
    let Ok(currency) = code(&ui).parse::<Currency>() else { return };
    if !ui.get_valid() || ui.get_saving() {
        return;
    }
    let (name, number) = (ui.get_name().to_string(), ui.get_number().to_string());
    let kind = picked_kind(&ui);
    let rate = parse_rate(&ui.get_change()).filter(|_| kind == AccountKind::Asset);
    let nothing = |_: &Shared, _: &App| {};
    // On its own lines: a guard held across the arms would block the job's own lock.
    let state = lock(shared);
    let Form { date, opened, first, was_money, .. } = state.accounts.form;
    let target = state.accounts.target;
    drop(state);
    match target {
        Some(id) if kind.is_valued() => {
            // Saving what the form opened with must not write a value: a rename would move what it is worth.
            let changed = was_money || date != opened || edited_figure(shared, kind) != Some(amount);
            let value = changed.then(|| wf::FirstValue { cents: amount, date, moved_from: first.map(|_| opened) });
            let job = move |v: &mut wf::Workspace| wf::edit_valued_account(v, id, &name, kind, rate, value);
            change(shared, app, ToastKind::AccountSaved, job, nothing);
        }
        Some(id) => {
            let job = move |v: &mut wf::Workspace| wf::edit_account(v, id, &name, kind, amount, Some(&number), None);
            change(shared, app, ToastKind::AccountSaved, job, nothing);
        }
        None if kind.is_valued() => {
            let job = move |v: &mut wf::Workspace| wf::create_valued_account(v, &name, kind, currency, amount, date, rate);
            change(shared, app, ToastKind::AccountCreated, job, nothing);
        }
        None => {
            let job = move |v: &mut wf::Workspace| wf::create_account(v, &name, kind, currency, amount, Some(&number));
            change(shared, app, ToastKind::AccountCreated, job, nothing);
        }
    }
}

/// How many listed transactions an account has, over all time.
fn count_of(workspace: &mut wf::Workspace, account: Uuid) -> wf::Result<usize> {
    let only = wf::ListFilter { account: Some(account), ..wf::ListFilter::default() };
    Ok(wf::transaction_days(workspace, &only)?.iter().map(|d| d.count).sum())
}

fn ask_delete(shared: &Shared, app: &App, account: Account) {
    let id = account.id;
    detail::run(
        shared,
        app,
        move |v| count_of(v, id),
        move |shared, app, outcome| match outcome {
            Ok(n) => {
                lock(shared).accounts.target = Some(id);
                let ui = app.global::<Accounts>();
                ui.set_target(account.name.as_str().into());
                ui.set_doomed(i32::try_from(n).unwrap_or(i32::MAX));
                ui.set_typed_name(SharedString::default());
                ui.set_saving(false);
                ui.set_dialog(AccountDialog::Delete);
            }
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn confirm(shared: &Shared, app: &App) {
    let ui = app.global::<Accounts>();
    let Some(id) = lock(shared).accounts.target else { return };
    if ui.get_saving() {
        return;
    }
    match ui.get_dialog() {
        AccountDialog::Archive => {
            change(shared, app, ToastKind::AccountArchived, move |v| wf::set_account_archived(v, id, true), |_, _| {});
        }
        AccountDialog::Delete if ui.get_typed_name() == ui.get_target() => {
            change(
                shared,
                app,
                ToastKind::AccountDeleted,
                move |v| wf::delete_account(v, id),
                move |shared, app| {
                    // Its transactions are gone: nothing may still point at them.
                    detail::forget(shared, app);
                    transactions::forget_account(shared, app, id);
                    lock(shared).last_account.take_if(|a| *a == id);
                },
            );
        }
        _ => {}
    }
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Accounts>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_add, |s, app| open_form(s, &app, None, None));
    on!(on_edit, |s, app, id| {
        if let Some(a) = find(s, &id) {
            edit(s, &app, a);
        }
    });
    on!(on_open_date, |s, app| change_date(s, &app, |f| f.month = f.date));
    on!(on_page_date, |s, app, by| change_date(s, &app, |f| f.month = dates::month_from(f.month, by).unwrap_or(f.month)));
    on!(on_pick_date, |s, app, key| change_date(s, &app, |f| f.date = dates::day(key).filter(|d| *d <= dates::today()).unwrap_or(f.date)));
    on!(on_show_values, |s, app, id| {
        if let Some(a) = find(s, &id) {
            show_values(s, &app, a);
        }
    });
    on!(on_typed_value, |_s, app| {
        let ui = app.global::<Accounts>();
        ui.set_valid(typed_value(&ui).is_some());
    });
    on!(on_add_value, |s, app| add_value(s, &app));
    on!(on_keep_value, |s, app| entry_line(s, &app, None));
    on!(on_edit_value, |s, app, key| {
        let found = lock(s).accounts.history.iter().find(|v| dates::key(v.date) == key).map(|v| (v.date, v.value_cents));
        if found.is_some() {
            entry_line(s, &app, found);
        }
    });
    on!(on_remove_value, |s, app, key| {
        let state = lock(s);
        let day = state.accounts.history.iter().find(|v| dates::key(v.date) == key).map(|v| v.date);
        let target = state.accounts.target;
        drop(state);
        if let (Some(account_id), Some(date)) = (target, day) {
            let command = wf::Command::Values { account_id, set: vec![(date, None)] };
            detail::command(s, &app, command, ToastKind::ValueRemoved);
            entry_line(s, &app, None);
        }
    });
    on!(on_show_transactions, |s, app, id| {
        if let Ok(id) = Uuid::parse_str(&id) {
            transactions::pick_only(s, &app, Some(id), None);
            app.global::<Main>().invoke_go(Page::Transactions);
        }
    });
    on!(on_ask_archive, |s, app, id| {
        if let Some(a) = find(s, &id) {
            lock(s).accounts.target = Some(a.id);
            let ui = app.global::<Accounts>();
            ui.set_target(a.name.as_str().into());
            ui.set_saving(false);
            ui.set_dialog(AccountDialog::Archive);
        }
    });
    on!(on_ask_delete, |s, app, id| {
        if let Some(a) = find(s, &id) {
            ask_delete(s, &app, a);
        }
    });
    on!(on_restore, |s, app, id| {
        if let Ok(id) = Uuid::parse_str(&id) {
            change(s, &app, ToastKind::AccountRestored, move |v| wf::set_account_archived(v, id, false), |_, _| {});
        }
    });
    on!(on_pick_kind, |s, app, index| {
        let ui = app.global::<Accounts>();
        let before = edited_figure(s, picked_kind(&ui));
        ui.set_kind(index);
        // Editing: the field holds something else for the new type, so it is filled again.
        if let Some(cents) = edited_figure(s, picked_kind(&ui)).filter(|c| Some(*c) != before) {
            set_amount(&app, cents);
        }
        check(s, &app);
    });
    on!(on_pick_currency, |s, app, index| {
        app.global::<Accounts>().set_currency(index);
        check(s, &app);
    });
    on!(on_typed, |s, app| check(s, &app));
    on!(on_save, |s, app| save(s, &app));
    on!(on_confirm, |s, app| confirm(s, &app));
    on!(on_cancel, |_s, app| close(&app));
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn other_currencies_are_counted_per_account_with_their_rate() {
        let usd: Currency = "USD".parse().unwrap();
        let chf: Currency = "CHF".parse().unwrap();
        let worth = |currency, archived| {
            let mut account = Account::new("A", AccountKind::Checking, currency, 0).unwrap();
            account.archived = archived;
            wf::Worth { account, balance: 1, value: 1, valued_on: None }
        };
        let rows = [worth(Currency::EUR, false), worth(usd, false), worth(usd, false), worth(usd, true), worth(chf, false)];
        let rate = |date, per_eur| Rate { currency: usd, date, per_eur, by_hand: true };
        let rates = [rate(date!(2026 - 01 - 01), 200_000_000), rate(date!(2027 - 01 - 01), 100_000_000)];
        let found = converted_from(&rows, Currency::EUR, &rates, date!(2026 - 06 - 01));
        assert_eq!(found, [(usd, 2, date!(2026 - 01 - 01))], "archived and unrated ones aside");
        assert_eq!(tail("DE00 1234 5678 90"), "7890");
        assert_eq!(tail("12"), "12");
    }

    #[test]
    fn the_currency_list_holds_the_account_s_own() {
        for own in ["EUR", "USD", "CHF", "AED"] {
            let (index, others) = currency_list(own);
            assert_eq!(NAMED.iter().chain(&others).nth(index), Some(&own));
            assert_eq!(others.len(), MORE.len() + usize::from(own == "AED"));
        }
        assert!(MORE.iter().all(|c| c.parse::<Currency>().is_ok() && !NAMED.contains(c)));
    }

    #[test]
    fn the_amount_field_follows_the_type() {
        let account = |kind| Account::new("A", kind, Currency::EUR, -500).unwrap();
        let card = account(AccountKind::CreditCard);
        assert_eq!(figure(AccountKind::Loan, &card, 900, None), 500);
        assert_eq!(figure(AccountKind::Investment, &card, 900, None), 900, "what it holds now, not what it opened with");
        let fund = account(AccountKind::Investment);
        assert_eq!(figure(AccountKind::Investment, &fund, 900, Some(700)), 700, "the first value, which the date belongs to");
    }

    #[test]
    fn a_yearly_rate_is_typed_and_shown_in_percent() {
        assert_eq!(parse_rate("-15 %"), Some(-1500));
        assert_eq!(parse_rate("2,25"), Some(225));
        assert_eq!(parse_rate(""), Some(0));
        assert_eq!(parse_rate("101"), None);
        assert_eq!(rate_text(-1500, false), "−15.0");
        assert_eq!(rate_text(225, true), "+2,25");
    }
}
