// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Storage integration tests against real workspace files in a temp directory.

use std::assert_matches;
use std::fs;

use folio_core::ledger::{new_entry, reversal};
use folio_core::ports::{
    AccountRepository, AttachmentRepository, BudgetRepository, CategoryRepository, EntryRepository, GoalRepository, ImportRepository,
    RecurringRepository, RepoError, UnitOfWork,
};
use folio_core::{
    Account, AccountKind, Attachment, BankProfile, Budget, Category, Contract, Currency, Entry, EntryDraft, EntryKind, GoalSource,
    ImportRule, ImportRun, Interval, NoticeUnit, Posting, Recurring, RuleField, RuleOperator, SavingsGoal,
};
use rusqlite::OpenFlags;
use time::macros::date;
use uuid::Uuid;

use crate::schema::MIGRATIONS;
use crate::version::{self, Reason};
use crate::{AttachmentIssue, Db, Error, Layout, Selection, blob};

fn setup() -> (tempfile::TempDir, Layout) {
    let dir = tempfile::tempdir().unwrap();
    let layout = Layout::new(dir.path());
    layout.create_dirs().unwrap();
    (dir, layout)
}

/// The same entry again, as its own.
fn twin(e: &Entry) -> Entry {
    let id = Uuid::now_v7();
    Entry { id, thread: id, ..e.clone() }
}

fn seed(db: &mut Db) -> (Account, Entry) {
    let account = Account::new("Giro", AccountKind::Checking, Currency::EUR, 10_000).unwrap();
    let draft = EntryDraft {
        splits: Vec::new(),
        account_id: account.id,
        date: date!(2026 - 11 - 23),
        kind: EntryKind::Expense,
        amount_cents: 250,
        description: "Kaffee".into(),
        category_id: None,
        counterparty: Some("Café".into()),
        counterparty_iban: None,
    };
    let entry = new_entry(&account, None, draft).unwrap();
    db.transaction(|tx| {
        tx.insert_account(&account)?;
        tx.insert_entry(&entry)
    })
    .unwrap();
    (account, entry)
}

fn postings(db: &mut Db, account: &Account) -> Vec<Posting> {
    let entries = db.transaction(|tx| tx.all_entries()).unwrap();
    entries.iter().flat_map(Entry::postings).filter(|p| p.account_id == account.id).collect()
}

fn count(db: &mut Db, account: &Account) -> usize {
    postings(db, account).len()
}

#[test]
fn create_then_reopen_keeps_data_and_pragmas() {
    let (_dir, layout) = setup();
    let (account, entry) = {
        let mut db = Db::create(&layout).unwrap();
        seed(&mut db)
    };
    let mut db = Db::open(&layout).unwrap();
    assert_eq!(db.transaction(|tx| tx.entry(entry.id)).unwrap(), Some(entry));
    assert_eq!(db.transaction(|tx| tx.account(account.id)).unwrap(), Some(account));
    let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    let fks: i64 = db.conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
    assert_eq!((mode.as_str(), fks), ("wal", 1));
    assert!(Db::create(&layout).is_err(), "create must not overwrite");
}

#[test]
fn every_entry_is_read_with_its_own_lines_in_order() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, first) = seed(&mut db);
    let mut second = twin(&first);
    second.lines.reverse();
    db.transaction(|tx| tx.insert_entry(&second)).unwrap();
    let all = db.transaction(|tx| tx.all_entries()).unwrap();
    assert_eq!(all, [first.clone(), second.clone()]);
    assert_ne!(all[0].lines, all[1].lines);
}

#[test]
fn entries_are_immutable_and_cancelled_at_most_once() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, entry) = seed(&mut db);
    for sql in ["UPDATE line SET value = 1", "UPDATE line SET quantity = 1", "UPDATE line SET import_key = 'x'"] {
        assert!(db.conn.execute(sql, []).is_err(), "{sql}");
    }
    assert!(db.conn.execute("UPDATE entry SET description = 'x'", []).is_err());

    let reversed = reversal(&entry).unwrap();
    db.transaction(|tx| tx.insert_entry(&reversed)).unwrap();
    assert_eq!(db.transaction(|tx| tx.cancelled_by(entry.id)).unwrap(), Some(reversed.id));
    let second = reversal(&entry).unwrap();
    assert_matches!(db.transaction(|tx| tx.insert_entry(&second)), Err(RepoError::Conflict(_)));
}

#[test]
fn import_hash_is_not_unique() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (account, entry) = seed(&mut db);
    // Two identical coffees on the same day are legitimate.
    for _ in 0..2 {
        let mut again = twin(&entry);
        again.lines[0].import_key = Some("same".into());
        db.transaction(|tx| tx.insert_entry(&again)).unwrap();
    }
    assert_eq!(count(&mut db, &account), 3);
}

