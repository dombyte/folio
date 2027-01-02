// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Bills & subscriptions: fixed costs, the due dates of the next two weeks to record or tick
//! off, hints at payments without an item, and the items with their contract terms.

use super::calendar::interval_code;
use super::chart::int as number;
use super::chart::model;
use super::german;
use super::showing;

use folio_core::recurring::{ContractStatus, contract_status};
use folio_core::subscription::Candidate;
use folio_core::{Account, Category, Contract, Currency, Interval, NoticeUnit, Recurring};
use folio_ui::{
    App, ContractDialog, Contracts, ContractsState, Cost, DueItem, Handled, Hint, Item, Main, Page, PickedDate, Reserve, ReserveBill,
    ToastKind,
};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::{Date, Duration};
use uuid::Uuid;

use super::{Shared, State, detail, editor, lock, main_window};
use super::{dates, figures, rows};
use crate::format;

/// How far ahead "Coming up" looks. Longer than most months: a monthly item that was just recorded
/// can be listed again with its next date.
pub(super) const AHEAD: Duration = Duration::days(30);
/// How far a next due date is looked for: past the longest interval.
const NEXT: Duration = Duration::days(800);
/// Hints listed before "Show all".
const HINTS_SHOWN: usize = 10;
/// Rows of "Coming up" before "Show all".
pub(super) const DUE_SHOWN: usize = 5;

const UNITS: [NoticeUnit; 3] = [NoticeUnit::Day, NoticeUnit::Week, NoticeUnit::Month];

#[derive(Debug, Default)]
pub struct Kept {
    /// The item whose form opens after the next read.
    edit_next: Option<SharedString>,
    data: Data,
    filter: i32,
    all_hints: bool,
    all_due: bool,
    draft: Option<Draft>,
    /// The item a question is about.
    doomed: Option<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

#[derive(Debug, Default)]
struct Data {
    items: Vec<Recurring>,
    accounts: Vec<Account>,
    categories: Vec<Category>,
    hints: Vec<Candidate>,
    dismissed: Vec<Candidate>,
    ticked: Vec<wf::Ticked>,
    balances: Vec<(Account, i64)>,
    reserves: Vec<(Currency, Uuid)>,
    reminders: Vec<wf::Notice>,
}

/// The choices of the open form; its texts live on screen.
#[derive(Debug)]
struct Draft {
    /// None for a new item.
    id: Option<Uuid>,
    income: bool,
    /// A regular transfer, to `to`.
    transfer: bool,
    to: Option<Uuid>,
    accounts: Vec<(Uuid, String, Currency)>,
    account: usize,
    categories: Vec<(Uuid, String)>,
    category: Option<Uuid>,
    interval: Interval,
    /// First due date, last due date, end of the minimum term; and the month each picker shows.
    dates: [Option<Date>; 3],
    months: [Date; 3],
    contract: bool,
    unit: NoticeUnit,
}

/// The typed texts of the form.
#[derive(Debug, Default)]
struct Typed {
    payee: String,
    note: String,
    description: String,
    amount: String,
    notice: String,
    renewal: String,
    reminder: String,
}

impl Draft {
    /// Where a transfer can go: the other accounts of the picked one's currency.
    fn targets(&self) -> impl Iterator<Item = &(Uuid, String, Currency)> {
        let from = self.accounts.get(self.account).map(|(id, _, c)| (*id, *c));
        self.accounts.iter().filter(move |(id, _, c)| from.is_some_and(|(own, currency)| *id != own && *c == currency))
    }

    /// The picked target, else the first.
    fn target(&self) -> Option<Uuid> {
        let picked = self.targets().find(|(id, ..)| Some(*id) == self.to);
        picked.or_else(|| self.targets().next()).map(|(id, ..)| *id)
    }

