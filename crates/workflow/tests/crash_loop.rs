// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Crash test: kill the writing process 100 times; the workspace must reopen each time with
//! at most the last unfinished action missing.
//!
//! The test binary re-executes itself: `crash_child` (ignored in normal runs) is the writer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test helpers outside #[test] fns

mod common;

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{create_transfer, create_with, entries_of};
use folio_core::{AccountKind, Currency, EntryDraft, EntryKind, TransferDraft};
use folio_workflow::*;
use time::macros::date;
use uuid::Uuid;

const RUNS: usize = 100;
const CHILD_ENV: &str = "FOLIO_CRASH_CHILD_DIR";

fn total_entries(workspace: &mut Workspace) -> usize {
    let accounts = account_balances(workspace).unwrap();
    accounts.iter().map(|(a, _)| entries_of(workspace, a.id).unwrap().len()).sum()
}

#[test]
#[ignore = "child process of crash_loop_100_runs"]
fn crash_child() {
    let dir = std::env::var(CHILD_ENV).expect("only run by crash_loop_100_runs");
    let mut workspace = open_workspace(Path::new(&dir)).unwrap();
    load_workspace(&mut workspace).unwrap();
    let ids: Vec<Uuid> = account_balances(&mut workspace).unwrap().iter().map(|(a, _)| a.id).collect();
    let mut count = total_entries(&mut workspace);
    for i in 0..usize::MAX {
        let (a, b) = (ids[i % 2], ids[(i + 1) % 2]);
        count += match i % 4 {
            0 | 1 => {
                let draft = EntryDraft {
                    splits: Vec::new(),
                    account_id: a,
                    date: date!(2026 - 11 - 23),
                    kind: EntryKind::Expense,
                    amount_cents: 199,
                    description: "Kaffee".into(),
                    category_id: None,
                    counterparty: None,
                    counterparty_iban: None,
                };
                // Few different contents, so rows share blobs.
                create_with(&mut workspace, draft, "bon.pdf", format!("%PDF {}", i % 7).as_bytes()).unwrap();
                1
            }
            2 => create_transfer(
                &mut workspace,
                TransferDraft {
                    from_account_id: a,
                    to_account_id: b,
                    date: date!(2026 - 11 - 23),
                    amount_cents: 500,
                    received_cents: None,
                    description: "Umbuchung".into(),
                },
            )
            .map(|_| 2)
            .unwrap(),
            _ => {
                let last = entries_of(&mut workspace, a).unwrap().into_iter().rev().find(|(b, by)| by.is_none() && b.cancels.is_none());
                last.map(|(b, _)| {
                    cancel_entry(&mut workspace, b.id).unwrap();
                    // A transfer shows in both accounts.
                    if b.kind == EntryKind::Transfer { 2 } else { 1 }
                })
                .unwrap_or(0)
            }
        };
        if i % 25 == 24 {
            save_version(&mut workspace, Reason::Auto).unwrap();
        }
        println!("count {count}");
    }
}

#[test]
fn crash_loop_100_runs() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut workspace = create_workspace(dir.path()).unwrap();
        for name in ["Giro", "Spar"] {
            create_account(&mut workspace, name, AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        }
    }
    let random = RandomState::new();
    for run in 0..RUNS {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["crash_child", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut counts = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| l.strip_prefix("count ").and_then(|n| n.parse::<usize>().ok()));
        let first = counts.next().unwrap_or_else(|| panic!("run {run}: child wrote nothing"));
        std::thread::sleep(Duration::from_millis(random.hash_one(run) % 40));
        child.kill().unwrap();
        child.wait().unwrap();
        let last = counts.last().unwrap_or(first);

        let mut workspace = open_workspace(dir.path()).unwrap();
        load_workspace(&mut workspace).unwrap_or_else(|e| panic!("run {run}: workspace does not reopen: {e}"));
        // Nothing may be missing or broken: a blob is written before the row that names it.
        assert_eq!(check_workspace(&mut workspace).unwrap(), [], "run {run}");
        let actual = total_entries(&mut workspace);
        // At most one action may have committed after its "count" line; a transfer adds two rows.
        assert!((last..=last + 2).contains(&actual), "run {run}: reported {last}, found {actual}");
        let balances: i64 = account_balances(&mut workspace).unwrap().iter().map(|(_, b)| b).sum();
        let expected: i64 = account_balances(&mut workspace)
            .unwrap()
            .iter()
            .flat_map(|(a, _)| entries_of(&mut workspace, a.id).unwrap())
            .filter(|(b, _)| b.kind != EntryKind::Transfer)
            .map(|(b, _)| b.amount_cents)
            .sum();
        assert_eq!(balances, expected, "run {run}: a transfer was written half");
    }
}
