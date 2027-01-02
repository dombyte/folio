// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The main window around the pages: notices, the full check after opening.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use folio_ui::{App, FullCheckState, Gate, Layers, Main, MenuSearch, Notice, NoticeKind, Screen};
use folio_workflow as wf;
use folio_workflow::jobs::{FullCheckRun, Priority};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, Timer, TimerMode};

use super::chart::model;
use super::{
    Shared, accounts, back, budgets, calendar, categories, contracts, cover, dates, detail, editor, export, goals, home, import, lock,
    month, profiles, rates, reports, search, settings, transactions,
};
use crate::format;

/// Says so if an idle version or its backup failed on the worker.
fn maintenance_failed(shared: &Shared, app: &App) {
    if app.global::<Gate>().get_screen() != Screen::Open {
        return;
    }
    let error = lock(shared).session.as_ref().and_then(|s| s.runner.take_maintenance_error());
    if let Some(error) = error {
        add_once(app, failed_version(app, &error));
    }
}

/// The notice for a version that could not be written, or whose backup could not.
pub fn failed_version(app: &App, error: &wf::Error) -> Notice {
    match error {
        // The local version was written; only the copy is missing.
        wf::Error::MirrorUnavailable(dir) => {
            Notice { kind: NoticeKind::MirrorUnavailable, detail: dir.display().to_string().into(), ..Notice::default() }
        }
        error => Notice { kind: NoticeKind::VersionFailed, detail: detail::error_text(app, error), ..Notice::default() },
    }
}

/// Shows one notice unless the same one is there.
pub fn add_once(app: &App, notice: Notice) {
    if !app.global::<Main>().get_notices().iter().any(|n| n == notice) {
        add(app, [notice]);
    }
}

/// What the workspace has to say right after opening, and the full check that follows. Runs on
/// the worker; the check reports back on its own.
pub fn after_open(
    shared: &Shared,
    app: &slint::Weak<App>,
    generation: u64,
    workspace: &mut wf::Workspace,
    mut notices: Vec<wf::Notice>,
) -> (Vec<wf::Notice>, Option<FullCheckRun>) {
    match wf::contract_reminders(workspace, dates::today()) {
        Ok(due) => notices.extend(due),
        Err(e) => eprintln!("folio: contract reminders: {e}"),
    }
    notices.extend(wf::kept_database(workspace));
    let (shared, app) = (Arc::clone(shared), app.clone());
    let check = FullCheckRun::start(workspace, move |result| {
        back(&shared, &app, generation, move |shared, app| checked(shared, app, result));
    });
    let check = check.map_err(|e| eprintln!("folio: full check: {e}")).ok();
    (notices, check)
}

/// Shows what [`after_open`] found and keeps its check running.
pub fn opened(shared: &Shared, app: &App, notices: &[wf::Notice], check: Option<FullCheckRun>) {
    if check.is_some() {
        app.global::<Main>().set_full_check(FullCheckState::Running);
    }
    let mut state = lock(shared);
    state.check = check;
    state.acted.found(notices);
    drop(state);
    add_notices(app, notices);
}

/// Takes the check's findings in on the worker.
fn checked(shared: &Shared, app: &App, result: wf::Result<Option<String>>) {
    let state = lock(shared);
    let Some(session) = &state.session else { return };
    let generation = state.generation;
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    session.runner.submit_with(
        Priority::Maintenance,
        move |workspace| {
            let found = wf::full_check_notices(result?);
            // A backup missed last time is made up now: only of a database found sound, as it
            // pushes an older backup out.
            let missed = if found.is_empty() { wf::catch_up_backup(workspace).err() } else { None };
            Ok((found, missed))
        },
        move |found| {
            back(&shared, &weak, generation, move |shared, app| {
                if let Ok((found, _)) = &found {
                    lock(shared).acted.found(found);
                    detail::refresh(shared, app);
                }
                let mut state = FullCheckState::Idle;
                match found {
                    // "Workspace checked" only when there is nothing to report.
                    Ok((found, missed)) if found.is_empty() => {
                        state = FullCheckState::Done;
                        if let Some(error) = missed {
                            add_once(app, failed_version(app, &error));
                        }
                    }
                    Ok((found, _)) => add_notices(app, &found),
                    Err(e) => {
                        let detail = detail::error_text(app, &e);
                        add(app, [Notice { kind: NoticeKind::CheckFailed, detail, ..Notice::default() }]);
                    }
                }
                app.global::<Main>().set_full_check(state);
            });
        },
    );
}