    /// The item the form describes; `None` while a field is missing or unreadable.
    fn build(&self, typed: &Typed) -> Option<Recurring> {
        let number = |s: &str| if s.trim().is_empty() { Some(None) } else { s.trim().parse::<u32>().ok().map(Some) };
        let amount = format::parse_amount(&typed.amount)?;
        let contract = if self.contract && !self.transfer {
            Some(Contract {
                term_until: self.dates[2]?,
                notice: number(&typed.notice)?.filter(|n| *n > 0).map(|n| (n, self.unit)),
                renewal_months: number(&typed.renewal)?.filter(|m| *m > 0),
                reminder_days: typed.reminder.trim().parse().ok()?,
            })
        } else {
            None
        };
        let item = Recurring {
            id: self.id.unwrap_or_else(Uuid::now_v7),
            account_id: self.accounts.get(self.account)?.0,
            to_account_id: if self.transfer { Some(self.target()?) } else { None },
            amount_cents: if self.income && !self.transfer { amount } else { -amount },
            interval: self.interval,
            start: self.dates[0]?,
            end: self.dates[1],
            category_id: self.category.filter(|_| !self.transfer),
            description: typed.description.trim().to_owned(),
            payee: Some(typed.payee.trim().to_owned()).filter(|p| !p.is_empty() && !self.transfer),
            note: typed.note.trim().to_owned(),
            settled_until: None,
            contract,
        };
        item.check().is_ok().then_some(item)
    }
}

impl Kept {
    fn item(&self, id: &str) -> Option<&Recurring> {
        let id = id.parse::<Uuid>().ok()?;
        self.data.items.iter().find(|r| r.id == id)
    }
}

fn load(workspace: &mut wf::Workspace) -> wf::Result<Data> {
    let hints = wf::subscription_hints(workspace, dates::today())?;
    Ok(Data {
        items: wf::recurring(workspace)?,
        accounts: wf::accounts(workspace)?,
        categories: wf::categories(workspace)?,
        hints: hints.open,
        dismissed: hints.dismissed,
        ticked: wf::ticked_off(workspace)?,
        balances: wf::account_balances(workspace)?,
        reserves: wf::reserve_accounts(workspace)?,
        reminders: wf::contract_reminders(workspace, dates::today())?,
    })
}

fn account(data: &Data, id: Uuid) -> (SharedString, Currency) {
    data.accounts
        .iter()
        .find(|a| a.id == id)
        .map_or_else(|| (SharedString::default(), Currency::EUR), |a| (a.name.as_str().into(), a.currency))
}

/// The next open due date of each item up to `to`, the earliest first.
pub(super) fn due(items: &[Recurring], to: Date) -> Vec<(Date, &Recurring)> {
    let mut due: Vec<(Date, &Recurring)> = items.iter().filter_map(|r| Some((*r.open_dates(to).first()?, r))).collect();
    due.sort_by(|a, b| (a.0, &a.1.description).cmp(&(b.0, &b.1.description)));
    due
}

pub(super) fn due_item(currency: Currency, date: Date, r: &Recurring, today: Date, german: bool) -> DueItem {
    DueItem {
        id: r.id.to_string().into(),
        name: r.description.as_str().into(),
        days: i32::try_from((date - today).whole_days()).unwrap_or(0),
        date: format::date(date).into(),
        amount: planned_amount(r, currency, german).into(),
        positive: r.amount_cents > 0,
    }
}

/// What a planned payment moves; a transfer has no sign.
pub(super) fn planned_amount(r: &Recurring, currency: Currency, german: bool) -> String {
    match r.to_account_id {
        Some(_) => format::balance(r.amount_cents.saturating_abs(), currency, german),
        None => format::money(r.amount_cents, currency, german),
    }
}

/// Fixed costs a year by currency of the running items: the expenses, 0 where there are only others.
fn yearly(data: &Data, today: Date) -> Vec<(Currency, i64)> {
    let running = data.items.iter().filter(|r| r.start <= today && r.end.is_none_or(|e| e >= today));
    let mut sums: Vec<(Currency, i64)> = Vec::new();
    for r in running {
        let currency = account(data, r.account_id).1;
        let expense = r.amount_cents < 0 && r.to_account_id.is_none();
        let cents = if expense { r.per_year().saturating_neg() } else { 0 };
        figures::add(&mut sums, currency, cents);
    }
    // The main currency first.
    let order: Vec<(Account, i64)> = data.accounts.iter().map(|a| (a.clone(), 0)).collect();
    let order = figures::currencies(&order);
    sums.sort_by_key(|(c, _)| order.iter().position(|o| o == c));
    // The totals always show, with what is next beside them.
    if sums.is_empty() {
        sums.push((order.first().copied().unwrap_or(Currency::EUR), 0));
    }
    sums
}

/// What the running items `which` picks move in a year, in one currency.
fn yearly_of(data: &Data, today: Date, currency: Currency, which: fn(&Recurring) -> bool) -> i64 {
    let running = data.items.iter().filter(|r| which(r) && r.start <= today && r.end.is_none_or(|e| e >= today));
    running.filter(|r| account(data, r.account_id).1 == currency).fold(0, |sum, r| sum.saturating_add(r.per_year()))
}

fn item(data: &Data, r: &Recurring, today: Date, german: bool) -> Item {
    let (name, currency) = account(data, r.account_id);
    let ended = r.end.is_some_and(|e| e < today);
    let upcoming = today.checked_add(NEXT).and_then(|to| r.open_dates(to).first().copied());
    let (next, date) = match (r.end, upcoming) {
        (Some(end), _) if ended => (3, Some(end)),
        (Some(end), None) => (2, Some(end)),
        (_, Some(next)) => (1, Some(next)),
        (None, None) => (0, None),
    };
    let (contract, deadline, warn) = match r.contract.as_ref().map(|c| contract_status(c, r.end, today)) {
        Some(ContractStatus::Cancellable { deadline, remind, .. }) => (1, Some(deadline), remind),
        Some(ContractStatus::Ends { term_end }) => (2, Some(term_end), false),
        Some(ContractStatus::Ended) => (3, None, false),
        None => (0, None, false),
    };
    let shown = |d: Option<Date>| d.map(|d| SharedString::from(format::date(d))).unwrap_or_default();
    let names = rows::category_names(&data.categories);
    let (category, colour) = rows::category(&names, r.category_id);
    Item {
        category: category.unwrap_or_default(),
        coloured: colour.is_some(),
        colour: colour.unwrap_or_default(),
        transfer: r.to_account_id.is_some(),
        yearly: format::money(r.per_year(), currency, german).into(),
        id: r.id.to_string().into(),
        name: r.description.as_str().into(),
        interval: interval_code(r.interval),
        account: match r.to_account_id {
            Some(to) => format!("{name} \u{2192} {}", account(data, to).0).into(),
            None => name,
        },
        next,
        date: shown(date),
        contract,
        deadline: shown(deadline),
        warn,
        amount: planned_amount(r, currency, german).into(),
        positive: r.amount_cents > 0,
        ended,
    }
}

/// A currency's reserve: its bills paid less often than monthly, soonest first, and the account that holds
/// the money for them.
struct Pot<'a> {
    currency: Currency,
    /// The open accounts in this currency, and the one picked.
    accounts: Vec<&'a (Account, i64)>,
    picked: Option<usize>,
    bills: Vec<(Date, i64, &'a Recurring)>,
}

impl Pot<'_> {
    fn should(&self) -> i64 {
        self.bills.iter().fold(0, |sum, (_, saved, _)| sum.saturating_add(*saved))
    }

