// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Damage test: attachment deleted or modified, a byte flipped in
//! folio.db. Each case reopens the workspace from disk like a fresh start; the app
//! must open, show hints and restore from a local version.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test helpers outside #[test] fns
mod common;

use std::assert_matches;

use std::fs;
use std::path::{Path, PathBuf};

use common::{create_with, entries_of};
use folio_core::{AccountKind, Currency, EntryDraft, EntryKind};
use folio_workflow::*;
use time::macros::date;

/// A workspace with one account, one entry with an attachment, and one version; closed again.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("workspace");
    let mut v = create_workspace(&dir).unwrap();
    let account = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 100_000, None).unwrap();
    let draft = EntryDraft {
        splits: Vec::new(),
        account_id: account,
        date: date!(2026 - 11 - 23),
        kind: EntryKind::Expense,
        amount_cents: 4250,
        description: "Tanken".into(),
        category_id: None,
        counterparty: None,
        counterparty_iban: None,
    };
    create_with(&mut v, draft, "quittung.pdf", b"%PDF-1.7 Quittung").unwrap();
    save_version(&mut v, Reason::Auto).unwrap();
    drop(v);
    (tmp, dir)
}

fn loaded(dir: &Path) -> Workspace {
    let mut v = open_workspace(dir).unwrap();
    load_workspace(&mut v).unwrap();
    v
}

fn balance(v: &mut Workspace) -> i64 {
    account_balances(v).unwrap()[0].1
}

fn attachment_file(dir: &Path) -> PathBuf {
    let prefix = fs::read_dir(dir.join("blobs")).unwrap().next().unwrap().unwrap().path();
    fs::read_dir(prefix).unwrap().next().unwrap().unwrap().path()
}

#[test]
fn deleted_attachment_is_a_hint_and_entry_stays_valid() {
    let (_tmp, dir) = fixture();
    fs::remove_file(attachment_file(&dir)).unwrap();
    let mut v = loaded(&dir);
    assert_matches!(check_workspace(&mut v).unwrap()[..], [Notice::AttachmentMissing { .. }]);
    assert_eq!(balance(&mut v), 95_750);
}

#[test]
fn modified_attachment_is_reported_damaged() {
    let (_tmp, dir) = fixture();
    let file = attachment_file(&dir);
    let mut bytes = fs::read(&file).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&file, bytes).unwrap();
    let mut v = loaded(&dir);
    assert_matches!(check_workspace(&mut v).unwrap()[..], [Notice::AttachmentDamaged { .. }]);
    assert_eq!(balance(&mut v), 95_750);
}

#[test]
fn flipped_byte_in_database_is_restored_from_a_version() {
    let (_tmp, dir) = fixture();
    let db = dir.join("folio.db");
    let mut bytes = fs::read(&db).unwrap();
    bytes[4096 + 512] ^= 0xff;
    fs::write(&db, bytes).unwrap();

    let mut v = open_workspace(&dir).unwrap();
    let damaged = load_workspace(&mut v).and_then(|_| account_balances(&mut v).map(drop));
    assert_matches!(damaged, Err(Error::DatabaseDamaged { version: Some(_), .. }), "{damaged:?}");
    drop(v);

    let mut v = open_workspace(&dir).unwrap();
    restore_version(&mut v, None).unwrap();
    drop(v);
    let mut v = loaded(&dir);
    assert_eq!(balance(&mut v), 95_750);
    assert!(check_workspace(&mut v).unwrap().is_empty());
}

#[test]
fn a_damaged_version_is_refused_before_going_back() {
    let (_tmp, dir) = fixture();
    let mut v = loaded(&dir);
    let version = save_version(&mut v, Reason::Manual).unwrap().unwrap();
    check_version(&v, &version).unwrap();
    fs::write(&version, b"no database").unwrap();
    assert_eq!(check_version(&v, &version).unwrap_err().fault(), Some(Fault::VersionDamaged));
}

#[test]
fn temp_leftovers_of_a_crash_go_on_opening() {
    let (_tmp, dir) = fixture();
    fs::write(dir.join("versions/left.db.tmp"), b"half").unwrap();
    let _v = loaded(&dir);
    assert!(!dir.join("versions/left.db.tmp").exists());
}

#[cfg(unix)]
#[test]
fn a_planted_link_never_reaches_files_outside_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("documents");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("taxes.pdf"), b"mine").unwrap();
    let root = dir.path().join("workspace");
    let mut workspace = folio_workflow::create_workspace(&root).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("blobs/zz")).unwrap();

    save_version(&mut workspace, Reason::Manual).unwrap();
    assert_eq!(std::fs::read(outside.join("taxes.pdf")).unwrap(), b"mine");

    drop(workspace);
    assert!(matches!(folio_workflow::open_workspace(&root), Err(folio_workflow::Error::LinkFound(_))));
}

