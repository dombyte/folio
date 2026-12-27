// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Exchange rates in the settings: the list, and the dialog that adds or changes one. A rate is kept as
//! units per euro and shown as what one unit is worth in euros.

use folio_core::{Currency, Rate, worth};
use folio_quotes as quotes;
use folio_ui::{App, Gate, Page, RateRow, Rates, Screen, Settings, SettingsSection, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, ModelRc, SharedString};
use time::Date;

use super::chart::model;
use super::{Shared, State, back, dates, detail, german, lock, main_window, save_prefs, showing};
use crate::format;
use crate::prefs::{self, Prefs};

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
    /// A download is running.
    busy: bool,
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

/// Where the preferences download from; none while that is off.
fn source(prefs: &Prefs) -> Option<quotes::Source> {
    match prefs.rate_source {
        1 => Some(quotes::Source::frankfurter(server(prefs))),
        2 => Some(quotes::Source {
            url: prefs.rate_url.clone(),
            dates: prefs.rate_dates.clone(),
            rates: prefs.rate_values.clone(),
            monthly: None,
        }),
        _ => None,
    }
}

fn server(prefs: &Prefs) -> &str {
    if prefs.rate_server.trim().is_empty() { quotes::FRANKFURTER } else { &prefs.rate_server }
}

/// How a failed test is shown: the codes of `Rates.test`.
fn code(error: quotes::Error) -> (i32, i32) {
    match error {
        quotes::Error::Address => (2, 0),
        quotes::Error::Network => (3, 0),
        quotes::Error::Refused(status) => (4, status.into()),
        quotes::Error::TooLarge => (5, 0),
        quotes::Error::Data => (6, 0),
    }
}

/// The preferences' entry of the open workspace.
fn recent(state: &mut State) -> Option<&mut prefs::Recent> {
    let open = state.session.as_ref().map(|s| s.path.clone())?;
    state.prefs.recent.iter_mut().find(|r| r.path == open)
}

/// Shows what the preferences say about downloading.
fn publish_download(state: &mut State, app: &App) {
    let at = recent(state).map_or(0, |r| r.rates_checked);
    let ui = app.global::<Rates>();
    let prefs = &state.prefs;
    ui.set_source(prefs.rate_source.into());
    ui.set_server(server(prefs).into());
    ui.set_url(prefs.rate_url.as_str().into());
    ui.set_dates_path(prefs.rate_dates.as_str().into());
    ui.set_rates_path(prefs.rate_values.as_str().into());
    let shown = (at > 0).then(|| format::date_time(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)));
    ui.set_checked(shown.unwrap_or_default().into());
    ui.set_busy(state.rates.busy);
}

/// Downloads on a thread of its own, so that a slow server never holds up the worker; `done` is not called
/// once the workspace is closed.
fn download<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Shared, &App, T) + Send + 'static,
) {
    let mut state = lock(shared);
    state.rates.busy = true;
    publish_download(&mut state, app);
    let generation = state.generation;
    drop(state);
    let (shared, weak) = (shared.clone(), app.as_weak());
    std::thread::spawn(move || {
        let found = job();
        back(&shared, &weak, generation, move |shared, app| {
            lock(shared).rates.busy = false;
            done(shared, app, found);
            publish_download(&mut lock(shared), app);
        });
    });
}

/// Fetches each currency from its day on: what came, and whether any failed. A server out of reach is not asked
/// again, and `wanted` ends the download once the settings say otherwise.
fn gather(
    currencies: Vec<(Currency, Date)>,
    today: Date,
    wanted: impl Fn() -> bool,
    fetch: impl Fn(Currency, Date) -> Result<Vec<(Date, i64)>, quotes::Error>,
) -> (Vec<(Currency, Date, i64)>, bool) {
    let (mut found, mut failed) = (Vec::new(), false);
    for (currency, from) in currencies {
        if !wanted() {
            break;
        }
        match fetch(currency, from) {
            // A few days can be without a rate, a month cannot.
            Ok(days) if days.is_empty() && today - from > time::Duration::days(30) => failed = true,
            Ok(days) => found.extend(days.into_iter().map(|(date, per_eur)| (currency, date, per_eur))),
            Err(e) => {
                failed = true;
                if e == quotes::Error::Network {
                    break;
                }
            }
        }
    }
    (found, failed)
}