/// The count beside Regular payments: what is due, whether or not its banner is still up.
fn count_deadlines(app: &App, found: &[wf::Notice]) {
    let due = found.iter().filter(|n| matches!(n, wf::Notice::ContractDeadline { .. })).count();
    app.global::<Main>().set_deadlines(i32::try_from(due).unwrap_or(i32::MAX));
}

fn add(app: &App, more: impl IntoIterator<Item = Notice>) {
    let main = app.global::<Main>();
    let all: Vec<Notice> = main.get_notices().iter().chain(more).collect();
    main.set_notices(model(all));
}

/// Shows findings, attachments counted together.
pub fn add_notices(app: &App, found: &[wf::Notice]) {
    let of = |kind| Notice { kind, ..Notice::default() };
    let number = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    let mut shown = Vec::new();
    let (mut missing, mut damaged) = (0usize, 0usize);
    for notice in found {
        shown.push(match notice {
            wf::Notice::DatabaseDamaged { reason } => Notice { detail: reason.into(), ..of(NoticeKind::DatabaseDamaged) },
            wf::Notice::AttachmentMissing { .. } => {
                missing += 1;
                continue;
            }
            wf::Notice::AttachmentDamaged { .. } => {
                damaged += 1;
                continue;
            }
            wf::Notice::DamagedKept { file } => Notice { detail: file.into(), ..of(NoticeKind::DamagedKept) },
            wf::Notice::BackupSettingsLost => of(NoticeKind::BackupLost),
            wf::Notice::ContractDeadline { name, deadline, .. } => Notice {
                name: name.into(),
                detail: format::date(*deadline).into(),
                day: dates::key(*deadline),
                ..of(NoticeKind::ContractDeadline)
            },
        });
    }
    for (count, kind) in [(missing, NoticeKind::AttachmentMissing), (damaged, NoticeKind::AttachmentDamaged)] {
        if count > 0 {
            shown.push(Notice { count: number(count), ..of(kind) });
        }
    }
    // Only opening finds deadlines; a later check must not clear the number.
    if found.iter().any(|n| matches!(n, wf::Notice::ContractDeadline { .. })) {
        count_deadlines(app, found);
    }
    add(app, shown);
}

/// What an import could not bring along.
pub fn add_losses(app: &App, attachments: usize, older_backup: bool) {
    let count = i32::try_from(attachments).unwrap_or(i32::MAX);
    let lost = (count > 0).then(|| Notice { kind: NoticeKind::ImportLost, count, ..Notice::default() });
    add(app, lost.into_iter().chain(older_backup.then(|| Notice { kind: NoticeKind::ImportOlder, ..Notice::default() })));
}

/// Drops the deadline reminders whose contract was deleted, ended or changed; a dismissed one stays gone.
pub fn keep_reminders(app: &App, due: &[wf::Notice]) {
    count_deadlines(app, due);
    let main = app.global::<Main>();
    let holds = |n: &Notice| {
        due.iter().any(|d| match d {
            wf::Notice::ContractDeadline { name, deadline, .. } => n.name == name.as_str() && n.day == dates::key(*deadline),
            _ => false,
        })
    };
    let kept: Vec<Notice> = main.get_notices().iter().filter(|n| n.kind != NoticeKind::ContractDeadline || holds(n)).collect();
    if kept.len() != main.get_notices().row_count() {
        main.set_notices(model(kept));
    }
}

