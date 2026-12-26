// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Exchange rates in the settings: the list, and the dialog that adds or changes one. A rate is kept as
//! units per euro and shown as what one unit is worth in euros.

use folio_core::{Currency, Rate, worth};
use folio_ui::{App, Page, RateRow, Rates, Settings, SettingsSection, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::Date;

use super::chart::model;
use super::{Shared, dates, detail, german, lock, main_window, showing};
use crate::format;

/// What the section keeps between reads.
#[derive(Debug, Default)]
pub struct Kept {
    /// As listed: newest first.
    rows: Vec<Rate>,
    /// Offered as the main currency.
    currencies: Vec<Currency>,
    main: Option<Currency>,
    /// The day of the open dialog and the month its calendar shows.
    day: Option<(Date, Date)>,
    query: u64,
}

/// A rate as typed, in 1e-8: digits with at most six decimals after a comma or point.
fn parse(text: &str) -> Option<i64> {
    let text = text.trim();
    let (whole, part) = text.split_once([',', '.']).unwrap_or((text, ""));
    if part.len() > 6 || (whole.is_empty() && part.is_empty()) || !whole.chars().chain(part.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let whole: i64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let part: i64 = format!("{part:0<8}").parse().ok()?;
    whole.checked_mul(worth::RATE_ONE)?.checked_add(part)
}

/// The other way round: euros per unit from units per euro, and back.
fn inverse(rate: i64) -> Option<i64> {
    worth::convert(worth::RATE_ONE, rate, worth::RATE_ONE).filter(|r| *r > 0)
}

/// A number in 1e-8, rounded to six decimals, with at least four.
// shortcut: kept as units per euro, so a unit worth thousands of euros loses digits; store both ways if one comes up.
fn text(e8: i64, german: bool) -> String {
    let e8 = e8.saturating_add(50) / 100 * 100;
    let part = format!("{:08}", e8 % worth::RATE_ONE);
    let kept = part.trim_end_matches('0').len().max(4);
    format!("{}{}{}", e8 / worth::RATE_ONE, if german { ',' } else { '.' }, &part[..kept])
}

fn publish(shared: &Shared, app: &App) {
    let german = german(app);
    let state = lock(shared);
    let rows = state.rates.rows.iter().map(|r| RateRow {
        title: format!("{} · {}", format::date(r.date), r.currency).into(),
        by_hand: r.by_hand,
        value: inverse(r.per_eur).map(|v| format!("{} €", text(v, german))).unwrap_or_default().into(),
    });
    let rows: Vec<_> = rows.collect();
    let ui = app.global::<Rates>();
    ui.set_rows(model(rows));
    let codes = state.rates.currencies.iter().map(|c| SharedString::from(c.as_str()));
    ui.set_currencies(model(codes.collect()));
    let main = state.rates.currencies.iter().position(|c| Some(*c) == state.rates.main);
    ui.set_main(main.and_then(|i| i32::try_from(i).ok()).unwrap_or(0));
}

/// Reads the rates again if the section is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Settings) || app.global::<Settings>().get_section() != SettingsSection::Currencies {
        return;
    }
    detail::latest(
        shared,
        app,
        |s| &mut s.rates.query,
        load,
        |shared, app, outcome| match outcome {
            Ok((rows, currencies, main)) => {
                let mut state = lock(shared);
                (state.rates.rows, state.rates.currencies, state.rates.main) = (rows, currencies, Some(main));
                drop(state);
                publish(shared, app);
            }
            Err(e) => detail::failed(app, &e),
        },
    );
}

/// The rates, the currencies there are to pick from and the main one.
fn load(workspace: &mut wf::Workspace) -> wf::Result<(Vec<Rate>, Vec<Currency>, Currency)> {
    let mut rates = wf::rates(workspace)?;
    rates.sort_by(|a, b| b.date.cmp(&a.date).then(a.currency.as_str().cmp(b.currency.as_str())));
    let main = wf::main_currency(workspace)?;
    let mut currencies: Vec<Currency> = wf::accounts(workspace)?.iter().map(|a| a.currency).collect();
    currencies.extend(rates.iter().map(|r| r.currency).chain([Currency::EUR, main]));
    currencies.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    currencies.dedup();
    Ok((rates, currencies, main))
}

pub fn retranslate(shared: &Shared, app: &App) {
    publish(shared, app);
}

