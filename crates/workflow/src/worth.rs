// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Investments and assets, their values by hand, and exchange rates.

use std::collections::HashMap;

use folio_core::ports::{AccountRepository, EntryRepository, Ledger, RateRepository, SettingRepository, UnitOfWork, ValuationRepository};
use folio_core::worth::{DayWorth, Holding};
use folio_core::{Account, AccountKind, Currency, DomainError, Rate, Valuation, worth};
use time::Date;
use uuid::Uuid;

use crate::Result;
use crate::entry::{account_of, balance_in};
use crate::undo::Command;

/// A yearly rate, which only an asset takes; 0 is none.
pub(crate) fn yearly_rate(kind: AccountKind, rate_bp: Option<i32>) -> Result<Option<i32>> {
    let rate_bp = rate_bp.filter(|r| *r != 0);
    if let Some(r) = rate_bp {
        if kind != AccountKind::Asset {
            return Err(DomainError::NotValued.into());
        }
        if r.unsigned_abs() > worth::MAX_YEARLY_RATE_BP.unsigned_abs() {
            return Err(DomainError::InvalidRate.into());
        }
    }
    Ok(rate_bp)
}

/// Creates an investment or asset worth `value_cents` on `date`, which is what it opens with and the first
/// value of its history. Returns its id.
pub fn create_valued_account<U: UnitOfWork>(
    uow: &mut U,
    name: &str,
    kind: AccountKind,
    currency: Currency,
    value_cents: i64,
    date: Date,
    rate_bp: Option<i32>,
) -> Result<Uuid> {
    if !kind.is_valued() {
        return Err(DomainError::NotValued.into());
    }
    let account = Account { yearly_rate_bp: yearly_rate(kind, rate_bp)?, ..Account::new(name.trim(), kind, currency, value_cents)? };
    let first = Valuation::new(account.id, date, value_cents)?;
    uow.transaction(|tx| {
        tx.insert_account(&account)?;
        tx.save_valuation(&first)?;
        Ok(account.id)
    })
}

/// A new first value of an investment or asset, replacing the one dated `moved_from`.
#[derive(Debug, Clone, Copy)]
pub struct FirstValue {
    pub cents: i64,
    pub date: Date,
    pub moved_from: Option<Date>,
}

/// Changes name, type and yearly rate of an investment or asset, and with `first` also what it opened with
/// and the first value of its history.
pub fn edit_valued_account<U: UnitOfWork>(
    uow: &mut U,
    id: Uuid,
    name: &str,
    kind: AccountKind,
    rate_bp: Option<i32>,
    first: Option<FirstValue>,
) -> Result<Uuid> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::EmptyName.into());
    }
    if !kind.is_valued() {
        return Err(DomainError::NotValued.into());
    }
    let yearly_rate_bp = yearly_rate(kind, rate_bp)?;
    let value = first.map(|f| Valuation::new(id, f.date, f.cents)).transpose()?;
    let moved = first.and_then(|f| f.moved_from.filter(|old| *old != f.date).map(|old| (old, f.date)));
    uow.transaction(|tx| {
        let account = account_of(tx, id)?;
        // Moving onto another value would replace it without a word.
        if let Some((_, to)) = moved
            && tx.valuations()?.iter().any(|v| v.account_id == id && v.date == to)
        {
            return Err(DomainError::ValueTaken.into());
        }
        // A money account that becomes one of these keeps what was paid into it; only the value is new.
        let follows = account.kind.is_valued() && opening_value(tx, &account)?.is_some();
        let opened = first.filter(|_| follows).map(|f| f.cents);
        let opening_balance_cents = opened.unwrap_or(account.opening_balance_cents);
        tx.update_account(&Account { name: name.to_owned(), kind, opening_balance_cents, number: None, yearly_rate_bp, ..account })?;
        if let Some(value) = &value {
            if let Some((old, _)) = moved {
                tx.delete_valuation(id, old)?;
            }
            tx.save_valuation(value)?;
        }
        Ok(id)
    })
}