/// Downloads the rates the open workspace needs, unless downloads are off: tried at most once a day, or when
/// `asked`. Only what is new, except that the history comes once from each source.
pub fn update(shared: &Shared, app: &App, asked: bool) {
    let mut state = lock(shared);
    let Some(used) = source(&state.prefs) else { return };
    if state.rates.busy || app.global::<Gate>().get_screen() != Screen::Open {
        return;
    }
    let due = prefs::now().saturating_sub(recent(&mut state).map_or(0, |r| r.rates_tried)) >= 86_400;
    if !(asked || due) {
        return;
    }
    // Nothing stored yet from these settings.
    let history = recent(&mut state).is_none_or(|r| r.rates_checked == 0);
    if let Some(recent) = recent(&mut state) {
        recent.rates_tried = prefs::now();
    }
    save_prefs(&state);
    state.rates.busy = true;
    publish_download(&mut state, app);
    drop(state);
    let today = dates::today();
    detail::run(
        shared,
        app,
        move |v| wf::wanted_rates(v, today, history),
        move |shared, app, currencies| match currencies {
            Ok(currencies) => {
                let (current, source_used) = (shared.clone(), used.clone());
                download(
                    shared,
                    app,
                    move || {
                        let wanted = || source(&lock(&current).prefs).as_ref() == Some(&source_used);
                        gather(currencies, today, wanted, |currency, from| quotes::fetch(&source_used, currency, from, today))
                    },
                    move |shared, app, (found, failed)| {
                        if source(&lock(shared).prefs).as_ref() != Some(&used) {
                            return;
                        }
                        if failed {
                            detail::toast(app, ToastKind::RatesFailed, 0, false, "");
                        }
                        if !found.is_empty() || !failed {
                            store(shared, app, found, asked && !failed);
                        }
                    },
                );
            }
            Err(e) => {
                lock(shared).rates.busy = false;
                publish_download(&mut lock(shared), app);
                detail::failed(app, &e);
            }
        },
    );
}

fn store(shared: &Shared, app: &App, found: Vec<(Currency, Date, i64)>, say: bool) {
    detail::run(
        shared,
        app,
        move |v| wf::save_downloaded_rates(v, &found),
        move |shared, app, outcome| match outcome {
            Ok(()) => {
                let mut state = lock(shared);
                if let Some(recent) = recent(&mut state) {
                    recent.rates_checked = prefs::now();
                }
                save_prefs(&state);
                publish_download(&mut state, app);
                drop(state);
                main_window::changed(shared, app);
                if say {
                    detail::toast(app, ToastKind::RatesUpdated, 0, false, "");
                }
            }
            Err(e) => detail::failed(app, &e),
        },
    );
}

/// Asks the source for the last days of one currency and says what came.
fn test(shared: &Shared, app: &App) {
    let state = lock(shared);
    save_prefs(&state);
    let Some(source) = source(&state.prefs) else { return };
    if state.rates.busy {
        return;
    }
    let currency = state.rates.currencies.iter().find(|c| **c != Currency::EUR).copied();
    drop(state);
    let Some(currency) = currency.or_else(|| "USD".parse().ok()) else { return };
    app.global::<Rates>().set_test(0);
    let used = source.clone();
    let today = dates::today();
    let from = today.checked_sub(time::Duration::days(10)).unwrap_or(today);
    download(
        shared,
        app,
        move || {
            let days = quotes::fetch(&source, currency, from, today)?;
            days.into_iter().max_by_key(|d| d.0).ok_or(quotes::Error::Data)
        },
        move |shared, app, found| {
            // Of a source no longer picked there is nothing to say.
            if self::source(&lock(shared).prefs).as_ref() != Some(&used) {
                return;
            }
            let ui = app.global::<Rates>();
            match found {
                Ok((date, per_eur)) => {
                    let value = inverse(per_eur).map(|v| text(v, german(app))).unwrap_or_default();
                    ui.set_test_currency(currency.as_str().into());
                    ui.set_test_value(value.into());
                    ui.set_test_date(format::date(date).into());
                    ui.set_test(1);
                }
                Err(e) => {
                    let (kind, status) = code(e);
                    ui.set_test_status(status);
                    ui.set_test(kind);
                }
            }
        },
    );
}