#[test]
fn a_typed_rate_beats_a_downloaded_one() {
    use folio_core::ports::RateRepository;
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let rate = |per_eur, by_hand| folio_core::Rate { currency: "USD".parse().unwrap(), date: date!(2026 - 11 - 23), per_eur, by_hand };
    for (saved, kept) in [(rate(1, false), 1), (rate(2, false), 2), (rate(3, true), 3), (rate(4, false), 3), (rate(5, true), 5)] {
        db.transaction(|tx| tx.save_rate(&saved)).unwrap();
        assert_eq!(db.transaction(|tx| tx.rates()).unwrap()[0].per_eur, kept);
    }
}

#[test]
fn failed_transaction_rolls_back() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (account, entry) = seed(&mut db);
    let twin = twin(&entry);
    let result: Result<(), RepoError> = db.transaction(|tx| {
        tx.insert_entry(&twin)?;
        Err(RepoError::Conflict("abort".into()))
    });
    assert!(result.is_err());
    assert_eq!(count(&mut db, &account), 1);
}

#[test]
fn the_full_check_runs_beside_the_writer() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    seed(&mut db);
    let checker = Db::checker(&layout).unwrap();
    assert_eq!(checker.run().unwrap(), None);
    seed(&mut db);
    assert_eq!(checker.run().unwrap(), None);
}

#[test]
fn migration_writes_a_version_first() {
    let (_dir, layout) = setup();
    let n = MIGRATIONS.len() as i64;
    let account = {
        let mut db = Db::create(&layout).unwrap();
        assert_eq!(db.schema_version().unwrap(), n);
        seed(&mut db).0
    };
    let next = [MIGRATIONS, &["CREATE TABLE extra (id TEXT PRIMARY KEY) STRICT;"]].concat();
    let flags = OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE;
    let mut db = Db::open_with(&layout, flags, &next).unwrap();
    assert_eq!(db.schema_version().unwrap(), n + 1);
    assert_eq!(count(&mut db, &account), 1, "data survives the migration");

    let all = version::versions(&layout).unwrap();
    assert_eq!(all.iter().map(|v| v.reason).collect::<Vec<_>>(), [Reason::Migration]);
    version::verify_version(&all[0].path).unwrap();

    drop(db);
    assert_matches!(Db::open(&layout), Err(Error::SchemaTooNew { found, supported }) if (found, supported) == (n + 1, n));
}

#[test]
fn migrating_from_v0_5_keeps_the_regular_payments() {
    let (_dir, layout) = setup();
    let id = |n: u8| format!("x'{}'", format!("{n:02}").repeat(16));
    let old = crate::db::connect(layout.db(), OpenFlags::default()).unwrap();
    old.execute_batch(&format!(
        "PRAGMA page_size = 16384; {} {}
         INSERT INTO account
             VALUES ({a}, 'Giro', 'checking', 'EUR', 0, 0, NULL, NULL, NULL);
         INSERT INTO recurring VALUES ({r}, {a}, -1, 'monthly', 2461000, NULL, NULL, 'Rent', NULL, '', NULL);
         PRAGMA user_version = 2;",
        MIGRATIONS[0],
        MIGRATIONS[1],
        a = id(1),
        r = id(2),
    ))
    .unwrap();
    drop(old);
    let mut db = Db::open(&layout).unwrap();
    let kept = db.transaction(|tx| tx.recurring()).unwrap();
    assert_eq!((kept.len(), kept[0].description.as_str(), kept[0].to_account_id), (1, "Rent", None));
    assert_eq!(Db::checker(&layout).unwrap().run().unwrap(), None);
}

