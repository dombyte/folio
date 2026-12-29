// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! What goes through a file dialog, and what the screens do when the workspace fails them.

use super::*;

fn pick(path: impl Into<PathBuf>) {
    PICK.set(Some(vec![path.into()]));
}

/// Runs `act` and waits for the message it ends with.
async fn says(app: &App, kind: ToastKind, act: impl FnOnce()) {
    app.global::<Main>().set_toast(Default::default());
    act();
    until(&format!("{kind:?}"), || app.global::<Main>().get_toast().kind == kind).await;
}

pub(super) async fn all(shell: &Shell, app: &App, dir: &Path) {
    let path = dir.join("Dialoge");
    let mut workspace = wf::create_workspace(&path).unwrap();
    let giro = wf::create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    wf::create_account(&mut workspace, "Kasse", AccountKind::Cash, Currency::EUR, 0, None).unwrap();
    wf::create_category(&mut workspace, "Essen", None, Default::default()).unwrap();
    let draft = EntryDraft {
        account_id: giro,
        date: dates::today(),
        amount_cents: 500,
        kind: EntryKind::Expense,
        description: "Lunch".into(),
        category_id: None,
        splits: Vec::new(),
        counterparty: Some("Cafe".into()),
        counterparty_iban: None,
    };
    let attached = [("bill.pdf", &b"%PDF-1.4 d"[..]), ("pic.png", b"\x89PNG\r\n\x1a\n"), ("photo.jpg", &[0xFF, 0xD8, 0xFF])];
    let save = wf::SaveTransaction {
        draft: wf::TransactionDraft::Entry(draft),
        editing: None,
        due: None,
        add: attached.map(|(name, content)| wf::NewFile { name: name.into(), content: content.to_vec() }).into(),
        remove: Vec::new(),
    };
    let entry = wf::save_transaction(&mut workspace, save).unwrap().entry;
    drop(workspace);
    app.global::<Gate>().invoke_close_workspace();

    start(shell, app, dir, &path).await;
    open(&shell.0, app, path.clone());
    until("open", || app.global::<Gate>().get_screen() == Screen::Open).await;
    turn().await;

    lists(shell, app, dir).await;
    files(shell, app, dir, &path, entry).await;
    settings(app, dir).await;
    editor(app, dir).await;
    rules(shell, app, dir).await;
    vanished(app, &path).await;
    app.global::<Gate>().invoke_close_workspace();
}

/// The screens before a workspace is open.
async fn start(shell: &Shell, app: &App, dir: &Path, workspace: &Path) {
    let gate = app.global::<Gate>();
    let screen = || gate.get_screen();

    // Cancelled dialogs change nothing.
    gate.invoke_open_other();
    gate.invoke_pick_restore();
    settle().await;
    assert!(screen() == Screen::Start);

    pick(dir);
    gate.invoke_choose_folder();
    until("folder chosen", || gate.get_folder().as_str() == dir.display().to_string()).await;

    pick(dir);
    gate.invoke_open_other();
    until("not a workspace", || gate.get_failure() == Failure::NotAWorkspace).await;

    gate.invoke_go(Screen::Restore);
    let zip = dir.join("nothing.zip");
    std::fs::write(&zip, "no").unwrap();
    pick(&zip);
    gate.invoke_pick_restore();
    until("refused", || gate.get_restore_check() == Check::Failed).await;
    gate.invoke_clear_restore();
    pick(dir);
    gate.invoke_pick_backup();
    until("no backup either", || gate.get_restore_check() == Check::Failed).await;
    gate.invoke_go(Screen::Start);

    let before = gate.get_recent().row_count();
    gate.invoke_forget(0);
    assert_eq!(gate.get_recent().row_count(), before - 1);
    gate.invoke_open_recent(99);
    // Every refusal has its own words.
    for (error, said) in [
        (wf::Error::Closed, Failure::Closed),
        (wf::Error::AlreadyOpen, Failure::AlreadyOpen),
        (wf::Error::AlreadyExists(workspace.into()), Failure::AlreadyExists),
        (wf::Error::NoValidVersion, Failure::NoValidVersion),
        (wf::Error::LinkFound(workspace.into()), Failure::LinkFound),
        (wf::Error::NotFound(uuid::Uuid::nil()), Failure::NotFound),
        (wf::Error::Panicked, Failure::Unexpected),
        (wf::Error::Io(std::io::ErrorKind::PermissionDenied.into()), Failure::Disk),
        (wf::Error::MirrorUnavailable(workspace.into()), Failure::Mirror),
        (wf::Error::Invalid("attachment"), Failure::BadExport),
        (wf::Error::DateFormat("?".into()), Failure::Other),
    ] {
        assert!(failure(&error) == said);
    }
    assert_eq!((language_code(1), language_code(2)), ("de", "en"));
    assert!(lock(&shell.0).session.is_none());
}

