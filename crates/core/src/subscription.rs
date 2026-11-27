// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Abos erkennen: steady payments to the same counterparty with a
//! similar amount at a fixed interval that no recurring entry covers yet. The app cannot know
//! whether a service is used; it asks "Still using this?" and offers to add it as a contract.

use std::collections::{BTreeMap, HashMap};

use time::Date;
use uuid::Uuid;

use crate::model::{EntryKind, Posting};
use crate::recurring::{Interval, Recurring, add_months};

/// A steady run of payments without a recurring entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Account and normalised counterparty; what "Dismiss" remembers.
    pub key: String,
    pub account_id: Uuid,
    /// Counterparty, or the description where there is none, as last written.
    pub name: String,
    /// The latest payment, negative.
    pub amount_cents: i64,
    pub interval: Interval,
    /// First and last payment of the run.
    pub first: Date,
    pub last: Date,
    pub count: usize,
    pub category_id: Option<Uuid>,
}

/// Amounts within 10 % of each other.
fn similar(a: i64, b: i64) -> bool {
    let (a, b) = (i128::from(a).abs(), i128::from(b).abs());
    (a - b).abs() * 10 <= a.max(b)
}

fn normalise(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Days a payment may move from its due date (weekends, bank holidays, short months).
fn tolerance(i: Interval) -> i64 {
    match i {
        Interval::Monthly => 5,
        Interval::Quarterly => 8,
        Interval::HalfYearly => 10,
        Interval::Yearly => 14,
    }
}

/// Payments in a row needed before a run counts.
fn min_count(i: Interval) -> usize {
    match i {
        Interval::Monthly | Interval::Quarterly => 3,
        Interval::HalfYearly | Interval::Yearly => 2,
    }
}

/// One payment as the detection needs it.
#[derive(Debug, Clone)]
struct Payment {
    amount_cents: i64,
    /// Counterparty, or the description where there is none, as written.
    name: String,
    category_id: Option<Uuid>,
}

/// The run of `interval` that ends with the latest payment of `list` (newest first). Payments of
/// another amount or off the beat are skipped, a gap ends the run. Returns the first payment of
/// the run, its length and the latest payment; it walks back no further than the run reaches.
fn run<'a>(mut list: impl Iterator<Item = (Date, &'a Payment)>, interval: Interval) -> Option<(Date, usize, Date, &'a Payment)> {
    let (last, latest) = list.next()?;
    let tol = tolerance(interval);
    let (mut first, mut count) = (last, 1);
    for (date, p) in list {
        let Some(expected) = add_months(date, i64::from(interval.months())) else { break };
        let off = (first - expected).whole_days();
        if off < -tol {
            continue; // too close to the next one: an extra payment
        }
        if off > tol {
            break;
        }
        if similar(p.amount_cents, latest.amount_cents) {
            first = date;
            count += 1;
        }
    }
    Some((first, count, last, latest))
}

/// The live expenses by account and normalised counterparty. The caller adds only live payments:
/// no cancellation, nothing a cancellation cancelled.
#[derive(Debug, Default, Clone)]
pub struct Index {
    groups: HashMap<(Uuid, String), BTreeMap<(Date, Uuid), Payment>>,
}

impl Index {
    fn key(e: &Posting) -> Option<((Uuid, String), &str)> {
        if e.kind != EntryKind::Expense || e.cancels.is_some() {
            return None;
        }
        let name = e.counterparty.as_deref().filter(|c| !c.trim().is_empty()).unwrap_or(&e.description);
        let key = normalise(name);
        (!key.is_empty()).then_some(((e.account_id, key), name))
    }

    /// Counts `e` if it is an expense with a name; anything else is left out.
    pub fn add(&mut self, e: &Posting) {
        let Some((key, name)) = Self::key(e) else { return };
        let payment = Payment { amount_cents: e.amount_cents, name: name.to_owned(), category_id: e.category_id };
        self.groups.entry(key).or_default().insert((e.date, e.id), payment);
    }