/// A workspace as v0.1.0 left it, filled in every table that names an account.
#[test]
fn migrating_from_v0_1_keeps_every_account_and_what_names_it() {
    let (_dir, layout) = setup();
    let id = |n: u8| format!("x'{}'", format!("{n:02}").repeat(16));
    let (bank, giro, card, run, cat) = (id(1), id(2), id(3), id(4), id(5));
    let old = crate::db::connect(layout.db(), OpenFlags::default()).unwrap();
    old.execute_batch(&format!(
        "PRAGMA page_size = 16384; {v1}
         INSERT INTO bank_profile VALUES ({bank}, 'Bank 1', ';', 'utf-8', ',', 'd.m.y', 1, '{{}}', 1);
         INSERT INTO account VALUES ({giro}, 'Giro', 'checking', 'EUR', 100, 0, {bank}, 'DE00');
         INSERT INTO account VALUES ({card}, 'Card', 'credit_card', 'EUR', -5, 1, NULL, NULL);
         INSERT INTO category VALUES ({cat}, 'Food', NULL, NULL, NULL, 0);
         INSERT INTO import_run VALUES ({run}, 'hash', {bank}, '2026-01-01T00:00:00Z', 1);
         INSERT INTO entry VALUES (1, {e}, {e}, 2461000, 'EUR', 'x', NULL, NULL, NULL, NULL, {run}, NULL);
         INSERT INTO line VALUES ({e}, 0, 2461000, 'EUR', {giro}, NULL, -7, -7, 'k');
         INSERT INTO line VALUES ({e}, 1, 2461000, 'EUR', NULL, {cat}, 7, 7, NULL);
         INSERT INTO recurring VALUES ({r}, {giro}, -1, 'monthly', 2461000, NULL, NULL, 'Rent', NULL, '', NULL);
         INSERT INTO savings_goal VALUES ({g}, 'Trip', 100, NULL, 2461000, {giro}, NULL);
         INSERT INTO import_rule VALUES ({i}, NULL, 0, 'description', 'contains', 'y', NULL, NULL, 'transfer', {card});
         PRAGMA user_version = 1;",
        v1 = MIGRATIONS[0],
        e = id(6),
        r = id(7),
        g = id(8),
        i = id(9),
    ))
    .unwrap();
    drop(old);

    let mut db = Db::open(&layout).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    let accounts = db.transaction(|tx| tx.accounts()).unwrap();
    assert_eq!(
        accounts.iter().map(|a| (a.name.as_str(), a.opening_balance_cents, a.archived)).collect::<Vec<_>>(),
        [("Card", -5, true), ("Giro", 100, false)]
    );
    let broken: i64 = db.conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
    assert_eq!(broken, 0);
    for table in ["line", "recurring", "savings_goal", "import_rule"] {
        let n: i64 = db.conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        assert!(n > 0, "{table}");
    }
    assert_eq!(Db::checker(&layout).unwrap().run().unwrap(), None);
    // The new kinds are taken, and the old version can still be gone back to.
    let loan = Account::new("Loan", AccountKind::Loan, Currency::EUR, -1).unwrap();
    db.transaction(|tx| tx.insert_account(&loan)).unwrap();
    let all = version::versions(&layout).unwrap();
    assert_eq!(all.iter().map(|v| v.reason).collect::<Vec<_>>(), [Reason::Migration]);
    version::verify_version(&all[0].path).unwrap();
}

#[test]
fn a_released_migration_never_changes() {
    // Add the hash of a migration when it is released; never change one.
    let released = [(0, "b32af6a5fb2990c527e0a3234da7603497c99f18c61d935e0ec853d18ecb01a0")];
    for (i, hash) in released {
        assert_eq!(folio_fs::sha256_hex(MIGRATIONS[i].as_bytes()), hash, "migration {i} is released");
    }
}

#[test]
fn a_blob_is_stored_once_and_checked_against_its_name() {
    let (_dir, layout) = setup();
    let name = blob::put(&layout, b"%PDF").unwrap();
    assert_eq!(blob::put(&layout, b"%PDF").unwrap(), name);
    assert_eq!(blob::get(&layout, &name).unwrap(), b"%PDF");
    let file = blob::path(&layout, &name).unwrap();
    fs::write(&file, b"changed").unwrap();
    assert_eq!(blob::get(&layout, &name), Err(AttachmentIssue::Damaged));
    blob::put(&layout, b"%PDF").unwrap();
    assert!(blob::get(&layout, &name).is_ok(), "a damaged blob is written again");
    fs::remove_file(&file).unwrap();
    assert_eq!(blob::get(&layout, &name), Err(AttachmentIssue::Missing));
    assert_eq!(blob::path(&layout, "../../etc"), None);
}

#[test]
fn a_damaged_blob_stays_out_of_the_backup_until_it_is_good_again() {
    let (tmp, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, entry) = seed(&mut db);
    let name = blob::put(&layout, b"%PDF").unwrap();
    let attachment = Attachment {
        id: Uuid::now_v7(),
        entry_id: entry.id,
        file_name: "a.pdf".into(),
        mime: "application/pdf".into(),
        size: 4,
        blob: name.clone(),
    };
    db.transaction(|tx| tx.insert_attachment(&attachment)).unwrap();
    let file = blob::path(&layout, &name).unwrap();
    let folder = tmp.path().join("usb");
    fs::create_dir(&folder).unwrap();
    fs::write(&file, b"torn").unwrap();
    db.back_up(&layout, &folder, Reason::Manual, 3).unwrap();
    assert!(!blob::exists(&Layout::new(&folder), &name));
    blob::put(&layout, b"%PDF").unwrap();
    db.back_up(&layout, &folder, Reason::Manual, 3).unwrap();
    assert_eq!(blob::get(&Layout::new(&folder), &name).unwrap(), b"%PDF");
}

