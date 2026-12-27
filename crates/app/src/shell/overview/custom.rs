// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The cards the user adds: one figure over picked accounts or categories, as a value, a line, columns or a ring.

use std::sync::Arc;

use folio_core::{Account, Currency};
use folio_ui::{BarPair, OverviewCustom, OverviewFlow, OverviewShare};
use folio_workflow as wf;
use time::Date;

use super::board::{self, BALANCE};
use super::{Data, Read, days_of, ring, share_rows};
use crate::format;
use crate::shell::categories::COLOURS;
use crate::shell::chart::{Value, model, plot, scale, ticks, worth_plot};
use crate::shell::dates::Period;
use crate::shell::dates::key;
use crate::shell::figures::{SHARES, all_shares, change, currencies, flow, fraction, largest, standing, tone};

const LINE: u8 = 1;
const BARS: u8 = 2;
pub const RING: u8 = 3;
/// What was read for one card.
#[derive(Debug, Clone, Default)]
pub struct Sums {
    days: Arc<Vec<wf::DaySum>>,
    /// By category over its period; only for a ring of income or expenses.
    categories: Vec<wf::CategorySum>,
}

/// A name, and something to count.
pub fn valid(card: &wf::Card) -> bool {
    !card.name.trim().is_empty() && (!card.by_category || !card.picked.is_empty())
}

/// The accounts the card can count: those of its currency still in use, with their balances.
pub fn offered(accounts: &[(Account, i64)], card: &wf::Card) -> Vec<(Account, i64)> {
    let currency = currency(accounts, card);
    accounts.iter().filter(|(a, _)| !a.archived && a.currency == currency).cloned().collect()
}

/// The card's currency; the main one if no account has it any more.
fn currency(accounts: &[(Account, i64)], card: &wf::Card) -> Currency {
    let all = currencies(accounts);
    let own = all.iter().copied().find(|c| c.to_string() == card.currency);
    own.or_else(|| all.first().copied()).unwrap_or(Currency::EUR)
}

/// What the card counts. A balance leaves archived accounts out; income and expenses keep what they had.
fn filter(card: &wf::Card, accounts: &[(Account, i64)], from: Date) -> wf::ListFilter {
    let (accounts, only) = if card.by_category {
        (Vec::new(), card.picked.clone())
    } else {
        // Whether anything is left out is a question of the card's own currency.
        let offered = offered(accounts, card);
        let left_out = !board::counted(card, &offered).is_empty();
        let from = if card.shows == BALANCE { &offered } else { accounts };
        let counted = from.iter().map(|(a, _)| a.id).filter(|id| !left_out || !card.accounts_off.contains(id));
        // None asks for every account, archived ones with their history.
        (if left_out || card.shows == BALANCE { counted.collect() } else { Vec::new() }, Vec::new())
    };
    wf::ListFilter { from: Some(from), accounts, only, ..wf::ListFilter::default() }
}

pub fn load(
    workspace: &mut wf::Workspace,
    read: &mut Read,
    card: &wf::Card,
    accounts: &[(Account, i64)],
    period: Period,
    today: Date,
    first: Date,
) -> wf::Result<Sums> {
    // Without a category there is nothing to count, not everything.
    // Nor for a balance with only archived accounts left, where no account would ask for all.
    if (card.by_category && card.picked.is_empty()) || (card.shows == BALANCE && offered(accounts, card).is_empty()) {
        return Ok(Sums::default());
    }
    let days = days_of(workspace, read, filter(card, accounts, first))?;
    let categories = if card.style == RING && card.shows != BALANCE {
        let (from, to) = period.days(today);
        let filter = wf::ListFilter { to: Some(to), ..filter(card, accounts, from) };
        if card.shows == 1 { wf::category_income(workspace, &filter)? } else { wf::category_expenses(workspace, &filter)? }
    } else {
        Vec::new()
    };
    Ok(Sums { days, categories })
}

