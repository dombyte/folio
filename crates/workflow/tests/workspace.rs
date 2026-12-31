// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Use cases against a real workspace in a temp directory.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test helpers outside #[test] fns
mod common;

use std::assert_matches;

use common::{create_entry, create_transfer, create_with, edit_entry, entries_of, save};
use folio_core::{AccountKind, Currency, DomainError, EntryDraft, EntryKind, Interval, Recurring, Split, TransferDraft};
use folio_workflow::*;
use time::macros::date;

fn expense(account_id: uuid::Uuid, amount_cents: i64) -> EntryDraft {
    EntryDraft {
        splits: Vec::new(),
        account_id,
        date: date!(2026 - 11 - 23),
        kind: EntryKind::Expense,
        amount_cents,
        description: "Miete".into(),
        category_id: None,
        counterparty: None,
        counterparty_iban: None,
    }
}

#[test]
fn lifecycle_close_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(dir.path()).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 100_000, None).unwrap();
    create_entry(&mut workspace, expense(account, 80_000)).unwrap();
    let pdf = dir.path().join("anhang.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    assert_matches!(create_workspace(dir.path()), Err(Error::AlreadyExists(_)));
    assert_matches!(open_workspace(dir.path()), Err(Error::AlreadyOpen), "lock file blocks a second instance");

    // Closed: nothing reads or writes.
    close_workspace(&mut workspace);
    assert!(workspace.is_closed());
    assert_matches!(create_entry(&mut workspace, expense(account, 1)), Err(Error::Closed));
    assert_matches!(account_balances(&mut workspace), Err(Error::Closed));
    assert_matches!(save_version(&mut workspace, Reason::Auto), Err(Error::Closed));
    assert_matches!(check_workspace(&mut workspace), Err(Error::Closed));
    assert_matches!(create_with(&mut workspace, expense(account, 1), "anhang.pdf", b"%PDF"), Err(Error::Closed), "attachments too");

    load_workspace(&mut workspace).unwrap();
    assert_eq!(account_balances(&mut workspace).unwrap()[0].1, 20_000);
    drop(workspace);

    let mut again = open_workspace(dir.path()).unwrap();
    load_workspace(&mut again).unwrap();
    assert_eq!(entries_of(&mut again, account).unwrap().len(), 1);
}

#[test]
fn a_change_from_before_a_lock_still_gets_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(dir.path()).unwrap();
    create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    // Closed (or crashed) without a version: opening writes the one still owed.
    close_workspace(&mut workspace);
    load_workspace(&mut workspace).unwrap();
    assert_eq!(version_list(&workspace).unwrap().len(), 1);
    // Nothing changed since that version: opening again owes none.
    close_workspace(&mut workspace);
    load_workspace(&mut workspace).unwrap();
    assert_eq!(save_version(&mut workspace, Reason::Auto).unwrap(), None);
}

#[test]
fn attachments_roundtrip_and_reject_other_types() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(dir.path().join("t").as_path()).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    create_with(&mut workspace, expense(account, 5), "anhang.pdf", b"%PDF-1.7 test").unwrap();
    assert_eq!(check_workspace(&mut workspace).unwrap(), vec![]);

    assert_matches!(create_with(&mut workspace, expense(account, 5), "x.exe", b"MZ"), Err(Error::UnsupportedAttachment(_)));
    create_with(&mut workspace, expense(account, 6), "copy.pdf", b"%PDF-1.7 test").unwrap();
    assert_eq!(blobs(&dir.path().join("t")), 1, "the same content is stored once");
}

#[test]
fn deleting_an_account_removes_its_entries_and_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(dir.path()).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    create_with(&mut workspace, expense(account, 5), "anhang.pdf", b"%PDF-1.7 test").unwrap();
    // Something no version holds yet.
    create_entry(&mut workspace, expense(account, 7)).unwrap();
    assert_eq!(delete_account(&mut workspace, account).unwrap(), 2);
    assert!(attachments(&mut workspace).unwrap().is_empty());
    assert_eq!(blobs(dir.path()), 1, "the safety version still names it");
    let reasons: Vec<Reason> = version_list(&workspace).unwrap().into_iter().map(|v| v.reason).collect();
    assert_eq!(reasons, [Reason::AccountDelete, Reason::Auto], "a safety version first");
    assert!(account_balances(&mut workspace).unwrap().is_empty());
    assert_eq!(check_workspace(&mut workspace).unwrap(), vec![], "nothing missing after deletes");
}

#[test]
fn deleting_an_account_keeps_a_moved_entry_with_its_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(dir.path()).unwrap();
    let old = create_account(&mut v, "Old", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let keep = create_account(&mut v, "Keep", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let first = create_with(&mut v, expense(old, 5), "bon.pdf", b"%PDF").unwrap();
    let moved = edit_entry(&mut v, first, expense(keep, 5)).unwrap();
    assert_eq!(delete_account(&mut v, old).unwrap(), 2, "the old version and its reversal");
    assert_eq!(account_balances(&mut v).unwrap()[0].1, -5);
    assert_eq!(attachments(&mut v).unwrap()[0].0.entry_id, moved);
    assert_eq!(check_workspace(&mut v).unwrap(), vec![]);
    let found = ListFilter { search: "Miete".into(), ..ListFilter::default() };
    assert_eq!(transaction_page(&mut v, &found, date!(2030 - 01 - 01), 0, 10).unwrap().len(), 1, "still searchable");

    // Its first version is gone: it still travels, and can be edited and deleted.
    let zip = dir.path().join("export.zip");
    export_workspace(&mut v, &zip, &CsvStyle { delimiter: b';', decimal: ',', headers: [""; 11], kinds: [""; 3] }).unwrap();
    let copy = tempfile::tempdir().unwrap();
    import_workspace(&zip, &copy.path().join("b")).unwrap();
    let mut b = open_workspace(&copy.path().join("b")).unwrap();
    load_workspace(&mut b).unwrap();
    assert_eq!(account_balances(&mut b).unwrap()[0].1, -5);
    assert_eq!(attachments(&mut b).unwrap().len(), 1);
    let again = edit_entry(&mut b, moved, expense(keep, 6)).unwrap();
    assert_eq!(delete_entry(&mut b, again).unwrap(), 3);
    assert!(attachments(&mut b).unwrap().is_empty());
}

fn blobs(workspace: &std::path::Path) -> usize {
    std::fs::read_dir(workspace.join("blobs")).unwrap().map(|d| std::fs::read_dir(d.unwrap().path()).unwrap().count()).sum()
}

#[test]
fn a_deleted_attachment_comes_back_with_an_older_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(&dir.path().join("t")).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let files: [(&str, &[u8]); 2] = [("rechnung.pdf", b"%PDF keep"), ("garantie.pdf", b"%PDF gone")];
    save(&mut workspace, TransactionDraft::Entry(expense(account, 1_000)), None, &files).unwrap();
    let on_it = attachments(&mut workspace).unwrap();
    let id = |name: &str| on_it.iter().find(|(a, _)| a.file_name == name).unwrap().0.id;
    let (keep, gone) = (id("rechnung.pdf"), id("garantie.pdf"));

    let before = save_version(&mut workspace, Reason::Manual).unwrap().unwrap();
    delete_attachment(&mut workspace, gone).unwrap();
    let left: Vec<_> = attachments(&mut workspace).unwrap().into_iter().map(|(r, present)| (r.id, present)).collect();
    assert_eq!(left, [(keep, true)]);
    assert_eq!(entries_of(&mut workspace, account).unwrap().len(), 1);
    assert_matches!(delete_attachment(&mut workspace, gone), Err(Error::NotFound(_)));
    save_version(&mut workspace, Reason::Manual).unwrap();
    assert_eq!(blobs(&dir.path().join("t")), 2, "a kept version names it");

    roll_back_to_version(&mut workspace, &before).unwrap();
    assert_eq!(attachments(&mut workspace).unwrap().len(), 2);
    assert_eq!(check_workspace(&mut workspace).unwrap(), vec![], "both attachments are intact");
}