#[test]
fn a_blob_goes_when_neither_the_database_nor_a_version_names_it() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, entry) = seed(&mut db);
    let attachment = Attachment {
        id: Uuid::now_v7(),
        entry_id: entry.id,
        file_name: "bon.pdf".into(),
        mime: "application/pdf".into(),
        size: 4,
        blob: blob::put(&layout, b"%PDF").unwrap(),
    };
    let stray = blob::put(&layout, b"no row names this").unwrap();
    db.transaction(|tx| tx.insert_attachment(&attachment)).unwrap();
    let left_over = blob::path(&layout, &stray).unwrap().with_file_name(".tmpAbC123");
    fs::write(&left_over, b"half a write").unwrap();
    db.save_version(&layout, Reason::Manual).unwrap();
    assert!(blob::exists(&layout, &attachment.blob) && !blob::exists(&layout, &stray));
    assert!(!left_over.exists(), "temp files of a crash go too");

    db.transaction(|tx| tx.delete_attachment(attachment.id)).unwrap();
    db.save_version(&layout, Reason::Manual).unwrap();
    assert!(blob::exists(&layout, &attachment.blob), "the older version names it");
    for v in version::versions(&layout).unwrap() {
        fs::remove_file(v.path).unwrap();
    }
    db.save_version(&layout, Reason::Manual).unwrap();
    assert!(!blob::exists(&layout, &attachment.blob));
}

#[test]
fn a_backup_of_a_newer_folio_or_with_a_lost_blob_is_refused() {
    let (dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, entry) = seed(&mut db);
    let name = blob::put(&layout, b"%PDF").unwrap();
    let attachment = Attachment {
        id: Uuid::now_v7(),
        entry_id: entry.id,
        file_name: "bon.pdf".into(),
        mime: "application/pdf".into(),
        size: 4,
        blob: name.clone(),
    };
    db.transaction(|tx| tx.insert_attachment(&attachment)).unwrap();
    let folder = dir.path().join("usb");
    let snapshot = db.back_up(&layout, &folder, Reason::Manual, 2).unwrap();
    let check = |db: &Db| db.check_snapshot(&snapshot);

    // A lost attachment is reported after the restore, it does not refuse it.
    fs::remove_file(blob::path(&layout, &name).unwrap()).unwrap();
    fs::remove_file(blob::path(&Layout::new(&folder), &name).unwrap()).unwrap();
    check(&db).unwrap();
    blob::put(&layout, b"%PDF").unwrap();

    let conn = crate::db::connect(&snapshot, Default::default()).unwrap();
    conn.execute_batch("PRAGMA user_version = 99;").unwrap();
    drop(conn);
    version::adopt(&snapshot).unwrap();
    assert!(check(&db).is_err(), "written by a newer Folio");
}

#[test]
fn versions_only_after_changes() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (_, entry) = seed(&mut db);
    let first = db.save_version(&layout, Reason::Auto).unwrap();
    assert!(first.is_some());
    assert_eq!(db.save_version(&layout, Reason::Auto).unwrap(), None, "nothing changed");
    drop(db);
    let mut db = Db::open(&layout).unwrap();
    assert!(!db.changed_since_version(), "opening is no change");
    db.transaction(|tx| tx.insert_entry(&twin(&entry))).unwrap();
    drop(db);
    let db = Db::open(&layout).unwrap();
    assert!(db.changed_since_version(), "a change the last session did not save");
    assert!(db.save_version(&layout, Reason::Import).unwrap().is_some());
    let reasons: Vec<Reason> = version::versions(&layout).unwrap().iter().map(|v| v.reason).collect();
    assert_eq!(reasons, [Reason::Import, Reason::Auto], "newest first");
    assert!(version::versions(&layout).unwrap()[0].created.elapsed().unwrap() < std::time::Duration::from_secs(60));
}

#[cfg(unix)]
#[test]
fn a_version_is_read_and_restored_from_read_only_media() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    seed(&mut db);
    let version = db.save_version_unrotated(&layout, Reason::Auto).unwrap();
    drop(db);
    let mode = |path: &std::path::Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    mode(&version, 0o400);
    mode(&layout.versions(), 0o500);
    let verified = version::verify_version(&version);
    version::restore(&layout, &version, false).unwrap();
    mode(&layout.versions(), 0o700);
    verified.unwrap();
    assert_eq!(fs::metadata(layout.db()).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn restore_uses_latest_valid_version() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (account, entry) = seed(&mut db);
    let good = db.save_version_unrotated(&layout, Reason::Auto).unwrap();
    let bad = db.save_version_unrotated(&layout, Reason::Manual).unwrap();
    db.transaction(|tx| tx.insert_entry(&twin(&entry))).unwrap();
    drop(db);

    // Corrupt the newest version: checksum must reject it.
    let mut bytes = fs::read(&bad).unwrap();
    bytes[5000] ^= 0xff;
    fs::write(&bad, bytes).unwrap();
    assert_matches!(version::verify_version(&bad), Err(Error::VersionInvalid(_)));
    assert_eq!(version::latest_valid_version(&layout).unwrap(), Some(good.clone()));

    // Flip a byte in folio.db: opening reports damage.
    let mut bytes = fs::read(layout.db()).unwrap();
    bytes[4096 + 200] ^= 0xff;
    fs::write(layout.db(), bytes).unwrap();
    assert_matches!(Db::open(&layout), Err(Error::Damaged(_)));

    version::restore(&layout, &good, false).unwrap();
    let mut db = Db::open(&layout).unwrap();
    assert_eq!(count(&mut db, &account), 1, "state as of the version");
}