#[cfg(unix)]
#[test]
fn restoring_does_not_write_through_a_planted_link() {
    let (tmp, dir) = fixture();
    let outside = tmp.path().join("taxes.pdf");
    fs::write(&outside, b"mine").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("folio.db.restore")).unwrap();
    fs::write(dir.join("folio.db"), vec![7; 32 * 1024]).unwrap();
    let mut v = open_workspace(&dir).unwrap();
    restore_version(&mut v, None).unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"mine");
    assert!(!fs::symlink_metadata(dir.join("folio.db")).unwrap().is_symlink());
}

#[cfg(unix)]
#[test]
fn folders_a_nas_adds_do_not_stop_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    drop(folio_workflow::create_workspace(&root).unwrap());
    for extra in ["versions/@eaDir", "blobs/ab/@eaDir"] {
        fs::create_dir_all(root.join(extra)).unwrap();
    }
    folio_workflow::load_workspace(&mut folio_workflow::open_workspace(&root).unwrap()).unwrap();
}

fn coffee(v: &mut Workspace, cents: i64) -> Result<uuid::Uuid> {
    let account = account_balances(v).unwrap()[0].0.id;
    let draft = EntryDraft {
        splits: Vec::new(),
        account_id: account,
        date: date!(2026 - 11 - 23),
        kind: EntryKind::Expense,
        amount_cents: cents,
        description: format!("shop number {cents}"),
        category_id: None,
        counterparty: None,
        counterparty_iban: None,
    };
    common::create_entry(v, draft)
}

fn files_named(dir: &Path, start: &str, end: &str) -> Vec<PathBuf> {
    let paths = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    paths.filter(|p| p.file_name().unwrap().to_str().is_some_and(|n| n.starts_with(start) && n.ends_with(end))).collect()
}

#[test]
fn going_back_keeps_the_damaged_database_and_its_attachments() {
    let (_tmp, dir) = fixture();
    let db = dir.join("folio.db");
    let mut bytes = fs::read(&db).unwrap();
    bytes[4096 + 512] ^= 0xff;
    fs::write(&db, &bytes).unwrap();

    let mut v = open_workspace(&dir).unwrap();
    restore_version(&mut v, None).unwrap();
    let kept = files_named(&dir, "damaged-", ".db");
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(&kept[0]).unwrap(), bytes);
    let name = kept[0].file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(kept_database(&v), Some(Notice::DamagedKept { file: name }));

    let attached = account_balances(&mut v).unwrap()[0].0.id;
    delete_account(&mut v, attached).unwrap();
    for n in 0..8 {
        create_account(&mut v, &format!("K{n}"), AccountKind::Cash, Currency::EUR, 0, None).unwrap();
        save_version(&mut v, Reason::Auto).unwrap();
    }
    assert!(attachment_file(&dir).exists(), "the kept database may still name it");
}

#[test]
fn an_emptied_database_is_damaged_not_a_new_workspace() {
    let (_tmp, dir) = fixture();
    fs::write(dir.join("folio.db"), b"").unwrap();
    let mut v = open_workspace(&dir).unwrap();
    assert_matches!(load_workspace(&mut v), Err(Error::DatabaseDamaged { version: Some(_), .. }));
}

#[test]
fn a_damaged_free_page_does_not_stop_versions() {
    let (_tmp, dir) = fixture();
    let mut v = loaded(&dir);
    for n in 0..300 {
        coffee(&mut v, 100 + n).unwrap();
    }
    drop(v);
    let db = dir.join("folio.db");
    let mut bytes = fs::read(&db).unwrap();
    // The file header names the first page of the free list, which lists the other free pages.
    let number = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let trunk = (number(&bytes, 32) - 1) * 16384;
    assert!(number(&bytes, trunk + 4) > 0, "the fixture has a free page");
    let free = (number(&bytes, trunk + 8) - 1) * 16384;
    bytes[free + 100] ^= 0xff;
    fs::write(&db, bytes).unwrap();

    let mut v = loaded(&dir);
    let version = save_version(&mut v, Reason::Manual).unwrap().unwrap();
    folio_storage::version::verify_version(&version).unwrap();
    drop(v);
    let mut v = loaded(&dir);
    let (tx, rx) = std::sync::mpsc::channel();
    let _check = jobs::FullCheckRun::start(&v, move |r| tx.send(r.unwrap()).unwrap()).unwrap();
    assert_eq!(rx.recv().unwrap(), None);
    let filter = ListFilter { search: "number 250".into(), ..Default::default() };
    assert_eq!(transaction_page(&mut v, &filter, date!(2026 - 12 - 31), 0, 10).unwrap().len(), 1);
    let account = account_balances(&mut v).unwrap()[0].0.id;
    assert_eq!(entries_of(&mut v, account).unwrap().len(), 301);
}

