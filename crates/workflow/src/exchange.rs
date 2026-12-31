// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Sums over several accounts are in the main currency: each day's amounts by the last rate up to that day.

use std::collections::BTreeMap;

use folio_core::Currency;
use folio_core::ports::{Ledger, UnitOfWork};
use folio_core::worth::{Rate, convert, rate_on};
use time::Date;

use crate::Result;

#[derive(Debug)]
pub(crate) struct Exchange {
    pub main: Currency,
    rates: Vec<Rate>,
}

impl Exchange {
    pub fn load(tx: &mut impl Ledger) -> Result<Self> {
        let accounts = tx.accounts()?;
        Ok(Self { main: crate::worth::main_of(tx, &accounts)?, rates: tx.rates()? })
    }

    /// `cents` of `currency` on `day` in the main currency. Without a rate they stay as they are, so that
    /// whoever adds them up can name them.
    pub fn at(&self, cents: i64, currency: Currency, day: Date) -> (Currency, i64) {
        if currency == self.main {
            return (currency, cents);
        }
        let per_eur = |c| rate_on(&self.rates, c, day).map(|(per_eur, _)| per_eur);
        let converted = per_eur(currency).zip(per_eur(self.main)).and_then(|(from, to)| convert(cents, from, to));
        converted.map_or((currency, cents), |cents| (self.main, cents))
    }
}

/// Adds up `rows` of a day and a sum by `key` and the currency each ends up in.
pub(crate) fn by_key<K: Ord + Copy>(
    exchange: &Exchange,
    rows: impl IntoIterator<Item = (Date, K, Currency, i64)>,
) -> Vec<(K, Currency, i64)> {
    let mut sums: BTreeMap<(K, String), (Currency, i64)> = BTreeMap::new();
    for (day, key, currency, cents) in rows {
        let (currency, cents) = exchange.at(cents, currency, day);
        let sum = sums.entry((key, currency.as_str().to_owned())).or_insert((currency, 0));
        sum.1 = sum.1.saturating_add(cents);
    }
    sums.into_iter().map(|((key, _), (currency, cents))| (key, currency, cents)).collect()
}

/// Each amount in the main currency by the rates of `day`, or as it is without one.
pub fn in_main(workspace: &mut crate::Workspace, amounts: &[(Currency, i64)], day: Date) -> Result<Vec<(Currency, i64)>> {
    workspace.transaction(|tx| {
        let exchange = Exchange::load(tx)?;
        Ok(amounts.iter().map(|(currency, cents)| exchange.at(*cents, *currency, day)).collect())
    })
}