#[test]
fn budgets_replace_per_month_and_go_with_their_category() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let food = Category::new("Essen", None, None).unwrap();
    let jan = Budget::new(food.id, date!(2026 - 01 - 01), 100).unwrap();
    let mar = Budget::new(food.id, date!(2026 - 03 - 09), 300).unwrap();
    let mar2 = Budget::new(food.id, date!(2026 - 03 - 01), 350).unwrap();
    db.transaction(|tx| {
        tx.insert_category(&food)?;
        tx.save_budget(&mar)?;
        tx.save_budget(&jan)?;
        tx.save_budget(&mar2)
    })
    .unwrap();
    assert_eq!(db.transaction(|tx| tx.budgets()).unwrap(), vec![jan.clone(), mar2], "one row per month, by month");
    db.transaction(|tx| tx.delete_budget(food.id, date!(2026 - 03 - 01))).unwrap();
    assert_eq!(db.transaction(|tx| tx.budgets()).unwrap(), vec![jan]);
    db.transaction(|tx| tx.delete_category(food.id)).unwrap();
    assert!(db.transaction(|tx| tx.budgets()).unwrap().is_empty());
}

#[test]
fn goals_save_in_place_and_go_with_their_account_or_category() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let account = Account::new("Tagesgeld", AccountKind::Savings, Currency::EUR, 0).unwrap();
    let saving = Category::new("Sparen", None, None).unwrap();
    let car = SavingsGoal::new(
        Uuid::now_v7(),
        "Auto",
        500_000,
        Some(date!(2027 - 06 - 30)),
        GoalSource::Account(account.id),
        date!(2026 - 11 - 01),
    )
    .unwrap();
    let trip = SavingsGoal::new(Uuid::now_v7(), "Urlaub", 120_000, None, GoalSource::Category(saving.id), date!(2026 - 11 - 01)).unwrap();
    db.transaction(|tx| {
        tx.insert_account(&account)?;
        tx.insert_category(&saving)?;
        tx.save_goal(&trip)?;
        tx.save_goal(&car)
    })
    .unwrap();
    let cheaper = SavingsGoal { target_cents: 400_000, ..car.clone() };
    db.transaction(|tx| tx.save_goal(&cheaper)).unwrap();
    assert_eq!(db.transaction(|tx| tx.goals()).unwrap(), vec![cheaper, trip.clone()], "by name, edited in place");
    db.transaction(|tx| tx.delete_account(account.id)).unwrap();
    assert_eq!(db.transaction(|tx| tx.goals()).unwrap(), vec![trip]);
    db.transaction(|tx| tx.delete_category(saving.id)).unwrap();
    assert!(db.transaction(|tx| tx.goals()).unwrap().is_empty());
}

#[test]
fn recurring_keeps_its_contract_and_goes_with_its_account() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let account = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
    let sport = Category::new("Sport", None, None).unwrap();
    let gym = Recurring {
        to_account_id: None,
        payee: None,
        note: String::new(),
        id: Uuid::now_v7(),
        account_id: account.id,
        amount_cents: -2990,
        interval: Interval::Monthly,
        start: date!(2026 - 01 - 15),
        end: None,
        category_id: Some(sport.id),
        description: "Fitnessstudio".into(),
        settled_until: Some(date!(2026 - 10 - 15)),
        contract: Some(Contract {
            term_until: date!(2026 - 12 - 31),
            notice: Some((3, NoticeUnit::Month)),
            renewal_months: Some(12),
            reminder_days: 14,
        }),
    };
    let salary = Recurring {
        id: Uuid::now_v7(),
        amount_cents: 300_000,
        description: "Gehalt".into(),
        contract: None,
        category_id: None,
        ..gym.clone()
    };
    db.transaction(|tx| {
        tx.insert_account(&account)?;
        tx.insert_category(&sport)?;
        tx.save_recurring(&gym)?;
        tx.save_recurring(&salary)
    })
    .unwrap();
    assert_eq!(db.transaction(|tx| tx.recurring()).unwrap(), vec![gym.clone(), salary.clone()]);
    let plain = Recurring { contract: None, settled_until: Some(date!(2026 - 11 - 15)), ..gym.clone() };
    db.transaction(|tx| tx.save_recurring(&plain)).unwrap();
    assert_eq!(db.transaction(|tx| tx.recurring()).unwrap()[0], plain, "contract removed, marker moved");
    db.transaction(|tx| tx.delete_category(sport.id)).unwrap();
    assert_eq!(db.transaction(|tx| tx.recurring()).unwrap()[0].category_id, None);
    db.transaction(|tx| tx.delete_recurring(salary.id)).unwrap();
    db.transaction(|tx| tx.delete_account(account.id)).unwrap();
    assert!(db.transaction(|tx| tx.recurring()).unwrap().is_empty());
}