/// The first value of an account while it still is what the account opened with: correcting it moves the
/// opening balance too, so that a corrected figure does not show up as a gain.
// shortcut: told apart by equal amounts, so a turned account without transactions looks the same; store a mark
// with the account if that comes up.
fn opening_value(tx: &mut impl Ledger, account: &Account) -> Result<Option<Valuation>> {
    let first = tx.valuations()?.into_iter().filter(|v| v.account_id == account.id).min_by_key(|v| v.date);
    Ok(first.filter(|f| f.value_cents == account.opening_balance_cents))
}

/// What becomes of the opening balance when values are set.
pub(crate) enum Opening {
    /// A change by hand: it follows the value the account opened with where that is overwritten or moved.
    Follows,
    /// Taking such a change back: this balance, or none to leave it.
    PutBack(Option<i64>),
}

/// Sets what an investment or asset was worth on each day, one after the other; none removes that value.
/// Returns the command that puts back what was there.
pub(crate) fn set_values<U: UnitOfWork>(uow: &mut U, account_id: Uuid, set: &[(Date, Option<i64>)], opening: Opening) -> Result<Command> {
    uow.transaction(|tx| {
        let account = account_of(tx, account_id)?;
        if !account.kind.is_valued() {
            return Err(DomainError::NotValued.into());
        }
        // A value moved to another day must not replace the one there. Taking it back may.
        if matches!(opening, Opening::Follows) && set.len() > 1 && set.iter().any(|s| s.1.is_none()) {
            let held: Vec<Date> = tx.valuations()?.into_iter().filter(|v| v.account_id == account_id).map(|v| v.date).collect();
            if set.iter().any(|s| s.1.is_some() && held.contains(&s.0)) {
                return Err(DomainError::ValueTaken.into());
            }
        }
        let opening = match opening {
            Opening::PutBack(cents) => cents,
            Opening::Follows => opening_value(tx, &account)?.and_then(|first| {
                let &(_, at_first) = set.iter().find(|s| s.0 == first.date)?;
                at_first.or_else(|| set.iter().find_map(|s| s.1))
            }),
        };
        let opened_with = opening.filter(|c| *c != account.opening_balance_cents).map(|_| account.opening_balance_cents);
        if let Some(cents) = opening {
            tx.update_account(&Account { opening_balance_cents: cents, ..account })?;
        }
        let mut before = Vec::with_capacity(set.len());
        for &(date, cents) in set {
            let old = tx.valuations()?.into_iter().find(|v| v.account_id == account_id && v.date == date);
            match cents {
                Some(cents) => tx.save_valuation(&Valuation::new(account_id, date, cents)?)?,
                None => tx.delete_valuation(account_id, date)?,
            }
            before.push((date, old.map(|v| v.value_cents)));
        }
        before.reverse();
        Ok(Command::Revalue { account_id, set: before, opening: opened_with })
    })
}

/// The values entered for an account, oldest first.
pub fn valuations<U: UnitOfWork>(uow: &mut U, account_id: Uuid) -> Result<Vec<Valuation>> {
    uow.transaction(|tx| Ok(tx.valuations()?.into_iter().filter(|v| v.account_id == account_id).collect()))
}

/// An account with what was paid into it and what it is worth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worth {
    pub account: Account,
    /// Opening balance plus every entry.
    pub balance: i64,
    /// For an investment or asset from its last value, otherwise the balance.
    pub value: i64,
    /// The day of the value it is worked out from.
    pub valued_on: Option<Date>,
}

/// Every account with what it is worth on `today`.
pub fn account_values<U: UnitOfWork>(uow: &mut U, today: Date) -> Result<Vec<Worth>> {
    uow.transaction(|tx| {
        let all = tx.valuations()?;
        tx.accounts()?.into_iter().map(|account| worth_of(tx, account, &all, today)).collect()
    })
}