/// Takes over what was typed or picked about downloading; written at once when `keep`, else with the next save.
fn configure(shared: &Shared, app: &App, keep: bool, change: impl FnOnce(&mut Prefs)) {
    let mut state = lock(shared);
    change(&mut state.prefs);
    // Another source: its history is due, in every workspace.
    for recent in &mut state.prefs.recent {
        recent.rates_checked = 0;
    }
    // What a test said was about the settings before.
    app.global::<Rates>().set_test(0);
    if keep {
        save_prefs(&state);
        publish_download(&mut state, app);
    }
}

fn publish(shared: &Shared, app: &App) {
    let german = german(app);
    let mut state = lock(shared);
    publish_download(&mut state, app);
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
    let rates = listed(rates);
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

/// The rates to list, newest first as they come: all entered by hand, and of the downloaded ones, which are
/// one for every day, each currency's newest.
fn listed(mut rates: Vec<Rate>) -> Vec<Rate> {
    let mut seen = Vec::new();
    rates.retain(|r| {
        r.by_hand
            || (!seen.contains(&r.currency) && {
                seen.push(r.currency);
                true
            })
    });
    rates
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
    let state = lock(shared);
    let Some((date, _)) = state.rates.day else { return };
    // The field holds the rate rounded: saved as it stands it would replace the exact one, as entered by hand.
    let shown = state.rates.rows.iter().find(|r| r.currency == currency && r.date == date).and_then(|r| inverse(r.per_eur));
    let unchanged = shown.is_some_and(|v| ui.get_amount() == text(v, german(app)).as_str());
    drop(state);
    ui.set_open(false);
    if unchanged {
        return;
    }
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
    on!(on_pick_source, |s, app, index| configure(s, &app, true, |p| p.rate_source = u8::try_from(index).unwrap_or(0)));
    on!(on_typed_server, |s, app, typed| configure(s, &app, false, |p| p.rate_server = typed.into()));
    on!(on_typed_url, |s, app, typed| configure(s, &app, false, |p| p.rate_url = typed.into()));
    on!(on_typed_dates, |s, app, typed| configure(s, &app, false, |p| p.rate_dates = typed.into()));
    on!(on_typed_rates, |s, app, typed| configure(s, &app, false, |p| p.rate_values = typed.into()));
    on!(on_run_test, |s, app| test(s, &app));
    on!(on_update, |s, app| update(s, &app, true));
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
    fn a_failed_currency_does_not_lose_the_others_and_no_server_ends_it() {
        let code = |c: &str| c.parse::<Currency>().unwrap();
        let today = time::macros::date!(2026 - 06 - 01);
        let far = time::macros::date!(2020 - 06 - 01);
        let asked = |from| ["USD", "XYZ", "CHF", "JPY"].map(|c| (code(c), from)).to_vec();
        let answer = |currency: Currency, _| match currency.as_str() {
            "XYZ" => Err(quotes::Error::Refused(422)),
            "CHF" => Ok(Vec::new()),
            "JPY" => Err(quotes::Error::Network),
            _ => Ok(vec![(today, 5)]),
        };
        assert_eq!(gather(asked(far), today, || true, answer), (vec![(code("USD"), today, 5)], true));
        assert_eq!(gather(vec![(code("CHF"), far)], today, || true, answer), (Vec::new(), true), "nothing in years");
        assert_eq!(gather(vec![(code("CHF"), today)], today, || true, answer), (Vec::new(), false), "nothing today");
        assert_eq!(gather(asked(far), today, || false, answer), (Vec::new(), false), "switched off");
    }

    #[test]
    fn of_the_downloaded_rates_only_the_newest_is_listed() {
        let usd: Currency = "USD".parse().unwrap();
        let rate =
            |day, by_hand| Rate { currency: usd, date: time::macros::date!(2026 - 01 - 01).replace_day(day).unwrap(), per_eur: 1, by_hand };
        let found = listed(vec![rate(4, false), rate(3, true), rate(2, false), rate(1, true)]);
        assert_eq!(found, [rate(4, false), rate(3, true), rate(1, true)]);
    }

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