pub fn reset(app: &App) {
    let ui = app.global::<Rates>();
    ui.set_open(false);
    ui.set_rows(ModelRc::default());
}

fn typed_currency(ui: &Rates) -> Option<Currency> {
    ui.get_currency().trim().to_ascii_uppercase().parse().ok().filter(|c| *c != Currency::EUR)
}

/// Shows the dialog's date and whether it can be saved.
fn check(shared: &Shared, app: &App) {
    let ui = app.global::<Rates>();
    ui.set_valid(typed_currency(&ui).is_some() && parse(&ui.get_amount()).and_then(inverse).is_some());
    let Some((date, month)) = lock(shared).rates.day else { return };
    ui.set_date(format::date(date).into());
    ui.set_month(dates::month_of(month));
    ui.set_today(dates::key(dates::today()));
    ui.set_selected(dates::key(date));
}

fn open(shared: &Shared, app: &App, rate: Option<Rate>) {
    let ui = app.global::<Rates>();
    let german = german(app);
    ui.set_editing(rate.is_some());
    ui.set_currency(rate.map(|r| SharedString::from(r.currency.as_str())).unwrap_or_default());
    ui.set_amount(rate.and_then(|r| inverse(r.per_eur)).map(|v| text(v, german)).unwrap_or_default().into());
    let date = rate.map_or_else(dates::today, |r| r.date);
    lock(shared).rates.day = Some((date, date));
    check(shared, app);
    ui.set_open(true);
}

fn change_date(shared: &Shared, app: &App, change: impl FnOnce(Date, Date) -> (Date, Date)) {
    let mut state = lock(shared);
    state.rates.day = state.rates.day.map(|(date, month)| change(date, month));
    drop(state);
    check(shared, app);
}

fn save(shared: &Shared, app: &App) {
    let ui = app.global::<Rates>();
    let (Some(currency), Some(per_eur)) = (typed_currency(&ui), parse(&ui.get_amount()).and_then(inverse)) else { return };
    let Some((date, _)) = lock(shared).rates.day else { return };
    ui.set_open(false);
    detail::command(shared, app, wf::Command::Rate { currency, date, rate: Some((per_eur, true)) }, ToastKind::RateSaved);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Rates>();
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_pick_main, |s, app, index| {
        let picked = usize::try_from(index).ok().and_then(|i| lock(s).rates.currencies.get(i).copied());
        if let Some(currency) = picked {
            detail::run(
                s,
                &app,
                move |v| wf::set_main_currency(v, currency),
                |shared, app, outcome| match outcome {
                    Ok(()) => main_window::changed(shared, app),
                    Err(e) => detail::failed(app, &e),
                },
            );
        }
    });
    on!(on_add, |s, app| open(s, &app, None));
    on!(on_edit, |s, app, index| {
        let rate = usize::try_from(index).ok().and_then(|i| lock(s).rates.rows.get(i).copied());
        if rate.is_some() {
            open(s, &app, rate);
        }
    });
    on!(on_remove, |s, app, index| {
        let rate = usize::try_from(index).ok().and_then(|i| lock(s).rates.rows.get(i).copied());
        if let Some(Rate { currency, date, .. }) = rate {
            detail::command(s, &app, wf::Command::Rate { currency, date, rate: None }, ToastKind::RateRemoved);
        }
    });
    on!(on_typed, |s, app| check(s, &app));
    on!(on_save, |s, app| save(s, &app));
    on!(on_cancel, |_s, app| app.global::<Rates>().set_open(false));
    on!(on_open_date, |s, app| change_date(s, &app, |date, _| (date, date)));
    on!(on_page_date, |s, app, by| change_date(s, &app, |date, month| (date, dates::month_from(month, by).unwrap_or(month))));
    on!(on_pick_date, |s, app, key| change_date(s, &app, |date, month| (
        dates::day(key).filter(|d| *d <= dates::today()).unwrap_or(date),
        month
    )));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_typed_in_euros_reads_back_the_same() {
        for typed in ["0.9341", "1,0750", "0.0061", "3.0000"] {
            let per_eur = inverse(parse(typed).unwrap()).unwrap();
            assert_eq!(text(inverse(per_eur).unwrap(), typed.contains(',')), typed);
        }
        assert_eq!(parse("0").and_then(inverse), None);
        assert_eq!(parse("-1"), None);
        assert_eq!(parse("1.2345678"), None);
    }
}