fn worth_of(tx: &mut impl Ledger, account: Account, all: &[Valuation], today: Date) -> Result<Worth> {
    let balance = balance_in(tx, &account)?;
    let last = all.iter().filter(|v| v.account_id == account.id && v.date <= today).max_by_key(|v| v.date);
    let last = last.filter(|_| account.kind.is_valued());
    let since = match last {
        Some(v) => tx.amount_total(account.id)?.saturating_sub(tx.amount_until(account.id, v.date)?),
        None => 0,
    };
    let value = worth::value(last, account.yearly_rate_bp, since, balance, today);
    Ok(Worth { balance, value, valued_on: last.map(|v| v.date), account })
}

const MAIN_CURRENCY: &str = "main_currency";
/// Older than this, in days, a rate and a value are named with their date.
const OLD_RATE: i64 = 7;
/// An investment or asset whose last value is older than this, in days, is due for a new one.
pub const OLD_VALUE: i64 = 90;

/// Net worth over some days, and what to know about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetWorth {
    pub currency: Currency,
    /// Oldest first, one for each day.
    pub days: Vec<DayWorth>,
    /// Currencies without a rate on the last day.
    pub missing: Vec<Currency>,
    /// The other currencies counted on the last day, with the date of the rate used.
    pub used: Vec<(Currency, Date)>,
    /// Those of `used` whose rate is old.
    pub old_rates: Vec<(Currency, Date)>,
    /// Investments and assets whose last value is old: name and date.
    pub old_values: Vec<(String, Date)>,
}

/// The currency net worth is shown in: the one picked, else the one most accounts in use have.
pub(crate) fn main_of(tx: &mut impl Ledger, accounts: &[Account]) -> Result<Currency> {
    if let Some(picked) = tx.read_setting(MAIN_CURRENCY)?.and_then(|c| c.parse().ok()) {
        return Ok(picked);
    }
    let count = |c: Currency| accounts.iter().filter(|a| !a.archived && a.currency == c).count();
    // Of equally frequent ones the first by code, so the answer does not depend on the order of the accounts.
    let mut all: Vec<_> = accounts.iter().filter(|a| !a.archived).map(|a| a.currency).collect();
    all.sort_by_key(|c| (std::cmp::Reverse(count(*c)), c.as_str().to_owned()));
    Ok(all.first().copied().unwrap_or(Currency::EUR))
}

pub fn main_currency<U: UnitOfWork>(uow: &mut U) -> Result<Currency> {
    uow.transaction(|tx| {
        let accounts = tx.accounts()?;
        main_of(tx, &accounts)
    })
}

pub fn set_main_currency<U: UnitOfWork>(uow: &mut U, currency: Currency) -> Result<()> {
    uow.transaction(|tx| Ok(tx.write_setting(MAIN_CURRENCY, currency.as_str())?))
}

/// One account for [`worth::series`] up to `to`, from all values and all days with entries.
fn holding(a: &Account, values: &[Valuation], moves: &[(Uuid, Date, i64)], to: Date) -> Holding {
    let mut values: Vec<_> = values.iter().filter(|v| v.account_id == a.id).copied().collect();
    values.sort_by_key(|v| v.date);
    Holding {
        kind: a.kind,
        currency: a.currency,
        rate_bp: a.yearly_rate_bp,
        opening: a.opening_balance_cents,
        moves: moves.iter().filter(|m| m.0 == a.id && m.1 <= to).map(|m| (m.1, m.2)).collect(),
        ahead: moves.iter().filter(|m| m.0 == a.id && m.1 > to).fold(0, |s, m| s.saturating_add(m.2)),
        values,
    }
}

/// What each of `ids` was worth at the end of every day from `from` to `to`, in its own currency, from one
/// read of the history.
pub fn value_history<U: UnitOfWork>(uow: &mut U, from: Date, to: Date, ids: &[Uuid]) -> Result<HashMap<Uuid, Vec<i64>>> {
    uow.transaction(|tx| {
        let (values, moves) = (tx.valuations()?, tx.account_days(to)?);
        let history = |a: Account| {
            let (days, _) = worth::series(&[holding(&a, &values, &moves, to)], &[], a.currency, from, to);
            (a.id, days.iter().map(DayWorth::total).collect())
        };
        Ok(tx.accounts()?.into_iter().filter(|a| ids.contains(&a.id)).map(history).collect())
    })
}