/// The endings of the files opened for the system's viewer, sorted.
fn viewed(shell: &Shell) -> Vec<String> {
    let state = lock(&shell.0);
    let Some(view) = &state.view_dir else { return Vec::new() };
    let entries = std::fs::read_dir(view.path()).unwrap();
    let mut endings: Vec<String> =
        entries.filter_map(|e| e.unwrap().path().extension().map(|x| x.to_string_lossy().into_owned())).collect();
    endings.retain(|e| e != "lock");
    endings.sort();
    endings
}

/// The transaction list and the reports leave as CSV and PDF.
async fn lists(shell: &Shell, app: &App, dir: &Path) {
    let list = app.global::<Transactions>();
    app.global::<Main>().invoke_go(Page::Transactions);
    list.invoke_shown();
    until("listed", || list.get_state() == ListState::Ready).await;
    let words = |all: &[&str]| slint::ModelRc::new(slint::VecModel::from(all.iter().map(|w| (*w).into()).collect::<Vec<SharedString>>()));

    for (language, delimiter, amount) in [(1, ';', "-5,00"), (2, ',', "-5.00")] {
        app.global::<Gate>().invoke_pick_language(language);
        let csv = dir.join(format!("list-{language}.csv"));
        pick(&csv);
        says(app, ToastKind::Exported, || list.invoke_export("list.csv".into(), words(&["Date", "Account"]), words(&["In"]))).await;
        let text = std::fs::read_to_string(&csv).unwrap();
        assert!(text.contains(delimiter) && text.contains(amount), "{text}");
    }
    pick(dir.join("missing/list.csv"));
    says(app, ToastKind::Failed, || list.invoke_export("list.csv".into(), words(&[]), words(&[]))).await;

    list.invoke_print(words(&["Transactions", "1", "Date", "Account", "Text", "Category", "Amount", "Transfer", "In", "Out"]));
    until("printed", || viewed(shell) == ["pdf"]).await;

    let reports = app.global::<folio_ui::Reports>();
    app.global::<Main>().invoke_go(Page::Reports);
    reports.invoke_shown();
    until("report", || reports.get_state() == folio_ui::ReportsState::Ready).await;
    turn().await;
    let report = dir.join("report.csv");
    pick(&report);
    press(app, "Export CSV");
    turn().await;
    says(app, ToastKind::Exported, || activate_last(app, "Export")).await;
    assert!(report.exists());
    pick(dir.join("missing/report.csv"));
    press(app, "Export CSV");
    turn().await;
    says(app, ToastKind::Failed, || activate_last(app, "Export")).await;
    press(app, "Print as PDF");
    turn().await;
    press(app, "Open PDF");
    until("report printed", || viewed(shell) == ["pdf", "pdf"]).await;
    for period in 0..6 {
        reports.invoke_pick_period(period);
        settle().await;
    }
    reports.invoke_pick_currency(0);
    reports.invoke_apply_range();
    reports.invoke_reset();
    until("report again", || reports.get_state() == folio_ui::ReportsState::Ready).await;
}

/// An attachment is viewed and saved; a lost or changed one is said so.
async fn files(shell: &Shell, app: &App, dir: &Path, workspace: &Path, entry: uuid::Uuid) {
    let detail_ui = app.global::<Detail>();
    detail::select(&shell.0, app, entry);
    until("details", || detail_ui.get_loaded()).await;
    for file in 0..3 {
        detail_ui.invoke_view_file(file);
    }
    until("viewed", || viewed(shell) == ["jpg", "pdf", "pdf", "pdf", "png"]).await;
    let saved = dir.join("saved.pdf");
    pick(&saved);
    says(app, ToastKind::AttachmentSaved, || detail_ui.invoke_save_file(0)).await;
    assert_eq!(std::fs::read(&saved).unwrap(), b"%PDF-1.4 d");
    pick(dir.join("missing/saved.pdf"));
    says(app, ToastKind::Failed, || detail_ui.invoke_save_file(0)).await;

    // The PDF's: the first file of the three.
    let stored = std::fs::read_dir(workspace.join("blobs")).unwrap().flat_map(|f| std::fs::read_dir(f.unwrap().path()).unwrap());
    let blob = stored.map(|f| f.unwrap().path()).find(|p| std::fs::read(p).unwrap() == b"%PDF-1.4 d").unwrap();
    let good = std::fs::read(&blob).unwrap();
    std::fs::write(&blob, "changed").unwrap();
    says(app, ToastKind::AttachmentDamaged, || detail_ui.invoke_view_file(0)).await;
    let settings = app.global::<Settings>();
    says(app, ToastKind::CheckFound, || settings.invoke_check_data()).await;
    std::fs::remove_file(&blob).unwrap();
    pick(&saved);
    says(app, ToastKind::AttachmentMissing, || detail_ui.invoke_save_file(0)).await;
    std::fs::write(&blob, good).unwrap();
    detail_ui.invoke_close();
}