#[test]
fn full_check_runs_beside_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = create_workspace(dir.path()).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let (done, result) = std::sync::mpsc::channel();
    let run = jobs::FullCheckRun::start(&workspace, move |r| done.send(r).unwrap()).unwrap();
    // The workspace goes on writing while the check reads its own snapshot.
    create_entry(&mut workspace, expense(account, 1_000)).unwrap();
    let check = result.recv_timeout(std::time::Duration::from_secs(30)).unwrap().unwrap();
    drop(run);
    assert!(full_check_notices(check).is_empty());

    // Closing drops a running check: it is interrupted and its thread joined.
    let run = jobs::FullCheckRun::start(&workspace, |_| {}).unwrap();
    drop(run);
    close_workspace(&mut workspace);
    assert_matches!(jobs::FullCheckRun::start(&workspace, |_| {}), Err(Error::Closed));
}

#[test]
fn a_split_survives_storage_cancel_merge_delete_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    let account = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let food = create_category(&mut v, "Food", None, Default::default()).unwrap();
    let home = create_category(&mut v, "Home", None, Default::default()).unwrap();
    let part = |category_id, amount_cents| Split { category_id, amount_cents };
    let split = |splits| EntryDraft { splits, ..expense(account, 8_000) };
    let wrong = split(vec![part(Some(food), 5_000), part(None, 2_000)]);
    assert_matches!(create_entry(&mut v, wrong), Err(Error::Domain(DomainError::InvalidSplit)));
    let id = create_entry(&mut v, split(vec![part(Some(food), 5_000), part(Some(home), 2_000), part(None, 1_000)])).unwrap();
    let parts = |v: &mut Workspace, id| {
        let found = entries_of(v, account).unwrap().into_iter().find(|(e, _)| e.id == id).unwrap().0;
        found.splits.iter().map(|p| (p.category_id, p.amount_cents)).collect::<Vec<_>>()
    };
    let recorded = vec![(Some(food), -5_000), (Some(home), -2_000), (None, -1_000)];
    assert_eq!(parts(&mut v, id), recorded);
    // A list longer than the split entry alone.
    for _ in 0..20 {
        create_entry(&mut v, EntryDraft { date: date!(2026 - 11 - 01), ..expense(account, 1) }).unwrap();
    }
    let all = ListFilter::default();
    let listed = transaction_page(&mut v, &all, date!(2026 - 11 - 30), 0, 100).unwrap();
    let split = listed.iter().find(|r| r.entry.id == id).unwrap();
    assert_eq!(split.entry.splits.len(), 3, "the list read carries the parts");

    let reversed = cancel_entry(&mut v, id).unwrap();
    assert_eq!(parts(&mut v, reversed), [(Some(food), 5_000), (Some(home), 2_000), (None, 1_000)]);

    // Undoing a merge moves back only the part that came over, not the one that was there.
    let undo = run_command(&mut v, &Command::Merge { from: food, into: home }).unwrap();
    assert_eq!(parts(&mut v, id), [(Some(home), -5_000), (Some(home), -2_000), (None, -1_000)]);
    run_command(&mut v, &undo).unwrap();
    assert_eq!(parts(&mut v, id), recorded);

    let zip = dir.path().join("export.zip");
    export_workspace(&mut v, &zip, &CsvStyle { delimiter: b';', decimal: ',', headers: [""; 11], kinds: [""; 3] }).unwrap();
    import_workspace(&zip, &dir.path().join("b")).unwrap();
    let mut restored = open_workspace(&dir.path().join("b")).unwrap();
    load_workspace(&mut restored).unwrap();
    assert_eq!(parts(&mut restored, id), recorded);

    delete_category(&mut v, food).unwrap();
    assert!(version_list(&v).unwrap().iter().any(|x| x.reason == Reason::CategoryDelete), "a safety version first");
    assert_eq!(parts(&mut v, id), [(None, -5_000), (Some(home), -2_000), (None, -1_000)]);
    assert_eq!(delete_entry(&mut v, id).unwrap(), 2);
    delete_account(&mut restored, account).unwrap();
    assert!(transaction_days(&mut restored, &all).unwrap().is_empty());
}