/// Net worth from `from` to `to`, in `currency` or else the main one. Archived accounts are left out, and with
/// `only` not empty all accounts but those. `now`: `to` is today, and what is dated later counts on it, as it
/// does in a balance.
pub fn net_worth<U: UnitOfWork>(
    uow: &mut U,
    from: Date,
    to: Date,
    currency: Option<Currency>,
    only: &[Uuid],
    now: bool,
) -> Result<NetWorth> {
    uow.transaction(|tx| {
        let accounts = tx.accounts()?;
        let currency = match currency {
            Some(c) => c,
            None => main_of(tx, &accounts)?,
        };
        let until = if now { Date::MAX } else { to };
        let (rates, values, moves) = (tx.rates()?, tx.valuations()?, tx.account_days(until)?);
        let counted: Vec<&Account> = accounts.iter().filter(|a| if only.is_empty() { !a.archived } else { only.contains(&a.id) }).collect();
        let holdings: Vec<Holding> = counted.iter().map(|a| holding(a, &values, &moves, to)).collect();
        let (days, missing) = worth::series(&holdings, &rates, currency, from, to);
        let age = |date: Date| i64::from(to.to_julian_day() - date.to_julian_day());
        let mut used: Vec<(Currency, Date)> = Vec::new();
        // The main currency's own rate is used too, as soon as anything is converted.
        let foreign = counted.iter().map(|a| a.currency).filter(|c| *c != currency);
        let foreign: Vec<_> = foreign.filter(|c| !missing.contains(c)).collect();
        for c in foreign.iter().copied().chain((!foreign.is_empty()).then_some(currency)) {
            if let Some((_, date)) = worth::rate_on(&rates, c, to).filter(|_| c != Currency::EUR)
                && used.iter().all(|u| u.0 != c)
            {
                used.push((c, date));
            }
        }
        let old_values = counted
            .iter()
            .zip(&holdings)
            .filter(|(a, _)| a.kind.is_valued())
            .filter_map(|(a, h)| {
                let last = h.values.iter().rev().find(|v| v.date <= to)?;
                (age(last.date) > OLD_VALUE).then(|| (a.name.clone(), last.date))
            })
            .collect();
        let old_rates = used.iter().copied().filter(|(_, date)| age(*date) > OLD_RATE).collect();
        Ok(NetWorth { currency, days, missing, used, old_rates, old_values })
    })
}

/// The currencies whose rates net worth needs, each with the day to download from: its last downloaded rate,
/// or else, and with `history`, far enough back for the longest report. Euro needs none.
// shortcut: six years; earlier days of an older workspace leave the currency out until entered by hand.
pub fn wanted_rates<U: UnitOfWork>(uow: &mut U, today: Date, history: bool) -> Result<Vec<(Currency, Date)>> {
    uow.transaction(|tx| {
        let accounts = tx.accounts()?;
        let main = main_of(tx, &accounts)?;
        let mut wanted: Vec<Currency> = accounts.iter().filter(|a| !a.archived).map(|a| a.currency).chain([main]).collect();
        wanted.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        wanted.dedup();
        wanted.retain(|c| *c != Currency::EUR);
        let rates = tx.rates()?;
        let far = today.replace_year(today.year() - 6).unwrap_or(today - time::Duration::days(6 * 365));
        let from = |c| rates.iter().filter(|r| r.currency == c && !r.by_hand && r.date <= today).map(|r| r.date).max();
        Ok(wanted.into_iter().map(|c| (c, from(c).filter(|_| !history).unwrap_or(far))).collect())
    })
}