    fn monthly(&self) -> i64 {
        self.bills.iter().fold(0, |sum, (.., r)| sum.saturating_add(r.per_month().saturating_neg()))
    }
}

fn pots(data: &Data, today: Date) -> Vec<Pot<'_>> {
    let mut out: Vec<Pot<'_>> = Vec::new();
    for r in &data.items {
        let Some((due, saved)) = r.put_aside(today) else { continue };
        let currency = account(data, r.account_id).1;
        let at = out.iter().position(|p| p.currency == currency).unwrap_or_else(|| {
            let accounts: Vec<_> = data.balances.iter().filter(|(a, _)| a.currency == currency && !a.archived).collect();
            let own = data.reserves.iter().find(|(c, _)| *c == currency).map(|(_, id)| *id);
            let picked = accounts.iter().position(|(a, _)| Some(a.id) == own);
            out.push(Pot { currency, accounts, picked, bills: Vec::new() });
            out.len() - 1
        });
        out[at].bills.push((due, saved, r));
    }
    for pot in &mut out {
        pot.bills.sort_by_key(|(due, ..)| *due);
    }
    let order = figures::currencies(&data.balances);
    out.sort_by_key(|p| order.iter().position(|c| *c == p.currency));
    out
}

fn reserve(pot: &Pot<'_>, german: bool) -> Reserve {
    let amount = |cents| SharedString::from(format::balance(cents, pot.currency, german));
    let balance = pot.picked.map_or(0, |i| pot.accounts[i].1);
    // An overdrawn account holds nothing for the bills; its overdraft is not part of what they need.
    let short = pot.should().saturating_sub(balance.max(0));
    let bills = pot.bills.iter().map(|(due, saved, r)| {
        let all = r.amount_cents.saturating_abs();
        ReserveBill {
            name: r.description.as_str().into(),
            interval: interval_code(r.interval),
            next: format::date(*due).into(),
            saved: amount(*saved),
            amount: amount(all),
            // The bar's share only: no money is worked out from it.
            fraction: (*saved as f64 / all.max(1) as f64) as f32,
        }
    });
    Reserve {
        currency: pot.currency.as_str().into(),
        account: pot.picked.map_or(0, |i| number(i + 1)),
        accounts: model(pot.accounts.iter().map(|(a, _)| SharedString::from(a.name.as_str())).collect()),
        account_leads: rows::account_leads(pot.accounts.iter().map(|(a, _)| a.kind)),
        balance: amount(balance),
        should: amount(pot.should()),
        monthly: amount(pot.monthly()),
        short: if pot.picked.is_some() && short > 0 { amount(short) } else { SharedString::new() },
        bills: model(bills.collect()),
    }
}

fn pick_reserve(shared: &Shared, app: &App, code: &SharedString, choice: i32) {
    let Ok(currency) = code.parse::<Currency>() else { return };
    let account = {
        let state = lock(shared);
        let pots = pots(&state.contracts.data, dates::today());
        let pot = pots.iter().find(|p| p.currency == currency);
        usize::try_from(choice - 1).ok().and_then(|i| pot?.accounts.get(i)).map(|(a, _)| a.id)
    };
    let job = move |v: &mut wf::Workspace| wf::set_reserve_account(v, currency, account);
    detail::run(shared, app, job, |shared, app, outcome| match outcome {
        Ok(_) => reload(shared, app),
        Err(e) => detail::failed(app, &e),
    });
}