#[test]
fn the_list_shows_the_newest_versions_filtered_and_adds_them_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let spar = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
    let food = create_category(&mut v, "Lebensmittel", None, Default::default()).unwrap();
    let bakery = create_category(&mut v, "Bäckerei", Some(food), Default::default()).unwrap();
    let home = create_category(&mut v, "Wohnen", None, Default::default()).unwrap();
    let on = |day: u8, cents, text: &str, category_id| EntryDraft {
        date: date!(2026 - 11 - 01).replace_day(day).unwrap(),
        description: text.into(),
        category_id,
        ..expense(giro, cents)
    };
    let pdf = dir.path().join("bon.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let bread = create_with(&mut v, on(1, 450, "Brot", Some(bakery)), "bon.pdf", b"%PDF").unwrap();
    // Edited: only the new version is listed, and the attachment moved to it.
    let bread = edit_entry(&mut v, bread, on(1, 500, "Brot und Kuchen", Some(bakery))).unwrap();
    // Reversed: the original and the reversal both stay and add up to nothing.
    let wrong = create_entry(&mut v, on(2, 9_999, "Irrtum", None)).unwrap();
    let reversal = cancel_entry(&mut v, wrong).unwrap();
    let part = |category_id, amount_cents| Split { category_id, amount_cents };
    let split =
        EntryDraft { splits: vec![part(Some(food), 3_000), part(Some(home), 1_000), part(None, 500)], ..on(3, 4_500, "Markt", None) };
    let split = create_entry(&mut v, split).unwrap();
    let moved = TransferDraft {
        from_account_id: giro,
        to_account_id: spar,
        date: date!(2026 - 11 - 03),
        amount_cents: 20_000,
        received_cents: None,
        description: "Rücklage".into(),
    };
    create_transfer(&mut v, moved).unwrap();
    create_entry(&mut v, EntryDraft { kind: EntryKind::Income, ..on(4, 100_000, "Gehalt", None) }).unwrap();

    // The overview's figures by category add up to the list's: parts one by one, an edit once, a
    // reversal netted, no transfers; each currency on its own.
    let usd = Currency::try_from("USD".to_owned()).unwrap();
    let abroad = create_account(&mut v, "Abroad", AccountKind::Checking, usd, 0, None).unwrap();
    create_entry(&mut v, EntryDraft { account_id: abroad, ..on(5, 300, "Coffee", Some(food)) }).unwrap();
    let spent = category_spending(&mut v, date!(2026 - 11 - 01), date!(2026 - 11 - 30)).unwrap();
    let of = |category, currency| spent.iter().find(|s| s.category == category && s.currency == currency).map(|s| s.cents);
    assert_eq!((of(Some(bakery), Currency::EUR), of(Some(food), Currency::EUR)), (Some(-500), Some(-3_000)));
    assert_eq!((of(Some(home), Currency::EUR), of(None, Currency::EUR), of(Some(food), usd)), (Some(-1_000), Some(-500), Some(-300)));
    assert_eq!(spent.iter().filter(|s| s.currency == Currency::EUR).map(|s| s.cents).sum::<i64>(), -5_000);
    assert!(category_spending(&mut v, date!(2026 - 12 - 01), date!(2026 - 12 - 31)).unwrap().is_empty());
    // Counts for the categories page: a split once, an edit once, a sub-category also under its parent.
    let counts = category_counts(&mut v).unwrap();
    let of = |id| counts.iter().find(|c| c.category == id).map(|c| (c.own, c.with_subs));
    assert_eq!((of(bakery), of(food), of(home)), (Some((1, 1)), Some((2, 3)), Some((1, 1))));
    delete_account(&mut v, abroad).unwrap();

    let mut rows = |filter: &ListFilter| {
        let days = transaction_days(&mut v, filter).unwrap();
        let rows = transaction_page(&mut v, filter, date!(2030 - 01 - 01), 0, 100).unwrap();
        // The largest are the expenses among these that stand, biggest first.
        let mut spent: Vec<i64> = (rows.iter())
            .filter(|r| r.entry.kind == EntryKind::Expense && r.entry.cancels.is_none() && r.cancelled_by.is_none())
            .map(|r| r.entry.amount_cents)
            .collect();
        spent.sort_unstable();
        spent.truncate(2);
        let largest = folio_workflow::largest_expenses(&mut v, filter, 2).unwrap();
        assert_eq!(largest.iter().map(|r| r.entry.amount_cents).collect::<Vec<_>>(), spent);
        assert_eq!(days.iter().map(|d| d.count).sum::<usize>(), rows.len(), "days and rows agree");
        // Page by page from each day gives the same rows.
        let mut paged = Vec::new();
        for d in &days {
            for skip in (0..d.count).step_by(2) {
                paged.extend(transaction_page(&mut v, filter, d.date, skip, 2.min(d.count - skip)).unwrap());
            }
        }
        assert_eq!(paged, rows);
        let sum = |f: fn(&DaySum) -> i64| days.iter().map(f).sum::<i64>();
        (rows, sum(|d| d.income_cents), sum(|d| d.expense_cents))
    };
    let (all, income, expenses) = rows(&ListFilter::default());
    assert_eq!(all.len(), 7, "bread, mistake, reversal, split, two transfer rows, salary");
    assert_eq!((income, expenses), (100_000, -5_000), "transfers count as neither");
    assert!(all.windows(2).all(|w| (w[0].entry.date, w[0].entry.id) >= (w[1].entry.date, w[1].entry.id)), "newest first, a transfer twice");
    let row = |id| all.iter().find(|r| r.entry.id == id).unwrap();
    assert_eq!((row(bread).attachments, row(bread).entry.replaces.is_some()), (1, true));
    assert_eq!(row(wrong).cancelled_by, Some(reversal));
    assert_eq!(row(split).entry.splits.len(), 3);
    let others: Vec<_> =
        all.iter().filter(|r| r.entry.kind == EntryKind::Transfer).map(|r| (r.entry.account_id, r.other_account)).collect();
    assert!(others.contains(&(giro, Some(spar))) && others.contains(&(spar, Some(giro))), "{others:?}");

    let (one, ..) = rows(&ListFilter { account: Some(spar), ..ListFilter::default() });
    assert_eq!(one.len(), 1, "one account shows its side of the transfer");
    let (edges, ..) = rows(&ListFilter { from: Some(date!(2026 - 11 - 02)), to: Some(date!(2026 - 11 - 03)), ..ListFilter::default() });
    assert_eq!(edges.len(), 5, "both ends included");

    // A category counts its sub-categories, and of a split only the parts in it.
    let (found, _, expenses) = rows(&ListFilter { category: CategoryFilter::Only(food), ..ListFilter::default() });
    assert_eq!((found.len(), expenses), (2, -3_500));
    let (found, income, expenses) = rows(&ListFilter { category: CategoryFilter::None, ..ListFilter::default() });
    assert_eq!((found.len(), income, expenses), (4, 100_000, -500), "mistake, reversal, split, salary");

    let mut find = |text: &str| rows(&ListFilter { search: text.into(), ..ListFilter::default() }).0.len();
    assert_eq!(find("KUCHEN"), 1);
    assert_eq!(find("ku br"), 1, "short terms, any order");
    assert_eq!(find("brot irrtum"), 0);
    assert_eq!(find("Brot und"), 1, "the replaced version is not found");
    assert_eq!(find("bäckerei"), 1, "by the category's name");
    assert_eq!(find("lebensmittel"), 2, "parent names count, split parts too");
    assert_eq!(find("%"), 0, "no wildcards");

    // An edited transfer keeps one row per side, and deleting takes the moved attachment along.
    let half = all.iter().find(|r| r.entry.account_id == spar).unwrap().entry.id;
    let again = TransferDraft {
        from_account_id: giro,
        to_account_id: spar,
        date: date!(2026 - 11 - 03),
        amount_cents: 1,
        received_cents: None,
        description: String::new(),
    };
    save(&mut v, TransactionDraft::Transfer(again), Some(half), &[("bon.pdf", b"%PDF")]).unwrap();
    let side = transaction_page(&mut v, &ListFilter { account: Some(spar), ..ListFilter::default() }, date!(2030 - 01 - 01), 0, 9).unwrap();
    assert_eq!(side.iter().map(|r| (r.entry.amount_cents, r.attachments)).collect::<Vec<_>>(), [(1, 1)]);
    delete_entry(&mut v, bread).unwrap();
    assert_eq!(attachments(&mut v).unwrap().len(), 1);

    // Reversed, each of the four halves of a transfer still names the other account of its own pair.
    let live = transaction_page(&mut v, &ListFilter::default(), date!(2030 - 01 - 01), 0, 100).unwrap();
    cancel_entry(&mut v, live.iter().find(|r| r.entry.kind == EntryKind::Transfer).unwrap().entry.id).unwrap();
    for account in [None, Some(giro)] {
        let found = transaction_page(&mut v, &ListFilter { account, ..ListFilter::default() }, date!(2030 - 01 - 01), 0, 100).unwrap();
        let transfers: Vec<_> = found.iter().filter(|r| r.entry.kind == EntryKind::Transfer).collect();
        assert_eq!(transfers.len(), if account.is_some() { 2 } else { 4 });
        assert!(transfers.iter().all(|r| r.other_account == Some(if r.entry.account_id == giro { spar } else { giro })));
    }

    // A recorded payment names its recurring item, also once that is deleted.
    let day = date!(2026 - 11 - 20);
    let rent = Recurring {
        to_account_id: None,
        payee: Some("Landlord".into()),
        note: "Flat".into(),
        id: uuid::Uuid::now_v7(),
        account_id: giro,
        amount_cents: -90_000,
        interval: Interval::Monthly,
        start: day,
        end: None,
        category_id: None,
        description: "Miete".into(),
        settled_until: None,
        contract: None,
    };
    save_recurring(&mut v, rent.clone(), day).unwrap();
    assert_eq!(folio_workflow::recurring(&mut v).unwrap()[0], rent);
    let record = SaveTransaction {
        draft: TransactionDraft::Entry(due_draft(&rent, day)),
        editing: None,
        due: Some((rent.id, day)),
        add: vec![NewFile { name: "bon.pdf".into(), content: b"%PDF".to_vec() }],
        remove: Vec::new(),
    };
    let paid = save_transaction(&mut v, record).unwrap().entry;
    delete_recurring(&mut v, rent.id).unwrap();
    let rows = transaction_page(&mut v, &ListFilter::default(), day, 0, 1).unwrap();
    assert_eq!((rows[0].entry.id, rows[0].entry.recurring), (paid, Some(rent.id)));

    // The CSV holds what the filter lists.
    let csv = pdf.with_file_name("list.csv");
    let style = CsvStyle { delimiter: b';', decimal: ',', headers: ["h"; 11], kinds: ["in", "out", "move"] };
    let everything = export_transactions_csv(&mut v, &ListFilter::default(), &csv, &style).unwrap();
    assert_eq!(std::fs::read_to_string(&csv).unwrap().lines().count(), everything + 1);
    // A split counts with its parts in the category only.
    let only_home = ListFilter { category: CategoryFilter::Only(home), ..ListFilter::default() };
    let lines = export_transactions_csv(&mut v, &only_home, &csv, &style).unwrap();
    let text = std::fs::read_to_string(&csv).unwrap();
    assert!(lines > 0 && lines < everything && text.lines().skip(1).all(|l| l.split(';').nth(6) == Some("Wohnen")), "{text}");
    let nothing = ListFilter { search: "no such thing".into(), ..ListFilter::default() };
    assert_eq!(export_transactions_csv(&mut v, &nothing, &csv, &style).unwrap(), 0);

    // One transaction in detail: the row as listed, with its own attachments.
    let bon = attachments(&mut v).unwrap().into_iter().find(|(a, _)| a.entry_id == paid).unwrap().0.id;
    let detail = transaction_detail(&mut v, paid, None).unwrap().unwrap();
    assert_eq!(detail.row, transaction_page(&mut v, &ListFilter::default(), day, 0, 1).unwrap()[0]);
    assert_eq!(detail.attachments.iter().map(|(a, there)| (a.id, *there)).collect::<Vec<_>>(), [(bon, true)]);
    assert_eq!(transaction_detail(&mut v, uuid::Uuid::now_v7(), None).unwrap(), None);

    // A reversal can be taken back from either side, and redone; a transfer comes back whole.
    let moved = TransferDraft {
        from_account_id: giro,
        to_account_id: spar,
        date: day,
        amount_cents: 700,
        received_cents: None,
        description: String::new(),
    };
    create_transfer(&mut v, moved).unwrap();
    let spar_only = ListFilter { account: Some(spar), ..ListFilter::default() };
    let half = transaction_page(&mut v, &spar_only, day, 0, 1).unwrap()[0].entry.id;
    for id in [paid, half] {
        let before = transaction_page(&mut v, &ListFilter::default(), day, 0, 100).unwrap().len();
        let reversal = cancel_entry(&mut v, id).unwrap();
        assert!(transaction_detail(&mut v, id, None).unwrap().unwrap().row.cancelled_by.is_some());
        // The reversal's id first: redoing makes new ones.
        for from in [reversal, id] {
            let undo = uncancel_command(&mut v, from).unwrap();
            let redo = run_command(&mut v, &undo).unwrap();
            assert_eq!(transaction_page(&mut v, &ListFilter::default(), day, 0, 100).unwrap().len(), before);
            run_command(&mut v, &redo).unwrap();
        }
        let undo = uncancel_command(&mut v, id).unwrap();
        run_command(&mut v, &undo).unwrap();
        assert_eq!(transaction_detail(&mut v, id, None).unwrap().unwrap().row.cancelled_by, None);
    }
}