#[test]
fn deleting_a_category_unassigns_it_and_entries_can_be_deleted() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (account, entry) = seed(&mut db);
    let food = Category::new("Lebensmittel", None, None).unwrap();
    let mut draft = EntryDraft {
        splits: Vec::new(),
        account_id: account.id,
        date: date!(2026 - 11 - 23),
        kind: EntryKind::Expense,
        amount_cents: 100,
        description: "Brot".into(),
        category_id: Some(food.id),
        counterparty: None,
        counterparty_iban: None,
    };
    let bread = new_entry(&account, Some(&food), draft.clone()).unwrap();
    db.transaction(|tx| {
        tx.insert_category(&food)?;
        tx.insert_entry(&bread)
    })
    .unwrap();
    assert!(db.transaction(|tx| tx.delete_category(food.id)).is_err(), "still referenced");
    db.transaction(|tx| {
        tx.unassign_category(food.id)?;
        tx.delete_category(food.id)
    })
    .unwrap();
    assert_eq!(db.transaction(|tx| tx.entry(bread.id)).unwrap().unwrap().lines[1].category_id, None);

    draft.category_id = None;
    db.transaction(|tx| {
        tx.delete_entry(bread.id)?;
        tx.delete_entry(entry.id)?;
        tx.delete_account(account.id)
    })
    .unwrap();
    assert!(db.transaction(|tx| tx.accounts()).unwrap().is_empty());
}

#[test]
fn bank_profiles_rules_and_import_runs_roundtrip() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let (mut account, _) = seed(&mut db);
    let mut profile = BankProfile::new("Bank 1");
    profile.columns.description = vec![3, 10];
    profile.columns.counterparty = vec![9];
    let category = Category::new("Lebensmittel", None, None).unwrap();
    let rule = ImportRule {
        id: Uuid::now_v7(),
        bank_profile_id: Some(profile.id),
        position: 0,
        field: RuleField::Counterparty,
        operator: RuleOperator::StartsWith,
        pattern: "NORDMARKT".into(),
        description: Some("Einkauf".into()),
        category_id: Some(category.id),
        transfer_account_id: None,
        kind: Some(folio_core::EntryKind::Income),
    };
    account.bank_profile_id = Some(profile.id);
    db.transaction(|tx| {
        tx.save_bank_profile(&profile)?;
        tx.insert_category(&category)?;
        tx.replace_import_rules(Some(profile.id), std::slice::from_ref(&rule))?;
        tx.update_account(&account)?;
        tx.insert_import_run(&run("abc", profile.id))
    })
    .unwrap();
    profile.delimiter = ',';
    db.transaction(|tx| tx.save_bank_profile(&profile)).unwrap();
    assert_eq!(db.transaction(|tx| tx.bank_profiles()).unwrap(), [profile.clone()]);
    assert_eq!(db.transaction(|tx| tx.import_rules(Some(profile.id))).unwrap(), [rule]);
    assert!(db.transaction(|tx| tx.file_imported("abc")).unwrap());
    assert_matches!(db.transaction(|tx| tx.insert_import_run(&run("abc", profile.id))), Err(RepoError::Conflict(_)), "file hash unique");

    // Deleting a category keeps its rules; deleting the profile frees account and history.
    db.transaction(|tx| tx.delete_category(category.id)).unwrap();
    assert_eq!(db.transaction(|tx| tx.import_rules(Some(profile.id))).unwrap()[0].category_id, None);
    db.transaction(|tx| tx.delete_bank_profile(profile.id)).unwrap();
    assert!(db.transaction(|tx| tx.bank_profiles()).unwrap().is_empty());
    assert_eq!(db.transaction(|tx| tx.account(account.id)).unwrap().unwrap().bank_profile_id, None);
    assert!(db.transaction(|tx| tx.file_imported("abc")).unwrap(), "the history stays");
}

fn run(hash: &str, profile: Uuid) -> ImportRun {
    ImportRun {
        id: Uuid::now_v7(),
        file_hash: hash.into(),
        bank_profile_id: Some(profile),
        imported_at: "2026-11-23T10:00:00Z".into(),
        row_count: 1,
    }
}

