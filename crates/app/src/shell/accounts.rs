// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The accounts page: its rows and totals, the form, and archiving and deleting.

use super::chart::model;
use super::german;
use super::showing;

use folio_core::{Account, AccountKind, Currency};
use folio_ui::{AccountDialog, AccountRow, Accounts, AccountsState, App, Main, Page, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use uuid::Uuid;

use super::{Shared, detail, figures, lock, main_window, transactions};
use crate::format;

/// The currencies a new account can have, in the order of the form's list; more with exchange rates.
const NAMED: [&str; 2] = ["EUR", "USD"];
// The form offers the first four; the others are listed with the savings until the page has its groups.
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
    rows: Vec<(Account, i64)>,
    /// The account of the open form or question; none for a new one.
    target: Option<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

/// The last four characters of a number.
fn tail(number: &str) -> String {
    let digits: Vec<char> = number.chars().filter(|c| !c.is_whitespace()).collect();
    digits[digits.len().saturating_sub(4)..].iter().collect()
}

/// Assets, debts and their sum in `main`, and what is held in other currencies.
fn totals(rows: &[(Account, i64)], main: Currency) -> (i64, i64, i64, Vec<(Currency, i64)>) {
    let (mut assets, mut debts) = (0i64, 0i64);
    let mut others: Vec<(Currency, i64)> = Vec::new();
    for (a, b) in rows.iter().filter(|(a, _)| !a.archived) {
        if a.currency != main {
            figures::add(&mut others, a.currency, *b);
        } else if *b > 0 {
            assets = assets.saturating_add(*b);
        } else {
            debts = debts.saturating_add(*b);
        }
    }
    (assets, debts, assets.saturating_add(debts), others)
}

fn publish(shared: &Shared, app: &App) {
    let state = lock(shared);
    let rows = &state.accounts.rows;
    let german = german(app);
    let ui = app.global::<Accounts>();
    let row = |(a, b): &(Account, i64)| AccountRow {
        id: a.id.to_string().into(),
        name: a.name.as_str().into(),
        kind: kind_code(a.kind),
        currency: a.currency.to_string().into(),
        tail: a.number.as_deref().map(tail).unwrap_or_default().into(),
        balance: format::balance(*b, a.currency, german).into(),
        negative: *b < 0,
    };
    let of = |archived: bool, kinds: &[AccountKind]| {
        model(rows.iter().filter(|(a, _)| a.archived == archived && kinds.contains(&a.kind)).map(row).collect())
    };
    ui.set_cards(of(false, &KINDS[..2]));
    ui.set_savings(of(false, &KINDS[2..]));
    ui.set_archived(of(true, &KINDS));
    let main = figures::main_currency(rows);
    let (assets, debts, net, others) = totals(rows, main);
    ui.set_main_currency(main.to_string().into());
    ui.set_assets(format::balance(assets, main, german).into());
    ui.set_debts(format::balance(debts, main, german).into());
    ui.set_net_worth(format::balance(net, main, german).into());
    ui.set_in_debt(debts < 0);
    ui.set_below_zero(net < 0);
    let others: Vec<String> = others.into_iter().map(|(c, b)| format::balance(b, c, german)).collect();
    ui.set_others(others.join(", ").into());
    ui.set_state(AccountsState::Ready);
}

/// Reads the page again if it is the one on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Accounts) {
        return;
    }
    detail::latest(
        shared,
        app,
        |s| &mut s.accounts.query,
        wf::account_balances,
        move |shared, app, outcome| match outcome {
            Ok(rows) => {
                lock(shared).accounts.rows = rows;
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
    ui.set_archived(ModelRc::default());
    ui.set_archive_open(false);
    let texts = [Accounts::set_assets, Accounts::set_debts, Accounts::set_net_worth, Accounts::set_others, Accounts::set_name];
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

/// Fills in what follows from the typed texts: whether the form can be saved, and the preview.
fn check(shared: &Shared, app: &App) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    let currency: Currency = code(&ui).parse().unwrap_or(Currency::EUR);
    let opening = format::parse_balance(&ui.get_opening());
    ui.set_currency_code(currency.to_string().into());
    ui.set_valid(!ui.get_name().trim().is_empty() && opening.is_some());
    // The balance the row will show: the opening one moved by what is already recorded.
    let state = lock(shared);
    let recorded = state
        .accounts
        .target
        .and_then(|id| state.accounts.rows.iter().find(|(a, _)| a.id == id))
        .map_or(0, |(a, b)| b.saturating_sub(a.opening_balance_cents));
    let shown = opening.unwrap_or(0).saturating_add(recorded);
    ui.set_preview_balance(format::balance(shown, currency, german).into());
    ui.set_preview_negative(shown < 0);
}

fn open_form(shared: &Shared, app: &App, account: Option<Account>) {
    let ui = app.global::<Accounts>();
    let german = german(app);
    let own = account.as_ref().map_or_else(|| Currency::EUR.to_string(), |a| a.currency.to_string());
    // An account made with another currency keeps it: listed after the two.
    let others: Vec<SharedString> = (!NAMED.contains(&own.as_str())).then(|| own.as_str().into()).into_iter().collect();
    let index = NAMED.iter().position(|c| *c == own).unwrap_or(NAMED.len());
    ui.set_currency(i32::try_from(index).unwrap_or(0));
    ui.set_other_currencies(model(others));
    ui.set_editing(account.is_some());
    ui.set_kind(account.as_ref().map_or(0, |a| kind_code(a.kind)));
    ui.set_name(account.as_ref().map(|a| a.name.as_str()).unwrap_or_default().into());
    ui.set_number(account.as_ref().and_then(|a| a.number.as_deref()).unwrap_or_default().into());
    let opening = account.as_ref().map_or(0, |a| a.opening_balance_cents);
    let sign = if opening < 0 { "-" } else { "" };
    ui.set_opening(format!("{sign}{}", format::amount_input(opening, german)).into());
    ui.set_saving(false);
    lock(shared).accounts.target = account.map(|a| a.id);
    check(shared, app);
    ui.set_dialog(AccountDialog::Form);
}

fn find(shared: &Shared, id: &str) -> Option<Account> {
    let id = Uuid::parse_str(id).ok()?;
    lock(shared).accounts.rows.iter().find(|(a, _)| a.id == id).map(|(a, _)| a.clone())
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
    let Some(opening) = format::parse_balance(&ui.get_opening()) else { return };
    let Ok(currency) = code(&ui).parse::<Currency>() else { return };
    if !ui.get_valid() || ui.get_saving() {
        return;
    }
    let (name, number) = (ui.get_name().to_string(), ui.get_number().to_string());
    let kind = usize::try_from(ui.get_kind()).ok().and_then(|i| KINDS.get(i).copied()).unwrap_or(AccountKind::Checking);
    let nothing = |_: &Shared, _: &App| {};
    // On its own line: a guard held across the arms would block the job's own lock.
    let target = lock(shared).accounts.target;
    match target {
        Some(id) => {
            // Not on the form yet: kept as it is, and dropped with the type that takes it.
            let rate = lock(shared).accounts.rows.iter().find(|(a, _)| a.id == id).and_then(|(a, _)| a.yearly_rate_bp);
            let rate = rate.filter(|_| kind == AccountKind::Asset);
            let job = move |v: &mut wf::Workspace| wf::edit_account(v, id, &name, kind, opening, Some(&number), rate);
            change(shared, app, ToastKind::AccountSaved, job, nothing);
        }
        None => {
            let job = move |v: &mut wf::Workspace| wf::create_account(v, &name, kind, currency, opening, Some(&number));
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
    on!(on_add, |s, app| open_form(s, &app, None));
    on!(on_edit, |s, app, id| {
        if let Some(a) = find(s, &id) {
            open_form(s, &app, Some(a));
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
        app.global::<Accounts>().set_kind(index);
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
    use super::*;

    #[test]
    fn totals_keep_currencies_apart() {
        let usd = "USD".parse().unwrap_or(Currency::EUR);
        let account = |currency, archived, cents| {
            let mut a = Account::new("A", AccountKind::Checking, currency, 0).unwrap();
            a.archived = archived;
            (a, cents)
        };
        let rows = [
            account(Currency::EUR, false, 500),
            account(Currency::EUR, false, -200),
            account(usd, false, 7),
            account(Currency::EUR, true, 900),
        ];
        assert_eq!(totals(&rows, Currency::EUR), (500, -200, 300, vec![(usd, 7)]));
        assert_eq!(tail("DE00 1234 5678 90"), "7890");
        assert_eq!(tail("12"), "12");
    }
}