/// What was ticked off or dismissed and can be brought back: the ticks first, the latest on top.
fn handled(data: &Data, german: bool) -> Vec<Handled> {
    let money = |cents, id| format::money(cents, account(data, id).1, german).into();
    let ticked = data.ticked.iter().filter_map(|t| {
        let r = data.items.iter().find(|r| r.id == t.id)?;
        Some(Handled {
            id: r.id.to_string().into(),
            ticked: true,
            name: r.description.as_str().into(),
            on: format::date(t.on).into(),
            due: format::date(t.due).into(),
            amount: money(r.amount_cents, r.account_id),
        })
    });
    let dismissed = data.dismissed.iter().map(|c| Handled {
        id: c.key.as_str().into(),
        name: c.name.as_str().into(),
        amount: money(c.amount_cents, c.account_id),
        ..Handled::default()
    });
    ticked.chain(dismissed).collect()
}

/// Opens a ticked-off date again, or shows a dismissed hint again.
fn restore(shared: &Shared, app: &App, id: &str, ticked: bool) {
    let (command, said) = if ticked {
        let found = lock(shared).contracts.data.ticked.iter().find(|t| t.id.to_string() == id).copied();
        let Some(t) = found else { return };
        (wf::Command::Unsettle { id: t.id, due: t.due, before: t.before, recorded: None }, ToastKind::Unsettled)
    } else {
        (wf::Command::Hint { key: id.to_owned(), hide: false }, ToastKind::HintRestored)
    };
    run(shared, app, said, move |v| wf::run_command(v, &command).map(Some));
}

fn publish(state: &State, app: &App) {
    let ui = app.global::<Contracts>();
    let kept = &state.contracts;
    let data = &kept.data;
    let (today, german) = (dates::today(), german(app));
    let amount = |cents, currency| SharedString::from(format::balance(cents, currency, german));
    // From the year, so that the month's rounding does not add up.
    let costs = yearly(data, today).into_iter().map(|(c, y)| Cost {
        monthly: amount(y / 12, c),
        yearly: amount(y, c),
        income: amount(yearly_of(data, today, c, |r| r.amount_cents > 0 && r.to_account_id.is_none()) / 12, c),
        aside: amount(yearly_of(data, today, c, |r| r.to_account_id.is_some()).saturating_abs() / 12, c),
    });
    ui.set_costs(model(costs.collect()));
    let soon = today.checked_add(AHEAD).map(|to| due(&data.items, to)).unwrap_or_default();
    ui.set_due_count(number(soon.len()));
    ui.set_all_due(kept.all_due);
    let rows = if kept.all_due { soon.len() } else { DUE_SHOWN };
    ui.set_upcoming(model(
        soon.into_iter().take(rows).map(|(d, r)| due_item(account(data, r.account_id).1, d, r, today, german)).collect(),
    ));
    ui.set_reserves(model(pots(data, today).iter().map(|p| reserve(p, german)).collect()));
    let shown = if kept.all_hints { data.hints.len() } else { HINTS_SHOWN };
    let hints = data.hints.iter().take(shown).map(|c| {
        let (name, currency) = account(data, c.account_id);
        Hint {
            key: c.key.as_str().into(),
            name: c.name.as_str().into(),
            interval: interval_code(c.interval),
            account: name,
            count: number(c.count),
            since: format::date(c.first).into(),
            amount: format::money(c.amount_cents, currency, german).into(),
        }
    });
    ui.set_hints(model(hints.collect()));
    ui.set_hint_count(number(data.hints.len()));
    ui.set_all_hints(kept.all_hints);
    ui.set_handled(model(handled(data, german)));
    ui.set_filter(kept.filter);
    let listed = data.items.iter().filter(|r| match kept.filter {
        1 => r.amount_cents < 0 && r.to_account_id.is_none(),
        2 => r.amount_cents > 0,
        3 => r.contract.is_some(),
        _ => true,
    });
    let items: Vec<_> = listed.map(|r| item(data, r, today, german)).collect();
    // A pick the list no longer holds would leave the side panel empty.
    if !items.iter().any(|i| i.id == ui.get_picked()) {
        ui.set_picked(SharedString::default());
    }
    ui.set_items(model(items));
    ui.set_item_count(number(data.items.len()));
    publish_form(state, app);
}

fn typed(ui: &Contracts) -> Typed {
    Typed {
        description: ui.get_description().into(),
        payee: ui.get_payee().into(),
        note: ui.get_note().into(),
        amount: ui.get_amount().into(),
        notice: ui.get_notice().into(),
        renewal: ui.get_renewal().into(),
        reminder: ui.get_reminder().into(),
    }
}