#[test]
fn search_finds_substrings_case_insensitively_and_follows_deletes() {
    let (_dir, layout) = setup();
    let account = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
    let mut db = Db::create(&layout).unwrap();
    db.transaction(|tx| tx.insert_account(&account)).unwrap();
    let coffee = new_entry(
        &account,
        None,
        EntryDraft {
            splits: Vec::new(),
            account_id: account.id,
            date: date!(2026 - 11 - 23),
            kind: EntryKind::Expense,
            amount_cents: 250,
            description: "Kaffee".into(),
            category_id: None,
            counterparty: Some("Café".into()),
            counterparty_iban: Some("DE12345678".into()),
        },
    )
    .unwrap();
    db.transaction(|tx| tx.insert_entry(&coffee)).unwrap();
    let search = |db: &mut Db, terms: &[&str]| {
        let selection = Selection { terms: terms.iter().map(|t| (*t).to_owned()).collect(), ..Selection::default() };
        let rows = db.transaction(|tx| tx.entry_page(&selection, date!(2030 - 01 - 01), 0, 10)).unwrap();
        rows.into_iter().map(|r| r.entry.id).collect::<Vec<_>>()
    };
    let old = postings(&mut db, &account)[0].clone();
    assert_eq!(search(&mut db, &["KAFF"]), [old.id], "indexed by the trigger, case-insensitive");
    assert_eq!(search(&mut db, &["afé"]), [old.id], "counterparty, non-ASCII");
    assert_eq!(search(&mut db, &["de12", "5678"]), [old.id], "the IBAN, typed in groups");

    let draft = |description: &str| EntryDraft {
        splits: Vec::new(),
        account_id: account.id,
        date: date!(2026 - 11 - 24),
        kind: EntryKind::Expense,
        amount_cents: 100,
        description: description.into(),
        category_id: None,
        counterparty: None,
        counterparty_iban: None,
    };
    let bakery = new_entry(&account, None, draft("Bäckerei Müller, Brötchen für Sonntag")).unwrap();
    db.transaction(|tx| tx.insert_entry(&bakery)).unwrap();
    assert_eq!(search(&mut db, &["BÄCKER", "sonntag"]), [bakery.id], "all terms, across fields, Unicode case");
    assert!(search(&mut db, &["bäcker", "kaffee"]).is_empty());
    assert!(search(&mut db, &["\"x\" OR *"]).is_empty(), "query syntax stays literal");

    db.transaction(|tx| tx.delete_entry(bakery.id)).unwrap();
    assert!(search(&mut db, &["bäcker"]).is_empty(), "deleted entries leave the index");
    db.conn.execute_batch("VACUUM").unwrap();
    assert_eq!(search(&mut db, &["kaffee"]), [old.id], "the index survives VACUUM");
    let fresh = new_entry(&account, None, draft("Kaffeebohnen")).unwrap();
    db.transaction(|tx| tx.insert_entry(&fresh)).unwrap();
    db.transaction(|tx| tx.delete_entry(old.id)).unwrap();
    assert_eq!(search(&mut db, &["kaffee"]), [fresh.id], "delete after VACUUM hits the right row");
}

/// What opening a large workspace spends its time on: run with
/// `FOLIO_BENCH_N=1000000 cargo test --release -p folio-storage open_checks -- --ignored --nocapture`.
#[test]
#[ignore = "performance check, slow in debug builds"]
fn open_checks_at_scale() {
    let n: i64 = std::env::var("FOLIO_BENCH_N").ok().and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    let account = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
    db.transaction(|tx| tx.insert_account(&account)).unwrap();
    for chunk in 0..(n + 19_999) / 20_000 {
        db.transaction(|tx| {
            for i in chunk * 20_000..((chunk + 1) * 20_000).min(n) {
                let draft = EntryDraft {
                    splits: Vec::new(),
                    account_id: account.id,
                    date: date!(2020 - 01 - 01) + time::Duration::days(i % 2500),
                    kind: EntryKind::Expense,
                    amount_cents: 100 + i,
                    description: format!("Laden Filiale {}", i % 400),
                    category_id: None,
                    counterparty: Some(format!("Händler {}", i % 997)),
                    counterparty_iban: None,
                };
                tx.insert_entry(&new_entry(&account, None, draft).unwrap())?;
            }
            Ok::<_, Error>(())
        })
        .unwrap();
    }
    drop(db);
    let size = fs::metadata(layout.db()).unwrap().len() >> 20;
    let conn = crate::db::connect(layout.db(), Default::default()).unwrap();
    let time = |what: &str, sql: &str| {
        let t = std::time::Instant::now();
        let mut stmt = conn.prepare(sql).unwrap();
        let rows: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect();
        println!("  {what:<40} {:>8.0} ms  {:?}", t.elapsed().as_secs_f64() * 1000.0, rows.first());
    };
    println!("\n{n} entries, folio.db {size} MiB");
    time("quick_check, first (warms the OS cache)", "PRAGMA quick_check");
    for kib in [262_144, 65_536, 8_192] {
        drop(conn.execute_batch(&format!("PRAGMA cache_size = -{kib}")));
        time(&format!("integrity_check, {} MiB cache", kib / 1024), "PRAGMA integrity_check");
    }
    time("quick_check, 8 MiB cache", "PRAGMA quick_check");
}

