// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The start screens headless, through accessible labels, against real workspaces.

use std::time::{Duration, Instant};

use i_slint_backend_testing::{AccessibleRole, ElementHandle};

use folio_core::{AccountKind, Contract, Currency, EntryDraft, EntryKind, Interval, NoticeUnit, Recurring};
use folio_ui::{
    AccountDialog, Accounts, AccountsState, Agenda, AmountHint, BackupsState, Budgets, BudgetsState, CalendarState, Categories,
    CategoriesState, CategoryDialog, ContractDialog, Contracts, ContractsState, DataCheck, Detail, Editor, FullCheckState, GoalDialog,
    Goals, GoalsState, Home, HomeState, ImportFailure, ImportStep, Importer, ListState, Main, NoticeKind, Page, PlainExport, ProfileEditor,
    Question, RangePick, Reports, ReportsState, RowKind, Search, Settings, SettingsDialog, SplitHint, ToastKind, Transactions,
};
use slint::platform::{Key, WindowEvent};
use slint::{Model, SharedString};

use super::*;

mod dialogs;

thread_local! {
    /// The answer to the next file dialog.
    pub(super) static PICK: std::cell::Cell<Option<Vec<PathBuf>>> = const { std::cell::Cell::new(None) };
}
use crate::format;

fn press(app: &App, label: &str) {
    // A heading may carry the same text as the button.
    let found = ElementHandle::find_by_accessible_label(app, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button));
    found.unwrap_or_else(|| panic!("no element {label:?}")).invoke_accessible_default_action();
}

fn fill(app: &App, label: &str, value: &str) {
    let found = ElementHandle::find_by_accessible_label(app, label).find(|e| e.accessible_value().is_some());
    found.unwrap_or_else(|| panic!("no field {label:?}")).set_accessible_value(value);
}

fn shows(app: &App, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(app, label).next().is_some()
}

/// Picks `entry` in the menu of the open workspace.
fn menu(app: &App, entry: &str) {
    press(app, &format!("Workspace {}", app.global::<Gate>().get_workspace_name()));
    activate_last(app, entry);
}

/// Goes where `label` leads: to its tab first, then to the view or button there.
fn nav(app: &App, label: &str) {
    let tab = match label {
        "Overview" => return press(app, "Home"),
        "Calendar" => "Month",
        "Accounts and assets" | "Reports" => "Wealth",
        "Budgets" | "Goals" | "Regular payments" => "Plan",
        "Settings" | "Close workspace" => return menu(app, label),
        "Categories" => {
            menu(app, "Settings");
            return press(app, label);
        }
        _ => return press(app, label),
    };
    press(app, tab);
    press(app, label);
}

/// Presses `keys` together, the last one while the others are held.
fn chord(app: &App, keys: &[SharedString]) {
    for key in keys {
        app.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
    }
    for key in keys.iter().rev() {
        app.window().dispatch_event(WindowEvent::KeyReleased { text: key.clone() });
    }
}

/// Closes the open workspace and opens it again: a new session.
async fn reopen(shell: &Shell, app: &App) {
    let path = lock(&shell.0).prefs.recent[0].path.clone();
    app.global::<Gate>().invoke_close_workspace();
    assert!(app.global::<Gate>().get_screen() == Screen::Start);
    open(&shell.0, app, path);
    until("open again", || app.global::<Gate>().get_screen() == Screen::Open).await;
    turn().await;
}

/// A workspace with a contract whose notice deadline is near.
fn workspace_with_contract(dir: &Path) -> PathBuf {
    let path = dir.join("Vertrag");
    let mut workspace = wf::create_workspace(&path).unwrap();
    let account = wf::create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let today = dates::today();
    let gym = Recurring {
        to_account_id: None,
        payee: None,
        note: String::new(),
        id: uuid::Uuid::now_v7(),
        account_id: account,
        amount_cents: -2_990,
        interval: Interval::Monthly,
        start: today,
        end: None,
        category_id: None,
        description: "Gym".into(),
        settled_until: None,
        contract: Some(Contract {
            term_until: today + time::Duration::days(60),
            notice: Some((1, NoticeUnit::Month)),
            renewal_months: Some(12),
            reminder_days: 60,
        }),
    };
    wf::save_recurring(&mut workspace, gym, today).unwrap();
    path
}

/// Both first-start questions on one screen. Ticking the update check and going on would ask the server, so the
/// last round only records the answer.
async fn first_start(shell: &Shell, app: &App) {
    let (settings, update) = (app.global::<folio_ui::Settings>(), app.global::<folio_ui::Update>());
    for (button, ticked) in [("Cancel", true), ("Continue", false)] {
        {
            let mut state = lock(&shell.0);
            (state.prefs.app_menu, state.prefs.update_check) = (0, 0);
        }
        settings.set_menu_asking(true);
        update.set_asking(true);
        turn().await;
        assert!(shows(app, "Add Folio to your app menu"));
        if ticked {
            activate(app, "Check for updates once a day");
        }
        press(app, button);
        turn().await;
        assert!(!shows(app, "Before you start"), "{button}");
        let state = lock(&shell.0);
        assert!(state.prefs.app_menu == 2 && state.prefs.update_check == 2, "{button}: nothing turned on, not asked again");
    }
    let answer = std::rc::Rc::new(std::cell::Cell::new(None));
    let (given, weak) = (answer.clone(), app.as_weak());
    update.on_answer(move |yes| {
        given.set(Some(yes));
        weak.unwrap().global::<folio_ui::Update>().set_asking(false);
    });
    update.set_asking(true);
    turn().await;
    activate(app, "Check for updates once a day");
    press(app, "Continue");
    assert_eq!(answer.get(), Some(true), "what is ticked is taken");
}