#[test]
fn a_version_and_backup_from_a_clock_ahead_do_not_count_as_newest() {
    let (tmp, dir) = fixture();
    let usb = tmp.path().join("usb");
    fs::create_dir(&usb).unwrap();
    let mut v = loaded(&dir);
    set_backup_mirror(&mut v, Some(&usb)).unwrap();
    save_version(&mut v, Reason::Manual).unwrap();
    let ahead = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 30 * 86_400;
    let ahead = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, ahead, 0));
    let folder = fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path();
    for store in [dir.join("versions"), folder.join("snapshots")] {
        let newest = files_named(&store, "", ".db").into_iter().max().unwrap();
        let stale = store.join(format!("{ahead}-auto.db"));
        fs::copy(&newest, &stale).unwrap();
        fs::copy(format!("{}.sha256", newest.display()), format!("{}.sha256", stale.display())).unwrap();
    }

    coffee(&mut v, 100).unwrap();
    let written = save_version(&mut v, Reason::Auto).unwrap().unwrap();
    assert_eq!(version_list(&v).unwrap()[0].path, written);
    let newest = backup_list(&v).unwrap()[0].clone();
    assert!(!newest.path.to_str().unwrap().contains(&ahead.to_string()));
    assert_eq!(backup_list(&v).unwrap().len(), 3, "the change was backed up");
}

#[test]
fn a_clock_a_few_hours_off_keeps_the_order_of_versions() {
    let (_tmp, dir) = fixture();
    let store = dir.join("versions");
    let ahead = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 2 * 3600;
    let ahead = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, ahead, 0));
    let newest = files_named(&store, "", ".db").into_iter().max().unwrap();
    let skewed = store.join(format!("{ahead}-auto.db"));
    fs::copy(&newest, &skewed).unwrap();
    fs::copy(format!("{}.sha256", newest.display()), format!("{}.sha256", skewed.display())).unwrap();
    assert_eq!(folio_storage::version::latest_valid_version(&folio_storage::Layout::new(&dir)).unwrap(), Some(skewed));

    let mut v = loaded(&dir);
    coffee(&mut v, 100).unwrap();
    let written = save_version(&mut v, Reason::Auto).unwrap().unwrap();
    assert_eq!(version_list(&v).unwrap()[0].path, written);
}