#[test]
fn sums_count_only_the_picked_accounts_and_categories() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let spar = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
    let food = create_category(&mut v, "Lebensmittel", None, Default::default()).unwrap();
    let bakery = create_category(&mut v, "Bäckerei", Some(food), Default::default()).unwrap();
    let home = create_category(&mut v, "Wohnen", None, Default::default()).unwrap();
    let day = date!(2026 - 11 - 03);
    let part = |category_id, amount_cents| Split { category_id, amount_cents };
    let splits = vec![part(Some(food), 3_000), part(Some(home), 1_000), part(None, 500)];
    create_entry(&mut v, EntryDraft { date: day, splits, ..expense(giro, 4_500) }).unwrap();
    create_entry(&mut v, EntryDraft { date: day, category_id: Some(bakery), ..expense(giro, 200) }).unwrap();
    let moved = TransferDraft {
        from_account_id: giro,
        to_account_id: spar,
        date: day,
        amount_cents: 20_000,
        received_cents: None,
        description: "Rücklage".into(),
    };
    create_transfer(&mut v, moved).unwrap();

    let mut sums = |filter: ListFilter| {
        let days = transaction_days(&mut v, &filter).unwrap();
        let by_category = category_expenses(&mut v, &filter).unwrap();
        let of = |id| by_category.iter().find(|s| s.category == id).map(|s| s.cents);
        let total = days.iter().fold((0, 0, 0), |t, d| (t.0 + d.count, t.1 + d.expense_cents, t.2 + d.transfer_cents));
        (total, [of(Some(food)), of(Some(bakery)), of(Some(home)), of(None)])
    };
    let any = ListFilter::default;
    assert_eq!(sums(any()), ((4, -4_700, 0), [Some(-3_000), Some(-200), Some(-1_000), Some(-500)]));
    // A transfer to an account not counted leaves the counted ones, and is no expense.
    assert_eq!(sums(ListFilter { accounts: vec![giro], ..any() }).0, (3, -4_700, -20_000));
    assert_eq!(sums(ListFilter { accounts: vec![spar], ..any() }), ((1, 0, 20_000), [None; 4]));
    // Leaving a category out takes its sub-categories and only its parts of a split.
    let without = sums(ListFilter { without: vec![food], ..any() });
    assert_eq!(without, ((3, -1_500, 0), [None, None, Some(-1_000), Some(-500)]));
    assert_eq!(sums(ListFilter { only: vec![food], ..any() }), ((2, -3_200, 0), [Some(-3_000), Some(-200), None, None]));
    // A category that is gone counts nothing.
    assert_eq!(sums(ListFilter { only: vec![uuid::Uuid::now_v7()], ..any() }), ((0, 0, 0), [None; 4]));
}