fn publish_form(state: &State, app: &App) {
    let ui = app.global::<Contracts>();
    let Some(draft) = &state.contracts.draft else { return };
    let names = |list: Vec<&str>| model(list.into_iter().map(SharedString::from).collect());
    ui.set_kind(if draft.transfer { 2 } else { i32::from(draft.income) });
    ui.set_to_accounts(names(draft.targets().map(|(_, n, _)| n.as_str()).collect()));
    let kinds = draft.targets().filter_map(|(id, ..)| state.contracts.data.accounts.iter().find(|a| a.id == *id)).map(|a| a.kind);
    ui.set_to_account_leads(rows::account_leads(kinds));
    let target = draft.target();
    ui.set_to_account(number(draft.targets().position(|(id, ..)| Some(*id) == target).unwrap_or(0)));
    ui.set_accounts(names(draft.accounts.iter().map(|(_, n, _)| n.as_str()).collect()));
    let data = &state.contracts.data;
    let kinds = draft.accounts.iter().filter_map(|(id, ..)| data.accounts.iter().find(|a| a.id == *id)).map(|a| a.kind);
    ui.set_account_leads(rows::account_leads(kinds));
    ui.set_category_leads(rows::category_leads(data.categories.iter(), draft.categories.iter().map(|(c, _)| *c)));
    ui.set_account(number(draft.account));
    let currency = draft.accounts.get(draft.account).map_or(Currency::EUR, |(.., c)| *c);
    ui.set_currency(format::symbol(&currency).into());
    ui.set_categories(names(draft.categories.iter().map(|(_, n)| n.as_str()).collect()));
    ui.set_category(draft.category.and_then(|id| draft.categories.iter().position(|(c, _)| *c == id)).map_or(0, |i| number(i + 1)));
    ui.set_interval(interval_code(draft.interval));
    let date = |i: usize| PickedDate {
        text: draft.dates[i].map(|d| format::date(d).into()).unwrap_or_default(),
        month: dates::month_of(draft.months[i]),
        selected: draft.dates[i].map_or(0, dates::key),
    };
    ui.set_dates(model((0..3).map(date).collect()));
    ui.set_today(dates::key(dates::today()));
    ui.set_contract(draft.contract);
    ui.set_unit(UNITS.iter().position(|u| *u == draft.unit).map_or(0, number));
    ui.set_valid(draft.build(&typed(&ui)).is_some());
}

/// Reads the items again if the page is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Contracts) {
        return;
    }
    detail::latest(
        shared,
        app,
        |s| &mut s.contracts.query,
        load,
        move |shared, app, outcome| {
            let mut state = lock(shared);
            let ui = app.global::<Contracts>();
            // Taken whatever the read gave, so that a form never opens at some later one.
            let edit = state.contracts.edit_next.take().filter(|_| showing(app, Page::Contracts));
            match outcome {
                Ok(data) => {
                    main_window::keep_reminders(app, &data.reminders);
                    state.contracts.data = data;
                    publish(&state, app);
                    ui.set_state(ContractsState::Ready);
                    if let Some(item) = edit.and_then(|id| state.contracts.item(&id).cloned()) {
                        open(&mut state, app, Some(&item), None);
                    }
                }
                Err(e) => {
                    drop(state);
                    ui.set_error(detail::error_text(app, &e));
                    ui.set_state(ContractsState::Failed);
                }
            }
        },
    );
}

/// Goes to the page with `id` in the side panel, and with its form once the items are read again if `edit`.
pub fn show(shared: &Shared, app: &App, id: SharedString, edit: bool) {
    let listed = showing(app, Page::Contracts);
    {
        let mut state = lock(shared);
        state.contracts.filter = 0;
        state.contracts.edit_next = edit.then(|| id.clone());
    }
    app.global::<Contracts>().set_picked(id);
    app.global::<Main>().invoke_go(Page::Contracts);
    if listed {
        publish(&lock(shared), app);
    }
}

/// Forgets what the closed workspace showed.
pub fn reset(app: &App) {
    let ui = app.global::<Contracts>();
    ui.set_state(ContractsState::Loading);
    ui.set_costs(ModelRc::default());
    ui.set_upcoming(ModelRc::default());
    ui.set_hints(ModelRc::default());
    ui.set_hint_count(0);
    ui.set_reserves(ModelRc::default());
    ui.set_due_count(0);
    ui.set_items(ModelRc::default());
    ui.set_item_count(0);
    ui.set_error(SharedString::default());
    close(app);
}

fn close(app: &App) {
    let ui = app.global::<Contracts>();
    ui.set_dialog(ContractDialog::None);
    ui.set_saving(false);
    for set in [
        Contracts::set_description,
        Contracts::set_payee,
        Contracts::set_note,
        Contracts::set_amount,
        Contracts::set_notice,
        Contracts::set_renewal,
        Contracts::set_reminder,
    ] {
        set(&ui, SharedString::default());
    }
    ui.set_target_name(SharedString::default());
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_categories(ModelRc::default());
    ui.set_category_leads(ModelRc::default());
    ui.set_to_accounts(ModelRc::default());
    ui.set_to_account_leads(ModelRc::default());
}

