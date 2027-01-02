// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The screens before the main window: it wires the `Gate` global to the workspace. Nothing here blocks the UI
//! thread on the workspace: work runs on the job worker or a thread of its own and comes back through the event loop.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// Defines `on!` for the callbacks of the Slint global `$ui`. A callback holds the app weakly: the app owns it.
macro_rules! callbacks {
    ($d:tt $ui:ident, $shared:ident, $app:ident) => {
        macro_rules! on {
                                                    ($d method:ident, |$d s:ident, $d a:ident $d(, $d arg:ident)*| $d body:expr) => {{
                                                        let (shared, weak) = (std::sync::Arc::clone($shared), $app.as_weak());
                                                        $ui.$d method(move |$d($d arg),*| {
                                                            let Some($d a) = weak.upgrade() else { return };
                                                            let $d s = &shared;
                                                            $d body
                                                        });
                                                    }};
                                                }
    };
}

mod accounts;
mod budgets;
mod calendar;
mod categories;
mod chart;
mod contracts;
mod cover;
mod dates;
mod detail;
mod editor;
mod export;
mod figures;
mod goals;
mod home;
mod import;
mod main_window;
mod month;
mod profiles;
mod rates;
mod reports;
mod rows;
mod search;
mod settings;
mod transactions;
mod update;

use folio_ui::{App, Check, Failure, Gate, Main, Page, RecentWorkspace, Screen, Source, ToastKind};
use folio_workflow as wf;
use folio_workflow::jobs::{FullCheckRun, JobRunner, Priority};
use slint::{ComponentHandle, SharedString, Weak};

use crate::files;
use crate::fonts;
use crate::format;
use crate::prefs::{self, Prefs};
use chart::model;

struct Session {
    path: PathBuf,
    runner: JobRunner,
}

#[derive(Default)]
struct State {
    prefs: Prefs,
    prefs_file: Option<PathBuf>,
    session: Option<Session>,
    /// Counts sessions; a result from an earlier one is dropped.
    generation: u64,
    /// Shutting down the last runner: it writes a version, which can take a while.
    closing: Option<JoinHandle<()>>,
    folder: PathBuf,
    /// The checked file to restore from.
    restore: Option<PathBuf>,
    /// Counts picked files; the check of an earlier one is dropped.
    pick: u64,
    /// Private folder for the PDFs opened to print; deleted on closing and exit.
    view_dir: Option<crate::viewer::ViewDir>,
    /// The full check after opening; dropping it stops it.
    check: Option<FullCheckRun>,
    /// What the transaction list shows.
    picked: transactions::Picked,
    /// Counts list queries; a job of an earlier one returns at once.
    latest: Arc<AtomicU64>,
    /// The picked transaction and what can be undone.
    acted: detail::Acted,
    /// The open dialog for a new or edited transaction.
    editor: Option<editor::Draft>,
    /// The account last recorded on; the next transaction starts with it.
    last_account: Option<uuid::Uuid>,
    accounts: accounts::Kept,
    rates: rates::Kept,
    categories: categories::Kept,
    budgets: budgets::Kept,
    contracts: contracts::Kept,
    calendar: calendar::Kept,
    month: month::Kept,
    reports: reports::Kept,
    goals: goals::Kept,
    /// Said once the next session is up.
    announce: Option<ToastKind>,
    settings: settings::Kept,
    search: search::Kept,
    import: import::Kept,
    /// What the overview shows.
    home: home::Kept,
    update: update::Kept,
}