/// Backups, exports and the app profile.
async fn settings(app: &App, dir: &Path) {
    let ui = app.global::<Settings>();
    let ready = || ui.get_backups_state() == BackupsState::Ready && !ui.get_saving();
    app.global::<Main>().invoke_go(Page::Settings);
    ui.invoke_show_backups();
    until("copies read", ready).await;

    let mirror = dir.join("mirror");
    std::fs::create_dir(&mirror).unwrap();
    pick(&mirror);
    says(app, ToastKind::MirrorSet, || ui.invoke_choose_mirror()).await;
    until("mirror shown", || ready() && ui.get_mirror() != "").await;
    ui.invoke_pick_frequency(1);
    until("frequency", || ready() && ui.get_frequency() == 1).await;
    // A second change while one runs is left out.
    ui.invoke_save_version();
    ui.invoke_save_version();
    until("saved once", ready).await;
    ui.invoke_pick_keep(1);
    until("kept", || ready() && ui.get_keep() == 1).await;
    let reasons = [
        wf::Reason::Auto,
        wf::Reason::Manual,
        wf::Reason::Import,
        wf::Reason::ImportRollback,
        wf::Reason::CategoryMerge,
        wf::Reason::AccountDelete,
        wf::Reason::Restore,
        wf::Reason::Migration,
        wf::Reason::CategoryDelete,
    ];
    assert_eq!(reasons.map(crate::shell::settings::reason_code), [0, 1, 2, 3, 4, 5, 6, 7, 8]);

    ui.invoke_ask_zip();
    let zip = dir.join("all.zip");
    pick(&zip);
    let words = || slint::ModelRc::new(slint::VecModel::from(Vec::<SharedString>::new()));
    says(app, ToastKind::Exported, || ui.invoke_export_zip("Export".into(), words(), words())).await;
    assert!(zip.exists());
    pick(dir.join("missing/all.zip"));
    says(app, ToastKind::Failed, || ui.invoke_export_zip("Export".into(), words(), words())).await;

    ui.invoke_ask_profile();
    let profile = dir.join("own-profile.json");
    pick(&profile);
    says(app, ToastKind::ProfileSaved, || ui.invoke_apply_profile("profile.json".into())).await;
    assert!(wf::read_app_profile(&profile).unwrap().settings.is_some());
    pick(&profile);
    ui.invoke_read_profile();
    until("profile read", || ui.get_dialog() == SettingsDialog::Profile && ui.get_importing()).await;
    ui.invoke_cancel();
    pick(&zip);
    says(app, ToastKind::Failed, || ui.invoke_read_profile()).await;
}

/// Files and split parts of the editor.
async fn editor(app: &App, dir: &Path) {
    let ui = app.global::<Editor>();
    app.global::<Main>().invoke_go(Page::Transactions);
    ui.invoke_new_transaction();
    until("editor", || ui.get_open()).await;
    let (good, bad) = (dir.join("receipt.pdf"), dir.join("notes.txt"));
    std::fs::write(&good, "%PDF-1.4").unwrap();
    std::fs::write(&bad, "text").unwrap();
    PICK.set(Some(vec![good.clone(), good.clone(), bad]));
    ui.invoke_add_files();
    until("files taken", || ui.get_files().row_count() == 1).await;
    ui.invoke_remove_file(0);
    assert_eq!(ui.get_files().row_count(), 0);

    ui.invoke_pick_account(1);
    ui.invoke_pick_kind(2);
    ui.invoke_pick_to(0);
    ui.invoke_pick_kind(1);
    ui.set_amount("10".into());
    ui.invoke_toggle_split();
    ui.invoke_part_category(0, 1);
    ui.invoke_part_typed(0, "4".into());
    ui.invoke_add_part();
    assert_eq!(ui.get_parts().row_data(2).unwrap().amount, "6.00");
    ui.invoke_remove_part(2);
    assert_eq!(ui.get_parts().row_count(), 2);
    ui.invoke_toggle_split();
    assert_eq!((ui.get_category(), ui.get_parts().row_count()), (1, 0));

    // A file that vanishes before saving stops the save.
    PICK.set(Some(vec![good.clone()]));
    ui.invoke_add_files();
    until("file again", || ui.get_files().row_count() == 1).await;
    std::fs::remove_file(&good).unwrap();
    ui.invoke_save(false);
    settle().await;
    assert!(ui.get_open());
    ui.invoke_cancel();
    assert!(ui.get_open() && ui.get_discarding());
    ui.invoke_discard();
    assert!(!ui.get_open() && !ui.get_discarding());
}