/// Forgets what the closed workspace was showing.
pub fn reset(app: &App) {
    let main = app.global::<Main>();
    main.set_notices(model(Vec::new()));
    main.set_deadlines(0);
    main.set_page(folio_ui::Page::Overview);
    main.set_came_from(folio_ui::Page::Overview);
    main.set_full_check(FullCheckState::Idle);
    transactions::reset(app);
    home::reset(app);
    accounts::reset(app);
    rates::reset(app);
    categories::reset(app);
    budgets::reset(app);
    contracts::reset(app);
    search::reset(app);
    cover::publish(app, std::iter::empty(), false);
    calendar::reset(app);
    month::reset(app);
    reports::reset(app);
    goals::reset(app);
    settings::reset(app);
    import::reset(app);
    detail::reset(app);
    editor::forget(app);
}

/// Entries changed: what is on screen is read again.
pub fn changed(shared: &Shared, app: &App) {
    transactions::reload(shared, app);
    home::reload(shared, app);
    accounts::reload(shared, app);
    rates::reload(shared, app);
    categories::reload(shared, app);
    budgets::reload(shared, app);
    contracts::reload(shared, app);
    calendar::reload(shared, app);
    month::reload(shared, app);
    reports::reload(shared, app);
    goals::reload(shared, app);
    import::reload(shared, app);
    // The open details name accounts and categories too.
    detail::refresh(shared, app);
}

/// The main window comes up.
pub fn show(app: &App) {
    app.global::<Gate>().set_screen(Screen::Open);
}

/// Goes to the page picked in the settings; Home is already there.
pub fn start_on(app: &App, page: u8) {
    use folio_ui::Page;
    let page = match page {
        1 => Page::Month,
        2 => Page::Transactions,
        3 => Page::Budgets,
        4 => Page::Accounts,
        _ => return,
    };
    app.global::<Main>().invoke_go(page);
}

/// Wires the main window's callbacks and returns the timer that reports failed maintenance.
pub fn wire(shared: &Shared, app: &App) -> Rc<Timer> {
    let main = app.global::<Main>();
    main.set_version(super::update::current().into());
    let weak = app.as_weak();
    // Later, once the form is gone; not if closing it raised a question, which the click must not answer.
    app.global::<Layers>().on_replay(move |x, y| {
        let weak = weak.clone();
        Timer::single_shot(std::time::Duration::from_millis(20), move || {
            let Some(app) = weak.upgrade() else { return };
            if app.global::<Layers>().get_top() != 0 {
                return;
            }
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            app.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            app.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        });
    });
    let weak = app.as_weak();
    main.on_dismiss(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let main = app.global::<Main>();
        let rest: Vec<Notice> =
            main.get_notices().iter().enumerate().filter(|(i, _)| i32::try_from(*i) != Ok(index)).map(|(_, n)| n).collect();
        main.set_notices(model(rest));
    });
    app.global::<MenuSearch>().on_matches(|item, query| item.to_lowercase().contains(&query.trim().to_lowercase()));
    transactions::wire(shared, app);
    home::wire(shared, app);
    accounts::wire(shared, app);
    rates::wire(shared, app);
    categories::wire(shared, app);
    budgets::wire(shared, app);
    contracts::wire(shared, app);
    search::wire(shared, app);
    cover::wire(shared, app);
    calendar::wire(shared, app);
    month::wire(shared, app);
    reports::wire(shared, app);
    goals::wire(shared, app);
    settings::wire(shared, app);
    import::wire(shared, app);
    profiles::wire(shared, app);
    detail::wire(shared, app);
    editor::wire(shared, app);
    export::wire(shared, app);
    let timer = Rc::new(Timer::default());
    let (s, weak) = (Arc::clone(shared), app.as_weak());
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(app) = weak.upgrade() {
            maintenance_failed(&s, &app);
        }
    });
    timer
}