type Shared = Arc<Mutex<State>>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` on the UI thread, unless the session it belongs to is gone.
fn back(shared: &Shared, app: &Weak<App>, generation: u64, f: impl FnOnce(&Shared, &App) + Send + 'static) {
    let shared = Arc::clone(shared);
    // A failed post means the app is shutting down.
    let _ = app.upgrade_in_event_loop(move |app| {
        if lock(&shared).generation == generation {
            f(&shared, &app);
        }
    });
}

fn failure(error: &wf::Error) -> Failure {
    match error {
        wf::Error::Closed => Failure::Closed,
        wf::Error::AlreadyOpen => Failure::AlreadyOpen,
        wf::Error::NotAWorkspace(_) => Failure::NotAWorkspace,
        wf::Error::AlreadyExists(_) => Failure::AlreadyExists,
        wf::Error::NoValidVersion => Failure::NoValidVersion,
        wf::Error::LinkFound(_) => Failure::LinkFound,
        wf::Error::NotFound(_) => Failure::NotFound,
        wf::Error::MirrorUnavailable(_) => Failure::Mirror,
        wf::Error::UnsupportedAttachment(wf::AttachmentRefusal::Type) => Failure::FileType,
        wf::Error::UnsupportedAttachment(wf::AttachmentRefusal::TooLarge) => Failure::FileTooLarge,
        wf::Error::UnsupportedAttachment(wf::AttachmentRefusal::Unreadable) => Failure::FileUnreadable,
        wf::Error::Import(_) => Failure::ImportFile,
        wf::Error::AlreadyCancelled(_) => Failure::AlreadyCancelled,
        wf::Error::Domain(folio_core::DomainError::ValueTaken) => Failure::ValueTaken,
        wf::Error::Panicked => Failure::Unexpected,
        _ => match error.fault() {
            Some(wf::Fault::Disk) => Failure::Disk,
            Some(wf::Fault::Database) => Failure::Database,
            Some(wf::Fault::Damaged) => Failure::Damaged,
            Some(wf::Fault::VersionDamaged) => Failure::VersionDamaged,
            Some(wf::Fault::TooNew) => Failure::TooNew,
            Some(wf::Fault::BadExport) => Failure::BadExport,
            Some(wf::Fault::ExportTooLarge) => Failure::ExportTooLarge,
            Some(wf::Fault::AppProfile) => Failure::AppProfile,
            None => Failure::Other,
        },
    }
}

/// The system's own words, only for an error without a code.
fn raw(code: Failure, error: &wf::Error) -> SharedString {
    if code == Failure::Other { error.to_string().into() } else { SharedString::default() }
}

fn show_failure(app: &App, error: &wf::Error) {
    let gate = app.global::<Gate>();
    let code = failure(error);
    gate.set_detail(raw(code, error));
    gate.set_failure(code);
}

fn clear_failure(app: &App) {
    app.global::<Gate>().set_failure(Failure::None);
}

fn german(app: &App) -> bool {
    app.global::<Gate>().get_spoken() == "de"
}

/// Whether `page` of the open workspace is on screen; only that one is read again.
fn showing(app: &App, page: Page) -> bool {
    app.global::<Gate>().get_screen() == Screen::Open && app.global::<Main>().get_page() == page
}

/// What a file dialog gives back.
trait Choice: Sized + 'static {
    /// Tests cannot drive the system's dialogs: they stage the answer instead.
    #[cfg(test)]
    fn staged(paths: Vec<PathBuf>) -> Option<Self>;
}

impl Choice for rfd::FileHandle {
    #[cfg(test)]
    fn staged(paths: Vec<PathBuf>) -> Option<Self> {
        paths.into_iter().next().map(Self::from)
    }
}

impl Choice for Vec<rfd::FileHandle> {
    #[cfg(test)]
    fn staged(paths: Vec<PathBuf>) -> Option<Self> {
        Some(paths.into_iter().map(rfd::FileHandle::from).collect())
    }
}

/// Awaits a file dialog and runs `then` with what was picked, unless the workspace changed while it was open. The
/// dialog is async: a blocking one would stop the event loop.
fn with_picked<T: Choice>(
    shared: &Shared,
    app: &App,
    dialog: impl Future<Output = Option<T>> + 'static,
    then: impl FnOnce(&Shared, &App, T) + 'static,
) {
    #[cfg(test)]
    let dialog = {
        // A real dialog must never open in a test; nothing staged is a cancelled one.
        drop(dialog);
        let staged = tests::PICK.take();
        async move { staged.and_then(T::staged) }
    };
    let generation = lock(shared).generation;
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    let asked = slint::spawn_local(async move {
        let (Some(picked), Some(app)) = (dialog.await, weak.upgrade()) else { return };
        if lock(&shared).generation == generation {
            then(&shared, &app, picked);
        }
    });
    if let Err(e) = asked {
        eprintln!("folio: file dialog: {e}");
    }
}

/// The file's name, or the whole path if it has none.
fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn show_recent(state: &State, app: &App) {
    let rows: Vec<RecentWorkspace> = state
        .prefs
        .recent
        .iter()
        .map(|r| RecentWorkspace {
            name: name_of(&r.path).into(),
            path: r.path.display().to_string().into(),
            days: i32::try_from(prefs::now().saturating_sub(r.used) / 86_400).unwrap_or(i32::MAX),
        })
        .collect();
    app.global::<Gate>().set_recent(model(rows));
}

fn save_prefs(state: &State) {
    // A preference that cannot be saved is lost on exit, nothing else.
    if let Some(file) = &state.prefs_file
        && let Err(e) = state.prefs.save(file)
    {
        eprintln!("folio: preferences: {e}");
    }
}

/// "System" language: German on a German system, English anywhere else.
fn language_code(choice: i32) -> &'static str {
    let system = || {
        // shortcut: reads only the Unix variables, so switching back to "System" on Windows and macOS gives
        // English, texts and numbers alike, until the next start; ask the OS once there is an approved way to.
        ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    };
    match choice {
        1 => "de",
        2 => "en",
        _ if system().is_some_and(|v| v.starts_with("de")) => "de",
        _ => "en",
    }
}

fn select_language(choice: i32) {
    // Fails only for a language that is not bundled.
    let _ = slint::select_bundled_translation(language_code(choice));
}

/// Opens the session for an opened workspace and remembers it.
fn begin(shared: &Shared, app: &App, path: PathBuf, workspace: wf::Workspace) -> bool {
    let runner = match JobRunner::start(workspace) {
        Ok(runner) => runner,
        Err(e) => {
            show_failure(app, &wf::Error::Io(e));
            return false;
        }
    };
    let mut state = lock(shared);
    state.prefs.remember(&path);
    save_prefs(&state);
    show_recent(&state, app);
    let gate = app.global::<Gate>();
    gate.set_workspace_name(name_of(&path).into());
    gate.set_workspace_path(path.display().to_string().into());
    state.session = Some(Session { path, runner });
    true
}

/// Ends the session: its runner writes a version and releases the workspace on a thread of its own.
fn end_session(state: &mut State) {
    // The download settings are kept as typed and written here.
    if state.session.is_some() {
        save_prefs(state);
    }
    forget_shown(state);
    if let Some(session) = state.session.take() {
        let earlier = state.closing.take();
        state.closing = Some(std::thread::spawn(move || {
            if let Some(earlier) = earlier {
                let _ = earlier.join();
            }
            drop(session.runner);
        }));
    }
}

/// Runs work that needs no open workspace on a thread, after any workspace still closing.
fn in_background<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    work: impl FnOnce() -> wf::Result<T> + Send + 'static,
    done: impl FnOnce(&Shared, &App, wf::Result<T>) + Send + 'static,
) {
    let (generation, closing) = {
        let mut state = lock(shared);
        (state.generation, state.closing.take())
    };
    app.global::<Gate>().set_busy(true);
    clear_failure(app);
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    let (state, waits) = (Arc::clone(&shared), closing.is_some());
    let thread = std::thread::spawn(move || {
        if let Some(closing) = closing {
            let _ = closing.join();
        }
        let result = work();
        back(&shared, &weak, generation, move |shared, app| {
            app.global::<Gate>().set_busy(false);
            done(shared, app, result);
        });
    });
    // Quitting still waits for the workspace that is closing, through the thread that took it over.
    if waits {
        lock(&state).closing = Some(thread);
    }
}

fn open(shared: &Shared, app: &App, path: PathBuf) {
    let target = path.clone();
    in_background(
        shared,
        app,
        move || wf::open_workspace(&target),
        move |shared, app, result| match result {
            Ok(workspace) => show_opened(shared, app, path, workspace),
            Err(e) => show_failure(app, &e),
        },
    );
}

fn show_opened(shared: &Shared, app: &App, path: PathBuf, workspace: wf::Workspace) {
    if begin(shared, app, path, workspace) {
        enter(shared, app, Screen::Start, |workspace| wf::load_workspace(workspace).map(|()| Vec::new()));
    }
}

/// Where a new workspace of this name goes; nowhere without a name.
fn new_path(shared: &Shared, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    (!name.is_empty()).then(|| lock(shared).folder.join(name))
}

fn create(shared: &Shared, app: &App, name: &str) {
    let Some(path) = new_path(shared, name) else { return };
    let target = path.clone();
    in_background(
        shared,
        app,
        move || wf::create_workspace(&target),
        move |shared, app, result| match result {
            Ok(workspace) => {
                lock(shared).prefs.forget(&path);
                show_opened(shared, app, path, workspace);
            }
            Err(e) => show_failure(app, &e),
        },
    );
}

/// The suggested workspace name: the source's, without what Folio adds when it writes an export or a backup.
fn restored_name(source: &Path, kind: wf::SourceKind) -> String {
    // A backup is a folder, so a dot in its name starts no file ending.
    let stem = if kind == wf::SourceKind::Backup { source.file_name() } else { source.file_stem() };
    let stem = stem.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = match kind {
        wf::SourceKind::Plain => stem.strip_suffix(" - Export"),
        // `<workspace>-<id>`
        wf::SourceKind::Backup => stem.rsplit_once('-').map(|(name, _)| name),
    };
    name.filter(|n| !n.is_empty()).map(str::to_owned).unwrap_or(stem)
}

fn clear_restore(shared: &Shared, app: &App) {
    let mut state = lock(shared);
    state.restore = None;
    state.pick += 1;
    app.global::<Gate>().set_restore_check(Check::Idle);
    clear_failure(app);
}

/// The check step of an import. Runs on a thread of its own.
fn check_restore(shared: &Shared, app: &App, source: PathBuf) {
    clear_restore(shared, app);
    let (generation, pick) = {
        let state = lock(shared);
        (state.generation, state.pick)
    };
    let gate = app.global::<Gate>();
    gate.set_restore_file(name_of(&source).into());
    gate.set_restore_check(Check::Checking);
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    std::thread::spawn(move || {
        let checked = wf::check_source(&source);
        back(&shared, &weak, generation, move |shared, app| {
            if lock(shared).pick == pick {
                show_checked(shared, app, source, checked);
            }
        });
    });
}

fn show_checked(shared: &Shared, app: &App, source: PathBuf, checked: wf::Result<wf::SourceInfo>) {
    let gate = app.global::<Gate>();
    let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    let info = match checked {
        Ok(info) => info,
        Err(e) => {
            gate.set_restore_check(Check::Failed);
            show_failure(app, &e);
            return;
        }
    };
    gate.set_restore_kind(match info.kind {
        wf::SourceKind::Plain => Source::Zip,
        wf::SourceKind::Backup => Source::Backup,
    });
    gate.set_restore_date(format::date_of(&info.created_at).into());
    gate.set_restore_accounts(count(info.accounts));
    gate.set_restore_entries(count(info.entries));
    gate.set_restore_categories(count(info.categories));
    gate.set_restore_attachments(count(info.attachments));
    gate.set_restore_missing(count(info.missing_attachments));
    gate.set_restore_name(restored_name(&source, info.kind).into());
    gate.set_restore_check(Check::Ok);
    lock(shared).restore = Some(source);
}

fn pick_restore(shared: &Shared, app: &App) {
    let dialog = async { rfd::AsyncFileDialog::new().add_filter("ZIP", &["zip"]).pick_file().await };
    with_picked(shared, app, dialog, |shared, app, file| check_restore(shared, app, file.path().to_owned()));
}

/// A new workspace from the checked source.
fn restore(shared: &Shared, app: &App, name: &str) {
    let (Some(path), Some(source)) = (new_path(shared, name), lock(shared).restore.clone()) else { return };
    let target = path.clone();
    in_background(
        shared,
        app,
        move || {
            let imported = wf::import_workspace(&source, &target)?;
            Ok((wf::open_workspace(&target)?, imported.lost_attachments, imported.older_backup))
        },
        move |shared, app, result| match result {
            Ok((workspace, lost, older)) => {
                clear_restore(shared, app);
                // Said in the new workspace, until dismissed; the source is unchanged, so it can be checked again.
                main_window::add_losses(app, lost, older);
                lock(shared).prefs.forget(&path);
                show_opened(shared, app, path, workspace);
            }
            Err(e) => show_failure(app, &e),
        },
    );
}

/// Opens the workspace through `load`, which returns what it has to say. A damaged database leads to the screen that goes back to a version; other
/// failures close the workspace again and are said on `from`.
fn enter(shared: &Shared, app: &App, from: Screen, load: impl FnOnce(&mut wf::Workspace) -> wf::Result<Vec<wf::Notice>> + Send + 'static) {
    let state = lock(shared);
    let Some(session) = &state.session else { return };
    let (generation, path) = (state.generation, session.path.clone());
    let gate = app.global::<Gate>();
    clear_failure(app);
    gate.set_busy(true);
    gate.set_step(0);
    gate.set_screen(Screen::Opening);
    let (step_shared, step_app) = (Arc::clone(shared), app.as_weak());
    let (done_shared, done_app) = (Arc::clone(shared), app.as_weak());
    let (check_shared, check_app) = (Arc::clone(shared), app.as_weak());
    session.runner.submit_with(
        Priority::User,
        move |workspace| {
            back(&step_shared, &step_app, generation, |_, app| app.global::<Gate>().set_step(1));
            let result = load(workspace);
            let damaged = match &result {
                Err(wf::Error::DatabaseDamaged { version, .. }) => {
                    Some(version.as_deref().map(|v| wf::version_info(&path, v)).transpose()?.flatten())
                }
                _ => None,
            };
            let (result, check) = match result {
                Ok(said) => {
                    back(&check_shared, &check_app, generation, |_, app| app.global::<Gate>().set_step(2));
                    let (notices, check) = main_window::after_open(&check_shared, &check_app, generation, workspace, said);
                    (Ok(notices), check)
                }
                Err(e) => (Err(e), None),
            };
            Ok((result, damaged, check))
        },
        move |outcome| {
            back(&done_shared, &done_app, generation, move |shared, app| {
                let gate = app.global::<Gate>();
                gate.set_busy(false);
                match outcome {
                    Ok((Ok(notices), _, check)) => {
                        main_window::opened(shared, app, &notices, check);
                        // The window changes once the overview it starts on is filled.
                        home::read(shared, app, |shared, app| {
                            app.global::<Gate>().set_step(4);
                            main_window::show(app);
                            // The lock must be gone first: the page that comes up takes it again.
                            let page = lock(shared).prefs.start_page;
                            main_window::start_on(app, page);
                            rates::update(shared, app, false);
                            let announce = lock(shared).announce.take();
                            if let Some(kind) = announce {
                                detail::toast(app, kind, 0, false, "");
                            }
                        });
                    }
                    Ok((Err(_), Some(version), _)) => {
                        gate.set_has_version(version.is_some());
                        if let Some((created, reason)) = version {
                            gate.set_version_date(format::date_time(created).into());
                            // The screen only tells automatic and by hand from the rest.
                            gate.set_version_reason(settings::reason_code(reason).min(2));
                        }
                        gate.set_screen(Screen::Damaged);
                    }
                    Ok((Err(e), None, _)) | Err(e) => {
                        if from == Screen::Start {
                            end_session(&mut lock(shared));
                        }
                        gate.set_screen(from);
                        show_failure(app, &e);
                    }
                }
            });
        },
    );
}

/// Forgets what an open workspace was showing; results of earlier jobs are dropped.
fn forget_shown(state: &mut State) {
    state.generation += 1;
    state.announce = None;
    state.view_dir = None;
    state.check = None;
    state.picked = transactions::Picked::default();
    state.acted = detail::Acted::default();
    state.editor = None;
    state.last_account = None;
    state.accounts = Default::default();
    state.rates = Default::default();
    state.categories = Default::default();
    state.budgets = Default::default();
    state.contracts = Default::default();
    state.calendar = Default::default();
    state.month = Default::default();
    state.reports = Default::default();
    state.goals = Default::default();
    state.settings = Default::default();
    state.search = Default::default();
    state.import = Default::default();
}

/// Takes the open workspace back to a version, or to a backup (`copy`): nothing of the old state stays, and the workspace
/// opens as at the start.
fn go_back_to(shared: &Shared, app: &App, version: PathBuf, copy: bool) {
    {
        let mut state = lock(shared);
        forget_shown(&mut state);
        // The older state may lack rates already downloaded: they are due again.
        let open = state.session.as_ref().map(|s| s.path.clone());
        if let Some(recent) = state.prefs.recent.iter_mut().find(|r| Some(&r.path) == open.as_ref()) {
            (recent.rates_checked, recent.rates_tried) = (0, 0);
            save_prefs(&state);
        }
        state.announce = Some(ToastKind::VersionRestored);
    }
    main_window::reset(app);
    enter(shared, app, Screen::Start, move |workspace| {
        if copy { wf::restore_backup(workspace, &version) } else { wf::roll_back_to_version(workspace, &version) }
    });
}

fn pick_folder(shared: &Shared, app: &App, then: impl FnOnce(&Shared, &App, PathBuf) + 'static) {
    let dialog = async { rfd::AsyncFileDialog::new().pick_folder().await };
    with_picked(shared, app, dialog, |shared, app, folder| then(shared, app, folder.path().to_owned()));
}

/// Opens a file with the system's program, from a private folder that is deleted on closing and
/// exit. `name` must be ours: it goes on a command line.
fn open_private(app: &App, state: &mut State, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    // Also again when the system cleared its temporary files under us.
    if state.view_dir.as_ref().is_none_or(|d| !d.path().is_dir()) {
        state.view_dir = Some(crate::viewer::ViewDir::new()?);
    }
    let Some(dir) = &state.view_dir else { return Err(std::io::ErrorKind::NotFound.into()) };
    let file = dir.path().join(name);
    files::write_private(&file, bytes)?;
    let weak = app.as_weak();
    files::open_in_system(&file, move || {
        // A failed post means the app is shutting down.
        let _ = weak.upgrade_in_event_loop(|app| detail::toast(&app, ToastKind::NoProgram, 0, false, ""));
    })
}

/// The running shell; [`Shell::shutdown`] after the event loop ends.
pub struct Shell(Shared, #[allow(dead_code)] Rc<slint::Timer>, #[allow(dead_code)] slint::Timer);

impl Shell {
    pub fn new(app: &App, prefs_file: Option<PathBuf>) -> Self {
        let prefs = prefs_file.as_deref().map(Prefs::load).unwrap_or_default();
        let folder = directories::UserDirs::new()
            .map(|d| d.document_dir().unwrap_or(d.home_dir()).to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let gate = app.global::<Gate>();
        gate.set_folder(folder.display().to_string().into());
        gate.set_language(prefs.language);
        gate.set_theme(prefs.theme);
        // The language is only passed so the text is formatted again when it changes.
        let weak = app.as_weak();
        gate.on_number(move |n, _| {
            let german = weak.upgrade().is_some_and(|app| german(&app));
            format::count(usize::try_from(n).unwrap_or(0), german).into()
        });
        app.invoke_set_scheme(prefs.theme);
        app.invoke_set_font(fonts::usable(&prefs.font).into(), prefs.text_scale());
        if prefs.language != 0 {
            select_language(prefs.language);
        }
        format::set_date_style(prefs.date_style);
        app.global::<folio_ui::Dates>().set_style(prefs.date_style.into());
        let state = State { prefs, prefs_file, folder, ..State::default() };
        let shared: Shared = Arc::new(Mutex::new(state));
        show_recent(&lock(&shared), app);
        wire(&shared, app);
        dates::wire(app);
        let daily = update::wire(&shared, app);
        let idle = main_window::wire(&shared, app);
        Self(shared, idle, daily)
    }

    /// Writes the last version and releases the workspace; blocks until that is done. Returns a downloaded update,
    /// which may only be installed now.
    pub fn shutdown(self) -> Option<crate::update::Pending> {
        let (closing, update) = {
            let mut state = lock(&self.0);
            end_session(&mut state);
            (state.closing.take(), state.update.take_pending())
        };
        if let Some(closing) = closing {
            let _ = closing.join();
        }
        update
    }
}

fn wire(shared: &Shared, app: &App) {
    let gate = app.global::<Gate>();
    callbacks!($ gate, shared, app);
    on!(on_go, |shared, app, screen| {
        clear_failure(&app);
        let gate = app.global::<Gate>();
        // Restoring makes a new workspace: whatever was open is closed first.
        if screen == Screen::Start || screen == Screen::Restore {
            end_session(&mut lock(shared));
            clear_restore(shared, &app);
            gate.set_busy(false);
        }
        gate.set_screen(screen);
    });
    on!(on_close_workspace, |shared, app| {
        end_session(&mut lock(shared));
        main_window::reset(&app);
        clear_failure(&app);
        app.global::<Gate>().set_busy(false);
        app.global::<Gate>().set_screen(Screen::Start);
    });
    on!(on_open_recent, |shared, app, index| {
        let path = usize::try_from(index).ok().and_then(|i| lock(shared).prefs.recent.get(i).map(|r| r.path.clone()));
        if let Some(path) = path {
            open(shared, &app, path);
        }
    });
    on!(on_forget, |shared, app, index| {
        let mut state = lock(shared);
        if let Some(path) = usize::try_from(index).ok().and_then(|i| state.prefs.recent.get(i).map(|r| r.path.clone())) {
            state.prefs.forget(&path);
            save_prefs(&state);
            show_recent(&state, &app);
        }
    });
    on!(on_pick_restore, |shared, app| pick_restore(shared, &app));
    on!(on_clear_restore, |shared, app| clear_restore(shared, &app));
    on!(on_pick_backup, |shared, app| pick_folder(shared, &app, check_restore));
    on!(on_restore, |shared, app, name| restore(shared, &app, &name));
    on!(on_open_other, |shared, app| pick_folder(shared, &app, open));
    on!(on_choose_folder, |shared, app| pick_folder(shared, &app, |shared, app, folder| {
        app.global::<Gate>().set_folder(folder.display().to_string().into());
        lock(shared).folder = folder;
    }));
    // Empty for a blank name: the pages keep their button off.
    gate.on_target(|folder, name| match name.trim() {
        "" => SharedString::default(),
        name => Path::new(folder.as_str()).join(name).display().to_string().into(),
    });
    on!(on_create, |shared, app, name| create(shared, &app, &name));
    on!(on_go_back_to_version, |shared, app| {
        enter(shared, &app, Screen::Damaged, |workspace| wf::restore_version(workspace, None));
    });
    on!(on_pick_language, |shared, app, choice| {
        select_language(choice);
        app.global::<Gate>().set_language(choice);
        // The list model is held in memory; the pages read again, this one now and the others when shown.
        transactions::retranslate(&app);
        settings::publish_preview(&app);
        main_window::changed(shared, &app);
        let mut state = lock(shared);
        state.prefs.language = choice;
        save_prefs(&state);
    });
    on!(on_pick_theme, |shared, app, choice| {
        app.global::<Gate>().set_theme(choice);
        let mut state = lock(shared);
        state.prefs.theme = choice;
        save_prefs(&state);
    });
}

#[cfg(test)]
mod tests;