    /// Steady expense runs that are still going on `today` and that neither a recurring entry in
    /// `known` (same account and interval with a similar amount, or the same name) nor a key in
    /// `dismissed` covers. Each group is walked back only as far as its latest run reaches.
    pub fn candidates(&self, known: &[Recurring], dismissed: &[String], today: Date) -> Vec<Candidate> {
        let mut out = Vec::new();
        for ((account_id, name_key), list) in &self.groups {
            let key = format!("{account_id}:{name_key}");
            if dismissed.contains(&key) {
                continue;
            }
            let found = Interval::ALL.into_iter().find_map(|interval| {
                let r = run(list.iter().rev().map(|((d, _), p)| (*d, p)), interval)?;
                let due = add_months(r.2, i64::from(interval.months()))?;
                (r.1 >= min_count(interval) && (today - due).whole_days() <= tolerance(interval)).then_some((interval, r))
            });
            let Some((interval, (first, count, last, latest))) = found else { continue };
            let covered = known.iter().any(|k| {
                k.account_id == *account_id
                    && ((k.interval == interval && similar(k.amount_cents, latest.amount_cents))
                        || normalise(&k.description) == *name_key
                        || k.payee.as_deref().is_some_and(|p| normalise(p) == *name_key))
            });
            if !covered {
                out.push(Candidate {
                    key,
                    account_id: *account_id,
                    name: latest.name.trim().to_owned(),
                    amount_cents: latest.amount_cents,
                    interval,
                    first,
                    last,
                    count,
                    category_id: latest.category_id,
                });
            }
        }
        // The longest runs first; they are the surest, and chance matches stay short.
        out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| (a.amount_cents, &a.name, &a.key).cmp(&(b.amount_cents, &b.name, &b.key))));
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use time::macros::date;

    use super::*;

    fn pay(who: &str, amount: i64, d: Date) -> Posting {
        Posting {
            splits: Default::default(),
            id: Uuid::now_v7(),
            account_id: Uuid::nil(),
            date: d,
            amount_cents: amount,
            currency: "EUR".parse().unwrap(),
            kind: EntryKind::Expense,
            description: format!("Lastschrift {who} ref {}", d.day()),
            category_id: None,
            counterparty: Some(who.into()),
            counterparty_iban: None,
            cancels: None,
            import_hash: None,
            replaces: None,
            import_run: None,
            recurring: None,
        }
    }

    /// The index over `entries`, as storage fills it: without cancellations and what they cancel.
    fn detect(entries: &[Posting], known: &[Recurring], dismissed: &[String], today: Date) -> Vec<Candidate> {
        let cancelled: HashSet<Uuid> = entries.iter().filter_map(|e| e.cancels).collect();
        let mut index = Index::default();
        for e in entries.iter().filter(|e| !cancelled.contains(&e.id)) {
            index.add(e);
        }
        index.candidates(known, dismissed, today)
    }

    #[test]
    fn finds_steady_runs_and_skips_covered_ended_and_noise() {
        let today = date!(2026 - 11 - 24);
        let mut list = vec![
            // Monthly, moved by weekends, one price rise within 10 %, one extra purchase between.
            pay("StreamCo", -999, date!(2026 - 08 - 03)),
            pay("StreamCo", -999, date!(2026 - 09 - 01)),
            pay("StreamCo", -4500, date!(2026 - 09 - 15)),
            pay("StreamCo", -1099, date!(2026 - 10 - 02)),
            pay("streamco ", -1099, date!(2026 - 11 - 03)),
            // Yearly, twice.
            pay("Insurer", -24_000, date!(2025 - 03 - 10)),
            pay("Insurer", -24_000, date!(2026 - 03 - 12)),
            // Stopped in July: no longer running.
            pay("OldGym", -2990, date!(2026 - 05 - 01)),
            pay("OldGym", -2990, date!(2026 - 06 - 01)),
            pay("OldGym", -2990, date!(2026 - 07 - 01)),
            // Random amounts: no run.
            pay("Shop", -1200, date!(2026 - 09 - 05)),
            pay("Shop", -5600, date!(2026 - 10 - 05)),
            pay("Shop", -300, date!(2026 - 11 - 05)),
        ];
        let found = detect(&list, &[], &[], today);
        let names: Vec<(&str, Interval, usize)> = found.iter().map(|c| (c.name.as_str(), c.interval, c.count)).collect();
        assert_eq!(names, [("streamco", Interval::Monthly, 4), ("Insurer", Interval::Yearly, 2)]);
        let stream = &found[0];
        assert_eq!((stream.first, stream.last, stream.amount_cents), (date!(2026 - 08 - 03), date!(2026 - 11 - 03), -1099));

        // Dismissed, or covered by a recurring entry, it is gone.
        assert_eq!(detect(&list, &[], std::slice::from_ref(&stream.key), today).len(), 1);
        let known = Recurring {
            payee: None,
            note: String::new(),
            id: Uuid::nil(),
            account_id: Uuid::nil(),
            amount_cents: -24_500,
            interval: Interval::Yearly,
            start: date!(2025 - 03 - 10),
            end: None,
            category_id: None,
            description: "House insurance".into(),
            settled_until: None,
            contract: None,
        };
        assert_eq!(detect(&list, std::slice::from_ref(&known), &[], today).len(), 1);

        // A cancelled payment breaks the run: October's cancellation leaves a gap.
        let oct = list[3].id;
        let mut reversal = pay("StreamCo", 1099, date!(2026 - 10 - 05));
        reversal.cancels = Some(oct);
        list.push(reversal);
        assert!(detect(&list, &[known], &[], today).is_empty());
    }
}
