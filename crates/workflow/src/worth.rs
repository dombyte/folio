// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Investments and assets, their values by hand, and exchange rates.

use folio_core::ports::{AccountRepository, Ledger, RateRepository, UnitOfWork, ValuationRepository};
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

/// Sets what an investment or asset was worth on `date`; none removes that value. Returns the command that
/// puts back what was there.
pub(crate) fn set_value<U: UnitOfWork>(uow: &mut U, account_id: Uuid, date: Date, value_cents: Option<i64>) -> Result<Command> {
    uow.transaction(|tx| {
        if !account_of(tx, account_id)?.kind.is_valued() {
            return Err(DomainError::NotValued.into());
        }
        let before = tx.valuations()?.into_iter().find(|v| v.account_id == account_id && v.date == date);
        match value_cents {
            Some(cents) => tx.save_valuation(&Valuation::new(account_id, date, cents)?)?,
            None => tx.delete_valuation(account_id, date)?,
        }
        Ok(Command::Value { account_id, date, value_cents: before.map(|v| v.value_cents) })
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
            description: "Repair".into(),
        };
        create_transfer(&mut m, draft).unwrap();
        assert_eq!(worth_of_all(&mut m, date!(2027 - 01 - 01))[1], (52_000, 47_000));
        assert_eq!(account_balances(&mut m).unwrap()[1].1, 52_000, "balances stay the sum of what was recorded");

        let set = |m: &mut Mem, cents| Command::Value { account_id: car, date: date!(2026 - 06 - 01), value_cents: cents }.run(m);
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
        assert_matches!(Command::Value { account_id: giro, date: day, value_cents: Some(1) }.run(&mut m), Err(Error::Domain(_)));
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