/// Stores downloaded rates, all or none. One entered by hand for the same day stays.
pub fn save_downloaded_rates<U: UnitOfWork>(uow: &mut U, rates: &[(Currency, Date, i64)]) -> Result<()> {
    uow.transaction(|tx| {
        for &(currency, date, per_eur) in rates {
            let rate = Rate { currency, date, per_eur, by_hand: false };
            rate.check()?;
            tx.save_rate(&rate)?;
        }
        Ok(())
    })
}

/// All exchange rates, by currency and then date.
pub fn rates<U: UnitOfWork>(uow: &mut U) -> Result<Vec<Rate>> {
    uow.transaction(|tx| Ok(tx.rates()?))
}

/// Sets the rate of `currency` on `date`, as per euro and whether by hand; none removes it. Returns the
/// command that puts back what was there.
pub(crate) fn set_rate<U: UnitOfWork>(uow: &mut U, currency: Currency, date: Date, rate: Option<(i64, bool)>) -> Result<Command> {
    let new = rate.map(|(per_eur, by_hand)| Rate { currency, date, per_eur, by_hand });
    if let Some(new) = &new {
        new.check()?;
    }
    uow.transaction(|tx| {
        let before = tx.rates()?.into_iter().find(|r| r.currency == currency && r.date == date);
        // Removed first: a downloaded rate being put back would not replace one by hand.
        tx.delete_rate(currency, date)?;
        if let Some(new) = &new {
            tx.save_rate(new)?;
        }
        Ok(Command::Rate { currency, date, rate: before.map(|r| (r.per_eur, r.by_hand)) })
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use folio_core::TransferDraft;
    use time::macros::date;

    use super::*;
    use crate::entry::delete_account;
    use crate::entry::tests::Mem;
    use crate::testing::create_transfer;
    use crate::{Error, account_balances, create_account, edit_account};

    fn worth_of_all(m: &mut Mem, today: Date) -> Vec<(i64, i64)> {
        account_values(m, today).unwrap().iter().map(|w| (w.balance, w.value)).collect()
    }

    #[test]
    fn the_history_of_an_account_is_its_net_worth_day_by_day() {
        let mut m = Mem::default();
        let usd: Currency = "USD".parse().unwrap();
        let giro = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1_000, None).unwrap();
        let cash = create_account(&mut m, "Dollar", AccountKind::Cash, usd, 500, None).unwrap();
        let draft = TransferDraft {
            from_account_id: giro,
            to_account_id: cash,
            date: date!(2026 - 03 - 02),
            amount_cents: 100,
            received_cents: Some(110),
            description: "x".into(),
        };
        create_transfer(&mut m, draft).unwrap();
        let found = value_history(&mut m, date!(2026 - 03 - 01), date!(2026 - 03 - 02), &[giro, cash]).unwrap();
        // Each in its own currency, without any rate.
        assert_eq!((&found[&giro], &found[&cash]), (&vec![1_000, 900], &vec![500, 610]));
        assert_eq!(value_history(&mut m, date!(2026 - 03 - 01), date!(2026 - 03 - 01), &[giro]).unwrap().len(), 1);
    }

    #[test]
    fn a_value_moves_with_payments_and_its_yearly_rate() {
        let mut m = Mem::default();
        let giro = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 100_000, None).unwrap();
        let start = date!(2026 - 01 - 01);
        let car = create_valued_account(&mut m, "Car", AccountKind::Asset, Currency::EUR, 50_000, start, Some(-1000)).unwrap();
        assert_eq!(worth_of_all(&mut m, date!(2027 - 01 - 01)), [(100_000, 100_000), (50_000, 45_000)]);
        let draft = TransferDraft {
            from_account_id: giro,
            to_account_id: car,
            date: date!(2026 - 03 - 01),
            amount_cents: 2_000,
            received_cents: None,
            description: "Repair".into(),
        };
        create_transfer(&mut m, draft).unwrap();
        assert_eq!(worth_of_all(&mut m, date!(2027 - 01 - 01))[1], (52_000, 47_000));
        assert_eq!(account_balances(&mut m).unwrap()[1].1, 52_000, "balances stay the sum of what was recorded");

        let set = |m: &mut Mem, cents| Command::Values { account_id: car, set: vec![(date!(2026 - 06 - 01), cents)] }.run(m);
        let undo = set(&mut m, Some(30_000)).unwrap();
        assert_eq!(account_values(&mut m, date!(2026 - 06 - 01)).unwrap()[1].value, 30_000);
        let redo = undo.run(&mut m).unwrap();
        assert_eq!(valuations(&mut m, car).unwrap().len(), 1);
        redo.run(&mut m).unwrap();
        assert_eq!(valuations(&mut m, car).unwrap().len(), 2);

        delete_account(&mut m, car).unwrap();
        assert!(valuations(&mut m, car).unwrap().is_empty());
    }

    #[test]
    fn only_assets_and_investments_take_values() {
        let mut m = Mem::default();
        let day = date!(2026 - 01 - 01);
        let giro = create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let refused = |r: Result<Uuid>| assert_matches!(r, Err(Error::Domain(DomainError::NotValued)));
        refused(create_valued_account(&mut m, "X", AccountKind::Loan, Currency::EUR, 1, day, None));
        refused(create_valued_account(&mut m, "X", AccountKind::Investment, Currency::EUR, 1, day, Some(100)));
        refused(edit_account(&mut m, giro, "Giro", AccountKind::Checking, 0, None, Some(100)));
        assert_matches!(Command::Values { account_id: giro, set: vec![(day, Some(1))] }.run(&mut m), Err(Error::Domain(_)));
    }

    #[test]
    fn editing_moves_the_first_value_and_keeps_the_later_ones() {
        let mut m = Mem::default();
        let (first, later, moved) = (date!(2026 - 01 - 01), date!(2026 - 05 - 01), date!(2026 - 02 - 01));
        let car = create_valued_account(&mut m, "Car", AccountKind::Asset, Currency::EUR, 9_000, first, None).unwrap();
        set_values(&mut m, car, &[(later, Some(7_000))], Opening::Follows).unwrap();
        let days = |m: &mut Mem| valuations(m, car).unwrap().iter().map(|v| (v.date, v.value_cents)).collect::<Vec<_>>();
        edit_valued_account(&mut m, car, "Auto", AccountKind::Asset, Some(-100), None).unwrap();
        assert_eq!(days(&mut m), [(first, 9_000), (later, 7_000)]);
        let change = FirstValue { cents: 8_000, date: moved, moved_from: Some(first) };
        edit_valued_account(&mut m, car, "Auto", AccountKind::Asset, None, Some(change)).unwrap();
        assert_eq!(days(&mut m), [(moved, 8_000), (later, 7_000)]);
        assert_eq!(account_values(&mut m, later).unwrap()[0].balance, 8_000);
    }

    #[test]
    fn a_moved_value_is_undone_in_one_step_and_a_money_account_keeps_what_it_opened_with() {
        let mut m = Mem::default();
        let (first, later) = (date!(2026 - 01 - 01), date!(2026 - 05 - 01));
        let savings = create_account(&mut m, "Old", AccountKind::Savings, Currency::EUR, 1_000, None).unwrap();
        let value = FirstValue { cents: 6_000, date: first, moved_from: None };
        edit_valued_account(&mut m, savings, "Fund", AccountKind::Investment, None, Some(value)).unwrap();
        assert_eq!(account_values(&mut m, later).unwrap()[0].balance, 1_000);
        let days = |m: &mut Mem| valuations(m, savings).unwrap().iter().map(|v| (v.date, v.value_cents)).collect::<Vec<_>>();
        let undo = set_values(&mut m, savings, &[(first, None), (later, Some(7_000))], Opening::Follows).unwrap();
        assert_eq!(days(&mut m), [(later, 7_000)]);
        undo.run(&mut m).unwrap();
        assert_eq!(days(&mut m), [(first, 6_000)]);
    }

    #[test]
    fn what_was_paid_into_a_turned_account_and_other_values_stay() {
        let mut m = Mem::default();
        let (first, later) = (date!(2026 - 01 - 01), date!(2026 - 05 - 01));
        let savings = create_account(&mut m, "Old", AccountKind::Savings, Currency::EUR, 1_000, None).unwrap();
        let edit = |m: &mut Mem, cents, date, moved_from| {
            let value = FirstValue { cents, date, moved_from };
            edit_valued_account(m, savings, "Fund", AccountKind::Investment, None, Some(value))
        };
        edit(&mut m, 6_000, first, None).unwrap();
        edit(&mut m, 6_600, first, Some(first)).unwrap();
        assert_eq!(m.accounts[0].opening_balance_cents, 1_000, "a corrected value is not what was paid in");
        set_values(&mut m, savings, &[(later, Some(7_000))], Opening::Follows).unwrap();
        assert_matches!(edit(&mut m, 6_600, later, Some(first)), Err(Error::Domain(DomainError::ValueTaken)));
        assert_eq!(valuations(&mut m, savings).unwrap().len(), 2);
        // Nor from the list of values.
        let onto = [(first, None), (later, Some(6_600))];
        assert_matches!(set_values(&mut m, savings, &onto, Opening::Follows), Err(Error::Domain(DomainError::ValueTaken)));
        // A value that happens to equal the opening balance does not turn into it when taken back.
        let undo = Command::Values { account_id: savings, set: vec![(first, Some(1_000))] }.run(&mut m).unwrap();
        undo.run(&mut m).unwrap();
        assert_eq!(m.accounts[0].opening_balance_cents, 1_000);
    }

    #[test]
    fn correcting_the_value_an_account_opened_with_is_not_a_gain() {
        let mut m = Mem::default();
        let (first, moved) = (date!(2026 - 01 - 01), date!(2026 - 02 - 01));
        let fund = create_valued_account(&mut m, "Fund", AccountKind::Investment, Currency::EUR, 100_000, first, None).unwrap();
        let opening = |m: &Mem| m.accounts[0].opening_balance_cents;
        let undo = set_values(&mut m, fund, &[(first, Some(10_000))], Opening::Follows).unwrap();
        assert_eq!(opening(&m), 10_000);
        let redo = undo.run(&mut m).unwrap();
        assert_eq!(opening(&m), 100_000);
        redo.run(&mut m).unwrap();
        let undo = set_values(&mut m, fund, &[(first, None), (moved, Some(9_000))], Opening::Follows).unwrap();
        assert_eq!(opening(&m), 9_000, "moved to another day");
        undo.run(&mut m).unwrap();
        assert_eq!(opening(&m), 10_000);
        set_values(&mut m, fund, &[(moved, Some(12_000))], Opening::Follows).unwrap();
        assert_eq!(opening(&m), 10_000, "a later value is a change in value");
    }

    #[test]
    fn net_worth_takes_the_picked_currency_and_names_what_is_old() {
        let mut m = Mem::default();
        let usd: Currency = "USD".parse().unwrap();
        let (then, now) = (date!(2026 - 01 - 01), date!(2026 - 06 - 01));
        create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 1_000, None).unwrap();
        create_valued_account(&mut m, "Car", AccountKind::Asset, Currency::EUR, 500, then, None).unwrap();
        create_account(&mut m, "Dollars", AccountKind::Cash, usd, 300, None).unwrap();
        Command::Rate { currency: usd, date: then, rate: Some((200_000_000, true)) }.run(&mut m).unwrap();
        let worth = net_worth(&mut m, now, now, None, &[], false).unwrap();
        assert_eq!((worth.currency, worth.days[0].total()), (Currency::EUR, 1_650));
        assert_eq!((worth.used, worth.old_rates), (vec![(usd, then)], vec![(usd, then)]));
        assert_eq!(worth.old_values, [("Car".to_owned(), then)]);
        let ahead = TransferDraft {
            from_account_id: m.accounts[0].id,
            to_account_id: m.accounts[1].id,
            date: date!(2026 - 07 - 01),
            amount_cents: 100,
            received_cents: None,
            description: "later".into(),
        };
        create_transfer(&mut m, ahead).unwrap();
        let side = |m: &mut Mem, today| net_worth(m, now, now, None, &[], today).unwrap().days[0].assets;
        assert_eq!((side(&mut m, false), side(&mut m, true)), (500, 600), "dated ahead counts in today's figure only");
        let fund = m.accounts[1].id;
        set_values(&mut m, fund, &[(now, Some(800))], Opening::Follows).unwrap();
        let total = |m: &mut Mem| net_worth(m, now, now, None, &[], true).unwrap().days[0].assets;
        let row = account_values(&mut m, now).unwrap().iter().find(|w| w.account.kind.is_valued()).unwrap().value;
        assert_eq!((total(&mut m), row), (900, 900), "also on top of a value of the same day");
        set_main_currency(&mut m, usd).unwrap();
        assert_eq!(main_currency(&mut m).unwrap(), usd);
        // Giro 900, the car 900 and the dollars, at two to the euro.
        assert_eq!(net_worth(&mut m, now, now, None, &[], false).unwrap().days[0].total(), 3_900);
    }

    #[test]
    fn downloads_cover_the_currencies_in_use_and_keep_what_was_typed() {
        let mut m = Mem::default();
        let (usd, chf): (Currency, Currency) = ("USD".parse().unwrap(), "CHF".parse().unwrap());
        let (day, today) = (date!(2026 - 05 - 01), date!(2026 - 06 - 01));
        create_account(&mut m, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        create_account(&mut m, "Dollars", AccountKind::Cash, usd, 0, None).unwrap();
        assert_eq!(wanted_rates(&mut m, today, false).unwrap(), [(usd, date!(2020 - 06 - 01))]);
        set_main_currency(&mut m, chf).unwrap();
        Command::Rate { currency: usd, date: day, rate: Some((5, true)) }.run(&mut m).unwrap();
        save_downloaded_rates(&mut m, &[(usd, day, 9), (chf, day, 7)]).unwrap();
        let kept: Vec<_> = rates(&mut m).unwrap().iter().map(|r| (r.currency, r.per_eur, r.by_hand)).collect();
        assert!(kept.contains(&(usd, 5, true)) && kept.contains(&(chf, 7, false)) && kept.len() == 2, "{kept:?}");
        assert_eq!(wanted_rates(&mut m, today, false).unwrap(), [(chf, day), (usd, date!(2020 - 06 - 01))]);
        let far = date!(2020 - 06 - 01);
        assert_eq!(wanted_rates(&mut m, today, true).unwrap(), [(chf, far), (usd, far)], "asked for: all of it again");
        assert!(save_downloaded_rates(&mut m, &[(usd, day, 0)]).is_err());
    }

    #[test]
    fn a_rate_is_checked_replaced_and_undone() {
        let mut m = Mem::default();
        let (usd, day) = ("USD".parse().unwrap(), date!(2026 - 01 - 01));
        let set = |m: &mut Mem, currency, rate| Command::Rate { currency, date: day, rate }.run(m);
        let per_eur = |m: &mut Mem| rates(m).unwrap().iter().map(|r| (r.per_eur, r.by_hand)).collect::<Vec<_>>();
        assert!(set(&mut m, Currency::EUR, Some((1, true))).is_err());
        set(&mut m, usd, Some((107_000_000, false))).unwrap();
        let undo = set(&mut m, usd, Some((108_000_000, true))).unwrap();
        assert_eq!(per_eur(&mut m), [(108_000_000, true)]);
        let redo = undo.run(&mut m).unwrap();
        assert_eq!(per_eur(&mut m), [(107_000_000, false)], "the downloaded one is back");
        redo.run(&mut m).unwrap();
        set(&mut m, usd, None).unwrap();
        assert!(per_eur(&mut m).is_empty());
    }
}