/// A found release: the notice, then the question before anything is downloaded.
async fn update_notice_and_question(shell: &Shell, app: &App) {
    let ui = app.global::<folio_ui::Update>();
    assert!(!ui.get_offered() && !ui.get_asking(), "a build without a version and keys never asks");
    let release = serde_json::from_str(r#"{"version":"9.0.0","notes":{"en":"Faster search."}}"#).unwrap();
    update::found(&shell.0, app, release);
    turn().await;
    assert!(shows(app, "Folio 9.0.0 is available") && ui.get_manual(), "no file for this copy");
    ui.set_manual(false);
    turn().await;
    press(app, "Update…");
    turn().await;
    assert!(shows(app, "Download") && shows(app, "Faster search."));
    press(app, "Cancel");
    turn().await;
    assert!(!shows(app, "Download"));
    press(app, "Not now");
    turn().await;
    assert!(!shows(app, "Folio 9.0.0 is available"));
    let again = serde_json::from_str(r#"{"version":"9.0.0"}"#).unwrap();
    update::found(&shell.0, app, again);
    turn().await;
    assert!(!shows(app, "Folio 9.0.0 is available"), "put away until the next start");
    let settings = app.global::<folio_ui::Settings>();
    assert!(!settings.get_menu_asking(), "not an AppImage");
    lock(&shell.0).prefs.app_menu = 0;
    settings.invoke_answer_menu(false);
    assert!(lock(&shell.0).prefs.app_menu != 0, "asked once");
    let file = std::env::temp_dir().join(format!("folio-test-update-{}", std::process::id()));
    std::fs::write(&file, "new").unwrap();
    let pending = || crate::update::Pending { install: crate::update::Install::Setup, file: file.clone() };
    update::downloaded(&shell.0, app, pending());
    turn().await;
    std::fs::remove_file(&file).unwrap();
    press(app, "Restart now");
    turn().await;
    assert!(shows(app, "Download") && !shows(app, "Restart now"), "a lost file is asked for again, Folio stays");
    press(app, "Cancel");
    std::fs::write(&file, "new").unwrap();
    update::downloaded(&shell.0, app, pending());
    turn().await;
    let newer = serde_json::from_str(r#"{"version":"9.1.0"}"#).unwrap();
    update::found(&shell.0, app, newer);
    turn().await;
    assert!(!file.exists(), "the older download is dropped");
    press(app, "Restart now");
    turn().await;
    assert!(shows(app, "Update to Folio 9.1.0?"));
    press(app, "Cancel");
    let same = serde_json::from_str(r#"{"version":"9.0.0"}"#).unwrap();
    update::found(&shell.0, app, same);
    std::fs::write(&file, "new").unwrap();
    update::downloaded(&shell.0, app, pending());
    turn().await;
    assert!(shows(app, "Restart now"), "asked, not restarted");
    let tried = {
        let mut state = lock(&shell.0);
        (state.prefs.update_check, state.prefs.update_tried) = (1, 0);
        state.prefs.update_tried
    };
    update::check_if_due(&shell.0, app);
    assert_eq!(lock(&shell.0).prefs.update_tried, tried, "no check behind an open dialog");
    lock(&shell.0).prefs.update_check = 0;
    press(app, "Later");
    turn().await;
    assert!(shows(app, "Folio 9.0.0 is ready to install") && file.exists());
    assert!(lock(&shell.0).update.take_pending().is_none(), "closing installs nothing");
    assert!(!file.exists());
    ui.set_dialog(folio_ui::UpdateDialog::OtherWindow);
    turn().await;
    assert!(shows(app, "Try again"));
    press(app, "Cancel");
    turn().await;
    assert!(!shows(app, "Try again"));
    lock(&shell.0).prefs.update_to = "9.0.0".into();
    assert!(update::note_unfinished(&shell.0, "1.0.0"));
    assert!(!update::note_unfinished(&shell.0, "1.0.0"), "said once");
    lock(&shell.0).prefs.update_to = "9.0.0".into();
    assert!(!update::note_unfinished(&shell.0, "9.0.0"));
}

/// The main window of an open workspace: notices, pages, the narrow window and restoring an export.
async fn main_window(shell: &Shell, app: &App, dir: &Path) {
    let screen = || app.global::<Gate>().get_screen();
    let main = app.global::<Main>();
    let (contract, zip) = (workspace_with_contract(dir), dir.join("Vertrag - Export.zip"));
    let mut workspace = wf::open_workspace(&contract).unwrap();
    wf::load_workspace(&mut workspace).unwrap();
    let style = wf::CsvStyle { delimiter: b';', decimal: ',', headers: [""; 11], kinds: [""; 3] };
    wf::export_workspace(&mut workspace, &zip, &style).unwrap();
    drop(workspace);
    open(&shell.0, app, contract);
    until("open with a contract", || screen() == Screen::Open).await;
    assert_eq!(main.get_notices().row_count(), 1);
    until("full check done", || main.get_full_check() == FullCheckState::Done).await;
    assert!(shows(app, "Workspace checked"));
    update_notice_and_question(shell, app).await;
    // Home names the deadline in its side panel.
    let deadline = main.get_notices().row_data(0).expect("the reminder");
    press(app, &format!("Cancel {} by {}", deadline.name, deadline.detail));
    assert!(main.get_page() == Page::Contracts);
    turn().await;
    press(app, "Dismiss");
    assert_eq!(main.get_notices().row_count(), 0);

    // Narrow, the tabs get a row of their own and lead to the same views.
    app.window().set_size(slint::LogicalSize::new(420., 900.));
    press(app, "Wealth");
    assert!(main.get_page() == Page::Accounts);
    nav(app, "Reports");
    assert!(main.get_page() == Page::Reports);
    nav(app, "Accounts and assets");
    assert!(main.get_page() == Page::Accounts);
    // A focused tab is rebuilt where the bar changes its shape; the shortcuts must outlive that.
    app.window().set_size(slint::LogicalSize::new(710., 900.));
    settle().await;
    chord(app, &[Key::Tab.into()]);
    settle().await;
    app.window().set_size(slint::LogicalSize::new(690., 900.));
    settle().await;
    chord(app, &[Key::Control.into(), "n".into()]);
    until("the editor after the bar was rebuilt", || app.global::<Editor>().get_open()).await;
    app.global::<Editor>().invoke_cancel();
    turn().await;
    // Tall enough for every card: what is below the window cannot be pressed.
    app.window().set_size(slint::LogicalSize::new(1100., 2600.));

    // An untouched form closes at once; one with typed text asks before it is dropped.
    nav(app, "Accounts and assets");
    let form = || app.global::<folio_ui::Accounts>().get_dialog();
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    settle().await;
    chord(app, &[Key::Escape.into()]);
    assert!(form() == folio_ui::AccountDialog::None);
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    settle().await;
    ElementHandle::find_by_accessible_label(app, "Name").next().unwrap().invoke_accessible_default_action();
    turn().await;
    chord(app, &["a".into()]);
    chord(app, &[Key::Escape.into()]);
    turn().await;
    assert!(form() == folio_ui::AccountDialog::Form);
    press(app, "Keep editing");
    turn().await;
    press(app, "Cancel");
    turn().await;
    press(app, "Discard");
    assert!(form() == folio_ui::AccountDialog::None);
    settle().await;

    // One click beside a form closes it and does what it would do without it; typed input is asked about first.
    let click = |label: &str| {
        let button = |e: &ElementHandle| e.accessible_role() == Some(AccessibleRole::Button);
        let found = ElementHandle::find_by_accessible_label(app, label).find(button).unwrap();
        let (at, size) = (found.absolute_position(), found.size());
        let position = slint::LogicalPosition::new(at.x + size.width / 2., at.y + size.height / 2.);
        let button = slint::platform::PointerEventButton::Left;
        app.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    settle().await;
    click("Reports");
    until("the other view", || main.get_page() == Page::Reports).await;
    assert!(form() == folio_ui::AccountDialog::None);
    nav(app, "Accounts and assets");
    turn().await;
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    settle().await;
    ElementHandle::find_by_accessible_label(app, "Name").next().unwrap().invoke_accessible_default_action();
    turn().await;
    chord(app, &["a".into()]);
    click("Reports");
    turn().await;
    assert!(form() == folio_ui::AccountDialog::Form && main.get_page() == Page::Accounts);
    press(app, "Discard");
    until("the view that was clicked", || main.get_page() == Page::Reports).await;
    settle().await;

    // A click answered with "keep editing" is forgotten: a later discard goes nowhere.
    nav(app, "Accounts and assets");
    turn().await;
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    settle().await;
    ElementHandle::find_by_accessible_label(app, "Name").next().unwrap().invoke_accessible_default_action();
    turn().await;
    chord(app, &["a".into()]);
    click("Reports");
    turn().await;
    chord(app, &[Key::Escape.into()]);
    turn().await;
    chord(app, &[Key::Escape.into()]);
    turn().await;
    press(app, "Discard");
    assert!(form() == folio_ui::AccountDialog::None);
    settle().await;
    settle().await;
    assert!(main.get_page() == Page::Accounts, "the forgotten click stays forgotten");

    reopen(shell, app).await;
    assert!(main.get_page() == Page::Overview, "a new session starts on the overview");
    assert_eq!(main.get_notices().row_count(), 1, "the reminder returns");

    lock(&shell.0).prefs.start_page = 3;
    reopen(shell, app).await;
    assert!(main.get_page() == Page::Budgets, "a new session starts on the chosen page");
    lock(&shell.0).prefs.start_page = 0;
    reopen(shell, app).await;

    // The shortcuts still work after the focused control is gone with its notice. On an empty page
    // the notice is the last thing the keyboard reaches.
    // The keyboard reaches a notice where it is shown.
    nav(app, "Regular payments");
    turn().await;
    chord(app, &[Key::Backtab.into()]);
    chord(app, &[Key::Return.into()]);
    assert_eq!(main.get_notices().row_count(), 0, "the keyboard reaches the notice");
    turn().await;
    chord(app, &[Key::Control.into(), "n".into()]);
    until("the editor after a dismissed notice", || app.global::<Editor>().get_open()).await;
    chord(app, &[Key::Escape.into()]);
    turn().await;
    nav(app, "Close workspace");

    // A restored export announces its contract at once.
    press(app, "Import a workspace");
    check_restore(&shell.0, app, zip);
    until("contract export checked", || app.global::<Gate>().get_restore_check() == Check::Ok).await;
    fill(app, "Name", "Vertrag neu");
    press(app, "Import");
    until("reminder after restore", || screen() == Screen::Open && main.get_notices().row_count() == 1).await;
    nav(app, "Close workspace");
}

/// A workspace with a transaction today, one last year and enough rows for several pages.
fn workspace_with_history(dir: &Path) -> PathBuf {
    let path = dir.join("Verlauf");
    let mut workspace = wf::create_workspace(&path).unwrap();
    let account = wf::create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let today = dates::today();
    // Without payee and description: the row is named by its kind.
    let nameless = EntryDraft {
        account_id: account,
        date: today.replace_year(today.year() - 1).unwrap_or(today - time::Duration::days(365)),
        amount_cents: 900,
        kind: EntryKind::Income,
        description: String::new(),
        category_id: None,
        splits: Vec::new(),
        counterparty: None,
        counterparty_iban: None,
    };
    record(&mut workspace, nameless, None);
    // Enough that their menu can be searched.
    let [.., food, _, _, _, _] = ["Auto", "Bank", "Cafe", "Dach", "Essen", "Fahrt", "Garten", "Haus", "Zoo"]
        .map(|name| wf::create_category(&mut workspace, name, None, Default::default()).unwrap());
    let mut spend = |date, cents, description: &str| {
        let draft = EntryDraft {
            account_id: account,
            date,
            amount_cents: cents,
            kind: EntryKind::Expense,
            description: description.into(),
            // One of them has a category, so the overview has a share to follow.
            category_id: (cents == 100).then_some(food),
            splits: Vec::new(),
            counterparty: None,
            counterparty_iban: None,
        };
        // The file of the antique is lost below.
        let file = (description == "Antique").then(|| wf::NewFile { name: "bill.pdf".into(), content: b"%PDF-1.4".to_vec() });
        record(&mut workspace, draft, file)
    };
    spend(today.replace_year(today.year() - 1).unwrap_or(today - time::Duration::days(365)), 700, "Antique");
    for i in 0..250 {
        spend(today, 100 + i, "Bread");
    }
    std::fs::remove_dir_all(path.join("blobs")).unwrap();
    std::fs::create_dir(path.join("blobs")).unwrap();
    path
}

fn record(workspace: &mut wf::Workspace, draft: EntryDraft, file: Option<wf::NewFile>) -> uuid::Uuid {
    let draft = wf::TransactionDraft::Entry(draft);
    let save = wf::SaveTransaction { draft, editing: None, due: None, add: file.into_iter().collect(), remove: Vec::new() };
    wf::save_transaction(workspace, save).unwrap().entry
}

/// The transaction list: periods, search, paging and the keyboard.
async fn transactions(shell: &Shell, app: &App, dir: &Path) {
    let list = app.global::<Transactions>();
    let ready = || list.get_state() == ListState::Ready;
    let count = || list.get_total();
    open(&shell.0, app, workspace_with_history(dir));
    until("open", || app.global::<Gate>().get_screen() == Screen::Open).await;
    press(app, "Transactions");
    until("this year", || ready() && count() == 250).await;
    assert_eq!(list.get_rows().row_count(), 250, "one row each");
    assert!(list.get_expenses().starts_with('−'));

    // A page further down is a placeholder until it arrives.
    let far = || list.get_rows().row_data(240).unwrap();
    assert!(far().kind == RowKind::Loading);
    until("third page", || far().kind == RowKind::Entry).await;
    assert!(far().title == "Bread");

    let totals = || ElementHandle::find_by_accessible_label(app, "Payee").next().map(|e| e.absolute_position().y);
    turn().await;
    let unfiltered = totals();
    list.invoke_pick_period(3);
    until("this year", || ready() && list.get_period() == 3).await;
    turn().await;
    press(app, "Previous period");
    until("last year", || ready() && count() == 2).await;
    turn().await;
    assert!(unfiltered.is_some() && totals() == unfiltered, "picking a filter moves nothing");
    app.global::<Gate>().invoke_pick_language(1);
    turn().await;
    assert!(shows(app, "Differenz"), "the sums in the panel");
    assert!(shows(app, "Einnahme, +9,00 €"), "one row of that kind");
    app.global::<Gate>().invoke_pick_language(2);
    press(app, "Clear");
    until("cleared", || ready() && count() == 250).await;

    // Plain files are confirmed first. Confirming would open the system's save dialog or viewer.
    turn().await;
    assert_eq!(list.get_total(), 250);
    for (entry, kind, title) in
        [("As a CSV file", PlainExport::Csv, "Export transactions as CSV"), ("Print as PDF", PlainExport::Print, "Print as PDF")]
    {
        press(app, "Export list");
        turn().await;
        press(app, entry);
        turn().await;
        assert!(list.get_asked() == kind && shows(app, title));
        chord(app, &[Key::Escape.into()]);
        turn().await;
        assert!(list.get_asked() == PlainExport::None && !shows(app, title));
    }

    // A range picked by hand: here today alone.
    let range = app.global::<RangePick>();
    turn().await;
    press(app, "Period");
    turn().await;
    press(app, "Custom range…");
    until("picker", || shows(app, "Previous month")).await;
    assert_eq!(range.get_months().row_count(), 2);
    let now = dates::today();
    let today = format::date(now);
    press(app, &today);
    assert!(range.get_from() != 0 && range.get_to() == 0);
    let key = now.year() * 512 + i32::from(u8::from(now.month())) * 32 + i32::from(now.day());
    assert_eq!(range.get_from(), key, "the day that was pressed");
    press(app, "Apply");
    turn().await;
    until("today only", || list.get_period() == 6 && !list.get_busy() && ready() && count() == 250).await;
    assert!(list.get_custom_from() == key && list.get_custom_to() == key);
    turn().await;
    assert!(!shows(app, "Previous month"), "closed");
    // Paging moves by a month; Escape closes without picking.
    press(app, "Period");
    turn().await;
    press(app, "Custom range…");
    until("picker again", || shows(app, "Previous month")).await;
    let shown = range.get_months().row_data(0).unwrap();
    press(app, "Previous month");
    assert!(range.get_months().row_data(1).unwrap() == shown);
    chord(app, &[Key::Escape.into()]);
    turn().await;
    assert!(!shows(app, "Previous month") && list.get_period() == 6);
    press(app, "Clear");
    until("the year again", || ready() && count() == 250 && list.get_period() == 0).await;

    // A long menu is searched; what is picked is what was seen, not its place in the short list.
    turn().await;
    press(app, "Category");
    turn().await;
    fill(app, "Search", "zO");
    turn().await;
    // Rows say "No category" too: only the menu's entries are buttons.
    let offered = |label| ElementHandle::find_by_accessible_label(app, label).any(|e| e.accessible_role() == Some(AccessibleRole::Button));
    assert!(offered("Zoo") && !offered("Haus") && !offered("No category"));
    press(app, "Zoo");
    until("only Zoo", || list.get_state() == ListState::NothingFound).await;
    assert_eq!(list.get_category(), 10);
    // The keyboard is back with the window.
    turn().await;
    press(app, "Category");
    turn().await;
    assert!(offered("Haus"), "the search starts empty again");
    chord(app, &[Key::Escape.into()]);
    turn().await;
    assert!(!offered("Haus"), "closed");
    chord(app, &[Key::Control.into(), "n".into()]);
    until("the keyboard stays", || app.global::<Editor>().get_open()).await;
    chord(app, &[Key::Escape.into()]);
    reopen(shell, app).await;
    press(app, "Transactions");
    until("unfiltered again", || ready() && count() == 250).await;
    assert!(list.get_category() == 0 && list.get_period() == 0, "closing forgets the filters");

    // The search in the top bar covers all history and forgives a typo; the list says what it shows.
    let search = app.global::<Search>();
    press(app, "Search everywhere");
    turn().await;
    fill(app, "Search", "Antiqe");
    until("found", || search.get_hits().iter().any(|h| h.kind == 4)).await;
    search.invoke_choose(search.get_hits().iter().find(|h| h.kind == 4).unwrap().at);
    until("listed", || ready() && count() == 1).await;
    assert!(!search.get_open() && list.get_search() != "");
    details(shell, app).await;
    until("deleted", || list.get_state() == ListState::NothingFound).await;
    press(app, "Remove search");
    until("cleared again", || ready() && count() == 250).await;
    assert_eq!(list.get_search(), "");

    // A new notice leaves the keyboard where someone is typing.
    chord(app, &[Key::Control.into(), "k".into()]);
    until("search by keyboard", || app.global::<Search>().get_open()).await;
    turn().await;
    main_window::add_notices(app, &[wf::Notice::DatabaseDamaged { reason: "x".into() }]);
    // A database changed under the app is said in the app's own words, on pages and after actions.
    assert_eq!(detail::error_text(app, &wf::Error::FileChanged), "");
    detail::failed(app, &wf::Error::FileChanged);
    assert!(app.global::<Main>().get_toast().kind == ToastKind::DatabaseChanged);
    let changed = |n: &folio_ui::Notice| n.kind == folio_ui::NoticeKind::DatabaseChanged;
    assert_eq!(app.global::<Main>().get_notices().iter().filter(changed).count(), 1);
    turn().await;
    chord(app, &["b".into()]);
    assert_eq!(app.global::<Search>().get_text(), "b");
    chord(app, &[Key::Escape.into()]);
    until("search closed", || !app.global::<Search>().get_open()).await;
    turn().await;
    let position = slint::LogicalPosition::new(400., 800.);
    app.window().dispatch_event(WindowEvent::PointerMoved { position });
    turn().await;

    // Far down, a button leads back to the top.
    assert!(!shows(app, "Back to top"), "not a screen down yet");
    app.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -4000. });
    until("far down", || shows(app, "Back to top")).await;
    press(app, "Back to top");
    until("at the top", || !shows(app, "Back to top")).await;
    // The shortcuts survive the button hiding itself.
    chord(app, &[Key::Control.into(), "n".into()]);
    until("the editor", || app.global::<Editor>().get_open()).await;
    chord(app, &[Key::Escape.into()]);
    turn().await;

    // Amounts follow the language.
    let before = list.get_expenses();
    app.global::<Gate>().invoke_pick_language(1);
    assert!(list.get_expenses().contains(',') && list.get_expenses() != before);
    assert!(list.get_rows().row_data(1).unwrap().amount.ends_with(" €"));
    app.global::<Gate>().invoke_pick_language(2);
    assert_eq!(list.get_expenses(), before);

    editing(shell, app).await;
    home(app).await;
    accounts(app).await;
    categories(app).await;
    budgets(app).await;
    goals(shell, app).await;
    contracts(app).await;
    calendar(app).await;
    reports(app).await;
    let budgets = app.global::<Budgets>();
    try_again(app, "Budgets", || budgets.set_state(BudgetsState::Failed), || budgets.get_state() == BudgetsState::Ready).await;
    let goals = app.global::<Goals>();
    try_again(app, "Goals", || goals.set_state(GoalsState::Failed), || goals.get_state() == GoalsState::Ready).await;
    let contracts = app.global::<Contracts>();
    try_again(app, "Regular payments", || contracts.set_state(ContractsState::Failed), || contracts.get_state() == ContractsState::Ready)
        .await;
    let calendar = app.global::<Agenda>();
    try_again(app, "Calendar", || calendar.set_state(CalendarState::Failed), || calendar.get_state() == CalendarState::Ready).await;
    let reports = app.global::<Reports>();
    try_again(app, "Reports", || reports.set_state(ReportsState::Failed), || reports.get_state() == ReportsState::Ready).await;
    settings(shell, app, dir).await;
    imports(shell, app, dir).await;

    // The next session starts without the filters.
    nav(app, "Close workspace");
    assert!(list.get_search() == "" && list.get_rows().row_count() == 0);
}

/// The settings: date style, data check and closing the workspace.
async fn settings(shell: &Shell, app: &App, dir: &Path) {
    let ui = app.global::<Settings>();
    let dialog = || ui.get_dialog();
    nav(app, "Settings");
    turn().await;

    ui.invoke_pick_date_style(1);
    assert_eq!(lock(&shell.0).prefs.date_style, 1);
    assert_eq!(format::date(time::macros::date!(2026 - 12 - 03)), "2026-12-03");
    assert_eq!(app.global::<folio_ui::Dates>().get_style(), 1, "the screens write dates that way too");
    ui.invoke_pick_date_style(0);

    app.global::<Settings>().invoke_show(folio_ui::SettingsSection::Workspace);
    turn().await;
    press(app, "Check now");
    until("checked", || ui.get_check() != DataCheck::Running).await;
    app.global::<Settings>().invoke_show(folio_ui::SettingsSection::About);
    turn().await;
    press(app, "Show licenses");
    turn().await;
    press(app, "Folio");
    assert!(ui.get_license() == 0 && ui.get_license_text().row_count() > 10);
    turn().await;
    press(app, "All licenses");
    turn().await;
    chord(app, &[Key::Escape.into()]);
    assert!(dialog() == SettingsDialog::None, "Escape closes the licenses");
    turn().await;
    // The reader keeps the keyboard: the first Tab is its "Close".
    press(app, "Show licenses");
    assert!(shows(app, "Close"));
    turn().await;
    chord(app, &[Key::Tab.into()]);
    chord(app, &[Key::Return.into()]);
    assert!(dialog() == SettingsDialog::None && !app.global::<Editor>().get_open());
    turn().await;

    versions(shell, app, dir).await;
    exports(shell, app, dir).await;

    app.global::<Settings>().invoke_show(folio_ui::SettingsSection::Workspace);
    turn().await;
    nav(app, "Close workspace");
    assert!(app.global::<Gate>().get_screen() == Screen::Start);
    let path = lock(&shell.0).prefs.recent[0].path.clone();
    open(&shell.0, app, path);
    until("open again", || app.global::<Gate>().get_screen() == Screen::Open).await;
    turn().await;
}

/// Saving a version, a second location, and going back: the old state returns.
async fn versions(shell: &Shell, app: &App, dir: &Path) {
    let ui = app.global::<Settings>();
    let gate = app.global::<Gate>();
    let ready = || ui.get_backups_state() == BackupsState::Ready && !ui.get_saving();
    let accounts = || {
        let state = lock(&shell.0);
        let runner = &state.session.as_ref().expect("a session").runner;
        runner.submit(Priority::User, |v| wf::account_balances(v).map(|a| a.len())).recv().unwrap().unwrap()
    };
    app.global::<Settings>().invoke_show(folio_ui::SettingsSection::Backups);
    until("versions listed", ready).await;
    turn().await;
    let before = accounts();
    let count = ui.get_versions().row_count();
    press(app, "Save a version now");
    until("saved by hand", || ready() && ui.get_versions().row_count() > 0 && ui.get_versions().row_data(0).unwrap().reason == 1).await;
    assert!(ui.get_versions().row_count() >= count.min(7));
    {
        let state = lock(&shell.0);
        let runner = &state.session.as_ref().expect("a session").runner;
        let added = runner.submit(Priority::User, |v| wf::create_account(v, "Danach", AccountKind::Cash, Currency::EUR, 0, None));
        added.recv().unwrap().unwrap();
    }
    assert_eq!(accounts(), before + 1);

    let usb = dir.join("usb");
    std::fs::create_dir(&usb).unwrap();
    {
        let state = lock(&shell.0);
        let runner = &state.session.as_ref().expect("a session").runner;
        let attached = runner.submit(Priority::User, |v| {
            let account_id = wf::account_balances(v).unwrap()[0].0.id;
            let draft = EntryDraft {
                account_id,
                date: time::macros::date!(2026 - 11 - 02),
                amount_cents: 1,
                kind: EntryKind::Expense,
                description: "Receipt".into(),
                category_id: None,
                splits: Vec::new(),
                counterparty: None,
                counterparty_iban: None,
            };
            record(v, draft, Some(wf::NewFile { name: "receipt.pdf".into(), content: b"%PDF-1.4 r".to_vec() }))
        });
        attached.recv().unwrap();
        let to = usb.clone();
        runner.submit(Priority::User, move |v| wf::set_backup_mirror(v, Some(&to))).recv().unwrap().unwrap();
    }
    ui.invoke_back_up();
    until("a backup there", || ready() && ui.get_backups().row_count() == 1).await;
    assert!(ui.get_reachable());
    // A damaged one is refused in the dialog; the workspace stays open.
    let snapshots = std::fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path().join("snapshots");
    let backup =
        std::fs::read_dir(snapshots).unwrap().map(|f| f.unwrap().path()).find(|p| p.extension().is_some_and(|e| e == "db")).unwrap();
    let good = std::fs::read(&backup).unwrap();
    std::fs::write(&backup, b"torn").unwrap();
    ui.invoke_ask_backup(0);
    turn().await;
    ui.invoke_restore_version();
    until("a torn backup refused", || gate.get_failure() == Failure::BadExport && !ui.get_saving()).await;
    assert!(ui.get_dialog() == SettingsDialog::RestoreBackup && gate.get_screen() == Screen::Open);
    ui.invoke_cancel();
    std::fs::write(&backup, good).unwrap();
    // Restoring it goes the way of a version: confirmed in the dialog, then the workspace opens again.
    // An attachment that is lost everywhere does not stop it; opening says which.
    let root = lock(&shell.0).prefs.recent[0].path.clone();
    let folder = std::fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path();
    let blobs = [root.join("blobs"), folder.join("blobs")];
    for (i, blobs) in blobs.iter().enumerate() {
        std::fs::rename(blobs, dir.join(format!("aside-{i}"))).unwrap();
    }
    std::fs::create_dir(&blobs[0]).unwrap();
    ui.invoke_ask_backup(0);
    turn().await;
    assert!(ui.get_dialog() == SettingsDialog::RestoreBackup && shows(app, "Restore"));
    // The question names the date the list shows, not the file.
    assert_eq!(ui.get_target(), ui.get_backups().row_data(0).unwrap().name);
    app.global::<Main>().set_toast(Default::default());
    ui.invoke_restore_version();
    until("back at the backup", || {
        gate.get_screen() == Screen::Open && app.global::<Main>().get_toast().kind == ToastKind::VersionRestored
    })
    .await;
    assert_eq!(accounts(), before + 1);
    assert!(app.global::<Main>().get_notices().iter().any(|n| n.kind == NoticeKind::AttachmentMissing));
    std::fs::remove_dir_all(&blobs[0]).unwrap();
    for (i, blobs) in blobs.iter().enumerate() {
        std::fs::rename(dir.join(format!("aside-{i}")), blobs).unwrap();
    }
    // A backup that is missing is made up after the check on opening.
    nav(app, "Close workspace");
    let snapshots = folder.join("snapshots");
    std::fs::remove_dir_all(&snapshots).unwrap();
    std::fs::create_dir(&snapshots).unwrap();
    open(&shell.0, app, root);
    until("backed up after the check", || gate.get_screen() == Screen::Open && std::fs::read_dir(&snapshots).unwrap().count() > 0).await;
    turn().await;
    nav(app, "Settings");
    turn().await;
    ui.invoke_show(folio_ui::SettingsSection::Backups);
    until("the backups again", || ready() && ui.get_reachable()).await;
    ui.invoke_pick_keep(0);
    until("fewer kept", || ready() && ui.get_keep() == 0).await;
    std::fs::remove_dir_all(&usb).unwrap();
    ui.invoke_back_up();
    until("out of reach", || ready() && !ui.get_reachable()).await;
    assert!(app.global::<Main>().get_notices().iter().any(|n| n.kind == NoticeKind::MirrorUnavailable));
    ui.invoke_ask_remove_mirror();
    turn().await;
    assert!(ui.get_dialog() == SettingsDialog::RemoveMirror && ui.get_mirror() != "");
    activate_last(app, "Remove");
    until("removed", || ready() && ui.get_mirror() == "").await;
    turn().await;

    // The version saved above is the newest by hand.
    let by_hand = (0..ui.get_versions().row_count()).find(|i| ui.get_versions().row_data(*i).unwrap().reason == 1).expect("by hand");
    ui.invoke_ask_version(i32::try_from(by_hand).unwrap());
    turn().await;
    ui.invoke_restore_version();
    until("back at the version", || gate.get_screen() == Screen::Open && ui.get_dialog() == SettingsDialog::None).await;
    until("the overview is up", || app.global::<Main>().get_toast().kind == ToastKind::VersionRestored).await;
    assert_eq!(accounts(), before);
    turn().await;
    nav(app, "Settings");
    turn().await;
}

/// The plain export is confirmed first; an app profile written here is read back and applied.
async fn exports(shell: &Shell, app: &App, dir: &Path) {
    let ui = app.global::<Settings>();
    let gate = app.global::<Gate>();
    app.global::<Settings>().invoke_show(folio_ui::SettingsSection::Export);
    turn().await;
    press(app, "Export everything as ZIP …");
    turn().await;
    assert!(ui.get_dialog() == SettingsDialog::ExportZip);
    chord(app, &[Key::Escape.into()]);
    assert!(ui.get_dialog() == SettingsDialog::None);
    turn().await;

    // As another workspace would have written it: only settings, one of them unknown here.
    let file = dir.join("profile.json");
    let settings = wf::Settings { theme: Some("dark".into()), lang: Some("en".into()), date_format: Some("iso".into()) };
    let mut profile = wf::AppProfile::default();
    profile.settings = Some(settings);
    wf::write_app_profile(&file, &profile).unwrap();
    super::settings::import_from(&shell.0, app, file);
    until("asked", || ui.get_dialog() == SettingsDialog::Profile).await;
    assert!(ui.get_importing() && ui.get_has_settings() && !ui.get_has_categories());
    turn().await;
    activate_last(app, "Import");
    until("applied", || app.global::<Main>().get_toast().kind == ToastKind::ProfileApplied).await;
    let kept = |state: &State| (state.prefs.theme, state.prefs.language, state.prefs.date_style);
    assert_eq!(kept(&lock(&shell.0)), (2, 2, 1));
    gate.invoke_pick_theme(0);
    app.invoke_set_scheme(0);
    ui.invoke_pick_date_style(0);

    // The look: the text size, and the font PDFs are written in, which follows the app's until one is picked.
    let look = || {
        let state = lock(&shell.0);
        (state.prefs.text_size, state.prefs.pdf_family().to_owned())
    };
    ui.invoke_pick_text_size(2);
    ui.invoke_pick_pdf_font(1);
    assert_eq!(look(), (1, crate::fonts::DEFAULT.to_owned()));
    ui.invoke_pick_pdf_font(0);
    ui.invoke_pick_text_size(1);
    assert_eq!(look(), (0, String::new()));
    turn().await;

    // An attachment whose file is gone is not in the ZIP, and the app says so.
    on_workspace(shell, app, |v| {
        let account = wf::create_account(v, "Export", AccountKind::Cash, Currency::EUR, 0, None)?;
        let draft = EntryDraft {
            account_id: account,
            date: super::dates::today(),
            kind: EntryKind::Expense,
            amount_cents: 100,
            description: "Lost".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
            splits: Vec::new(),
        };
        let file = wf::NewFile { name: "lost.pdf".into(), content: b"%PDF-1.7 lost".to_vec() };
        record(v, draft, Some(file));
        Ok(())
    })
    .await;
    let blobs = lock(&shell.0).session.as_ref().unwrap().path.join("blobs");
    for folder in std::fs::read_dir(blobs).unwrap() {
        for blob in std::fs::read_dir(folder.unwrap().path()).unwrap() {
            std::fs::remove_file(blob.unwrap().path()).unwrap();
        }
    }
    PICK.set(Some(vec![dir.join("lossy.zip")]));
    ui.invoke_export_zip("Export".into(), Default::default(), Default::default());
    let main = app.global::<Main>();
    until("the loss said", || main.get_notices().iter().any(|n| n.kind == NoticeKind::ExportLost && n.count > 0)).await;
}

/// Runs `job` on the open workspace and waits for its result.
async fn on_workspace<T: Send + 'static>(
    shell: &Shell,
    app: &App,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<T> + Send + 'static,
) -> T {
    let got = Arc::new(std::sync::Mutex::new(None));
    let put = got.clone();
    detail::run(&shell.0, app, job, move |_, _, outcome| *put.lock().unwrap() = Some(outcome.unwrap()));
    until("job done", || got.lock().unwrap().is_some()).await;
    got.lock().unwrap().take().unwrap()
}

/// The profile editor keeps what it does not show, guesses a new profile's columns from the picked file, and deletes.
async fn bank_profiles(shell: &Shell, app: &App) {
    use folio_core::{BankProfile, Columns, ImportRule, RuleField, RuleOperator};
    let ui = app.global::<Importer>();
    let position = |name: &str| ui.get_profiles().iter().position(|p| p.name == name).and_then(|i| i32::try_from(i).ok());
    let mut old = BankProfile::new("Alt");
    old.global_rules = false;
    old.delimiter = '#';
    old.columns = Columns { description: vec![2], counterparty_iban: vec![3], bank_category: vec![4], ..Columns::default() };
    old.columns.amount = 1;
    let rule = |field, description: Option<&str>| ImportRule {
        id: uuid::Uuid::now_v7(),
        bank_profile_id: Some(old.id),
        position: i64::from(description.is_some()),
        field,
        operator: RuleOperator::StartsWith,
        pattern: "DE".into(),
        description: description.map(str::to_owned),
        category_id: None,
        transfer_account_id: None,
        kind: None,
    };
    let rules = vec![rule(RuleField::CounterpartyIban, None), rule(RuleField::BankCategory, Some("Neu"))];
    let (kept, kept_rules) = (old.clone(), rules.clone());
    on_workspace(shell, app, move |v| wf::save_bank_profile(v, kept, kept_rules)).await;

    ui.invoke_pick_tab(1);
    ui.invoke_shown();
    until("profiles read", || position("Alt").is_some()).await;
    ui.invoke_edit_profile(position("Alt").unwrap());
    turn().await;
    assert!(ui.get_editor() == ProfileEditor::Profile && ui.get_ready() && ui.get_rules().row_count() == 2);
    fill(app, "Name", "Alt 2");
    turn().await;
    // A link to a tab, such as "Import rules" on the categories page, keeps the profile being edited.
    ui.invoke_pick_tab(0);
    assert!(ui.get_editor() == ProfileEditor::Profile);
    press(app, "Save");
    until("saved", || ui.get_editor() == ProfileEditor::None && position("Alt 2").is_some()).await;
    let id = old.id;
    let (saved, saved_rules) =
        on_workspace(shell, app, move |v| Ok(wf::bank_profiles(v)?.into_iter().find(|(p, _)| p.id == id))).await.unwrap();
    assert_eq!(saved, BankProfile { name: "Alt 2".into(), ..old });
    assert_eq!(saved_rules, rules);

    // Room for the rules below the preview.
    app.window().set_size(slint::LogicalSize::new(1100., 2000.));
    ui.invoke_new_profile();
    turn().await;
    assert!(ui.get_has_date() && ui.get_has_amount() && ui.get_has_counterparty() && !ui.get_ready());
    assert_eq!(ui.get_preview().row_count(), 3);
    ui.invoke_add_rule();
    ui.invoke_rule_pattern(0, "laden".into());
    assert_eq!((ui.get_rules().row_data(0).unwrap().matches, ui.get_assigned()), (1, 1));
    ui.set_test("Der Laden".into());
    ui.invoke_typed();
    assert_eq!((ui.get_tested().state, ui.get_tested().number), (1, 1));
    fill(app, "Name", "Neubank");
    ui.invoke_typed();
    turn().await;
    // The statement's "Text" is not a name that detection knows; a profile needs a description.
    assert!(!ui.get_has_description() && !ui.get_ready());
    ui.invoke_assign(2, 2);
    turn().await;
    // The extras stay folded until asked for; a transfer takes an account at once and drops the category.
    assert!(!ui.get_rules().row_data(0).unwrap().open && !shows(app, "Type of rule 1"));
    press(app, "More options for rule 1");
    turn().await;
    assert!(shows(app, "Type of rule 1"));
    ui.invoke_rule_kind(0, 3);
    turn().await;
    assert!(shows(app, "Other account of rule 1") && !shows(app, "Category of rule 1"));
    ui.invoke_rule_replace(0, "Sparen".into());
    ui.invoke_general_rules_toggled();
    turn().await;
    press(app, "Save");
    until("new one saved", || position("Neubank").is_some()).await;
    let (saved, saved_rules) =
        on_workspace(shell, app, move |v| Ok(wf::bank_profiles(v)?.into_iter().find(|(p, _)| p.name == "Neubank"))).await.unwrap();
    assert!(!saved.global_rules);
    assert!(saved_rules[0].transfer_account_id.is_some() && saved_rules[0].description.as_deref() == Some("Sparen"));
    ui.invoke_ask_delete(position("Neubank").unwrap());
    turn().await;
    assert_eq!(ui.get_doomed(), "Neubank");
    ui.invoke_delete_profile();
    until("deleted", || position("Neubank").is_none() && ui.get_doomed() == "").await;
    ui.invoke_pick_tab(0);
    turn().await;
}

/// A statement goes through the wizard: a row left out, a category picked, a rule made; the same file is refused after.
async fn imports(shell: &Shell, app: &App, dir: &Path) {
    let ui = app.global::<Importer>();
    let mut profile = folio_core::BankProfile::new("Testbank");
    profile.columns = folio_core::Columns { date: 0, amount: 1, description: vec![2], counterparty: vec![3], ..Default::default() };
    // It matches a café row, rewrites its text and says nothing else, so it stands in the way of a later rule.
    let earlier = folio_core::ImportRule {
        id: uuid::Uuid::now_v7(),
        bank_profile_id: Some(profile.id),
        position: 0,
        field: folio_core::RuleField::Description,
        operator: folio_core::RuleOperator::Contains,
        pattern: "Kaffee".into(),
        description: Some("Coffee".into()),
        category_id: None,
        transfer_account_id: None,
        kind: None,
    };
    on_workspace(shell, app, move |v| wf::save_bank_profile(v, profile, vec![earlier])).await;
    let file = dir.join("statement.csv");
    std::fs::write(&file, "Datum;Betrag;Text;Name\n01.12.2026;-3,50;Kaffee;Cafe\n02.12.2026;12,00;Zurueck;Laden\n04.12.2026;-4,00;Kuchen;Cafe\n03.12.2026;;kaputt;x\n")
        .unwrap();

    app.global::<Main>().invoke_go(Page::Imports);
    until("accounts read", || ui.get_accounts().row_count() > 0).await;
    // A new profile takes a file of its own as its example, without one picked for an import.
    ui.invoke_pick_tab(1);
    ui.invoke_new_profile();
    turn().await;
    assert!(!ui.get_has_sample() && shows(app, "Choose CSV file …"));
    super::profiles::take_sample(&shell.0, app, file.clone());
    until("the example read", || ui.get_has_sample() && ui.get_sample_name() == "statement.csv").await;
    assert!(ui.get_has_date() && ui.get_has_amount() && ui.get_sample_rows() == 3, "columns found by their names");
    ui.invoke_close_editor();
    ui.invoke_pick_tab(0);
    super::import::take_file(&shell.0, app, file.clone());
    until("file taken", || ui.get_file_name() == "statement.csv").await;
    until("its rows counted", || ui.get_file_rows() == 4).await;
    turn().await;
    // The profile saved above, wherever it sorts.
    let at = ui.get_profiles().iter().position(|p| p.name == "Testbank").unwrap();
    ui.invoke_pick_profile(i32::try_from(at).unwrap());
    turn().await;
    // Setting up a profile is part of the settings, and leads back with the file still picked.
    press(app, "Set up a profile for this bank…");
    turn().await;
    ui.invoke_close_editor();
    turn().await;
    press(app, "Back to Transactions");
    turn().await;
    assert!(ui.get_tab() == 0 && ui.get_file_name() == "statement.csv");
    press(app, "Check rows");
    until("review", || ui.get_step() == ImportStep::Review).await;
    turn().await;
    assert_eq!((ui.get_rows().row_count(), ui.get_selected(), ui.get_skipped().row_count()), (3, 3, 1));
    ElementHandle::find_by_accessible_label(app, "Include Laden").next().unwrap().invoke_accessible_default_action();
    assert_eq!((ui.get_selected(), ui.get_rows().row_data(1).unwrap().include), (2, false));
    // A row without a category says nothing a rule could repeat.
    ui.invoke_rule_from(1);
    settle().await;
    assert_eq!(ui.get_profiles().row_data(at).unwrap().rules, 1);
    ui.invoke_pick_category(0, 1);
    assert_eq!(ui.get_rows().row_data(0).unwrap().category, 1);
    ui.invoke_rule_from(0);
    until("rule saved", || app.global::<Main>().get_toast().kind == ToastKind::RuleAdded).await;
    until("rule read", || ui.get_profiles().row_data(at).is_some_and(|p| p.rules == 2)).await;
    let saved = on_workspace(shell, app, wf::bank_profiles).await;
    let rules = &saved.iter().find(|(p, _)| p.name == "Testbank").expect("the profile").1;
    assert_eq!(rules.iter().map(|r| r.pattern.as_str()).collect::<Vec<_>>(), ["Cafe", "Kaffee"], "the new rule wins");
    assert_eq!((ui.get_selected(), ui.get_rows().row_data(0).unwrap().category), (2, 1), "the picks stay");
    assert_eq!(ui.get_rows().row_data(2).unwrap().category, 1, "the new rule fills the other row of the payee");
    // A second file dialog that answers now does not take over what is under review.
    let other = dir.join("other.csv");
    std::fs::copy(&file, &other).unwrap();
    super::import::take_file(&shell.0, app, other);
    settle().await;
    turn().await;
    assert_eq!(ui.get_file_name(), "statement.csv");
    press(app, "Import 2 transactions");
    until("imported", || ui.get_step() == ImportStep::Done).await;
    assert_eq!(ui.get_imported(), 2);

    // Today's balance, asked after a first statement; here offered whatever the account held.
    ui.set_ask_balance(true);
    ui.set_balance("abc".into());
    ui.invoke_typed_balance();
    assert!(!ui.get_balance_valid());
    ui.set_balance("-12,50".into());
    ui.invoke_typed_balance();
    assert!(ui.get_balance_valid());
    ui.invoke_save_balance();
    until("balance set", || !ui.get_ask_balance()).await;

    turn().await;
    press(app, "Import another file");
    super::import::take_file(&shell.0, app, file);
    until("file taken again", || ui.get_file_name() == "statement.csv").await;
    ui.invoke_review();
    until("refused", || ui.get_failure() == ImportFailure::AlreadyImported).await;

    // Rolled back from the history, the same file imports again.
    ui.invoke_pick_tab(2);
    ui.invoke_shown();
    until("history read", || ui.get_runs().row_count() == 1).await;
    let run = ui.get_runs().row_data(0).unwrap();
    assert_eq!((run.profile.as_str(), run.rows, run.live), ("Testbank", 2, 2));
    turn().await;

    // Its transactions, whatever their dates, and back.
    let list = app.global::<Transactions>();
    press(app, &format!("Show the transactions of {}", run.date));
    until("the import listed", || list.get_state() == ListState::Ready && list.get_total() == 2).await;
    assert_eq!(list.get_import().as_str(), format!("{} · Testbank", run.date));
    turn().await;
    press(app, "Back to import history");
    assert!(list.get_import() == "" && app.global::<Main>().get_page() == Page::Imports);
    ui.invoke_shown();
    turn().await;
    press(app, &format!("Undo the import of {}", run.date));
    turn().await;
    assert_eq!((ui.get_rolling(), ui.get_rolling_live()), (run.date.clone(), 2));
    chord(app, &[Key::Escape.into()]);
    assert_eq!(ui.get_rolling(), "");
    // With its transactions deleted one by one, the import can still be undone.
    on_workspace(shell, app, |v| {
        let run = wf::import_history(v)?[0].id;
        let only = wf::ListFilter { import_run: Some(run), ..wf::ListFilter::default() };
        for day in wf::transaction_days(v, &only)? {
            for row in wf::transaction_page(v, &only, day.date, 0, day.count)? {
                wf::delete_entry(v, row.entry.id)?;
            }
        }
        Ok(())
    })
    .await;
    ui.invoke_shown();
    until("nothing left", || ui.get_runs().row_data(0).is_some_and(|r| r.live == 0)).await;
    turn().await;
    press(app, &format!("Undo the import of {}", run.date));
    turn().await;
    assert_eq!((ui.get_rolling(), ui.get_rolling_live()), (run.date, 0));
    chord(app, &[Key::Escape.into()]);
    ui.invoke_ask_roll_back(0);
    turn().await;
    press(app, "Undo import");
    until("rolled back", || ui.get_runs().row_count() == 0 && ui.get_rolling() == "").await;
    ui.invoke_pick_tab(0);
    assert!(ui.get_failure() == ImportFailure::None);
    ui.invoke_review();
    until("accepted again", || ui.get_step() == ImportStep::Review).await;
    // A saved profile may read the file differently: the rows under review are gone with it.
    ui.invoke_pick_tab(1);
    ui.invoke_edit_profile(i32::try_from(at).unwrap());
    turn().await;
    press(app, "Save");
    until("saved", || ui.get_editor() == ProfileEditor::None).await;
    assert!(ui.get_step() == ImportStep::File && ui.get_rows().row_count() == 0);
    // The statement picked for the import is another bank's as far as a saved profile knows: it keeps its names.
    let saved = on_workspace(shell, app, wf::bank_profiles).await;
    let testbank = &saved.iter().find(|(p, _)| p.name == "Testbank").expect("the profile").0;
    assert_eq!(testbank.columns.header, Vec::<String>::new());
    bank_profiles(shell, app).await;
    // The statement does not outlive the workspace: opening it again starts over.
    reopen(shell, app).await;
    assert_eq!(ui.get_file_name(), "");
    assert!(ui.get_step() == ImportStep::File);
}

/// The picked transaction, in a dialog at this width: reverse, undo, redo and delete.
async fn details(shell: &Shell, app: &App) {
    let list = app.global::<Transactions>();
    let detail = app.global::<Detail>();
    let count = || list.get_total();
    let pick = || {
        let rows = ElementHandle::find_by_accessible_label(app, "Antique, −7.00 €");
        let mut rows = rows.filter(|e| e.accessible_role() == Some(AccessibleRole::ListItem));
        rows.next().expect("the row").invoke_accessible_default_action();
    };
    let reversed = || detail.get_data().row.reversed;
    turn().await;
    pick();
    until("details", || detail.get_loaded()).await;
    turn().await;
    assert!(shows(app, "The file is missing.") && !shows(app, "View attachment"));
    app.global::<Gate>().invoke_pick_language(1);
    until("the details follow the language", || detail.get_data().row.amount == "−7,00 €").await;
    app.global::<Gate>().invoke_pick_language(2);
    until("and back", || detail.get_data().row.amount == "−7.00 €").await;
    turn().await;

    press(app, "Delete attachment");
    assert!(detail.get_question() == Question::DeleteFile && detail.get_file_name() == "bill.pdf");
    detail.invoke_delete_file();
    until("attachment gone", || detail.get_data().files.row_count() == 0).await;

    press(app, "Reverse");
    turn().await;
    activate_last(app, "Reverse");
    until("reversed", || reversed() && count() == 2).await;
    turn().await;
    press(app, "Undo");
    assert_eq!(app.global::<Main>().get_toast().kind, ToastKind::None, "used up at once, a second click finds nothing");
    until("undone", || !reversed() && count() == 1).await;
    chord(app, &[Key::Control.into(), "y".into()]);
    until("redone", || reversed() && count() == 2).await;
    turn().await;
    press(app, "Undo reversal");
    turn().await;
    activate_last(app, "Undo reversal");
    until("taken back in the details", || !reversed() && count() == 1).await;

    // Escape closes the top layer, and the keyboard stays with the window.
    turn().await;
    press(app, "Delete");
    turn().await;
    // The shortcuts of the page underneath are off while it asks.
    chord(app, &[Key::Control.into(), "n".into()]);
    chord(app, &[Key::Control.into(), "z".into()]);
    settle().await;
    assert!(!app.global::<Editor>().get_open() && count() == 1);
    chord(app, &[Key::Escape.into()]);
    assert!(detail.get_question() == Question::None && detail.get_loaded());
    turn().await;
    chord(app, &[Key::Escape.into()]);
    assert!(!detail.get_loaded() && detail.get_selected() == "");
    turn().await;
    chord(app, &[Key::Control.into(), "z".into()]);
    until("undo with the dialog closed", || count() == 2).await;
    chord(app, &[Key::Control.into(), "y".into()]);
    until("and redo", || count() == 1).await;

    // Deleting needs the box ticked, every time.
    turn().await;
    pick();
    until("details again", || detail.get_loaded()).await;
    turn().await;
    // Another row is picked while the worker is busy: the old details are still on screen, but nothing acts on them.
    let (free, busy) = std::sync::mpsc::channel::<()>();
    {
        let state = lock(&shell.0);
        drop(state.session.as_ref().expect("a session").runner.submit(Priority::User, move |_| busy.recv()));
    }
    detail.invoke_open(uuid::Uuid::now_v7().to_string().into());
    turn().await;
    detail.invoke_ask_delete();
    press(app, "Reverse");
    assert!(detail.get_question() == Question::None);
    free.send(()).unwrap();
    until("the other one is gone", || detail.get_selected() == "").await;
    turn().await;
    pick();
    until("details once more", || detail.get_loaded()).await;
    turn().await;
    press(app, "Delete");
    turn().await;
    detail.invoke_delete();
    assert!(detail.get_question() == Question::Delete);
    let mut boxes = ElementHandle::find_by_accessible_label(app, "I understand: deleting cannot be undone.");
    boxes.next().expect("the box").invoke_accessible_default_action();
    turn().await;
    press(app, "Delete permanently");
    until("closed", || detail.get_selected() == "").await;
}

fn activate(app: &App, label: &str) {
    let found = ElementHandle::find_by_accessible_label(app, label).next();
    found.unwrap_or_else(|| panic!("no element {label:?}")).invoke_accessible_default_action();
}

/// Home's figures follow changes.
async fn home(app: &App) {
    let page = app.global::<Home>();
    nav(app, "Overview");
    until("Home", || page.get_state() == HomeState::Ready && page.get_change() != "").await;
    assert!(page.get_groups().row_count() > 0 && page.get_plot().points.row_count() > 1);
    let before = page.get_worth();
    turn().await;
    chord(app, &[Key::Control.into(), "n".into()]);
    until("new from Home", || app.global::<Editor>().get_open()).await;
    turn().await;
    fill(app, "Amount", "1000000");
    chord(app, &[Key::Return.into()]);
    until("Home is read again", || page.get_worth() != before).await;
    turn().await;
    press(app, "Transactions");
    turn().await;
}

async fn drag(app: &App, from: slint::LogicalPosition, to: slint::LogicalPosition) {
    let button = slint::platform::PointerEventButton::Left;
    app.window().dispatch_event(WindowEvent::PointerMoved { position: from });
    app.window().dispatch_event(WindowEvent::PointerPressed { position: from, button });
    turn().await;
    let half = slint::LogicalPosition::new((from.x + to.x) / 2., (from.y + to.y) / 2.);
    for position in [half, to] {
        app.window().dispatch_event(WindowEvent::PointerMoved { position });
        turn().await;
    }
    app.window().dispatch_event(WindowEvent::PointerReleased { position: to, button });
    turn().await;
}

/// Adding, editing and splitting a transaction.
async fn editing(shell: &Shell, app: &App) {
    let list = app.global::<Transactions>();
    let editor = app.global::<Editor>();
    let detail = app.global::<Detail>();
    let total = || list.get_total();
    let ready = || list.get_state() == ListState::Ready;
    until("unfiltered", || ready() && list.get_search() == "").await;
    turn().await;
    let before = total();

    chord(app, &[Key::Control.into(), "n".into()]);
    until("new", || editor.get_open()).await;
    turn().await;
    assert!(!editor.get_valid(), "an amount is needed");
    let hint = || (editor.get_amount_hint(), editor.get_amount_read());
    assert_eq!(hint().0, AmountHint::None, "nothing typed, nothing to say");
    fill(app, "Amount", "12.345");
    assert_eq!(hint(), (AmountHint::Reads, "−12,345.00 €".into()));
    fill(app, "Amount", "12+3");
    assert_eq!(hint(), (AmountHint::Unreadable, "12.50".into()));
    fill(app, "Amount", "12,34");
    fill(app, "Shop, company", "Zebra");
    assert!(editor.get_valid() && hint().0 == AmountHint::None, "two decimals need no reading");
    // Enter saves from a field.
    chord(app, &[Key::Return.into()]);
    until("saved", || !editor.get_open() && total() == before + 1).await;

    // Saving and going on keeps the dialog, empty.
    turn().await;
    press(app, "New transaction");
    until("new again", || editor.get_open()).await;
    turn().await;
    fill(app, "Amount", "1");
    press(app, "Save and add another");
    until("one more", || total() == before + 2 && editor.get_amount() == "" && !editor.get_saving()).await;
    assert!(editor.get_open());
    turn().await;
    // Nothing typed since: it closes without a question.
    chord(app, &[Key::Escape.into()]);
    assert!(!editor.get_open() && !editor.get_discarding());
    turn().await;
    press(app, "New transaction");
    until("new once more", || editor.get_open()).await;
    turn().await;
    // Ctrl+Enter saves too, and Escape closes.
    fill(app, "Amount", "2");
    chord(app, &[Key::Control.into(), Key::Return.into()]);
    until("saved with Ctrl+Enter", || !editor.get_open() && total() == before + 3).await;

    let pick = |label: &str| {
        let rows = ElementHandle::find_by_accessible_label(app, label);
        let mut rows = rows.filter(|e| e.accessible_role() == Some(AccessibleRole::ListItem));
        rows.next().unwrap_or_else(|| panic!("no row {label}")).invoke_accessible_default_action();
    };
    turn().await;
    pick("Zebra, −12.34 €");
    until("details", || detail.get_loaded()).await;
    turn().await;
    press(app, "Edit");
    until("edit", || editor.get_open()).await;
    assert!(editor.get_editing() && editor.get_amount() == "12.34" && editor.get_payee() == "Zebra");
    turn().await;
    fill(app, "Amount", "20");
    press(app, "Save");
    // Only the new version is listed, and shown.
    until("edited", || !editor.get_open() && detail.get_data().row.amount == "−20.00 €").await;
    until("listed once", || ready() && total() == before + 3).await;
    turn().await;
    assert!(!shows(app, "Zebra, −12.34 €") && shows(app, "Zebra, −20.00 €"));

    // Saving without a change writes nothing.
    let shown = detail.get_selected();
    press(app, "Edit");
    until("edit, nothing to change", || editor.get_open()).await;
    turn().await;
    press(app, "Save");
    assert!(!editor.get_open() && !editor.get_saving());
    settle().await;
    assert!(detail.get_selected() == shown && total() == before + 3);
    turn().await;

    // A duplicate is a new transaction with the same figures; closing it untouched asks nothing.
    press(app, "Duplicate");
    until("duplicate", || editor.get_open()).await;
    assert!(!editor.get_editing() && editor.get_amount() == "20.00" && editor.get_payee() == "Zebra");
    turn().await;
    chord(app, &[Key::Escape.into()]);
    assert!(!editor.get_open() && !editor.get_discarding());
    turn().await;

    // An edit cannot be undone, so "Undo" must not take back the step before it instead.
    press(app, "Reverse");
    turn().await;
    activate_last(app, "Reverse");
    until("reversed", || detail.get_data().row.reversed && total() == before + 4).await;
    turn().await;
    pick("Expense, −2.00 €");
    until("another row", || detail.get_data().row.amount == "−2.00 €").await;
    turn().await;
    press(app, "Edit");
    until("edit the other", || editor.get_open()).await;
    turn().await;
    fill(app, "Description (optional)", "changed");
    press(app, "Save");
    until("saved the other", || !editor.get_open() && detail.get_data().description == "changed").await;
    turn().await;
    chord(app, &[Key::Control.into(), "z".into()]);
    settle().await;
    turn().await;
    pick("Zebra, −20.00 €");
    until("still reversed", || detail.get_data().row.amount == "−20.00 €" && detail.get_data().row.reversed).await;
    turn().await;
    press(app, "Undo reversal");
    turn().await;
    activate_last(app, "Undo reversal");
    until("counts again", || !detail.get_data().row.reversed && total() == before + 3).await;
    turn().await;

    press(app, "Edit");
    until("edit again", || editor.get_open()).await;
    turn().await;
    press(app, "Split into parts");
    turn().await;
    assert!(editor.get_split() && !editor.get_valid() && editor.get_split_hint() == SplitHint::None);
    fill(app, "Amount of part 1", "15");
    assert!(editor.get_split_hint() == SplitHint::Left && editor.get_split_amount() == "5.00 €");
    fill(app, "Amount of part 2", "6");
    assert!(!editor.get_valid() && editor.get_split_hint() == SplitHint::Over);
    fill(app, "Amount of part 2", "5");
    assert!(editor.get_valid() && editor.get_split_hint() == SplitHint::None);
    // With the keyboard in a part's field, adding a part rebuilds the fields: the dialog must keep the keys.
    turn().await;
    let field = ElementHandle::find_by_accessible_label(app, "Amount of part 1").find(|e| e.accessible_value().is_some()).unwrap();
    let (at, size) = (field.absolute_position(), field.size());
    let middle = slint::LogicalPosition::new(at.x + size.width / 2., at.y + size.height / 2.);
    drag(app, middle, middle).await;
    press(app, "Add part");
    turn().await;
    // What was changed is only thrown away on a yes; Escape on the question keeps it.
    chord(app, &[Key::Escape.into()]);
    assert!(editor.get_open() && editor.get_discarding());
    turn().await;
    chord(app, &[Key::Escape.into()]);
    assert!(editor.get_open() && !editor.get_discarding() && editor.get_amount() == "20.00");
    turn().await;
    chord(app, &[Key::Escape.into()]);
    turn().await;
    press(app, "Discard");
    assert!(!editor.get_open() && detail.get_loaded(), "the dialog closes only");
    turn().await;
    chord(app, &[Key::Control.into(), "n".into()]);
    until("the keyboard is back", || editor.get_open()).await;
    // Closing takes the half-typed transaction along.
    fill(app, "Amount", "99");
    reopen(shell, app).await;
    assert!(!editor.get_open() && editor.get_amount() == "");
    press(app, "Transactions");
    until("list again", || ready() && total() == before + 3).await;
}

/// Adding, changing, archiving and deleting an account.
async fn accounts(app: &App) {
    let page = app.global::<Accounts>();
    let names = |m: slint::ModelRc<folio_ui::AccountRow>| {
        (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|r| format!("{} {}", r.name, r.balance)).collect::<Vec<_>>()
    };
    nav(app, "Accounts and assets");
    until("accounts", || page.get_state() == AccountsState::Ready).await;
    assert_eq!(names(page.get_cards()).len(), 1);
    turn().await;
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add account");
    turn().await;
    assert!(!page.get_valid(), "a name is needed");
    assert!(shows(app, "Loan") && !shows(app, "Investment") && !shows(app, "Asset"), "only what belongs to this page");
    // Typing goes on in the field while the window is narrowed.
    let size = app.window().size();
    app.window().set_size(slint::LogicalSize::new(600., 900.));
    assert!(shows(app, "Name"));
    settle().await;
    chord(app, &["x".into()]);
    let name = ElementHandle::find_by_accessible_label(app, "Name").find_map(|e| e.accessible_value());
    assert_eq!(name.as_deref(), Some("x"));
    app.window().set_size(size);
    turn().await;
    fill(app, "Name", "Wallet");
    press(app, "Cash");
    fill(app, "Opening balance", "-12.50");
    assert!(page.get_valid() && page.get_preview_balance() == "−12.50 €");
    fill(app, "Opening balance", "1,2345");
    assert!(!page.get_valid());
    fill(app, "Opening balance", "40");
    // Enter saves from a field.
    turn().await;
    chord(app, &[Key::Return.into()]);
    until("created", || page.get_dialog() == AccountDialog::None && names(page.get_savings()) == ["Wallet 40.00 €"]).await;

    // The closed dialog hands the keys back before the next one opens.
    turn().await;
    // The menu's actions.
    let ask = |what: &str| match what {
        "archive" => page.invoke_ask_archive(page.get_savings().row_data(0).unwrap().id),
        "delete" => page.invoke_ask_delete(page.get_savings().row_data(0).unwrap().id),
        _ => page.invoke_restore(page.get_archived().row_data(0).unwrap().id),
    };
    page.set_picked(page.get_savings().row_data(0).unwrap().id);
    turn().await;
    press(app, "More about Wallet");
    turn().await;
    activate_last(app, "Edit");
    turn().await;
    assert!(page.get_editing() && page.get_opening() == "40.00");
    fill(app, "Name", "Cash box");
    turn().await;
    chord(app, &[Key::Return.into()]);
    until("renamed", || names(page.get_savings()) == ["Cash box 40.00 €"]).await;
    turn().await;
    ask("archive");
    turn().await;
    chord(app, &[Key::Escape.into()]);
    assert!(page.get_dialog() == AccountDialog::None && names(page.get_savings()).len() == 1);
    // The keyboard stays in the question, round after round, both ways. Its first button is "Cancel".
    for (key, times, archives) in [(Key::Tab, 4, false), (Key::Backtab, 5, true)] {
        ask("archive");
        turn().await;
        // Looking for it builds the dialog, as drawing the window does.
        assert!(shows(app, "Cancel"));
        // Two buttons and one stop at the wrap: this ends on "Cancel" forwards, on "Archive" backwards.
        for _ in 0..times {
            chord(app, &[key.into()]);
        }
        chord(app, &[Key::Return.into()]);
        until("answered", || page.get_dialog() == AccountDialog::None).await;
        assert!(app.global::<Main>().get_page() == Page::Accounts);
        turn().await;
        if archives {
            until("archived by the keyboard", || page.get_archived().row_count() == 1).await;
            turn().await;
            ask("restore");
            until("restored again", || page.get_savings().row_count() == 1).await;
            turn().await;
        } else {
            assert_eq!(page.get_savings().row_count(), 1);
        }
    }
    // Asked through the panel's menu, whose closing must not hand the keyboard to the page.
    page.set_picked(page.get_savings().row_data(0).unwrap().id);
    turn().await;
    press(app, "More about Cash box");
    turn().await;
    activate_last(app, "Archive");
    // Built at once, as a window draws it before the menu has finished closing.
    assert!(shows(app, "Cancel"));
    turn().await;
    chord(app, &[Key::Tab.into()]);
    chord(app, &[Key::Return.into()]);
    until("cancelled by the keyboard", || page.get_dialog() == AccountDialog::None).await;
    assert!(!app.global::<Editor>().get_open(), "Tab stayed in the question");
    turn().await;
    ask("archive");
    turn().await;
    activate_last(app, "Archive");
    until("archived", || page.get_savings().row_count() == 0 && page.get_archived().row_count() == 1).await;
    turn().await;
    ask("restore");
    until("restored", || page.get_savings().row_count() == 1).await;
    turn().await;
    ask("delete");
    until("asked", || page.get_dialog() == AccountDialog::Delete).await;
    turn().await;
    assert_eq!(page.get_doomed(), 0);
    press(app, "Archive instead");
    until("archived instead", || page.get_dialog() == AccountDialog::None && page.get_archived().row_count() == 1).await;
    turn().await;
    ask("restore");
    until("restored again", || page.get_savings().row_count() == 1).await;
    turn().await;
    ask("delete");
    until("asked again", || page.get_dialog() == AccountDialog::Delete).await;
    turn().await;
    // Only the right name deletes.
    page.invoke_confirm();
    fill(app, "Type “Cash box” to confirm", "cash box");
    page.invoke_confirm();
    turn().await;
    assert!(page.get_dialog() == AccountDialog::Delete && page.get_savings().row_count() == 1);
    fill(app, "Type “Cash box” to confirm", "Cash box");
    press(app, "Delete permanently");
    until("deleted", || page.get_dialog() == AccountDialog::None && page.get_savings().row_count() == 0).await;
    turn().await;
    // Investments and assets have a page of their own, and a new value is typed at the row's button.
    let main = app.global::<Main>();
    main.invoke_go(Page::Accounts);
    turn().await;
    press(app, "Add account or asset");
    turn().await;
    activate_last(app, "Add asset");
    turn().await;
    assert_eq!(page.get_kind(), 4);
    assert!(shows(app, "Asset") && !shows(app, "Checking") && !shows(app, "Loan"), "only what belongs to this page");
    fill(app, "Name", "Shares");
    fill(app, "Value", "100");
    activate_last(app, "Add");
    until("asset", || page.get_dialog() == AccountDialog::None && page.get_investments().row_count() == 1).await;
    turn().await;
    press(app, "Shares");
    turn().await;
    press(app, "Update value");
    turn().await;
    assert!(page.get_dialog() == AccountDialog::Update && !page.get_valid());
    fill(app, "Value", "130");
    turn().await;
    chord(app, &[Key::Return.into()]);
    until("valued", || page.get_dialog() == AccountDialog::None && page.get_worth_now() == "130.00 €").await;
    // Typed on the day it opened, it corrects what was paid in: nothing was gained.
    assert_eq!(page.get_investments().row_data(0).unwrap().paid, "130.00 €");
    // Paying in from the value dialog is a transfer into it, listed in its history.
    // Beside the list a click picks the account, and the panel leads on.
    press(app, "Shares");
    assert!(page.get_picked() != "" && shows(app, "Show history"));
    turn().await;
    press(app, "Show history");
    until("history", || page.get_history().row_count() == 1).await;
    turn().await;
    assert!(!page.get_charted(), "one value makes no line");
    press(app, "Pay in");
    let editor = app.global::<Editor>();
    until("transfer", || editor.get_open()).await;
    assert!(page.get_dialog() == AccountDialog::None);
    turn().await;
    fill(app, "Amount", "5");
    turn().await;
    chord(app, &[Key::Return.into()]);
    until("paid in", || !editor.get_open() && page.get_investments().row_data(0).is_some_and(|r| r.paid == "135.00 €")).await;
    turn().await;
    press(app, "Show history");
    until("listed", || page.get_history().iter().any(|r| r.moved == 1 && r.other == "Giro")).await;
    assert!(page.get_movable());
    // Editing the first value changes what was paid in, also when its date moves with it.
    let first = page.get_history().iter().find(|r| r.moved == 0).unwrap().key;
    page.invoke_edit_value(first);
    assert!(page.get_corrects());
    page.invoke_pick_date(first - 10);
    assert!(page.get_corrects());
    page.invoke_cancel();
    turn().await;
    // An archived asset offers no transfer.
    let shares = page.get_investments().row_data(0).unwrap().id;
    page.invoke_ask_archive(shares.clone());
    turn().await;
    page.invoke_confirm();
    until("put away", || page.get_archived_assets().row_count() == 1).await;
    turn().await;
    page.invoke_show_values(shares.clone());
    until("its history", || page.get_history().row_count() > 0).await;
    assert!(!page.get_movable() && !page.get_lacking());
    page.invoke_cancel();
    page.invoke_restore(shares);
    until("restored", || page.get_archived_assets().row_count() == 0).await;
    turn().await;
    // An edit that makes it a money account opens the page it now lives on.
    let shares = page.get_investments().row_data(0).unwrap().id;
    page.invoke_edit(shares);
    until("its form", || page.get_dialog() == AccountDialog::Form).await;
    page.invoke_pick_kind(2);
    page.invoke_save();
    until("followed", || main.get_page() == Page::Accounts && page.get_savings().row_count() == 1).await;
    turn().await;
    main.invoke_go(Page::Accounts);
    turn().await;
    // A row picks its account, and the panel leads to its transactions.
    press(app, "Giro");
    turn().await;
    press(app, "Show transactions");
    let list = app.global::<Transactions>();
    until("its transactions", || list.get_state() == ListState::Ready && list.get_account() == 1).await;
    turn().await;
}

/// Adding, folding, merging with undo, archiving and deleting categories.
async fn categories(app: &App) {
    let page = app.global::<Categories>();
    let shown = || {
        let groups = page.get_groups();
        let line = |g: folio_ui::CategoryGroup| {
            let subs: Vec<String> =
                (0..g.subs.row_count()).filter_map(|i| g.subs.row_data(i)).map(|s| format!("{} {}", s.name, s.count)).collect();
            format!("{} {} [{}]", g.name, g.count, subs.join(", "))
        };
        (0..groups.row_count()).filter_map(|i| groups.row_data(i)).map(line).collect::<Vec<_>>()
    };
    let id = |name: &str| {
        let groups = page.get_groups();
        let all = (0..groups.row_count()).filter_map(|i| groups.row_data(i));
        all.flat_map(|g| {
            let subs: Vec<_> = (0..g.subs.row_count()).filter_map(|i| g.subs.row_data(i)).map(|s| (s.name, s.id)).collect();
            std::iter::once((g.name, g.id)).chain(subs)
        })
        .find(|(n, _)| n.as_str() == name)
        .unwrap_or_else(|| panic!("no category {name}"))
        .1
    };
    nav(app, "Categories");
    until("categories", || page.get_state() == CategoriesState::Ready).await;
    let before = shown();
    let food = (0..page.get_groups().row_count()).filter_map(|i| page.get_groups().row_data(i)).find(|g| g.count == 1);
    let food = food.expect("the category with the transaction").name.to_string();
    let n = before.len();
    turn().await;

    press(app, "New category");
    turn().await;
    assert!(!page.get_valid(), "a name is needed");
    fill(app, "Name", "Pets");
    press(app, "Ochre");
    turn().await;
    chord(app, &[Key::Return.into()]);
    until("created", || page.get_dialog() == CategoryDialog::None && shown().contains(&"Pets 0 []".to_owned())).await;
    turn().await;
    page.invoke_add_sub(id("Pets"));
    turn().await;
    assert_eq!(page.get_parents().row_data(usize::try_from(page.get_parent() - 1).unwrap()).unwrap(), "Pets");
    fill(app, "Name", "Vet");
    activate_last(app, "Create category");
    until("sub-category", || shown().contains(&"Pets 0 [Vet 0]".to_owned())).await;
    turn().await;
    press(app, "Collapse Pets");
    turn().await;
    assert!(shows(app, "Expand Pets") && !shows(app, "Vet"));
    press(app, "Expand Pets");
    turn().await;
    assert!(shows(app, "Vet"));

    // A sub-category's menu has one entry less, and every other one still does its own thing.
    for (entry, opens) in [("Merge into…", CategoryDialog::Merge), ("Archive", CategoryDialog::Archive), ("Delete", CategoryDialog::Delete)]
    {
        press(app, "More about Vet");
        turn().await;
        activate_last(app, entry);
        turn().await;
        assert!(page.get_dialog() == opens && page.get_target() == "Vet", "{entry}");
        page.invoke_cancel();
        turn().await;
    }

    // The category with the transaction moves into Pets, and back.
    page.invoke_ask_merge(id(&food));
    turn().await;
    assert_eq!(page.get_doomed(), 1);
    let targets = page.get_targets();
    let pets = (0..targets.row_count()).position(|i| targets.row_data(i).is_some_and(|t| t == "Pets")).unwrap();
    page.set_into(i32::try_from(pets).unwrap());
    activate_last(app, "Merge");
    until("merged", || shown().len() == n && shown().contains(&"Pets 1 [Vet 0]".to_owned())).await;
    assert!(app.global::<Main>().get_toast().undo);
    turn().await;
    chord(app, &[Key::Control.into(), "z".into()]);
    until("unmerged", || shown().len() == n + 1 && shown().contains(&"Pets 0 [Vet 0]".to_owned())).await;
    turn().await;

    page.invoke_ask_archive(id("Pets"));
    turn().await;
    assert_eq!(page.get_doomed_subs(), 1);
    activate_last(app, "Archive");
    until("archived", || page.get_archived().row_count() == 2 && shown().len() == n).await;
    turn().await;
    // An archived category's transactions are listed under its name.
    let list = app.global::<Transactions>();
    page.invoke_show_transactions(page.get_archived().row_data(0).unwrap().id);
    until("its empty list", || list.get_state() == ListState::NothingFound || list.get_state() == ListState::NoTransactions).await;
    assert!(list.get_category() > 1, "the filter shows the archived category");
    turn().await;
    nav(app, "Categories");
    until("categories again", || page.get_state() == CategoriesState::Ready).await;
    turn().await;
    page.invoke_restore(page.get_archived().row_data(0).unwrap().id);
    until("restored", || page.get_archived().row_count() == 0 || shown().len() == n + 1).await;
    turn().await;
    page.invoke_ask_delete(id("Pets"));
    turn().await;
    assert_eq!((page.get_doomed(), page.get_doomed_subs()), (0, 1));
    activate_last(app, "Delete");
    until("deleted", || page.get_dialog() == CategoryDialog::None && shown() == before && page.get_archived().row_count() == 0).await;
    turn().await;
    // A row's menu leads to its transactions.
    press(app, &format!("More about {food}"));
    turn().await;
    activate_last(app, "Show transactions");
    let list = app.global::<Transactions>();
    until("its transactions", || list.get_state() == ListState::Ready && list.get_category() > 1).await;
    turn().await;
}

/// A budget is set in the popover at its category, with Escape and undo.
/// A page that could not be read offers to read it again.
async fn try_again(app: &App, page: &str, fail: impl Fn(), ready: impl Fn() -> bool) {
    nav(app, page);
    until("the page", &ready).await;
    // Entering the page reads it; that answer must be in before the failure is staged.
    settle().await;
    fail();
    turn().await;
    press(app, "Try again");
    until("read again", &ready).await;
    turn().await;
}

/// A row picks its category; the panel opens the budget.
async fn budget_of(app: &App, name: &str) {
    press(app, name);
    turn().await;
    let label = if shows(app, "Change budget") { "Change budget" } else { "Set budget" };
    press(app, label);
    turn().await;
}

async fn budgets(app: &App) {
    let page = app.global::<Budgets>();
    nav(app, "Budgets");
    until("budgets", || page.get_state() == BudgetsState::Ready && page.get_unbudgeted().row_count() > 0).await;
    assert_eq!(page.get_rows().row_count(), 0);
    let name = page.get_unbudgeted().row_data(0).unwrap().head.name;
    turn().await;
    budget_of(app, &name).await;
    assert!(page.get_open() && !page.get_existing() && !page.get_valid());
    chord(app, &[Key::Escape.into()]);
    assert!(!page.get_open());
    turn().await;
    budget_of(app, &name).await;
    fill(app, "Budget per month", "50");
    turn().await;
    activate_last(app, "Save");
    until("budget set", || page.get_rows().row_count() == 1).await;
    let row = page.get_rows().row_data(0).unwrap().head;
    assert_eq!((row.name.clone(), row.limit.as_str()), (name.clone(), "50.00 €"));
    assert!(app.global::<Main>().get_toast().undo);

    // Saving what already holds changes nothing, so there is nothing to undo.
    app.global::<Main>().set_toast(Default::default());
    turn().await;
    budget_of(app, &name).await;
    activate_last(app, "Save");
    assert!(!page.get_open());
    settle().await;
    assert!(!app.global::<Main>().get_toast().undo);

    // The month before has none yet: a budget holds from its month on.
    let month = page.get_month();
    page.invoke_step(-1);
    // Not loaded yet: the old month's row opens nothing.
    page.invoke_edit(row.id.clone());
    assert!(!page.get_open());
    until("the month before", || page.get_month() != month && page.get_rows().row_count() == 0).await;
    page.invoke_step(1);
    until("back", || page.get_rows().row_count() == 1).await;

    // The month's name opens a year's twelve; one pick goes there.
    turn().await;
    let (year, month) = (page.get_year(), page.get_month());
    press(app, "Pick a month");
    turn().await;
    press(app, "Previous year");
    turn().await;
    press(app, &format!("January {}", year - 1));
    until("picked", || (page.get_year(), page.get_month()) == (year - 1, 1)).await;
    page.invoke_step((year - page.get_year()) * 12 + month - 1);
    until("picked back", || (page.get_year(), page.get_month()) == (year, month) && page.get_rows().row_count() == 1).await;

    // A family folds away and back.
    let parent = page.get_rows().row_data(0).unwrap().head;
    let categories = app.global::<Categories>();
    categories.invoke_add_sub(parent.id.clone());
    categories.set_name("Sub".into());
    categories.invoke_typed();
    categories.invoke_save();
    let open = || page.get_rows().row_data(0).filter(|g| g.subs.row_count() == 1).map(|g| g.open);
    until("a sub-category", || open() == Some(true)).await;
    turn().await;
    press(app, &format!("Collapse {}", parent.name));
    assert_eq!(open(), Some(false));
    // Still folded after the page was read again.
    page.invoke_step(-1);
    until("folded, the month before", || page.get_rows().row_count() == 0).await;
    page.invoke_step(1);
    until("folded, back", || page.get_rows().row_count() == 1).await;
    assert_eq!(open(), Some(false));
    turn().await;
    press(app, &format!("Expand {}", parent.name));
    assert_eq!(open(), Some(true));

    turn().await;
    budget_of(app, &name).await;
    assert!(page.get_existing() && page.get_amount() == "50.00");
    activate_last(app, "Remove budget");
    until("removed", || page.get_rows().row_count() == 0).await;
    turn().await;
    chord(app, &[Key::Control.into(), "z".into()]);
    until("undone", || page.get_rows().row_count() == 1).await;

    // A later change is named in the popover of an earlier month.
    turn().await;
    page.invoke_step(-1);
    until("before it", || page.get_rows().row_count() == 0).await;
    turn().await;
    budget_of(app, &name).await;
    assert_eq!((page.get_later_year(), page.get_later_month(), page.get_later_amount().as_str()), (year, month, "50.00 €"));
    chord(app, &[Key::Escape.into()]);
    page.invoke_step(1);
    until("at it again", || page.get_rows().row_count() == 1).await;
}

/// A goal is created, edited with and without a target date, and deleted after a question.
async fn goals(shell: &Shell, app: &App) {
    let page = app.global::<Goals>();
    nav(app, "Goals");
    until("goals", || page.get_state() == GoalsState::Ready).await;
    assert_eq!(page.get_cards().row_count(), 0);
    turn().await;
    activate_last(app, "New goal");
    turn().await;
    assert!(!page.get_valid());
    fill(app, "Name", "Bike");
    fill(app, "Target amount", "1000000");
    turn().await;
    assert!(page.get_valid());
    page.invoke_pick_date(2030 * 512 + 6 * 32 + 15);
    chord(app, &[Key::Return.into()]);
    activate_last(app, "Create goal");
    until("goal", || page.get_cards().row_count() == 1 && page.get_dialog() == GoalDialog::None).await;
    let card = page.get_cards().row_data(0).unwrap();
    assert!(!card.done && !card.rate.is_empty() && !card.date.is_empty());

    page.invoke_edit(card.id.clone());
    turn().await;
    assert!(page.get_name() == "Bike" && page.get_amount() == "1000000.00");
    press(app, "Remove date");
    turn().await;
    activate_last(app, "Save");
    until("no date", || page.get_cards().row_data(0).is_some_and(|c| c.date.is_empty())).await;

    page.invoke_ask_delete(card.id);
    turn().await;
    assert_eq!(page.get_target_name(), "Bike");
    chord(app, &[Key::Escape.into()]);
    assert!(page.get_dialog() == GoalDialog::None);
    page.invoke_ask_delete(page.get_cards().row_data(0).unwrap().id);
    turn().await;
    activate_last(app, "Delete");
    until("deleted", || page.get_cards().row_count() == 0).await;
    turn().await;

    // A category goal keeps the day it counts from.
    activate_last(app, "New goal");
    turn().await;
    fill(app, "Name", "Trip");
    fill(app, "Target amount", "100");
    page.invoke_pick_by(1);
    page.invoke_pick_start(2020 * 512 + 32 + 1);
    turn().await;
    let from = page.get_start();
    assert!(page.get_valid() && from.contains("2020"), "{from}");
    activate_last(app, "Create goal");
    until("category goal", || page.get_cards().row_count() == 1 && page.get_dialog() == GoalDialog::None).await;
    let id = page.get_cards().row_data(0).unwrap().id;
    page.invoke_edit(id.clone());
    turn().await;
    assert_eq!(page.get_start(), from);
    chord(app, &[Key::Escape.into()]);
    page.invoke_ask_delete(id);
    turn().await;
    activate_last(app, "Delete");
    until("deleted again", || page.get_cards().row_count() == 0).await;
    turn().await;

    // A goal whose account was archived keeps it in the form.
    let account = on_workspace(shell, app, |v| {
        let id = wf::create_account(v, "Alt", AccountKind::Savings, Currency::EUR, 0, None)?;
        let today = dates::today();
        let source = folio_core::GoalSource::Account(id);
        wf::save_goal(v, folio_core::SavingsGoal::new(uuid::Uuid::now_v7(), "Boat", 100, None, source, today)?)?;
        wf::set_account_archived(v, id, true)
    })
    .await;
    nav(app, "Overview");
    turn().await;
    nav(app, "Goals");
    until("the goal", || page.get_cards().row_count() == 1).await;
    page.invoke_edit(page.get_cards().row_data(0).unwrap().id);
    turn().await;
    let offered = page.get_accounts().row_data(usize::try_from(page.get_account()).unwrap()).unwrap();
    assert_eq!(offered, "Alt", "not the first open account");
    chord(app, &[Key::Escape.into()]);
    page.invoke_ask_delete(page.get_cards().row_data(0).unwrap().id);
    turn().await;
    activate_last(app, "Delete");
    until("boat deleted", || page.get_cards().row_count() == 0).await;
    on_workspace(shell, app, move |v| wf::delete_account(v, account)).await;
    turn().await;
}

/// A recurring item is created, its due date recorded through the transaction dialog and ticked off, then deleted.
async fn contracts(app: &App) {
    let page = app.global::<Contracts>();
    let editor = app.global::<Editor>();
    // A reminder whose contract is gone goes when the items are read.
    let main = app.global::<Main>();
    let due = wf::Notice::ContractDeadline { recurring: uuid::Uuid::nil(), name: "Gone".into(), deadline: super::dates::today() };
    main_window::add_notices(app, &[due]);
    main.invoke_dismiss(0);
    assert_eq!((main.get_notices().row_count(), main.get_deadlines()), (0, 1), "a closed banner is still due");
    let stale = folio_ui::Notice { kind: NoticeKind::ContractDeadline, name: "Gone".into(), ..Default::default() };
    main.set_notices(slint::ModelRc::new(slint::VecModel::from(vec![stale])));
    nav(app, "Regular payments");
    until("items", || page.get_state() == ContractsState::Ready).await;
    let before = page.get_item_count();
    assert_eq!((main.get_notices().row_count(), main.get_deadlines()), (0, 0));
    turn().await;
    activate_last(app, "New regular payment");
    turn().await;
    assert!(!page.get_valid());
    fill(app, "Name", "Gym");
    fill(app, "Payee (optional)", "Gym Ltd");
    fill(app, "Amount", "30");
    turn().await;
    // The first due date is today unless another is picked.
    let today = super::dates::today();
    assert!(page.get_valid());
    activate_last(app, "Save");
    until("created", || page.get_item_count() == before + 1 && page.get_dialog() == ContractDialog::None).await;
    // The timeline's "Edit regular payment" arrives with the payment picked and its form open.
    let gym = (0..page.get_items().row_count()).filter_map(|i| page.get_items().row_data(i)).find(|i| i.name == "Gym").unwrap();
    main.invoke_go(Page::Timeline);
    turn().await;
    page.invoke_open_form(gym.id.clone());
    until("its form", || page.get_dialog() == ContractDialog::Form).await;
    turn().await;
    assert!(page.get_picked() == gym.id && page.get_editing());
    page.invoke_cancel();
    turn().await;
    let due = || (0..page.get_upcoming().row_count()).filter_map(|i| page.get_upcoming().row_data(i)).find(|d| d.name == "Gym");
    assert_eq!(due().expect("due today").days, 0);
    turn().await;
    press(app, "Record Gym");
    until("the dialog", || editor.get_open()).await;
    assert!(
        editor.get_recording() && editor.get_amount() == "30.00" && editor.get_description() == "Gym" && editor.get_payee() == "Gym Ltd"
    );
    turn().await;
    activate_last(app, "Save");
    until("recorded", || !editor.get_open() && due().is_none()).await;

    // Ticking off the next one adds no transaction: a second item, due today.
    activate_last(app, "New regular payment");
    turn().await;
    fill(app, "Name", "Water");
    fill(app, "Amount", "5");
    turn().await;
    activate_last(app, "Save");
    let water = || (0..page.get_upcoming().row_count()).filter_map(|i| page.get_upcoming().row_data(i)).find(|d| d.name == "Water");
    until("due", || water().is_some()).await;
    turn().await;
    press(app, "Already recorded: Water");
    until("ticked off", || water().is_none() && !page.get_saving()).await;
    main.invoke_undo();
    until("open again", || water().is_some()).await;
    main.invoke_redo();
    until("ticked off again", || water().is_none()).await;
    // Later it is found again at the end of the page.
    until("listed", || page.get_handled().row_count() == 1).await;
    turn().await;
    press(app, "Dismissed and ticked off (1)");
    turn().await;
    press(app, "Reopen Water");
    until("reopened", || water().is_some() && page.get_handled().row_count() == 0 && !page.get_saving()).await;
    turn().await;
    press(app, "Already recorded: Water");
    until("ticked off once more", || water().is_none() && !page.get_saving()).await;
    // A quarterly bill asks for a reserve account; picking one keeps it.
    assert_eq!(page.get_reserves().row_count(), 0);
    turn().await;
    activate_last(app, "New regular payment");
    turn().await;
    fill(app, "Name", "Insurance");
    fill(app, "Amount", "90");
    page.invoke_pick_interval(1);
    turn().await;
    activate_last(app, "Save");
    until("a reserve", || page.get_reserves().row_count() == 1).await;
    let pot = page.get_reserves().row_data(0).unwrap();
    assert_eq!((pot.account, pot.bills.row_count(), pot.monthly.as_str()), (0, 1, "30.00 €"));
    page.invoke_pick_reserve("EUR".into(), 1);
    until("picked", || page.get_reserves().row_data(0).is_some_and(|p| p.account == 1 && p.should == "90.00 €")).await;
    // Five rows until all are asked for.
    assert_eq!(page.get_upcoming().row_count(), usize::try_from(page.get_due_count()).unwrap().min(5));
    let water = (0..page.get_items().row_count()).filter_map(|i| page.get_items().row_data(i)).find(|i| i.name == "Water").unwrap().id;
    page.invoke_ask_delete(water);
    turn().await;
    activate_last(app, "Delete");
    until("water deleted", || page.get_item_count() == before + 2 && !page.get_saving()).await;
    turn().await;

    let id = (0..page.get_items().row_count()).filter_map(|i| page.get_items().row_data(i)).find(|i| i.name == "Gym").unwrap().id;
    page.invoke_edit(id.clone());
    turn().await;
    page.invoke_toggle_contract();
    assert!(!page.get_valid(), "a contract needs the end of its term");
    page.invoke_pick_date(2, super::dates::key(folio_core::recurring::add_months(today, 12).unwrap()));
    turn().await;
    activate_last(app, "Save");
    until("a contract", || page.get_items().iter().any(|i| i.name == "Gym" && i.contract == 1)).await;
    page.invoke_pick_filter(2);
    assert!(page.get_items().iter().all(|i| i.positive));
    page.invoke_pick_filter(0);
    page.invoke_ask_delete(id);
    turn().await;
    activate_last(app, "Delete");
    until("deleted", || page.get_item_count() == before + 1).await;
    turn().await;
}

/// The calendar picks today, adds a transaction on a day and leads to it in the list; months turn.
async fn calendar(app: &App) {
    // The summary of the running month: it lists what was spent, and shares its month with the calendar.
    let month = app.global::<folio_ui::MonthView>();
    press(app, "Month");
    until("the summary", || month.get_state() == folio_ui::MonthState::Ready).await;
    assert!(month.get_current() && !month.get_left().is_empty());
    press(app, "Previous month");
    until("last month", || month.get_state() == folio_ui::MonthState::Ready && month.get_past() && !month.get_current()).await;
    press(app, "Today");
    until("this month again", || month.get_current()).await;
    turn().await;
    // The row without a category leads to exactly those.
    // The timeline ends on the month's balance, and its rows lead to the transaction.
    press(app, "Month");
    until("the summary again", || month.get_state() == folio_ui::MonthState::Ready).await;
    press(app, "Timeline");
    turn().await;
    assert!(!month.get_today_balance().is_empty() && !month.get_end_balance().is_empty());
    assert!(month.get_rows().row_count() > 0 && month.get_rows().row_count() <= 7);
    month.invoke_show_earlier();
    until("more rows", || month.get_rows().row_count() > 7).await;
    turn().await;
    month.invoke_open("none".into());
    let list = app.global::<Transactions>();
    until("the uncategorised", || list.get_state() != ListState::Loading && list.get_category() == 1).await;
    turn().await;
    let page = app.global::<Agenda>();
    let editor = app.global::<Editor>();
    nav(app, "Calendar");
    until("the month", || page.get_state() == CalendarState::Ready).await;
    assert!(page.get_today());
    let before = page.get_recorded().row_count();
    // This window has no room beside the month: the day opens over it.
    page.set_day_open(true);
    turn().await;
    press(app, "New transaction on this day");
    until("the dialog", || editor.get_open()).await;
    assert_eq!(editor.get_date_key(), super::dates::key(super::dates::today()));
    // Plain Enter belongs to a focused control first: here the type before the amount, which has the focus.
    assert!(shows(app, "Amount"));
    turn().await;
    chord(app, &[Key::Backtab.into()]);
    chord(app, &[Key::Return.into()]);
    assert!(editor.get_open() && editor.get_entry_kind() == 2, "Enter picked the focused type");
    editor.invoke_pick_kind(0);
    turn().await;
    fill(app, "Amount", "7");
    fill(app, "Description (optional)", "Kiosk");
    turn().await;
    activate_last(app, "Save");
    until("on the day", || !editor.get_open() && page.get_recorded().row_count() == before + 1).await;
    assert!(page.get_net() != "");

    let month = page.get_month();
    turn().await;
    press(app, "Next month");
    until("the next month", || page.get_month() == month % 12 + 1 && !page.get_today()).await;
    page.invoke_go_today();
    until("back", || page.get_month() == month && page.get_today()).await;
    turn().await;
    // The button sits below the day's rows, out of sight on a busy day.
    page.invoke_open("".into());
    until("the list", || app.global::<Main>().get_page() == Page::Transactions).await;
    turn().await;
}

/// The reports add up this year, switch to years over five, and lead from a period without anything back.
async fn reports(app: &App) {
    let page = app.global::<Reports>();
    nav(app, "Reports");
    until("the report", || page.get_state() == ReportsState::Ready).await;
    assert_eq!((page.get_period(), page.get_empty()), (3, 0));
    // The arrows step from this year to the one before, which the menu names, and back.
    let year = page.get_period_at().year;
    press(app, "Previous period");
    until("last year", || page.get_period() == -1 && page.get_period_at().year == year - 1).await;
    press(app, "Next period");
    until("this year", || page.get_period() == 3 && page.get_state() == ReportsState::Ready).await;
    turn().await;
    assert!(page.get_columns().row_count() >= 1 && page.get_payees().row_count() >= 1);
    turn().await;
    page.invoke_pick_period(5);
    until("five years", || page.get_columns().row_data(0).is_some_and(|c| c.yearly)).await;
    let range = app.global::<RangePick>();
    range.invoke_open(true, page.get_custom_from(), page.get_custom_to());
    let old = range.get_today() - 20 * 512;
    range.invoke_pick_day(old);
    page.invoke_apply_range();
    until("nothing then", || page.get_period() == 6 && page.get_empty() == 1).await;
    turn().await;
    page.invoke_reset();
    until("back", || page.get_period() == 3 && page.get_empty() == 0).await;
    turn().await;
    // Nothing leaves without a yes.
    press(app, "Export CSV");
    turn().await;
    assert!(page.get_asked() == PlainExport::Csv && shows(app, "Export report as CSV"));
    activate_last(app, "Cancel");
    assert_eq!(page.get_asked(), PlainExport::None);
    turn().await;
}

/// Presses the last element with this label: a dialog's button over the page's.
fn activate_last(app: &App, label: &str) {
    let found = ElementHandle::find_by_accessible_label(app, label).filter(|e| e.accessible_role() == Some(AccessibleRole::Button)).last();
    found.unwrap_or_else(|| panic!("no element {label:?}")).invoke_accessible_default_action();
}

/// Waits while the event loop runs, so job results arrive.
async fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "timed out: {what}");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let _ = tx.send(slint::invoke_from_event_loop(|| {}));
        });
        Yield(false).await;
        let _ = rx.recv();
    }
}