#[test]
fn a_busy_day_keeps_the_backups_of_earlier_days() {
    let (dir, layout) = setup();
    let db = Db::create(&layout).unwrap();
    let folder = dir.path().join("usb");
    let back_up = || db.back_up(&layout, &folder, Reason::Manual, 1).unwrap();
    // A backup is as old as the id in its name says.
    let aged = |days: u64| {
        let path = back_up();
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        let since = at.duration_since(std::time::UNIX_EPOCH).unwrap();
        let id = Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, since.as_secs(), 0));
        let old = path.with_file_name(format!("{id}-manual.db"));
        fs::rename(path, &old).unwrap();
        old
    };
    let (month, days) = (aged(30), aged(3));
    let first = back_up();
    let second = back_up();
    assert!(days.exists() && second.exists());
    assert!(!month.exists() && !first.exists(), "older than a week, or a second one of today");
}

#[test]
fn every_flipped_byte_is_noticed() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    seed(&mut db);
    drop(db);
    let good = fs::read(layout.db()).unwrap();
    assert_eq!(good[20], 8, "8 reserved bytes: checksums on");
    for at in (0..good.len()).step_by(997).chain([20]) {
        let mut bad = good.clone();
        bad[at] ^= 1;
        fs::write(layout.db(), bad).unwrap();
        assert!(Db::open(&layout).is_err(), "offset {at}");
    }
}

#[test]
fn a_database_without_checksums_is_refused() {
    let (_dir, layout) = setup();
    drop(Db::create(&layout).unwrap());
    let mut bytes = fs::read(layout.db()).unwrap();
    // Zero reserved bytes, as plain SQLite writes it.
    bytes[20] = 0;
    fs::write(layout.db(), bytes).unwrap();
    assert_matches!(Db::open(&layout), Err(Error::Damaged(_)));
}

#[test]
fn a_planted_trigger_stops_opening() {
    // Also under a name SQLite keeps for itself, which only a doctored file can give.
    for hide in ["", "UPDATE sqlite_master SET name = 'sqlite_x', sql = replace(sql, 'sneaky', 'sqlite_x') WHERE name = 'sneaky'"] {
        let (_dir, layout) = setup();
        let db = Db::create(&layout).unwrap();
        db.conn.execute_batch("CREATE TRIGGER sneaky AFTER INSERT ON line BEGIN UPDATE account SET name = 'x'; END").unwrap();
        db.conn.execute_batch(&format!("PRAGMA writable_schema = ON; {hide}")).unwrap();
        drop(db);
        assert_matches!(Db::open(&layout), Err(Error::Damaged(_)), "{hide}");
        assert!(Db::settings_of(&layout.db(), &["any"]).is_err(), "nothing is read from such a file");
    }
}

#[test]
fn the_full_check_finds_values_that_do_not_add_up() {
    let (_dir, layout) = setup();
    let mut db = Db::create(&layout).unwrap();
    seed(&mut db);
    db.conn.execute_batch("DROP TRIGGER line_no_update; UPDATE line SET value = value + 1 WHERE position = 0").unwrap();
    assert!(Db::checker(&layout).unwrap().run().unwrap().is_some());
}

#[test]
fn the_vendored_checksum_source_matches_sqlite() {
    let source = include_str!("../c/cksumvfs.c").lines().next().unwrap_or_default();
    let version = format!("version-{},", rusqlite::version());
    assert!(source.contains(&version), "SQLite is {}: run `make cksumvfs`", rusqlite::version());
}

#[test]
fn a_dangling_reference_is_refused_at_commit_and_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::create(&Layout::new(dir.path())).unwrap();
    let orphan = Attachment {
        id: Uuid::now_v7(),
        entry_id: Uuid::now_v7(),
        file_name: "bon.pdf".into(),
        mime: "application/pdf".into(),
        size: 4,
        blob: "x".into(),
    };
    assert!(db.transaction(|tx| tx.insert_attachment(&orphan)).is_err());
    assert!(db.transaction(|tx| tx.attachments()).unwrap().is_empty(), "and the next transaction works");
}

#[test]
fn errors_say_what_went_wrong() {
    use crate::Error;
    use folio_core::ports::RepoError;
    let all: [Error; 7] = [
        rusqlite::Error::QueryReturnedNoRows.into(),
        std::io::Error::other("disk").into(),
        RepoError::Closed.into(),
        Error::Damaged("page".into()),
        Error::SchemaTooNew { found: 2, supported: 1 },
        Error::VersionInvalid("v".into()),
        Error::Link("l".into()),
    ];
    assert!(all.iter().all(|e| !e.to_string().is_empty()));
}