#[test]
fn each_workspace_keeps_its_own_overview_cards() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    let cards = vec![Card { card: 5, span: 6, hidden: true, ..Card::default() }];
    set_overview_cards(&mut v, &cards).unwrap();
    close_workspace(&mut v);
    load_workspace(&mut v).unwrap();
    assert_eq!(overview_cards(&v).unwrap(), cards);
    let other = create_workspace(&dir.path().join("b")).unwrap();
    assert!(overview_cards(&other).unwrap().is_empty(), "the standard arrangement");
}

#[test]
fn payees_net_reversals_and_merge_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("t")).unwrap();
    let a = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let pay = |v: &mut Workspace, who: &str, amount_cents, date| {
        let draft = EntryDraft {
            splits: Vec::new(),
            account_id: a,
            date,
            kind: EntryKind::Expense,
            amount_cents,
            description: "Card".into(),
            category_id: None,
            counterparty: Some(who.into()),
            counterparty_iban: None,
        };
        create_entry(v, draft).unwrap()
    };
    pay(&mut v, "Grocer", 1000, date!(2026 - 10 - 03));
    pay(&mut v, "grocer ", 2000, date!(2026 - 11 - 03));
    let wrong = pay(&mut v, "Grocer", 5000, date!(2026 - 10 - 10));
    run_command(&mut v, &Command::Cancel(wrong)).unwrap();
    pay(&mut v, "Landlord", 90_000, date!(2026 - 10 - 01));
    pay(&mut v, "Landlord", 90_000, date!(2026 - 09 - 30));
    let gone = pay(&mut v, "Reversed only", 700, date!(2026 - 10 - 05));
    run_command(&mut v, &Command::Cancel(gone)).unwrap();
    let found = top_payees(&mut v, Currency::EUR, date!(2026 - 10 - 01), date!(2026 - 11 - 30), None, 10).unwrap();
    let found: Vec<(&str, usize, i64)> = found.iter().map(|p| (p.name.as_str(), p.payments, p.cents)).collect();
    assert_eq!(found, [("Landlord", 1, -90_000), ("Grocer", 2, -3000)]);
}