/// Waits until cards that glide to a new place are there.
async fn settle() {
    let start = Instant::now();
    until("the cards at rest", || start.elapsed() > Duration::from_millis(400)).await;
}

/// Lets the UI react to what changed.
async fn turn() {
    let waited = std::cell::Cell::new(false);
    until("one turn", || waited.replace(true)).await;
}

/// Gives the event loop one turn.
struct Yield(bool);

impl std::future::Future for Yield {
    type Output = ();
    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

async fn start_screens(dir: PathBuf) {
    let workspace_path = dir.join("Haushalt");
    drop(wf::create_workspace(&workspace_path).unwrap());
    let prefs_file = dir.join("preferences.json");
    let mut prefs = Prefs { language: 2, ..Prefs::default() };
    prefs.remember(&workspace_path);
    prefs.save(&prefs_file).unwrap();

    let app = App::new().unwrap();
    // Tall enough for the longest form: elements scrolled out of view are not found.
    // Tall enough for every card: what is below the window cannot be pressed.
    app.window().set_size(slint::LogicalSize::new(1100., 2600.));
    app.show().unwrap();
    let shell = Shell::new(&app, Some(prefs_file.clone()));
    let screen = || app.global::<Gate>().get_screen();
    first_start(&shell, &app).await;

    // A recent workspace opens at once and closes.
    press(&app, "Haushalt");
    until("open", || screen() == Screen::Open).await;
    nav(&app, "Close workspace");
    assert!(screen() == Screen::Start);

    // So does a new one.
    app.global::<Gate>().set_folder(dir.display().to_string().into());
    lock(&shell.0).folder = dir.clone();
    press(&app, "Create workspace");
    fill(&app, "Name", "Neu");
    // Pinned under the form.
    activate_last(&app, "Create workspace");
    until("new workspace open", || screen() == Screen::Open).await;
    // Without an account a new transaction asks for one first and follows it.
    let (accounts, editor) = (app.global::<Accounts>(), app.global::<Editor>());
    press(&app, "New transaction");
    until("the account form", || accounts.get_dialog() == AccountDialog::Form).await;
    fill(&app, "Name", "Giro");
    fill(&app, "Opening balance", "0");
    turn().await;
    activate_last(&app, "Add");
    until("the transaction after the account", || editor.get_open()).await;
    // Another type alone is nothing to discard.
    editor.invoke_pick_kind(2);
    editor.invoke_cancel();
    assert!(!editor.get_open());
    nav(&app, "Close workspace");

    // A damaged database without a version says so.
    let broken = dir.join("Kaputt");
    drop(wf::create_workspace(&broken).unwrap());
    std::fs::write(broken.join("folio.db"), vec![7; 32 * 1024]).unwrap();
    let _ = std::fs::remove_dir_all(broken.join("versions"));
    open(&shell.0, &app, broken);
    until("damaged", || screen() == Screen::Damaged).await;
    assert!(!app.global::<Gate>().get_has_version());
    assert!(shows(&app, "No version to restore."));

    // A damaged database with a version goes back to it and opens.
    press(&app, "Close workspace");
    let hurt = dir.join("Wund");
    let mut workspace = wf::create_workspace(&hurt).unwrap();
    wf::save_version(&mut workspace, wf::Reason::Manual).unwrap();
    drop(workspace);
    std::fs::write(hurt.join("folio.db"), vec![7; 32 * 1024]).unwrap();
    open(&shell.0, &app, hurt.clone());
    until("damaged with version", || screen() == Screen::Damaged).await;
    assert!(app.global::<Gate>().get_has_version());
    press(&app, "Restore the last version");
    until("open from version", || screen() == Screen::Open).await;
    nav(&app, "Close workspace");

    // Plural forms of the bundled German translation.
    let day =
        |days: u64| prefs::Recent { path: workspace_path.clone(), used: prefs::now() - days * 86_400, rates_checked: 0, rates_tried: 0 };
    lock(&shell.0).prefs.recent = vec![day(1), day(3)];
    show_recent(&lock(&shell.0), &app);
    slint::select_bundled_translation("de").unwrap();
    assert!(shows(&app, "Haushalt") && app.global::<Gate>().get_recent().row_count() == 2);
    let texts: Vec<String> = ElementHandle::find_by_element_type_name(&app, "Text")
        .filter_map(|e| e.accessible_label().map(Into::into))
        .filter(|t: &String| t.contains("verwendet"))
        .collect();
    assert!(texts.iter().any(|t| t == "Vor 1 Tag verwendet") && texts.iter().any(|t| t == "Vor 3 Tagen verwendet"), "{texts:?}");
    slint::select_bundled_translation("en").unwrap();
    lock(&shell.0).prefs.recent = vec![day(0)];
    save_prefs(&lock(&shell.0));

    restoring(&shell, &app, &dir, &workspace_path).await;
    main_window(&shell, &app, &dir).await;
    transactions(&shell, &app, &dir).await;
    dialogs::all(&shell, &app, &dir).await;

    shell.shutdown();
    // Closing released every workspace.
    drop(wf::open_workspace(&workspace_path).unwrap());
    assert_eq!(Prefs::load(&prefs_file).recent.len(), 5, "the list of recent workspaces is full");
}

/// Restores from a ZIP export of `source`; a file that is none is refused.
async fn restoring(shell: &Shell, app: &App, dir: &Path, source: &Path) {
    let gate = app.global::<Gate>();
    let screen = || gate.get_screen();
    let zip = dir.join("Haushalt - Export.zip");
    let mut workspace = wf::open_workspace(source).unwrap();
    wf::load_workspace(&mut workspace).unwrap();
    let style = wf::CsvStyle { delimiter: b';', decimal: ',', headers: [""; 11], kinds: [""; 3] };
    wf::export_workspace(&mut workspace, &zip, &style).unwrap();
    drop(workspace);
    let garbage = dir.join("kaputt.zip");
    std::fs::write(&garbage, "not a zip").unwrap();

    press(app, "Import a workspace");
    assert!(screen() == Screen::Restore);
    check_restore(&shell.0, app, garbage);
    until("bad file", || gate.get_restore_check() == Check::Failed).await;
    assert!(gate.get_failure() == Failure::BadExport);
    press(app, "Remove file");
    assert!(gate.get_restore_check() == Check::Idle && gate.get_failure() == Failure::None);

    check_restore(&shell.0, app, zip);
    until("export checked", || gate.get_restore_check() == Check::Ok).await;
    assert!(gate.get_restore_kind() == Source::Zip && gate.get_restore_name() == "Haushalt" && gate.get_restore_accounts() == 0);
    // A name typed for one source does not stay for the next.
    fill(app, "Name", "Verworfen");
    press(app, "Remove file");
    // Looking at the screen drops the field, as drawing it would.
    assert!(shows(app, "Import a workspace"));
    assert!(ElementHandle::find_by_accessible_label(app, "Name").next().is_none());
    check_restore(&shell.0, app, dir.join("Haushalt - Export.zip"));
    until("export checked again", || gate.get_restore_check() == Check::Ok).await;
    assert!(!shows(app, &format!("Will be created as {}", dir.join("Verworfen").display())));
    fill(app, "Name", "Aus Export");
    press(app, "Import");
    until("imported and open", || screen() == Screen::Open).await;
    nav(app, "Close workspace");
    // The next workspace must not show this one's page.
    assert!(screen() == Screen::Start && app.global::<Main>().get_page() == Page::Overview);
}

#[test]
fn a_restored_workspace_gets_the_name_back() {
    use wf::SourceKind::{Backup, Plain};
    assert_eq!(restored_name(Path::new("/x/Household - Export.zip"), Plain), "Household");
    assert_eq!(restored_name(Path::new("/x/My-Home-0a1b2c3d"), Backup), "My-Home");
    assert_eq!(restored_name(Path::new("/x/St. Anna-0a1b2c3d"), Backup), "St. Anna");
}

#[test]
fn the_calendar_drops_a_filter_on_what_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut workspace = wf::create_workspace(&dir.path().join("Weg")).unwrap();
    wf::create_account(&mut workspace, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let gone = Some(uuid::Uuid::now_v7());
    let first = super::dates::today().replace_day(1).unwrap();
    let data = super::calendar::load(&mut workspace, first, gone).unwrap();
    assert_eq!(data.account, None);
}

#[test]
fn open_create_restore_and_damaged() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    slint::spawn_local(async move {
        start_screens(path).await;
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::run_event_loop().unwrap();
}
