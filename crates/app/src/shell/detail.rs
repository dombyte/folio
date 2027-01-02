// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The picked transaction: its details, what can be done with it, and undo.

use std::collections::HashMap;
use std::time::Duration;

use folio_core::{Attachment, EntryKind};
use folio_ui::{
    App, DateParts, Detail, DetailFile, DetailPart, Failures, Gate, Main, Notice, NoticeKind, Question, Screen, Toast, ToastKind, TxDetail,
};
use folio_workflow as wf;
use folio_workflow::jobs::Priority;
use slint::{ComponentHandle, SharedString};
use time::OffsetDateTime;
use uuid::Uuid;

use super::chart::model;
use super::dates;
use super::with_picked;
use super::{Shared, State, back, lock, main_window, open_private, transactions};
use super::{failure, raw};
use crate::format;

/// What the open workspace remembers about picking and acting; dropped on close.
#[derive(Default)]
pub struct Acted {
    selected: Option<Uuid>,
    /// What is on screen: actions only ever touch this.
    shown: Option<(Uuid, Vec<Attachment>)>,
    /// The attachment a question is about.
    doomed: Option<Uuid>,
    undo: Vec<wf::Command>,
    offer: Option<Offer>,
    redo: Vec<wf::Command>,
    /// Attachments found wanting; true for damaged, false for missing.
    bad_files: HashMap<Uuid, bool>,
}

impl Acted {
    pub fn found(&mut self, notices: &[wf::Notice]) {
        for notice in notices {
            match notice {
                wf::Notice::AttachmentMissing { attachment, .. } => self.bad_files.insert(*attachment, false),
                wf::Notice::AttachmentDamaged { attachment, .. } => self.bad_files.insert(*attachment, true),
                _ => None,
            };
        }
    }
}

/// Runs `job` on the workspace and hands its result to `done` on the UI thread.
pub(super) fn run<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<T> + Send + 'static,
    done: impl FnOnce(&Shared, &App, wf::Result<T>) + Send + 'static,
) {
    if app.global::<Gate>().get_screen() != Screen::Open {
        return;
    }
    let state = lock(shared);
    let Some(session) = &state.session else { return };
    let generation = state.generation;
    let (shared, weak) = (shared.clone(), app.as_weak());
    session.runner.submit_with(Priority::User, job, move |outcome| back(&shared, &weak, generation, move |s, app| done(s, app, outcome)));
}

/// [`run`] for reading a page: `done` only gets the answer no later read has overtaken. `query` counts the reads.
pub(super) fn latest<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    query: fn(&mut State) -> &mut u64,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<T> + Send + 'static,
    done: impl FnOnce(&Shared, &App, wf::Result<T>) + Send + 'static,
) {
    let asked = {
        let mut state = lock(shared);
        let count = query(&mut state);
        *count += 1;
        *count
    };
    run(shared, app, job, move |shared, app, outcome| {
        if *query(&mut lock(shared)) == asked {
            done(shared, app, outcome);
        }
    });
}

pub(super) fn toast(app: &App, kind: ToastKind, count: usize, undo: bool, detail: &str) {
    let main = app.global::<Main>();
    let seq = main.get_toast().seq.wrapping_add(1);
    let count = i32::try_from(count).unwrap_or(i32::MAX);
    main.set_toast(Toast { kind, count, undo, detail: detail.into(), seq });
    let stays = Duration::from_millis(match kind {
        _ if undo => 6000,
        ToastKind::Failed | ToastKind::DatabaseChanged | ToastKind::AttachmentMissing | ToastKind::AttachmentDamaged => 5000,
        _ => 2600,
    });
    let weak = app.as_weak();
    slint::Timer::single_shot(stays, move || {
        if let Some(app) = weak.upgrade() {
            let main = app.global::<Main>();
            if main.get_toast().seq == seq {
                main.set_toast(Toast { seq, ..Toast::default() });
            }
        }
    });
}

/// What a page says of `error` itself. A database changed under the app is a translated notice, which stays
/// until the workspace is closed, so there is nothing to add.
pub(super) fn error_text(app: &App, error: &wf::Error) -> SharedString {
    if matches!(error, wf::Error::FileChanged) {
        main_window::add_once(app, Notice { kind: NoticeKind::DatabaseChanged, ..Notice::default() });
        return SharedString::default();
    }
    let code = failure(error);
    app.global::<Failures>().invoke_text(code, raw(code, error))
}