#[test]
fn a_workspace_has_readable_private_files_and_survives_damage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let mut workspace = create_workspace(&root).unwrap();
    let account = create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let entry = create_with(&mut workspace, expense(account, 5), "bon.pdf", b"%PDF plain").unwrap();
    let version = save_version(&mut workspace, Reason::Manual).unwrap().unwrap();
    for file in [root.join("folio.db"), version.clone()] {
        assert!(std::fs::read(file).unwrap().starts_with(b"SQLite format 3"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            (mode(&root), mode(&root.join("folio.db")), mode(&root.join("folio.db-wal")), mode(&version)),
            (0o700, 0o600, 0o600, 0o600)
        );
    }
    drop(workspace);

    // It reopens, and going back works.
    let mut workspace = open_workspace(&root).unwrap();
    assert!(workspace.is_closed());
    load_workspace(&mut workspace).unwrap();
    assert_eq!(check_workspace(&mut workspace).unwrap(), vec![]);
    delete_entry(&mut workspace, entry).unwrap();
    roll_back_to_version(&mut workspace, &version).unwrap();
    assert_eq!(entries_of(&mut workspace, account).unwrap().len(), 1);
    drop(workspace);

    // A damaged database is seen as one, and a version brings it back.
    std::fs::write(root.join("folio.db"), vec![7; 32 * 1024]).unwrap();
    let mut workspace = open_workspace(&root).unwrap();
    assert_matches!(load_workspace(&mut workspace), Err(Error::DatabaseDamaged { version: Some(_), .. }));
    restore_version(&mut workspace, None).unwrap();
}

#[test]
fn saving_a_transaction_is_all_or_nothing_and_offers_undo_without_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(dir.path()).unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let day = date!(2026 - 11 - 23);
    let item = Recurring {
        to_account_id: None,
        id: uuid::Uuid::now_v7(),
        account_id: giro,
        amount_cents: -500,
        interval: Interval::Monthly,
        start: day,
        end: None,
        category_id: None,
        description: "Gym".into(),
        payee: None,
        note: String::new(),
        settled_until: None,
        contract: None,
    };
    save_recurring(&mut v, item.clone(), day).unwrap();
    let save = |due: bool, file: Option<&str>| SaveTransaction {
        draft: TransactionDraft::Entry(expense(giro, 500)),
        editing: None,
        due: due.then_some((item.id, day)),
        add: file.map(|name| NewFile { name: name.into(), content: b"%PDF".to_vec() }).into_iter().collect(),
        remove: Vec::new(),
    };
    let until = |v: &mut Workspace| recurring(v).unwrap()[0].settled_until;
    let balance = |v: &mut Workspace| account_balances(v).unwrap()[0].1;

    let refused = save_transaction(&mut v, save(true, Some("x.exe")));
    assert!(matches!(refused, Err(Error::UnsupportedAttachment(AttachmentRefusal::Type))));
    assert_eq!((until(&mut v), balance(&mut v)), (None, 0));

    let undo = save_transaction(&mut v, save(true, None)).unwrap().undo.unwrap();
    assert_eq!((until(&mut v), balance(&mut v)), (Some(day), -500));
    run_command(&mut v, &undo).unwrap();
    assert_eq!((until(&mut v), balance(&mut v)), (None, 0));

    let saved = save_transaction(&mut v, save(true, Some("bill.pdf"))).unwrap();
    assert!(saved.undo.is_none());
    assert_eq!(attachments(&mut v).unwrap()[0].0.entry_id, saved.entry);
}

#[test]
fn going_back_keeps_the_backup_settings() {
    let dir = tempfile::tempdir().unwrap();
    let usb = dir.path().join("usb");
    std::fs::create_dir(&usb).unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    let old = save_version(&mut v, Reason::Manual).unwrap().unwrap();
    set_backup_mirror(&mut v, Some(&usb)).unwrap();
    assert!(roll_back_to_version(&mut v, &old).unwrap().is_empty());
    assert_eq!(backup_mirror(&v).unwrap(), Some(usb.clone()));

    // A lost database has no settings to read: the user is told.
    drop(v);
    std::fs::remove_file(dir.path().join("a/folio.db")).unwrap();
    let mut v = open_workspace(&dir.path().join("a")).unwrap();
    assert_eq!(restore_version(&mut v, Some(&old)).unwrap(), [Notice::BackupSettingsLost]);
}

#[test]
fn a_new_workspace_needs_an_empty_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("versions")).unwrap();
    assert_matches!(create_workspace(dir.path()), Err(Error::AlreadyExists(_)));
}

#[test]
fn a_damaged_backup_fails_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let usb = dir.path().join("usb");
    std::fs::create_dir(&usb).unwrap();
    let mut v = create_workspace(&dir.path().join("a")).unwrap();
    set_backup_mirror(&mut v, Some(&usb)).unwrap();
    save_version(&mut v, Reason::Manual).unwrap();
    let folder = std::fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path();
    check_source(&folder).unwrap();
    for file in std::fs::read_dir(folder.join("snapshots")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|e| e == "db") {
            std::fs::write(path, b"torn").unwrap();
        }
    }
    assert_matches!(check_source(&folder), Err(Error::NoValidVersion));
}

#[test]
fn a_safety_version_is_written_when_nothing_changed() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(dir.path()).unwrap();
    let account = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    close_workspace(&mut v);
    // Writes the version the last session ended without; nothing changes after it.
    load_workspace(&mut v).unwrap();
    delete_account(&mut v, account).unwrap();
    assert_eq!(version_list(&v).unwrap()[0].reason, Reason::AccountDelete);
}