/// Columns over an axis with zero, of one value each or of income and expenses.
pub(super) fn columns(period: Period, c: Currency, values: &[(Date, i64, Option<i64>)], german: bool) -> OverviewFlow {
    let (low, top, step) = scale(values.iter().flat_map(|v| [v.1, v.2.unwrap_or(0)]), 100, true);
    let span = top.saturating_sub(low);
    // Below zero it hangs from the zero line.
    let height = |v: i64| if v < 0 { -fraction(v.saturating_neg(), span) } else { fraction(v, span) };
    let columns = values
        .iter()
        .enumerate()
        .map(|(i, (from, first, second))| BarPair {
            date: key(*from),
            monthly: period.monthly(),
            yearly: period.yearly(),
            with_year: period.names_year(i, *from),
            first: height(*first),
            second: second.map_or(0., height),
            first_text: format::money(*first, c, german).into(),
            // The second are expenses, drawn upwards and written as spent.
            second_text: second.map(|v| format::money(v.saturating_neg(), c, german)).unwrap_or_default().into(),
            net_text: Default::default(),
        })
        .collect();
    OverviewFlow {
        currency: c.to_string().into(),
        empty: values.iter().all(|v| v.1 == 0 && v.2.unwrap_or(0) == 0),
        columns: model(columns),
        ticks: ticks(low, top, step, 100, german),
        first_line: Default::default(),
        second_line: Default::default(),
        zero: fraction(low.saturating_neg(), span),
    }
}