/// The account the form starts on: the item's own, else one that is paid from.
fn preselected(accounts: &[&Account], own: Option<Uuid>) -> usize {
    let own = own.and_then(|id| accounts.iter().position(|a| a.id == id));
    own.or_else(|| accounts.iter().position(|a| editor::spends(a.kind))).unwrap_or(0)
}

/// Opens the form for the item `from`, a hint, or an empty one.
fn open(state: &mut State, app: &App, from: Option<&Recurring>, hint: Option<&Candidate>) {
    let data = &state.contracts.data;
    let german = german(app);
    let own = from.map(|r| (r.account_id, r.category_id)).or_else(|| hint.map(|c| (c.account_id, c.category_id)));
    let to = from.and_then(|r| r.to_account_id);
    // Open ones, and what the item already uses.
    let open: Vec<&Account> =
        data.accounts.iter().filter(|a| !a.archived || own.is_some_and(|(id, _)| id == a.id) || to == Some(a.id)).collect();
    let picked = preselected(&open, own.map(|(id, _)| id));
    let accounts: Vec<_> = open.iter().map(|a| (a.id, a.name.clone(), a.currency)).collect();
    if accounts.is_empty() {
        return detail::toast(app, ToastKind::NoAccount, 0, false, "");
    }
    let categories: Vec<_> = rows::category_names(&data.categories)
        .into_iter()
        .filter(|(c, _)| !c.archived || own.is_some_and(|(_, id)| id == Some(c.id)))
        .map(|(c, n)| (c.id, n))
        .collect();
    let contract = from.and_then(|r| r.contract.as_ref());
    let start = from.map(|r| r.start).or_else(|| hint.map(|c| c.first)).unwrap_or_else(dates::today);
    let dates = [Some(start), from.and_then(|r| r.end), contract.map(|c| c.term_until)];
    let amount = from.map(|r| r.amount_cents).or_else(|| hint.map(|c| c.amount_cents));
    let draft = Draft {
        id: from.map(|r| r.id),
        income: amount.is_some_and(|a| a > 0),
        transfer: to.is_some(),
        to,
        account: picked,
        accounts,
        categories,
        category: own.and_then(|(_, c)| c),
        interval: from.map(|r| r.interval).or_else(|| hint.map(|c| c.interval)).unwrap_or(Interval::Monthly),
        dates,
        months: dates.map(|d| d.unwrap_or(start)),
        contract: contract.is_some(),
        unit: contract.and_then(|c| c.notice).map_or(NoticeUnit::Month, |n| n.1),
    };
    let ui = app.global::<Contracts>();
    ui.set_editing(from.is_some());
    let name = from.map(|r| r.description.as_str()).or_else(|| hint.map(|c| c.name.as_str())).unwrap_or_default();
    ui.set_description(name.into());
    // A hint's name is who was paid.
    ui.set_payee(from.map(|r| r.payee.clone().unwrap_or_default()).or_else(|| hint.map(|c| c.name.clone())).unwrap_or_default().into());
    ui.set_note(from.map(|r| r.note.as_str()).unwrap_or_default().into());
    ui.set_amount(amount.map(|a| format::amount_input(a.saturating_abs(), german).into()).unwrap_or_default());
    let text = |n: Option<u32>| n.map(|n| n.to_string().into()).unwrap_or_default();
    ui.set_notice(text(contract.and_then(|c| c.notice).map(|n| n.0)));
    ui.set_renewal(text(contract.and_then(|c| c.renewal_months)));
    ui.set_reminder(contract.map_or(14, |c| c.reminder_days).to_string().into());
    ui.set_saving(false);
    state.contracts.draft = Some(draft);
    publish_form(state, app);
    ui.set_dialog(ContractDialog::Form);
}

fn change(shared: &Shared, app: &App, edit: impl FnOnce(&mut Draft)) {
    let mut state = lock(shared);
    if let Some(draft) = &mut state.contracts.draft {
        edit(draft);
        publish_form(&state, app);
    }
}

/// Runs a change of the items; an open dialog stays on an error.
fn run(
    shared: &Shared,
    app: &App,
    said: ToastKind,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<Option<wf::Command>> + Send + 'static,
) {
    let ui = app.global::<Contracts>();
    // While one is being saved the lists are stale: a second click would settle the next due date.
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    detail::run(shared, app, job, move |shared, app, outcome| {
        app.global::<Contracts>().set_saving(false);
        let undo = match outcome {
            Ok(undo) => undo,
            Err(e) => return detail::failed(app, &e),
        };
        {
            let kept = &mut lock(shared).contracts;
            (kept.draft, kept.doomed) = (None, None);
        }
        close(app);
        let offered = undo.is_some();
        if let Some(inverse) = undo {
            detail::remember(shared, inverse);
        }
        detail::toast(app, said, 0, offered, "");
        main_window::changed(shared, app);
    });
}