#[test]
fn an_imported_row_moved_to_another_account_is_found_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("t")).unwrap();
    let wrong = create_account(&mut v, "Wrong", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let right = create_account(&mut v, "Right", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let mut profile = folio_core::BankProfile::new("Bank");
    profile.columns = folio_core::Columns { date: 0, amount: 1, description: vec![2], ..Default::default() };
    let id = profile.id;
    save_bank_profile(&mut v, profile, Vec::new()).unwrap();
    let file = b"Date;Amount;Text\n23.11.2026;-5,00;Miete\n";
    let preview = preview_import(&mut v, wrong, id, file).unwrap();
    import_statement(&mut v, wrong, id, &preview).unwrap();
    let entry = entries_of(&mut v, wrong).unwrap()[0].0.id;
    edit_entry(&mut v, entry, expense(right, 500)).unwrap();
    let later = b"Date;Amount;Text\n23.11.2026;-5,00;Miete\n24.11.2026;-1,00;Brot\n";
    let preview = preview_import(&mut v, right, id, later).unwrap();
    assert_eq!(preview.rows.iter().map(|r| r.duplicate).collect::<Vec<_>>(), [true, false]);
}

#[test]
fn an_import_whose_transactions_are_gone_can_be_undone_and_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("t")).unwrap();
    let wrong = create_account(&mut v, "Wrong", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let right = create_account(&mut v, "Right", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let mut profile = folio_core::BankProfile::new("Bank");
    profile.columns = folio_core::Columns { date: 0, amount: 1, description: vec![2], ..Default::default() };
    let id = profile.id;
    save_bank_profile(&mut v, profile, Vec::new()).unwrap();
    let file = b"Date;Amount;Text\n23.11.2026;-5,00;Miete\n";
    let preview = preview_import(&mut v, wrong, id, file).unwrap();
    import_statement(&mut v, wrong, id, &preview).unwrap();
    delete_account(&mut v, wrong).unwrap();
    let run = import_history(&mut v).unwrap()[0].clone();
    assert_eq!(run.live, 0);
    assert_eq!(roll_back_import(&mut v, run.id).unwrap(), 0);
    let preview = preview_import(&mut v, right, id, file).unwrap();
    assert_eq!(import_statement(&mut v, right, id, &preview).unwrap(), 1);
}

#[test]
fn errors_keep_their_meaning_and_say_it() {
    use folio_core::ports::RepoError;
    let path = std::path::PathBuf::from("x");
    let id = uuid::Uuid::nil();
    let all: [Error; 17] = [
        RepoError::Closed.into(),
        RepoError::FileChanged.into(),
        RepoError::Conflict("name".into()).into(),
        folio_storage::Error::Link(path.clone()).into(),
        folio_storage::Error::Repo(RepoError::Closed).into(),
        folio_storage::Error::Damaged("page".into()).into(),
        std::io::Error::other("disk").into(),
        DomainError::EmptyName.into(),
        Error::AlreadyOpen,
        Error::NotAWorkspace(path.clone()),
        Error::AlreadyExists(path.clone()),
        Error::NoValidVersion,
        Error::NotFound(id),
        Error::AlreadyCancelled(id),
        Error::AlreadyImported,
        Error::Panicked,
        Error::MirrorUnavailable(path),
    ];
    assert_matches!(all[0], Error::Closed);
    assert_matches!(all[1], Error::FileChanged);
    assert_matches!(all[2], Error::Repo(_));
    assert_matches!(all[3], Error::LinkFound(_));
    assert_matches!(all[4], Error::Closed);
    assert_matches!(all[5], Error::Storage(_));
    assert!(all.iter().all(|e| !e.to_string().is_empty()));
    let new = NewFile { name: "a.pdf".into(), content: b"secret".to_vec() };
    assert!(!format!("{new:?}").contains("secret"));
}

#[test]
fn sums_over_accounts_are_in_the_main_currency() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("w")).unwrap();
    let usd: Currency = "USD".parse().unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let dollars = create_account(&mut v, "Dollars", AccountKind::Checking, usd, 0, None).unwrap();
    // Two dollars to the euro from November on.
    save_downloaded_rates(&mut v, &[(usd, date!(2026 - 11 - 01), 200_000_000)]).unwrap();
    for (account, day) in [(giro, date!(2026 - 11 - 05)), (dollars, date!(2026 - 11 - 05)), (dollars, date!(2026 - 10 - 05))] {
        let draft = EntryDraft { date: day, ..expense(account, 1_000) };
        create_entry(&mut v, draft).unwrap();
    }
    let sums = |v: &mut Workspace, filter: &ListFilter| {
        transaction_days(v, filter).unwrap().iter().map(|d| (d.date, d.currency, d.expense_cents, d.count)).collect::<Vec<_>>()
    };
    // Before the first rate the dollars stay dollars.
    let all = [(date!(2026 - 11 - 05), Currency::EUR, -1_500, 2), (date!(2026 - 10 - 05), usd, -1_000, 1)];
    assert_eq!(sums(&mut v, &ListFilter::default()), all);
    // One account keeps its own currency.
    let one = ListFilter { account: Some(dollars), ..ListFilter::default() };
    assert_eq!(sums(&mut v, &one)[0].2, -1_000);
    let spent = category_expenses(&mut v, &ListFilter::default()).unwrap();
    let spent: Vec<_> = spent.iter().map(|s| (s.currency, s.cents)).collect();
    assert_eq!(spent, [(Currency::EUR, -1_500), (usd, -1_000)]);
    // The same payee in both currencies is one, with what has a rate.
    let top = top_payees(&mut v, Currency::EUR, date!(2026 - 10 - 01), date!(2026 - 11 - 30), None, 3).unwrap();
    assert_eq!(top.iter().map(|p| p.cents).collect::<Vec<_>>(), [-1_500]);
}

#[test]
fn a_transfer_between_currencies_takes_both_amounts() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("w")).unwrap();
    let usd: Currency = "USD".parse().unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let dollars = create_account(&mut v, "Dollars", AccountKind::Checking, usd, 0, None).unwrap();
    let draft = |received_cents| TransferDraft {
        from_account_id: giro,
        to_account_id: dollars,
        date: date!(2026 - 11 - 05),
        amount_cents: 1_000,
        received_cents,
        description: "Travel money".into(),
    };
    create_transfer(&mut v, draft(None)).unwrap_err();
    create_transfer(&mut v, draft(Some(1_080))).unwrap();
    let balances: Vec<_> = account_balances(&mut v).unwrap().iter().map(|(a, b)| (a.currency, *b)).collect();
    assert!(balances.contains(&(Currency::EUR, -1_000)) && balances.contains(&(usd, 1_080)), "{balances:?}");
    let lines = transaction_lines(&mut v, &ListFilter::default()).unwrap();
    let mut sides: Vec<_> = lines.iter().map(|(p, ..)| (p.currency, p.amount_cents)).collect();
    sides.sort_by_key(|(_, cents)| *cents);
    assert_eq!(sides, [(Currency::EUR, -1_000), (usd, 1_080)]);
    // The lines in two currencies are no damage.
    let (done, result) = std::sync::mpsc::channel();
    let run = jobs::FullCheckRun::start(&v, move |r| done.send(r).unwrap()).unwrap();
    let check = result.recv_timeout(std::time::Duration::from_secs(30)).unwrap().unwrap();
    drop(run);
    assert_eq!(full_check_notices(check), []);
    // And the export brings them into a new workspace.
    let zip = dir.path().join("e.zip");
    export_workspace(&mut v, &zip, &CsvStyle { delimiter: b';', decimal: ',', headers: [""; 11], kinds: [""; 3] }).unwrap();
    import_workspace(&zip, &dir.path().join("b")).unwrap();
    let mut b = open_workspace(&dir.path().join("b")).unwrap();
    load_workspace(&mut b).unwrap();
    let mut again: Vec<_> = account_balances(&mut b).unwrap().iter().map(|(a, b)| (a.currency, *b)).collect();
    again.sort_by_key(|(_, cents)| *cents);
    assert_eq!(again, [(Currency::EUR, -1_000), (usd, 1_080)]);
    assert_eq!(transaction_days(&mut v, &ListFilter::default()).unwrap().iter().map(|d| d.count).sum::<usize>(), 2);
}