pub(super) fn failed(app: &App, error: &wf::Error) {
    let text = error_text(app, error);
    let kind = if matches!(error, wf::Error::FileChanged) { ToastKind::DatabaseChanged } else { ToastKind::Failed };
    toast(app, kind, 0, false, &text);
}

/// The day a UUIDv7 was made.
fn made_on(id: Uuid) -> DateParts {
    let secs = id.get_timestamp().and_then(|t| i64::try_from(t.to_unix().0).ok());
    secs.and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok()).map(|t| dates::parts(format::local(t).date())).unwrap_or_default()
}

/// In groups of four, as banks print it.
fn grouped(iban: &str) -> String {
    let plain: Vec<char> = iban.chars().filter(|c| !c.is_whitespace()).collect();
    plain.chunks(4).map(|g| g.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

fn data(app: &App, bad: &HashMap<Uuid, bool>, found: &wf::Detail) -> Option<TxDetail> {
    let e = &found.row.entry;
    let (row, parts) = transactions::with_list(app, |list| {
        let parts: Vec<DetailPart> = e
            .splits
            .iter()
            .map(|p| {
                let (name, colour) = list.category(p.category_id);
                DetailPart {
                    categorised: name.is_some(),
                    category: name.unwrap_or_default(),
                    coloured: colour.is_some(),
                    category_color: colour.unwrap_or_default(),
                    amount: list.money(p.amount_cents, e.currency),
                }
            })
            .collect();
        (list.entry_row(&found.row, false), parts)
    })?;
    let files: Vec<DetailFile> = found
        .attachments
        .iter()
        .map(|(a, there)| {
            let damaged = bad.get(&a.id) == Some(&true);
            DetailFile {
                name: a.file_name.as_str().into(),
                image: a.mime.starts_with("image/"),
                missing: !there,
                damaged: *there && damaged,
            }
        })
        .collect();
    let transfer = e.kind == EntryKind::Transfer;
    Some(TxDetail {
        row,
        reversed_on: found.row.cancelled_by.map(made_on).unwrap_or_default(),
        edited_on: e.replaces.map(|_| made_on(e.id)).unwrap_or_default(),
        date: dates::parts(e.date),
        parts: model(parts),
        payee: if transfer { Default::default() } else { e.counterparty.as_deref().unwrap_or_default().into() },
        description: e.description.as_str().into(),
        iban: grouped(e.counterparty_iban.as_deref().unwrap_or_default()).into(),
        files: model(files),
    })
}

fn forget_shown(app: &App) {
    let ui = app.global::<Detail>();
    ui.set_selected(Default::default());
    ui.set_offer_payee(Default::default());
    ui.set_loaded(false);
    ui.set_data(TxDetail::default());
    ui.set_file_name(Default::default());
    ui.set_question(Question::None);
    ui.set_understood(false);
}

/// Lets go of everything that may name transactions that are gone.
pub(super) fn forget(shared: &Shared, app: &App) {
    forget_history(shared);
    close(shared, app);
}

/// After an action that cannot be undone, so that "Undo" never reaches back past it.
pub(super) fn forget_history(shared: &Shared) {
    let mut state = lock(shared);
    state.acted.undo.clear();
    state.acted.redo.clear();
}

fn close(shared: &Shared, app: &App) {
    let mut state = lock(shared);
    state.acted.selected = None;
    state.acted.shown = None;
    state.acted.doomed = None;
    drop(state);
    forget_shown(app);
}

/// Shows the details of `id`.
pub fn select(shared: &Shared, app: &App, id: Uuid) {
    // The offer belongs to the transaction it was made for.
    if lock(shared).acted.selected != Some(id) {
        withdraw_offer(shared, app);
    }
    lock(shared).acted.selected = Some(id);
    app.global::<Detail>().set_selected(id.to_string().into());
    refresh(shared, app);
}

/// What a corrected category offers to repeat.
#[derive(Debug, Clone)]
pub(super) struct Offer {
    pub payee: String,
    pub kind: EntryKind,
    pub from: Option<Uuid>,
    pub category: Uuid,
    /// The payee's earlier transactions, filled in once read.
    pub ids: Vec<Uuid>,
}

/// Reads what the correction would also apply to and offers it beside the details.
pub(super) fn offer(shared: &Shared, app: &App, offer: Offer) {
    let beside = lock(shared).acted.selected;
    run(
        shared,
        app,
        move |v| {
            let ids = wf::same_payee(v, &offer.payee, offer.kind, offer.from)?;
            let name = wf::categories(v)?.into_iter().find(|c| c.id == offer.category).map(|c| c.name);
            Ok((Offer { ids, ..offer }, name.unwrap_or_default()))
        },
        move |shared, app, outcome| match outcome {
            // Another transaction was picked while this was read.
            Ok(_) if lock(shared).acted.selected != beside => {}
            Ok((offer, name)) => {
                let ui = app.global::<Detail>();
                ui.set_offer_payee(offer.payee.as_str().into());
                ui.set_offer_category(name.into());
                ui.set_offer_count(i32::try_from(offer.ids.len()).unwrap_or(i32::MAX));
                ui.set_offer_earlier(true);
                ui.set_offer_rule(true);
                lock(shared).acted.offer = Some(offer);
            }
            Err(e) => failed(app, &e),
        },
    );
}

fn withdraw_offer(shared: &Shared, app: &App) {
    lock(shared).acted.offer = None;
    app.global::<Detail>().set_offer_payee(Default::default());
}

fn apply_offer(shared: &Shared, app: &App) {
    let ui = app.global::<Detail>();
    let Some(offer) = lock(shared).acted.offer.clone() else { return };
    let ids = if ui.get_offer_earlier() { offer.ids } else { Vec::new() };
    let rule = ui.get_offer_rule().then(|| Box::new(wf::payee_rule(&offer.payee, offer.kind, offer.category)));
    withdraw_offer(shared, app);
    command(shared, app, wf::Command::Recategorise { ids, category: offer.category, rule }, ToastKind::Recategorised);
}

/// Reads the picked transaction again; one that is gone closes the details.
pub fn refresh(shared: &Shared, app: &App) {
    let state = lock(shared);
    let Some(id) = state.acted.selected else { return };
    // Of a transfer, the side of the filtered account.
    let account = transactions::picked_account(&state);
    drop(state);
    run(
        shared,
        app,
        move |workspace| wf::transaction_detail(workspace, id, account),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            // Another row was picked meanwhile.
            if state.acted.selected != Some(id) {
                return;
            }
            match outcome {
                Ok(Some(found)) => {
                    let Some(shown) = data(app, &state.acted.bad_files, &found) else { return };
                    state.acted.shown = Some((id, found.attachments.into_iter().map(|(a, _)| a).collect()));
                    drop(state);
                    let ui = app.global::<Detail>();
                    ui.set_data(shown);
                    ui.set_loaded(true);
                }
                Ok(None) => {
                    drop(state);
                    close(shared, app);
                }
                Err(e) => {
                    drop(state);
                    close(shared, app);
                    failed(app, &e);
                }
            }
        },
    );
}

/// What is on screen, unless another row was picked and is still being read.
fn current(state: &State) -> Option<&(Uuid, Vec<Attachment>)> {
    state.acted.shown.as_ref().filter(|(id, _)| state.acted.selected == Some(*id))
}

fn shown_id(state: &State) -> Option<Uuid> {
    current(state).map(|(id, _)| *id)
}

fn shown_file(state: &State, index: i32) -> Option<Attachment> {
    let (_, files) = current(state)?;
    files.get(usize::try_from(index).ok()?).cloned()
}

/// Keeps what takes back a new action; what was undone before cannot be redone any more.
pub(super) fn remember(shared: &Shared, inverse: wf::Command) {
    let mut state = lock(shared);
    state.acted.undo.push(inverse);
    state.acted.redo.clear();
}

/// A new action: it can be undone, and what was undone before cannot be redone.
fn acted(shared: &Shared, app: &App, kind: ToastKind, outcome: wf::Result<wf::Command>) {
    match outcome {
        Ok(inverse) => {
            remember(shared, inverse);
            toast(app, kind, 0, true, "");
            main_window::changed(shared, app);
        }
        Err(e) => failed(app, &e),
    }
}

/// Runs a command another page asked for, as an action that can be undone.
pub(super) fn command(shared: &Shared, app: &App, command: wf::Command, said: ToastKind) {
    run(shared, app, move |workspace| wf::run_command(workspace, &command), move |shared, app, outcome| acted(shared, app, said, outcome));
}

/// Takes the newest command from one stack, runs it and puts its inverse on the other.
fn replay(shared: &Shared, app: &App, redo: bool) {
    if app.global::<Gate>().get_screen() != Screen::Open {
        return;
    }
    let mut state = lock(shared);
    let taken = if redo { state.acted.redo.pop() } else { state.acted.undo.pop() };
    drop(state);
    let Some(command) = taken else { return };
    // Its "Undo" is used up: a second click must not take back the step before.
    // Its number stays, so that no older timer takes the next message for its own.
    let main = app.global::<Main>();
    main.set_toast(Toast { seq: main.get_toast().seq, ..Toast::default() });
    let kind = match command {
        wf::Command::Cancel(_) => Some(ToastKind::Reversed),
        wf::Command::Uncancel(_) => Some(ToastKind::ReversalUndone),
        wf::Command::Merge { .. } => Some(ToastKind::CategoryMerged),
        wf::Command::Unmerge(_) => Some(ToastKind::MergeUndone),
        wf::Command::Settle { draft: Some(_), .. } => Some(ToastKind::Saved),
        wf::Command::Settle { draft: None, .. } => Some(ToastKind::TickedOff),
        wf::Command::Unsettle { .. } => Some(ToastKind::Unsettled),
        wf::Command::Hint { hide: true, .. } => Some(ToastKind::HintDismissed),
        wf::Command::Hint { hide: false, .. } => Some(ToastKind::HintRestored),
        wf::Command::Values { .. } | wf::Command::Revalue { .. } => Some(ToastKind::ValueSaved),
        wf::Command::Rate { .. } => Some(ToastKind::RateSaved),
        wf::Command::Recategorise { .. } => Some(ToastKind::Recategorised),
        wf::Command::Revert { .. } => Some(ToastKind::RecategoriseUndone),
        _ => None,
    };
    run(
        shared,
        app,
        move |workspace| Ok((wf::run_command(workspace, &command), command)),
        move |shared, app, outcome| match outcome.and_then(|(done, command)| {
            done.map_err(|e| {
                // Disk or database trouble may pass; anything else would block the steps below it for good.
                if matches!(e, wf::Error::Io(_) | wf::Error::Storage(_) | wf::Error::Repo(folio_core::ports::RepoError::Backend(_))) {
                    let mut state = lock(shared);
                    let stack = if redo { &mut state.acted.redo } else { &mut state.acted.undo };
                    stack.push(command);
                }
                e
            })
        }) {
            Ok(inverse) => {
                let mut state = lock(shared);
                if redo {
                    state.acted.undo.push(inverse)
                } else {
                    state.acted.redo.push(inverse)
                }
                drop(state);
                if let Some(kind) = kind {
                    toast(app, kind, 0, false, "");
                }
                main_window::changed(shared, app);
            }
            Err(e) => failed(app, &e),
        },
    );
}

/// An attachment that could not be read is marked in the details.
fn unreadable(shared: &Shared, app: &App, file: Uuid, issue: &wf::AttachmentIssue) {
    let damaged = !matches!(issue, wf::AttachmentIssue::Missing);
    lock(shared).acted.bad_files.insert(file, damaged);
    toast(app, if damaged { ToastKind::AttachmentDamaged } else { ToastKind::AttachmentMissing }, 0, false, "");
    refresh(shared, app);
}

/// Puts the attachment into the session's private folder and opens it, under a new name each time: a
/// viewer may still hold the last one. The attachment's own name never goes on a command line.
fn open_view(shared: &Shared, app: &App, file: &Attachment, plain: &[u8]) -> std::io::Result<()> {
    let suffix = match file.mime.as_str() {
        "application/pdf" => "pdf",
        "image/png" => "png",
        _ => "jpg",
    };
    open_private(app, &mut lock(shared), &format!("{}.{suffix}", Uuid::now_v7()), plain)
}

fn view(shared: &Shared, app: &App, index: i32) {
    let Some(file) = shown_file(&lock(shared), index) else { return };
    let asked = file.clone();
    run(
        shared,
        app,
        move |workspace| wf::open_attachment(workspace, &asked),
        move |shared, app, outcome| match outcome {
            Ok(Ok(plain)) => {
                if let Err(e) = open_view(shared, app, &file, &plain) {
                    failed(app, &wf::Error::Io(e));
                }
            }
            Ok(Err(issue)) => unreadable(shared, app, file.id, &issue),
            Err(e) => failed(app, &e),
        },
    );
}

fn save(shared: &Shared, app: &App, index: i32) {
    let Some(file) = shown_file(&lock(shared), index) else { return };
    let name = file.file_name.clone();
    let dialog = async move { rfd::AsyncFileDialog::new().set_file_name(name).save_file().await };
    with_picked(shared, app, dialog, move |shared, app, picked| {
        let dest = picked.path().to_owned();
        let asked = file.clone();
        run(
            shared,
            app,
            move |workspace| {
                Ok(match wf::open_attachment(workspace, &asked)? {
                    Ok(plain) => Ok(wf::write_atomic(&dest, &plain)?),
                    Err(issue) => Err(issue),
                })
            },
            move |shared, app, outcome| match outcome {
                Ok(Ok(())) => toast(app, ToastKind::AttachmentSaved, 0, false, ""),
                Ok(Err(issue)) => unreadable(shared, app, file.id, &issue),
                Err(e) => failed(app, &e),
            },
        );
    });
}

fn delete(shared: &Shared, app: &App) {
    let ui = app.global::<Detail>();
    let state = lock(shared);
    let Some(id) = shown_id(&state) else { return };
    drop(state);
    if !ui.get_understood() {
        return;
    }
    ui.set_question(Question::None);
    run(
        shared,
        app,
        move |workspace| wf::delete_entry(workspace, id),
        |shared, app, outcome| match outcome {
            // Its earlier versions went with it: to the user it was one transaction.
            Ok(_) => {
                // What could be undone may be gone with it.
                forget(shared, app);
                toast(app, ToastKind::Deleted, 1, false, "");
                main_window::changed(shared, app);
            }
            Err(e) => failed(app, &e),
        },
    );
}

fn delete_file(shared: &Shared, app: &App) {
    let Some(id) = lock(shared).acted.doomed.take() else { return };
    app.global::<Detail>().set_question(Question::None);
    run(
        shared,
        app,
        move |workspace| wf::delete_attachment(workspace, id).map(drop),
        |shared, app, outcome| match outcome {
            Ok(()) => {
                toast(app, ToastKind::AttachmentDeleted, 0, false, "");
                main_window::changed(shared, app);
            }
            Err(e) => failed(app, &e),
        },
    );
}

/// Forgets the picked transaction of a closed workspace.
pub fn reset(app: &App) {
    forget_shown(app);
    app.global::<Main>().set_toast(Toast::default());
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Detail>();
    callbacks!($ ui, shared, app);
    on!(on_open, |shared, app, id| {
        let Ok(id) = Uuid::parse_str(&id) else { return };
        select(shared, &app, id);
    });
    on!(on_close, |shared, app| close(shared, &app));
    on!(on_apply_offer, |shared, app| apply_offer(shared, &app));
    on!(on_dismiss_offer, |shared, app| withdraw_offer(shared, &app));
    on!(on_reverse, |shared, app| {
        let Some(id) = shown_id(&lock(shared)) else { return };
        run(
            shared,
            &app,
            move |workspace| {
                wf::cancel_entry(workspace, id)?;
                wf::uncancel_command(workspace, id)
            },
            |shared, app, outcome| acted(shared, app, ToastKind::Reversed, outcome),
        );
    });
    on!(on_undo_reversal, |shared, app| {
        let Some(id) = shown_id(&lock(shared)) else { return };
        run(
            shared,
            &app,
            move |workspace| {
                let command = wf::uncancel_command(workspace, id)?;
                wf::run_command(workspace, &command)
            },
            |shared, app, outcome| acted(shared, app, ToastKind::ReversalUndone, outcome),
        );
    });
    on!(on_ask_delete, |shared, app| {
        if shown_id(&lock(shared)).is_some() {
            let ui = app.global::<Detail>();
            ui.set_understood(false);
            ui.set_question(Question::Delete);
        }
    });
    on!(on_delete, |shared, app| delete(shared, &app));
    on!(on_view_file, |shared, app, index| view(shared, &app, index));
    on!(on_save_file, |shared, app, index| save(shared, &app, index));
    on!(on_ask_delete_file, |shared, app, index| {
        let mut state = lock(shared);
        let Some(file) = shown_file(&state, index) else { return };
        state.acted.doomed = Some(file.id);
        drop(state);
        let ui = app.global::<Detail>();
        ui.set_file_name(file.file_name.into());
        ui.set_question(Question::DeleteFile);
    });
    on!(on_delete_file, |shared, app| delete_file(shared, &app));
    wire_history(shared, app);
}

/// Undo and redo, which belong to the window. Apart, as `callbacks!` serves one global in a function.
fn wire_history(shared: &Shared, app: &App) {
    let main = app.global::<Main>();
    callbacks!($ main, shared, app);
    on!(on_undo, |shared, app| replay(shared, &app, false));
    on!(on_redo, |shared, app| replay(shared, &app, true));
}