/// Marks a due date as already recorded, with the way back in the message.
pub(super) fn tick(shared: &Shared, app: &App, id: Uuid, due: Date) {
    let tick = wf::Command::Settle { id, due, draft: None };
    run(shared, app, ToastKind::TickedOff, move |v| wf::run_command(v, &tick).map(Some));
}

/// The item and its next open due date, as the list shows it.
fn next_due(shared: &Shared, id: &str) -> Option<(Recurring, Date)> {
    let state = lock(shared);
    let r = state.contracts.item(id)?;
    let to = dates::today().checked_add(AHEAD)?;
    Some((r.clone(), *r.open_dates(to).first()?))
}

fn pick_date(draft: &mut Draft, which: i32, date: Option<Date>) {
    if let Some(slot) = usize::try_from(which).ok().and_then(|i| draft.dates.get_mut(i)) {
        *slot = date;
    }
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Contracts>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_record, |s, app, id| {
        if let Some((item, date)) = next_due(s, &id) {
            editor::record(s, &app, item, date);
        }
    });
    on!(on_tick, |s, app, id| {
        if let Some((item, date)) = next_due(s, &id) {
            tick(s, &app, item.id, date);
        }
    });
    on!(on_add_hint, |s, app, key| {
        let mut state = lock(s);
        if let Some(hint) = state.contracts.data.hints.iter().find(|c| c.key.as_str() == key.as_str()).cloned() {
            open(&mut state, &app, None, Some(&hint));
        }
    });
    on!(on_dismiss_hint, |s, app, key| {
        let dismiss = wf::Command::Hint { key: key.into(), hide: true };
        run(s, &app, ToastKind::HintDismissed, move |v| wf::run_command(v, &dismiss).map(Some));
    });
    on!(on_restore, |s, app, id, ticked| restore(s, &app, &id, ticked));
    on!(on_toggle_hints, |s, app| {
        let mut state = lock(s);
        state.contracts.all_hints = !state.contracts.all_hints;
        publish(&state, &app);
    });
    on!(on_pick_reserve, |s, app, code, choice| pick_reserve(s, &app, &code, choice));
    on!(on_toggle_due, |s, app| {
        let mut state = lock(s);
        state.contracts.all_due = !state.contracts.all_due;
        publish(&state, &app);
    });
    on!(on_pick_filter, |s, app, filter| {
        let mut state = lock(s);
        state.contracts.filter = filter;
        publish(&state, &app);
    });
    on!(on_add, |s, app| {
        // Before the page is read, or after it failed, nothing is known to be missing.
        let ready = app.global::<Contracts>().get_state() == ContractsState::Ready;
        if ready && lock(s).contracts.data.accounts.iter().all(|a| a.archived || a.kind.is_valued()) {
            super::accounts::add_first(s, &app, false);
        } else {
            open(&mut lock(s), &app, None, None);
        }
    });
    on!(on_edit, |s, app, id| {
        let mut state = lock(s);
        if let Some(item) = state.contracts.item(&id).cloned() {
            open(&mut state, &app, Some(&item), None);
        }
    });
    on!(on_open_form, |s, app, id| show(s, &app, id, true));
    on!(on_ask_delete, |s, app, id| {
        let kept = &mut lock(s).contracts;
        let Some((id, name)) = kept.item(&id).map(|r| (r.id, r.description.clone())) else { return };
        kept.doomed = Some(id);
        let ui = app.global::<Contracts>();
        ui.set_target_name(name.into());
        ui.set_saving(false);
        ui.set_dialog(ContractDialog::Delete);
    });
    on!(on_typed, |s, app| publish_valid(&lock(s), &app));
    on!(on_pick_kind, |s, app, kind| change(s, &app, |d| (d.income, d.transfer) = (kind == 1, kind == 2)));
    on!(on_pick_to, |s, app, at| change(s, &app, |d| {
        let to = usize::try_from(at).ok().and_then(|i| d.targets().nth(i)).map(|(id, ..)| *id);
        d.to = to;
    }));
    on!(on_pick_account, |s, app, at| change(s, &app, |d| d.account = usize::try_from(at).unwrap_or(0)));
    on!(on_pick_category, |s, app, at| change(s, &app, |d| {
        d.category = usize::try_from(at - 1).ok().and_then(|i| d.categories.get(i)).map(|(id, _)| *id);
    }));
    on!(on_pick_interval, |s, app, at| change(s, &app, |d| {
        d.interval = usize::try_from(at).ok().and_then(|i| Interval::ALL.get(i)).copied().unwrap_or(d.interval);
    }));
    on!(on_pick_unit, |s, app, at| change(s, &app, |d| {
        d.unit = usize::try_from(at).ok().and_then(|i| UNITS.get(i)).copied().unwrap_or(d.unit);
    }));
    on!(on_toggle_contract, |s, app| change(s, &app, |d| d.contract = !d.contract));
    on!(on_open_date, |s, app, which| change(s, &app, |d| {
        if let Some(i) = usize::try_from(which).ok().filter(|i| *i < 3) {
            d.months[i] = d.dates[i].or(d.dates[0]).unwrap_or_else(dates::today);
        }
    }));
    on!(on_page_date, |s, app, which, by| change(s, &app, |d| {
        if let Some(month) = usize::try_from(which).ok().and_then(|i| d.months.get_mut(i)) {
            *month = dates::month_from(*month, by).unwrap_or(*month);
        }
    }));
    on!(on_pick_date, |s, app, which, key| change(s, &app, |d| {
        if let Some(date) = dates::day(key) {
            pick_date(d, which, Some(date));
        }
    }));
    on!(on_clear_date, |s, app, which| change(s, &app, |d| pick_date(d, which, None)));
    on!(on_save, |s, app| {
        let item = {
            let state = lock(s);
            state.contracts.draft.as_ref().and_then(|d| d.build(&typed(&app.global::<Contracts>())))
        };
        if let Some(item) = item {
            run(s, &app, ToastKind::ItemSaved, move |v| wf::save_recurring(v, item, dates::today()).map(|_| None));
        }
    });
    on!(on_delete, |s, app| {
        let Some(id) = lock(s).contracts.doomed else { return };
        run(s, &app, ToastKind::ItemDeleted, move |v| wf::delete_recurring(v, id).map(|_| None));
    });
    on!(on_cancel, |s, app| {
        {
            let kept = &mut lock(s).contracts;
            (kept.draft, kept.doomed) = (None, None);
        }
        close(&app);
    });
}

