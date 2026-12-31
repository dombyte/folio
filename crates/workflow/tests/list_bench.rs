// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Times of the transaction list and of the heavier pages on ten years of fake data:
//! `FOLIO_BENCH_N=1000000 cargo test --release -p folio-workflow --test list_bench -- --ignored --nocapture`.
#![allow(clippy::unwrap_used)] // test helpers outside #[test] fns

#[allow(dead_code)]
#[path = "../examples/dev_workspace.rs"]
mod seed;

use std::time::Instant;

use folio_workflow::net_worth;
use folio_workflow::*;
use time::{Duration, OffsetDateTime};

#[test]
#[ignore = "performance check, slow in debug builds"]
fn the_list_at_scale() {
    let n: usize = std::env::var("FOLIO_BENCH_N").ok().and_then(|s| s.parse().ok()).unwrap_or(50_000);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v");
    seed::seed_at(&path, n);
    let mut v = open_workspace(&path).unwrap();
    load_workspace(&mut v).unwrap();
    let today = OffsetDateTime::now_utc().date();
    let quarter = ListFilter { from: Some(today - Duration::days(90)), to: Some(today), ..ListFilter::default() };
    let everything = ListFilter::default();
    let search = |text: &str, base: &ListFilter| ListFilter { search: text.into(), ..base.clone() };
    for (name, filter) in [
        ("quarter", quarter.clone()),
        ("year", ListFilter { from: Some(today - Duration::days(365)), ..quarter.clone() }),
        ("quarter, short term", search("al", &quarter)),
        ("quarter, term", search("bäckerei", &quarter)),
        ("all history, term", search("filiale 123", &everything)),
        ("all history, common term", search("filiale", &everything)),
        ("all history, short term", search("al", &everything)),
        ("all history, category", search("lebensmittel", &everything)),
    ] {
        let start = Instant::now();
        let days = transaction_days(&mut v, &filter).unwrap();
        let summed = start.elapsed();
        let rows: usize = days.iter().map(|d| d.count).sum();
        let Some(newest) = days.first() else { panic!("{name}: nothing found") };
        let start = Instant::now();
        transaction_page(&mut v, &filter, newest.date, 0, 100).unwrap();
        let first = start.elapsed();
        let start = Instant::now();
        transaction_page(&mut v, &filter, days[days.len() * 9 / 10].date, 1, 100).unwrap();
        let deep = start.elapsed();
        println!("{n} entries, {name}: {rows} rows, sums {summed:?}, first page {first:?}, deep page {deep:?}");
    }
}

fn time<T>(n: usize, name: &str, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = run();
    println!("{n} entries, {name}: {:?}", start.elapsed());
    out
}

#[test]
#[ignore = "performance check, slow in debug builds"]
fn the_pages_at_scale() {
    let n: usize = std::env::var("FOLIO_BENCH_N").ok().and_then(|s| s.parse().ok()).unwrap_or(50_000);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v");
    seed::seed_at(&path, n);
    let mut v = open_workspace(&path).unwrap();
    load_workspace(&mut v).unwrap();
    let today = OffsetDateTime::now_utc().date();
    let ago = |days| today - Duration::days(days);
    time(n, "subscription hints", || subscription_hints(&mut v, today).unwrap());
    time(n, "net worth, a year", || net_worth(&mut v, ago(365), today, None, &[], true).unwrap());
    time(n, "net worth, today", || net_worth(&mut v, today, today, None, &[], true).unwrap());
    let month = ListFilter { from: Some(ago(31)), to: Some(today), ..ListFilter::default() };
    time(n, "calendar, one month with its rows", || {
        let count = transaction_days(&mut v, &month).unwrap().iter().map(|d| d.count).sum();
        transaction_page(&mut v, &month, today, 0, count).unwrap().len()
    });
    let currency = accounts(&mut v).unwrap()[0].currency;
    time(n, "reports, largest payees of a year", || top_payees(&mut v, currency, ago(365), today, None, 8).unwrap());
    time(n, "reports, largest payees of ten years", || top_payees(&mut v, currency, ago(3653), today, None, 8).unwrap());
    time(n, "overview, account balances", || account_balances(&mut v).unwrap());
    // A category goal that counts the whole history, the worst case.
    let food = categories(&mut v).unwrap()[0].id;
    let goal = folio_core::SavingsGoal::new(uuid::Uuid::now_v7(), "Puffer", 1, None, folio_core::GoalSource::Category(food), ago(3653));
    save_goal(&mut v, goal.unwrap()).unwrap();
    time(n, "overview, savings goals", || goal_savings(&mut v, None).unwrap());
    time(n, "opening the workspace", || {
        close_workspace(&mut v);
        load_workspace(&mut v).unwrap();
    });
    let days = transaction_days(&mut v, &month).unwrap();
    let id = transaction_page(&mut v, &month, days[0].date, 0, 1).unwrap()[0].entry.id;
    time(n, "details of one transaction", || transaction_detail(&mut v, id, None).unwrap());
    // What each card with its own accounts or categories reads: two years of days.
    let two_years = ListFilter { from: Some(ago(730)), ..ListFilter::default() };
    time(n, "overview, days of two years", || transaction_days(&mut v, &two_years).unwrap());
    let account = accounts(&mut v).unwrap()[0].id;
    let one = ListFilter { accounts: vec![account], ..two_years.clone() };
    time(n, "overview, a card of one account", || transaction_days(&mut v, &one).unwrap());
    let category = categories(&mut v).unwrap()[0].id;
    let only = ListFilter { only: vec![category], ..two_years };
    time(n, "overview, a card of one category", || transaction_days(&mut v, &only).unwrap());
}