#[test]
fn a_copied_workspace_backs_up_to_its_own_folder() {
    let (tmp, dir) = fixture();
    let usb = tmp.path().join("usb");
    fs::create_dir(&usb).unwrap();
    let mut v = loaded(&dir);
    set_backup_mirror(&mut v, Some(&usb)).unwrap();
    save_backup(&v).unwrap();
    drop(v);
    let copy = tmp.path().join("elsewhere/workspace");
    fs::create_dir_all(&copy).unwrap();
    fs::copy(dir.join("folio.db"), copy.join("folio.db")).unwrap();
    // With the drive unplugged its mount point is empty; the next try, with it back, still works.
    let away = tmp.path().join("away");
    fs::rename(&usb, &away).unwrap();
    fs::create_dir(&usb).unwrap();
    assert_matches!(save_backup(&loaded(&copy)), Err(Error::MirrorUnavailable(_)));
    fs::remove_dir(&usb).unwrap();
    fs::rename(&away, &usb).unwrap();
    save_backup(&loaded(&copy)).unwrap();
    assert_eq!(fs::read_dir(&usb).unwrap().count(), 2);

    // A moved workspace keeps its folder.
    let moved = tmp.path().join("moved/workspace");
    fs::create_dir(tmp.path().join("moved")).unwrap();
    fs::rename(&dir, &moved).unwrap();
    let v = loaded(&moved);
    save_backup(&v).unwrap();
    assert_eq!(fs::read_dir(&usb).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn pipes_and_links_in_place_of_workspace_files_are_refused() {
    for name in ["folio.db", "lock", "folio.db-wal"] {
        let (tmp, dir) = fixture();
        let file = dir.join(name);
        let _ = fs::remove_file(&file);
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        assert_matches!(open_workspace(&dir), Err(Error::LinkFound(_)), "{name}");
        fs::remove_file(&file).unwrap();
        fs::write(tmp.path().join("outside"), b"").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside"), &file).unwrap();
        assert_matches!(open_workspace(&dir), Err(Error::LinkFound(_)), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_deleted_lock_file_does_not_let_a_second_one_in() {
    let (_tmp, dir) = fixture();
    let _first = loaded(&dir);
    fs::remove_file(dir.join("lock")).unwrap();
    assert_matches!(open_workspace(&dir), Err(Error::AlreadyOpen));
}

#[test]
fn an_emptied_database_under_an_open_workspace_refuses_writes() {
    let (_tmp, dir) = fixture();
    let mut v = loaded(&dir);
    coffee(&mut v, 100).unwrap();
    let before = version_list(&v).unwrap().len();
    fs::write(dir.join("folio.db"), b"").unwrap();
    assert_matches!(create_account(&mut v, "Bar", AccountKind::Cash, Currency::EUR, 0, None), Err(_));
    assert_eq!(version_list(&v).unwrap().len(), before + 1, "saved from what was still open");
    drop(v);
    let mut v = open_workspace(&dir).unwrap();
    restore_version(&mut v, None).unwrap();
    assert_eq!(balance(&mut v), 95_650);
}

#[cfg(unix)]
#[test]
fn a_deleted_or_replaced_database_refuses_writes_and_is_saved_as_a_version() {
    for replace in [false, true] {
        let (tmp, dir) = fixture();
        let other = tmp.path().join("synced.db");
        fs::copy(dir.join("folio.db"), &other).unwrap();
        let mut v = loaded(&dir);
        coffee(&mut v, 100).unwrap();
        if replace {
            fs::rename(&other, dir.join("folio.db")).unwrap();
        } else {
            fs::remove_file(dir.join("folio.db")).unwrap();
        }
        let before = version_list(&v).unwrap().len();
        assert_matches!(create_account(&mut v, "Bar", AccountKind::Cash, Currency::EUR, 0, None), Err(Error::FileChanged));
        assert_matches!(folio_workflow::set_main_currency(&mut v, Currency::EUR), Err(Error::FileChanged));
        assert!(create_account(&mut v, "Bar", AccountKind::Cash, Currency::EUR, 0, None).is_err());
        assert_eq!(version_list(&v).unwrap().len(), before + 1, "saved once");
        drop(v);
        let mut v = open_workspace(&dir).unwrap();
        restore_version(&mut v, None).unwrap();
        assert_eq!(balance(&mut v), 95_650);
    }
}

/// A sync tool brings a newer database and its attachment, but not its versions.
#[cfg(unix)]
#[test]
fn a_replaced_database_keeps_its_attachments_when_a_version_is_due() {
    let (tmp, dir) = fixture();
    let other = tmp.path().join("synced.db");
    fs::copy(dir.join("folio.db"), &other).unwrap();
    let mut v = loaded(&dir);
    coffee(&mut v, 100).unwrap();
    let synced = dir.join("blobs/ab");
    fs::create_dir_all(&synced).unwrap();
    let synced = synced.join(format!("ab{}", "0".repeat(62)));
    fs::write(&synced, "named by the new database only").unwrap();
    fs::rename(&other, dir.join("folio.db")).unwrap();
    assert_matches!(save_version(&mut v, Reason::Auto), Err(Error::FileChanged));
    assert!(synced.exists());
}

#[test]
fn a_session_that_ended_without_its_version_gets_it_on_opening() {
    let (_tmp, dir) = fixture();
    let mut v = loaded(&dir);
    coffee(&mut v, 100).unwrap();
    let before = version_list(&v).unwrap().len();
    drop(v); // as after a kill: no version
    let v = loaded(&dir);
    assert_eq!(version_list(&v).unwrap().len(), before + 1);
    drop(v);
    let v = loaded(&dir);
    assert_eq!(version_list(&v).unwrap().len(), before + 1, "and only once");
}

/// A sync tool puts an older copy in place of the open database. Neither a kill nor a clean close
/// afterwards may mix the old WAL into it.
#[cfg(unix)]
#[test]
fn an_older_database_synced_over_an_open_workspace_is_not_mixed_with_its_wal() {
    let entries = |dir: &Path| {
        let mut v = loaded(dir);
        let account = account_balances(&mut v).unwrap()[0].0.id;
        entries_of(&mut v, account).unwrap().len()
    };
    let (tmp, dir) = fixture();
    let old = tmp.path().join("old.db");
    fs::copy(dir.join("folio.db"), &old).unwrap();
    let mut v = loaded(&dir);
    for n in 0..5 {
        coffee(&mut v, 100 + n).unwrap();
    }
    drop(v);
    let mut v = loaded(&dir);
    coffee(&mut v, 200).unwrap();
    fs::rename(&old, dir.join("folio.db")).unwrap();
    assert!(account_balances(&mut v).is_err());

    // What a kill at this point leaves behind.
    let killed = tmp.path().join("killed");
    fs::create_dir(&killed).unwrap();
    for name in ["folio.db", "folio.db-wal"] {
        if dir.join(name).exists() {
            fs::copy(dir.join(name), killed.join(name)).unwrap();
        }
    }
    assert_eq!(entries(&killed), 1, "after a kill");
    drop(v);
    assert_eq!(entries(&dir), 1, "after a clean close");
}