#[test]
fn todays_balance_sets_the_opening_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("w")).unwrap();
    let account = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    create_entry(&mut v, expense(account, 1_000)).unwrap();
    set_balance(&mut v, account, 50_000, date!(2099 - 01 - 01)).unwrap();
    let (found, balance) = account_balances(&mut v).unwrap().remove(0);
    assert_eq!((found.opening_balance_cents, balance), (51_000, 50_000));
}

#[test]
fn a_correction_reaches_the_payees_other_transactions_and_can_be_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("w")).unwrap();
    let account = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let food = create_category(&mut v, "Food", None, Default::default()).unwrap();
    let home = create_category(&mut v, "Home", None, Default::default()).unwrap();
    let paid = |payee: &str, category_id| EntryDraft { counterparty: Some(payee.into()), category_id, ..expense(account, 100) };
    create_entry(&mut v, paid("Rewe", Some(home))).unwrap();
    create_entry(&mut v, paid("REWE", None)).unwrap();
    // Filed elsewhere on purpose, and another payee.
    create_entry(&mut v, paid("Rewe", Some(food))).unwrap();
    create_entry(&mut v, paid("Rewe Reisen", Some(home))).unwrap();
    let ids = same_payee(&mut v, "Rewe", EntryKind::Expense, Some(home)).unwrap();
    assert_eq!(ids.len(), 2);
    let filed = |v: &mut Workspace| {
        let filter = ListFilter { category: CategoryFilter::Only(food), ..ListFilter::default() };
        let rows = transaction_page(v, &filter, time::Date::MAX, 0, 100).unwrap();
        (rows.iter().filter(|r| r.cancelled_by.is_none() && r.entry.cancels.is_none()).count(), global_rules(v).unwrap().len())
    };
    let rule = Some(Box::new(payee_rule("Rewe", EntryKind::Expense, food)));
    let undo = run_command(&mut v, &Command::Recategorise { ids, category: food, rule }).unwrap();
    assert_eq!(filed(&mut v), (3, 1));
    let redo = run_command(&mut v, &undo).unwrap();
    assert_eq!(filed(&mut v), (1, 0));
    assert_eq!(entries_of(&mut v, account).unwrap().len(), 4, "no version or reversal stays");
    run_command(&mut v, &redo).unwrap();
    assert_eq!(filed(&mut v), (3, 1));
}

#[test]
fn records_that_stop_are_behind_and_usual_spending_fills_the_gap() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = create_workspace(&dir.path().join("w")).unwrap();
    let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let spend = |v: &mut Workspace, date, amount_cents| {
        let draft = EntryDraft {
            splits: Vec::new(),
            account_id: giro,
            date,
            kind: EntryKind::Expense,
            amount_cents,
            counterparty: None,
            description: "x".into(),
            category_id: None,
            counterparty_iban: None,
        };
        create_entry(v, draft).unwrap();
    };
    spend(&mut v, date!(2026 - 10 - 05), 31_000);
    spend(&mut v, date!(2026 - 11 - 10), 31_000);
    assert_eq!(records_behind(&mut v, date!(2026 - 11 - 17)).unwrap(), None, "a week is not behind");
    let behind = records_behind(&mut v, date!(2026 - 11 - 20)).unwrap().unwrap();
    assert_eq!(behind.accounts, [("Giro".to_owned(), date!(2026 - 11 - 10))]);
    // 20 of November's 30 days are open, of a usual 310.
    assert_eq!(behind.missing, Some(20_666));
    assert_eq!(records_behind(&mut v, date!(2027 - 06 - 01)).unwrap(), None, "left alone for long");
}

#[test]
fn the_largest_expenses_are_compared_in_the_main_currency() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = folio_workflow::create_workspace(&dir.path().join("v")).unwrap();
    let yen: Currency = "JPY".parse().unwrap();
    let chf: Currency = "CHF".parse().unwrap();
    let day = date!(2026 - 11 - 05);
    let mut spend = |name: &str, currency, cents| {
        let account = create_account(&mut v, name, AccountKind::Checking, currency, 0, None).unwrap();
        let draft = EntryDraft {
            account_id: account,
            date: day,
            kind: EntryKind::Expense,
            amount_cents: cents,
            description: name.into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
            splits: Vec::new(),
        };
        folio_workflow::save_transaction(
            &mut v,
            folio_workflow::SaveTransaction {
                draft: folio_workflow::TransactionDraft::Entry(draft),
                editing: None,
                due: None,
                add: Vec::new(),
                remove: Vec::new(),
            },
        )
        .unwrap();
        account
    };
    spend("Euro", Currency::EUR, 2_500);
    spend("Lunch", yen, 3_000);
    let unrated = spend("Francs", chf, 900_000);
    folio_workflow::set_main_currency(&mut v, Currency::EUR).unwrap();
    // 160 yen for a euro: the lunch is 18.75.
    folio_workflow::save_downloaded_rates(&mut v, &[(yen, day, 16_000_000_000)]).unwrap();
    let mut names = |account, take| {
        let filter = ListFilter { account, ..ListFilter::default() };
        let rows = folio_workflow::largest_expenses(&mut v, &filter, take).unwrap();
        rows.into_iter().map(|r| r.entry.description).collect::<Vec<_>>()
    };
    assert_eq!(names(None, 3), ["Euro", "Lunch", "Francs"], "without a rate last");
    assert_eq!(names(None, 1), ["Euro"]);
    assert_eq!(names(Some(unrated), 3), ["Francs"]);
}