/// Typing changes only whether the form may save; rebuilding its lists would take the focus.
fn publish_valid(state: &State, app: &App) {
    let ui = app.global::<Contracts>();
    ui.set_valid(state.contracts.draft.as_ref().is_some_and(|d| d.build(&typed(&ui)).is_some()));
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use folio_core::AccountKind;

    use super::*;

    #[test]
    fn a_regular_payment_starts_on_an_account_that_is_paid_from() {
        let account = |name, kind| Account::new(name, kind, Currency::EUR, 0).unwrap();
        let all = [account("Auto", AccountKind::Asset), account("Bank loan", AccountKind::Loan), account("Giro", AccountKind::Checking)];
        let listed: Vec<&Account> = all.iter().collect();
        assert_eq!(preselected(&listed, None), 2);
        assert_eq!(preselected(&listed, Some(all[0].id)), 0, "an item keeps its own");
    }

    #[test]
    fn costs_spread_longer_intervals_and_a_form_needs_its_term() {
        let giro = Account {
            id: Uuid::now_v7(),
            name: "Giro".into(),
            kind: folio_core::AccountKind::Checking,
            currency: Currency::EUR,
            opening_balance_cents: 0,
            number: None,
            bank_profile_id: None,
            archived: false,
            yearly_rate_bp: None,
        };
        let mut draft = Draft {
            id: None,
            income: false,
            transfer: false,
            to: None,
            accounts: vec![(giro.id, "Giro".into(), Currency::EUR)],
            account: 0,
            categories: Vec::new(),
            category: None,
            interval: Interval::Yearly,
            dates: [Some(date!(2026 - 01 - 01)), None, None],
            months: [date!(2026 - 01 - 01); 3],
            contract: false,
            unit: NoticeUnit::Month,
        };
        let typed = Typed { description: "Insurance".into(), amount: "120".into(), reminder: "14".into(), ..Typed::default() };
        let item = draft.build(&typed).unwrap();
        let data = Data { items: vec![item], accounts: vec![giro], ..Data::default() };
        assert_eq!(yearly(&data, date!(2026 - 12 - 04)), [(Currency::EUR, 12_000)]);
        // Income alone still gets a row, with no costs.
        let salary = Recurring { amount_cents: 5_000, ..data.items[0].clone() };
        let income_only = Data { items: vec![salary], accounts: data.accounts.clone(), ..Data::default() };
        assert_eq!(yearly(&income_only, date!(2026 - 12 - 04)), [(Currency::EUR, 0)]);
        let usd: Currency = "USD".parse().unwrap();
        let abroad = Account { id: Uuid::now_v7(), currency: usd, ..data.accounts[0].clone() };
        let paid = Recurring { account_id: abroad.id, amount_cents: 5_000, ..data.items[0].clone() };
        let both = Data { items: vec![data.items[0].clone(), paid], accounts: vec![data.accounts[0].clone(), abroad], ..Data::default() };
        assert_eq!(yearly(&both, date!(2026 - 12 - 04)), [(Currency::EUR, 12_000), (usd, 0)]);
        draft.contract = true;
        assert!(draft.build(&typed).is_none(), "a contract needs the end of its term");
        draft.dates[2] = Some(date!(2027 - 01 - 01));
        assert!(draft.build(&typed).is_some());
        assert!(draft.build(&Typed { notice: "x".into(), ..typed }).is_none());
    }
}