pub fn view(d: &Data, card: &wf::Card, sums: &Sums, period: Period, german: bool) -> OverviewCustom {
    let c = currency(&d.accounts, card);
    let (start, end) = period.days(d.today);
    let buckets = period.buckets(d.today);
    let counted = board::counted(card, &offered(&d.accounts, card));
    let counts = |a: &Account| a.currency == c && (counted.is_empty() || counted.contains(&a.id));
    let mut out = OverviewCustom {
        card: card.card.into(),
        shows: card.shows.into(),
        style: card.style.into(),
        period: period.index(),
        ..OverviewCustom::default()
    };
    let money = |v: i64| format::money(v, c, german);
    if card.shows == BALANCE {
        // What is there now: an archived account is out, as it is of the net worth.
        let held: Vec<&(Account, i64)> = d.accounts.iter().filter(|(a, _)| !a.archived && counts(a)).collect();
        let now = held.iter().fold(0i64, |s, (_, b)| s.saturating_add(*b));
        let (amount, change, series) = standing(&sums.days, c, now, start, end, d.today);
        // A ring shows where the money is today, so its figure is today's too.
        if card.style == RING {
            out.amount = format::balance(now, c, german).into();
        } else {
            out.amount = format::balance(amount, c, german).into();
            out.change = money(change).into();
            out.change_tone = tone(change);
        }
        if card.style == LINE {
            out.plot = worth_plot(&series, start, c, german);
        } else if card.style == BARS {
            let before = start.previous_day().unwrap_or(start);
            let at = |day: Date| usize::try_from((day - before).whole_days()).ok().and_then(|i| series.get(i).copied()).unwrap_or(0);
            let values: Vec<_> = buckets.iter().map(|(from, to)| (*from, at(*to), None)).collect();
            out.flow = columns(period, c, &values, german);
        } else if card.style == RING {
            // Only what is there can be a slice.
            let rows = held.iter().filter(|(_, b)| *b > 0).enumerate().map(|(i, (a, b))| {
                // The first six category colours.
                let [r, g, blue] = COLOURS[i % 6].0;
                let share = OverviewShare {
                    id: a.id.to_string().into(),
                    kind: 3,
                    name: a.name.as_str().into(),
                    amount: format::balance(*b, c, german).into(),
                    fraction: 0.,
                    note: Default::default(),
                    coloured: true,
                    color: slint::Color::from_rgb_u8(r, g, blue),
                };
                (share, *b)
            });
            out.spending = ring(c, true, rows.collect(), german);
        }
        return out;
    }
    // 1 income, 2 expenses (zero or negative), 3 net.
    let side = |from, to| {
        let (income, expense) = flow(&sums.days, c, from, to);
        match card.shows {
            1 => income,
            2 => expense,
            _ => income.saturating_add(expense),
        }
    };
    let total = side(start, end);
    out.amount = money(total).into();
    if card.shows == board::NET {
        out.tone = tone(total);
    } else {
        // Against the same stretch before, as the income and expense cards say it.
        let (from, to) = period.before(d.today);
        let before = side(from, to);
        if let Some((p, text)) = change(total, before, german) {
            out.change = text.into();
            out.change_tone = i32::from(card.shows == 1 && p > 0);
        }
    }
    // Spent money is drawn upwards, a net as it is.
    let drawn = |v: i64| if card.shows == board::NET { v } else { v.saturating_abs() };
    if card.style == LINE {
        let values = buckets.iter().enumerate().map(|(i, (a, b))| {
            let v = side(*a, *b);
            Value { date: *a, kind: period.kind(i, *a), value: drawn(v), text: money(v), unit: 0 }
        });
        out.plot = plot(values.collect(), 100, true, german);
    } else if card.style == BARS {
        let values: Vec<_> = buckets.iter().map(|(a, b)| (*a, drawn(side(*a, *b)), None)).collect();
        out.flow = columns(period, c, &values, german);
    } else if card.style == RING {
        let spent = card.shows == 2;
        // The shares count money spent; income is turned round for them.
        let turned: Vec<wf::CategorySum> = sums
            .categories
            .iter()
            .map(|s| wf::CategorySum { cents: if spent { s.cents } else { s.cents.saturating_neg() }, ..*s })
            .collect();
        let rows = largest(all_shares(&turned, &d.categories, c), SHARES);
        out.spending = ring(c, true, share_rows(d, rows, c, spent, german), german);
    }
    out
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Category};
    use slint::Model;
    use time::macros::date;

    use super::*;

    #[test]
    fn a_card_shows_its_balance_and_its_sides_of_a_period() {
        let today = date!(2026 - 11 - 17);
        let giro = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
        let cash = Account::new("Cash", AccountKind::Cash, Currency::EUR, 0).unwrap();
        let food = Category::new("Food", None, None).unwrap();
        let old = Account { archived: true, ..Account::new("Old", AccountKind::Cash, Currency::EUR, 0).unwrap() };
        let d = Data {
            today,
            period: Period::ThisMonth,
            cards: Vec::new(),
            accounts: vec![(giro.clone(), 2_500), (cash.clone(), 700), (old, 5_000)],
            worth: Vec::new(),
            net: None,
            now: None,
            categories: vec![food.clone()],
            days: Default::default(),
            custom: Default::default(),
            spending: Vec::new(),
            month_spending: Vec::new(),
            saved: Default::default(),
            goals: Vec::new(),
            budgets: Vec::new(),
            recent: Vec::new(),
            empty: false,
            steps: [false; 5],
        };
        let day = wf::DaySum {
            date: date!(2026 - 11 - 03),
            currency: Currency::EUR,
            count: 2,
            income_cents: 1_000,
            expense_cents: -1_500,
            transfer_cents: 0,
        };
        let sums = Sums {
            days: Arc::new(vec![day]),
            categories: vec![wf::CategorySum { category: Some(food.id), currency: Currency::EUR, cents: 1_000 }],
        };
        let card = |shows, style| wf::Card { card: 9, name: "x".into(), shows, style, currency: "EUR".into(), ..wf::Card::default() };
        let of = |card: &wf::Card| view(&d, card, &sums, Period::ThisMonth, false);
        let picked = wf::Card { accounts_off: vec![giro.id], ..card(BALANCE, 0) };
        assert_eq!((of(&card(BALANCE, 0)).amount.as_str(), of(&picked).amount.as_str()), ("32.00 €", "7.00 €"));
        let net = of(&card(board::NET, BARS));
        // The screen words a card by what it shows.
        assert_eq!((net.shows, net.amount.as_str(), net.tone), (3, "−5.00 €", 2));
        // A net below zero hangs from the zero line.
        assert!(net.flow.columns.iter().any(|c| c.first < 0.) && net.flow.zero > 0.);
        // Income is not money spent, and still fills its ring.
        let ring = of(&card(1, RING)).spending;
        assert_eq!((ring.total.as_str(), ring.rows.row_count()), ("10.00 €", 1));
        // The balance as a ring shows where the money is.
        assert_eq!(of(&card(BALANCE, RING)).spending.rows.row_count(), 2);
        // For a past period too its figure is what the ring holds, today's.
        let past = view(&d, &card(BALANCE, RING), &sums, Period::LastYear, false);
        assert_eq!((past.amount.as_str(), past.spending.total.as_str(), past.change.as_str()), ("32.00 €", "32.00 €", ""));
        // Every account of the currency left out, as after a change of currency: all count.
        let none = wf::Card { accounts_off: vec![giro.id, cash.id], ..card(BALANCE, 0) };
        assert_eq!(of(&none).amount.as_str(), "32.00 €");
        // Income and expenses too, also with an account of another currency beside them.
        let dollar = Account::new("Dollar", AccountKind::Cash, "USD".parse().unwrap(), 0).unwrap();
        let both = [(giro.clone(), 0), (dollar.clone(), 0)];
        let asked = wf::Card { accounts_off: vec![giro.id], ..card(2, 0) };
        assert!(filter(&asked, &both, today).accounts.is_empty(), "all of them count");
        assert!(!valid(&wf::Card { name: " ".into(), ..card(2, 0) }) && !valid(&wf::Card { by_category: true, ..card(2, 0) }));
    }
}