/// The controls of a bank profile and its rules.
async fn rules(shell: &Shell, app: &App, dir: &Path) {
    let ui = app.global::<Importer>();
    app.global::<Main>().invoke_go(Page::Imports);
    ui.invoke_shown();
    until("accounts", || ui.get_accounts().row_count() > 0).await;
    ui.invoke_pick_tab(1);
    ui.invoke_new_profile();
    let broken = dir.join("broken.csv");
    std::fs::write(&broken, "Date;Amount;Text\n01.12.2026;-1,00;a\n02.12.2026;-1,00;\"b\n03.12.2026;-1,00;c\n").unwrap();
    pick(&broken);
    ui.invoke_choose_sample();
    until("broken sample", || ui.get_has_sample()).await;
    turn().await;
    assert!(shows(app, "Line 3: a quote is never closed, so the lines after it are lost: “b”"));
    let sample = dir.join("sample.csv");
    std::fs::write(&sample, "Date;Amount;Text;Reference;Balance\n01.12.2026;-1,00;a;r;5,00\n").unwrap();
    pick(&sample);
    ui.invoke_choose_sample();
    until("sample", || ui.get_has_sample()).await;
    for column in 0..5 {
        for role in 0..8 {
            ui.invoke_assign(column, role);
        }
    }
    for which in 0..4 {
        ui.invoke_pick_format(which, 1);
    }
    ui.invoke_pick_header(0);
    ui.invoke_pick_header(0);
    ui.invoke_detect();
    ui.invoke_add_rule();
    ui.invoke_add_rule();
    ui.invoke_rule_field(0, 1);
    ui.invoke_rule_operator(0, 1);
    ui.invoke_rule_pattern(0, "a".into());
    ui.invoke_rule_category(0, 1);
    let rule = ui.get_rules().row_data(0).unwrap();
    assert_eq!((rule.field, rule.operator, rule.category), (1, 1, 1));
    for kind in [1, 2, 3] {
        ui.invoke_rule_kind(0, kind);
    }
    ui.invoke_rule_account(0, 1);
    ui.invoke_rule_extras(1);
    ui.invoke_rule_extras(1);
    ui.invoke_move_rule(1, -1);
    ui.invoke_delete_rule(1);
    // The blank rule moved up, so the one with a pattern was deleted.
    assert_eq!(ui.get_rules().row_count(), 1);
    assert_eq!(ui.get_rules().row_data(0).unwrap().pattern, "");
    pick(dir.join("gone.csv"));
    says(app, ToastKind::Failed, || ui.invoke_choose_sample()).await;
    ui.invoke_close_editor();

    ui.invoke_edit_rules();
    ui.invoke_add_rule();
    ui.invoke_rule_pattern(0, "everywhere".into());
    says(app, ToastKind::RulesSaved, || ui.invoke_save_editor()).await;
    on_workspace(shell, app, |_| Ok(())).await;
}

/// The database goes away under the open workspace: every screen says so and nothing is written.
async fn vanished(app: &App, workspace: &Path) {
    let (db, aside) = (workspace.join("folio.db"), workspace.join("aside.db"));
    std::fs::rename(&db, &aside).unwrap();
    let main = app.global::<Main>();
    let noticed = || main.get_notices().iter().any(|n| n.kind == NoticeKind::DatabaseChanged);
    for page in [
        Page::Overview,
        Page::Transactions,
        Page::Accounts,
        Page::Assets,
        Page::Categories,
        Page::Budgets,
        Page::Goals,
        Page::Contracts,
        Page::Calendar,
        Page::Reports,
        Page::Imports,
    ] {
        main.invoke_go(page);
        turn().await;
    }
    app.global::<Transactions>().invoke_shown();
    app.global::<folio_ui::Categories>().invoke_shown();
    app.global::<folio_ui::Categories>().invoke_add_starters();
    app.global::<folio_ui::Reports>().invoke_shown();
    app.global::<Overview>().invoke_shown();
    app.global::<Settings>().invoke_show_backups();
    app.global::<Settings>().invoke_check_data();
    app.global::<Editor>().invoke_new_transaction();
    until("noticed", noticed).await;
    settle().await;
    // Back for the list of recent workspaces, which leaves out what has no database.
    assert!(!db.exists(), "nothing was written");
    std::fs::rename(&aside, &db).unwrap();
}
