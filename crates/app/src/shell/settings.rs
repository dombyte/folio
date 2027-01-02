// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The settings: date style, data check, versions and backups, exports, the app
//! profile and licenses.
//! Theme and language are wired with the start screens.

use super::chart::int as number;
use super::chart::model;
use super::export::Wanted;
use super::german;
use super::with_picked;
use folio_core::Currency;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use folio_ui::{
    App, BackupRow, BackupsState, DataCheck, Gate, LicenseRow, Notice, NoticeKind, Settings, SettingsDialog, SettingsSection, TextBlock,
    ToastKind, VersionRow,
};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};

use super::dates;
use super::{Shared, clear_failure, detail, go_back_to, lock, main_window, pick_folder, save_prefs, show_failure};
use crate::desktop;
use crate::fonts;
use crate::format;
use crate::licenses;
use crate::prefs::Prefs;

/// What the AppImage row offers: adding (or updating the copy), and removing. Nothing outside an AppImage.
fn publish_menu(app: &App) {
    let found = desktop::appimage().zip(desktop::data_dir());
    let (add, remove) = found.map_or((false, false), |(running, data)| {
        let installed = desktop::is_installed(&data);
        (!installed || running != desktop::installed_copy(&data), installed)
    });
    let ui = app.global::<Settings>();
    ui.set_menu_add(add);
    ui.set_menu_remove(remove);
}

/// The answer at the first start. No workspace is open then, so the copy runs on a thread of its own.
fn answer_menu(shared: &Shared, app: &App, add: bool) {
    let ui = app.global::<Settings>();
    ui.set_menu_asking(false);
    ui.set_menu_error("".into());
    {
        let mut state = lock(shared);
        state.prefs.app_menu = if add { 1 } else { 2 };
        save_prefs(&state);
    }
    let Some((running, data)) = desktop::appimage().zip(desktop::data_dir()).filter(|_| add) else { return };
    let weak = app.as_weak();
    // shortcut: closing Folio within the second this takes leaves it out of the menu; Settings still adds it.
    std::thread::spawn(move || {
        let added = desktop::install(&running, &data);
        let _ = weak.upgrade_in_event_loop(move |app| {
            publish_menu(&app);
            if let Err(e) = added {
                let ui = app.global::<Settings>();
                ui.set_menu_error(e.to_string().into());
                ui.set_menu_asking(true);
            }
        });
    });
}

fn change_menu(shared: &Shared, app: &App, add: bool) {
    let ui = app.global::<Settings>();
    let Some((running, data)) = desktop::appimage().zip(desktop::data_dir()) else { return };
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    {
        let mut state = lock(shared);
        state.prefs.app_menu = if add { 1 } else { 2 };
        save_prefs(&state);
    }
    // Copying the AppImage takes a while, so it runs as a job.
    let job = move |_: &mut wf::Workspace| Ok(if add { desktop::install(&running, &data) } else { desktop::uninstall(&data) });
    detail::run(shared, app, job, move |_, app, outcome| {
        app.global::<Settings>().set_saving(false);
        publish_menu(app);
        let said = if add { ToastKind::AppMenuAdded } else { ToastKind::AppMenuRemoved };
        match outcome {
            Ok(Ok(())) => detail::toast(app, said, 0, false, ""),
            Ok(Err(e)) => detail::toast(app, ToastKind::Failed, 0, false, &e.to_string()),
            Err(e) => detail::failed(app, &e),
        }
    });
}

/// Today in every date style.
fn date_styles() -> ModelRc<SharedString> {
    let today = dates::today();
    let all: Vec<SharedString> = (0..format::DATE_STYLES).map(|s| format::date_in(today, s).into()).collect();
    model(all)
}

/// The sample the appearance settings show, in the language and date style in use.
pub(super) fn publish_preview(app: &App) {
    let ui = app.global::<Settings>();
    let (german, today) = (german(app), dates::today());
    let money = |cents| format::money(cents, Currency::EUR, german).into();
    ui.set_preview_total(format::balance(118_706, Currency::EUR, german).into());
    ui.set_preview_spent(money(-4_280));
    ui.set_preview_earned(money(342_000));
    let earlier = today.saturating_sub(time::Duration::days(10));
    ui.set_preview_days(model([today, earlier].map(|day| SharedString::from(format::date(day))).to_vec()));
}

/// Where the stored fonts stand in the lists: one that is not installed shows as what is used instead.
fn publish_fonts(app: &App, prefs: &Prefs) {
    let ui = app.global::<Settings>();
    let families = ui.get_fonts();
    let at = |name: &str| families.iter().position(|f| f == name).map(number);
    let font = at(&prefs.font).map_or(0, |i| i + 1);
    // A picked PDF font that is gone prints in the default one, not in the app's.
    let own = i32::from(!prefs.pdf_font.is_empty());
    ui.set_font(font);
    ui.set_pdf_font(at(&prefs.pdf_font).map_or(own, |i| i + 2));
    ui.set_text_size(i32::from(prefs.text_size) + 1);
    ui.set_start_page(prefs.start_page.into());
}

/// Reading the system's fonts takes a moment: only once the settings are opened, and beside the event loop.
fn list_fonts(shared: &Shared, app: &App) {
    let (shared, weak) = (shared.clone(), app.as_weak());
    std::thread::spawn(move || {
        let families: Vec<SharedString> = fonts::installed().into_iter().map(Into::into).collect();
        // A failed post means the app is shutting down.
        let _ = weak.upgrade_in_event_loop(move |app| {
            app.global::<Settings>().set_fonts(model(families));
            publish_fonts(&app, &lock(&shared).prefs);
        });
    });
}

/// The family at `index` of a list whose entries before the system's families are `fixed`.
fn picked_family(app: &App, index: i32, fixed: &[&str]) -> Option<String> {
    let index = usize::try_from(index).ok()?;
    match fixed.get(index) {
        Some(name) => Some((*name).to_owned()),
        None => app.global::<Settings>().get_fonts().row_data(index - fixed.len()).map(Into::into),
    }
}

/// Applies and stores a change to the look.
fn restyle(shared: &Shared, app: &App, change: impl FnOnce(&mut Prefs)) {
    let mut state = lock(shared);
    change(&mut state.prefs);
    app.invoke_set_font(fonts::usable(&state.prefs.font).into(), state.prefs.text_scale());
    publish_fonts(app, &state.prefs);
    save_prefs(&state);
}

/// The backups kept at the second location, offered in the list; another stored number is added.
const KEEP: [usize; 3] = [7, 14, 30];
const FREQUENCIES: [wf::BackupFrequency; 4] =
    [wf::BackupFrequency::EveryVersion, wf::BackupFrequency::Daily, wf::BackupFrequency::Weekly, wf::BackupFrequency::Manual];

/// What the versions and backups section keeps between reads.
#[derive(Debug, Default)]
pub struct Kept {
    versions: Vec<wf::VersionInfo>,
    backups: Vec<wf::VersionInfo>,
    keep: Vec<usize>,
    settings: wf::BackupSettings,
    /// The version or backup a question is about.
    target: Option<PathBuf>,
    /// The profile read for import.
    profile: Option<wf::AppProfile>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

/// What a read of the section brings.
struct Read {
    versions: Vec<(wf::VersionInfo, u64)>,
    mirror: Option<PathBuf>,
    reachable: bool,
    backups: Vec<(wf::VersionInfo, u64)>,
    settings: wf::BackupSettings,
}

fn size_of(path: &Path) -> u64 {
    // A file that just went away shows no size.
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Each copy with its size on disk.
fn sized<T>(copies: Vec<T>, path: impl Fn(&T) -> &Path) -> Vec<(T, u64)> {
    let size = |c: T| {
        let size = size_of(path(&c));
        (c, size)
    };
    copies.into_iter().map(size).collect()
}

fn read_workspace(workspace: &mut wf::Workspace) -> wf::Result<Read> {
    let (reachable, backups) = match wf::backup_list(workspace) {
        Ok(found) => (true, found),
        Err(wf::Error::MirrorUnavailable(_)) => (false, Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(Read {
        versions: sized(wf::version_list(workspace)?, |v| &v.path),
        mirror: wf::backup_mirror(workspace)?,
        reachable,
        backups: sized(backups, |b| &b.path),
        settings: wf::backup_settings(workspace)?,
    })
}

pub(super) fn reason_code(reason: wf::Reason) -> i32 {
    match reason {
        wf::Reason::Auto => 0,
        wf::Reason::Manual => 1,
        wf::Reason::Import => 2,
        wf::Reason::ImportRollback => 3,
        wf::Reason::CategoryMerge => 4,
        wf::Reason::AccountDelete => 5,
        wf::Reason::Restore => 6,
        wf::Reason::Migration => 7,
        wf::Reason::CategoryDelete => 8,
    }
}

fn when(created: SystemTime) -> SharedString {
    format::date_time(created).into()
}

fn show_read(shared: &Shared, app: &App, read: Read) {
    let ui = app.global::<Settings>();
    let mut state = lock(shared);
    let german = german(app);
    let versions: Vec<VersionRow> = read
        .versions
        .iter()
        .map(|(v, size)| VersionRow { when: when(v.created), reason: reason_code(v.reason), size: format::size(*size, german).into() })
        .collect();
    let backups: Vec<BackupRow> = read
        .backups
        .iter()
        .map(|(backup, size)| BackupRow { name: when(backup.created), size: format::size(*size, german).into() })
        .collect();
    let mut keep = KEEP.to_vec();
    if !keep.contains(&read.settings.keep) {
        keep.push(read.settings.keep);
        keep.sort_unstable();
    }
    let options: Vec<SharedString> = keep.iter().map(|n| n.to_string().into()).collect();
    ui.set_versions(model(versions));
    ui.set_backups(model(backups));
    ui.set_mirror(read.mirror.map(|d| d.display().to_string().into()).unwrap_or_default());
    ui.set_reachable(read.reachable);
    ui.set_frequency(number(FREQUENCIES.iter().position(|f| *f == read.settings.frequency).unwrap_or(0)));
    ui.set_keep(number(keep.iter().position(|n| *n == read.settings.keep).unwrap_or(0)));
    ui.set_keep_options(model(options));
    ui.set_backups_state(BackupsState::Ready);
    let kept = &mut state.settings;
    kept.versions = read.versions.into_iter().map(|(v, _)| v).collect();
    kept.backups = read.backups.into_iter().map(|(b, _)| b).collect();
    kept.keep = keep;
    kept.settings = read.settings;
}

fn read(shared: &Shared, app: &App) {
    detail::latest(
        shared,
        app,
        |s| &mut s.settings.query,
        read_workspace,
        move |shared, app, outcome| match outcome {
            Ok(found) => show_read(shared, app, found),
            Err(e) => {
                let ui = app.global::<Settings>();
                ui.set_error(detail::error_text(app, &e));
                ui.set_backups_state(BackupsState::Failed);
            }
        },
    );
}

/// A change to versions or backups, followed by a fresh read. A second location out of reach still leaves the local
/// part done.
fn change(shared: &Shared, app: &App, done: ToastKind, job: impl FnOnce(&mut wf::Workspace) -> wf::Result<()> + Send + 'static) {
    let ui = app.global::<Settings>();
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    detail::run(shared, app, job, move |shared, app, outcome| {
        app.global::<Settings>().set_saving(false);
        match outcome {
            Ok(()) => detail::toast(app, done, 0, false, ""),
            Err(e @ wf::Error::MirrorUnavailable(_)) => main_window::add_once(app, main_window::failed_version(app, &e)),
            Err(e) => detail::failed(app, &e),
        }
        read(shared, app);
    });
}

fn set_backup(shared: &Shared, app: &App, alter: impl FnOnce(&mut wf::BackupSettings, &[usize])) {
    let mut settings = {
        let state = lock(shared);
        (state.settings.settings, state.settings.keep.clone())
    };
    alter(&mut settings.0, &settings.1);
    let new = settings.0;
    change(shared, app, ToastKind::None, move |v| wf::set_backup_settings(v, new).map(drop));
}

/// What a question about one of the listed copies holds: its file, and the date the question names.
fn picked(copies: &[wf::VersionInfo], index: i32) -> Option<(PathBuf, SharedString)> {
    let copy = copies.get(usize::try_from(index).ok()?)?;
    Some((copy.path.clone(), when(copy.created)))
}

fn ask(shared: &Shared, app: &App, dialog: SettingsDialog, target: Option<(PathBuf, SharedString)>) {
    let Some((path, name)) = target else { return };
    open_dialog(app, dialog);
    app.global::<Settings>().set_target(name);
    lock(shared).settings.target = Some(path);
}

/// Checks the picked version or backup while the dialog stays open, then takes the workspace back.
fn restore_version(shared: &Shared, app: &App) {
    let ui = app.global::<Settings>();
    let Some(version) = lock(shared).settings.target.clone() else { return };
    if ui.get_saving() {
        return;
    }
    let copy = ui.get_dialog() == SettingsDialog::RestoreBackup;
    clear_failure(app);
    ui.set_saving(true);
    let file = version.clone();
    detail::run(
        shared,
        app,
        move |v| if copy { wf::check_backup(v, &file) } else { wf::check_version(v, &file) },
        move |shared, app, outcome| match outcome {
            Ok(()) => go_back_to(shared, app, version, copy),
            Err(e) => {
                app.global::<Settings>().set_saving(false);
                show_failure(app, &e);
            }
        },
    );
}

/// The codes the app profile stores; "system" and none follow the system.
const THEMES: [&str; 3] = ["system", "light", "dark"];
const LANGUAGES: [&str; 2] = ["de", "en"];
const DATE_CODES: [&str; 4] = ["dots", "iso", "day-first", "month-first"];

fn index_of(codes: &[&str], code: Option<&str>) -> Option<i32> {
    codes.iter().position(|c| Some(*c) == code).map(number)
}

fn profile_settings(prefs: &Prefs) -> wf::Settings {
    let at = |codes: &[&str], i: i32| usize::try_from(i).ok().and_then(|i| codes.get(i)).map(|c| (*c).to_owned());
    wf::Settings {
        theme: at(&THEMES, prefs.theme),
        lang: at(&LANGUAGES, prefs.language - 1),
        date_format: at(&DATE_CODES, i32::from(prefs.date_style)),
    }
}

/// Takes the shared settings through the same handlers as the controls; values the app does not offer are ignored.
fn apply_settings(app: &App, settings: &wf::Settings) {
    let gate = app.global::<Gate>();
    let ui = app.global::<Settings>();
    if let Some(theme) = index_of(&THEMES, settings.theme.as_deref()) {
        app.invoke_set_scheme(theme);
        gate.invoke_pick_theme(theme);
    }
    if let Some(language) = index_of(&LANGUAGES, settings.lang.as_deref()) {
        gate.invoke_pick_language(language + 1);
    }
    if let Some(style) = index_of(&DATE_CODES, settings.date_format.as_deref()) {
        ui.invoke_pick_date_style(style);
    }
}

/// Asks where to save, then runs `job` with the picked file, unless the workspace was closed meanwhile. `job`
/// returns how many attachments it had to leave out.
fn save_to(
    shared: &Shared,
    app: &App,
    filter: (&'static str, &'static str),
    suggested: String,
    done: ToastKind,
    job: impl FnOnce(&mut wf::Workspace, &Path) -> wf::Result<usize> + Send + 'static,
) {
    let dialog = async move { rfd::AsyncFileDialog::new().add_filter(filter.0, &[filter.1]).set_file_name(suggested).save_file().await };
    with_picked(shared, app, dialog, move |shared, app, picked| {
        let path = picked.path().to_owned();
        detail::run(
            shared,
            app,
            move |v| job(v, &path),
            move |_, app, outcome| match outcome {
                Ok(left_out) => {
                    detail::toast(app, done, 0, false, "");
                    if left_out > 0 {
                        let notice = Notice { kind: NoticeKind::ExportLost, count: number(left_out), ..Notice::default() };
                        main_window::add_once(app, notice);
                    }
                }
                Err(e) => detail::failed(app, &e),
            },
        );
    });
}

/// The whole workspace as a plain ZIP: what the file holds is readable by anyone.
fn export_zip(shared: &Shared, app: &App, word: &str, headers: Vec<SharedString>, kinds: Vec<SharedString>) {
    let german = german(app);
    let suggested = format!("{} - {word}.zip", app.global::<Gate>().get_workspace_name());
    close_dialog(app);
    save_to(shared, app, ("ZIP", "zip"), suggested, ToastKind::Exported, move |v, path| {
        Wanted { german, headers, kinds }.with_style(|style| wf::export_workspace(v, path, style))
    });
}

fn show_parts(app: &App, importing: bool, present: [bool; 3]) {
    open_dialog(app, SettingsDialog::Profile);
    let ui = app.global::<Settings>();
    ui.set_importing(importing);
    ui.set_has_categories(present[0]);
    ui.set_has_banks(present[1]);
    ui.set_has_settings(present[2]);
    ui.set_with_categories(true);
    ui.set_with_banks(true);
    ui.set_with_settings(true);
}

fn read_profile(shared: &Shared, app: &App) {
    let dialog = async { rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]).pick_file().await };
    with_picked(shared, app, dialog, |shared, app, file| import_from(shared, app, file.path().to_owned()));
}

/// Reads a picked profile and asks which of its parts to take.
pub(super) fn import_from(shared: &Shared, app: &App, file: PathBuf) {
    detail::run(
        shared,
        app,
        move |_| wf::read_app_profile(&file),
        |shared, app, outcome| match outcome {
            Ok(profile) => {
                show_parts(app, true, [profile.categories.is_some(), profile.bank_profiles.is_some(), profile.settings.is_some()]);
                lock(shared).settings.profile = Some(profile);
            }
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn apply_profile(shared: &Shared, app: &App, suggested: String) {
    let ui = app.global::<Settings>();
    let parts = wf::Parts {
        categories: ui.get_has_categories() && ui.get_with_categories(),
        bank_profiles: ui.get_has_banks() && ui.get_with_banks(),
    };
    let settings = ui.get_has_settings() && ui.get_with_settings();
    if ui.get_importing() {
        let Some(mut profile) = lock(shared).settings.profile.take() else { return };
        close_dialog(app);
        // Applied only once the rest of the profile is in.
        let settings = profile.settings.take().filter(|_| settings);
        detail::run(
            shared,
            app,
            move |v| wf::import_app_profile(v, &profile, parts),
            move |shared, app, outcome| match outcome {
                Ok(_) => {
                    if let Some(settings) = &settings {
                        apply_settings(app, settings);
                    }
                    detail::toast(app, ToastKind::ProfileApplied, 0, false, "");
                    main_window::changed(shared, app);
                }
                Err(e) => detail::failed(app, &e),
            },
        );
    } else {
        let settings = settings.then(|| profile_settings(&lock(shared).prefs));
        close_dialog(app);
        save_to(shared, app, ("JSON", "json"), suggested, ToastKind::ProfileSaved, move |v, path| {
            let mut profile = wf::export_app_profile(v, parts)?;
            profile.settings = settings;
            wf::write_app_profile(path, &profile).map(|()| 0)
        });
    }
}

/// Forgets what the closed workspace was doing here; the lists of licenses and styles stay.
pub fn reset(app: &App) {
    let ui = app.global::<Settings>();
    ui.set_section(SettingsSection::Appearance);
    close_dialog(app);
    ui.set_check(DataCheck::Idle);
    ui.set_backups_state(BackupsState::Loading);
    ui.set_versions(ModelRc::default());
    ui.set_backups(ModelRc::default());
    ui.set_mirror(SharedString::default());
    ui.set_all_versions(false);
    ui.set_all_backups(false);
}

/// Closes the dialog and clears what it showed.
fn close_dialog(app: &App) {
    let ui = app.global::<Settings>();
    ui.set_dialog(SettingsDialog::None);
    ui.set_saving(false);
    ui.set_license(-1);
    ui.set_license_text(ModelRc::default());
}

fn open_dialog(app: &App, dialog: SettingsDialog) {
    close_dialog(app);
    clear_failure(app);
    app.global::<Settings>().set_dialog(dialog);
}

fn cancel(app: &App) {
    // A change on its way cannot be taken back: the dialog waits for it.
    if app.global::<Settings>().get_saving() {
        return;
    }
    close_dialog(app);
}

fn check_data(shared: &Shared, app: &App) {
    let ui = app.global::<Settings>();
    if ui.get_check() == DataCheck::Running {
        return;
    }
    ui.set_check(DataCheck::Running);
    detail::run(shared, app, wf::check_workspace, |shared, app, outcome| {
        let ui = app.global::<Settings>();
        match outcome {
            Ok(found) if found.is_empty() => ui.set_check(DataCheck::Ok),
            Ok(found) => {
                ui.set_check(DataCheck::Idle);
                lock(shared).acted.found(&found);
                detail::refresh(shared, app);
                main_window::add_notices(app, &found);
                detail::toast(app, ToastKind::CheckFound, 0, false, "");
            }
            Err(e) => {
                ui.set_check(DataCheck::Idle);
                detail::failed(app, &e);
            }
        }
    });
}

/// The license text of one row of the list: 0 is Folio's own, then the components from 1. In paragraphs,
/// so that only those in view are laid out.
fn license_blocks(index: usize) -> Vec<TextBlock> {
    let block = |text: &str, heading| TextBlock { text: text.into(), heading };
    let paragraphs = |text: &str| -> Vec<TextBlock> {
        text.split("\n\n").map(|p| p.trim_matches('\n')).filter(|p| !p.is_empty()).map(|p| block(p, false)).collect()
    };
    let Some(index) = index.checked_sub(1) else { return paragraphs(licenses::FOLIO) };
    let Some(component) = licenses::components().get(index) else { return Vec::new() };
    let mut blocks = Vec::new();
    for (license, notice, source) in &component.under {
        blocks.push(block(license.name, true));
        // MPL-2.0 (section 3.2) asks that whoever gets the binary learns where the source is; shown for all.
        blocks.push(block(source, false));
        blocks.extend(paragraphs(notice.text));
    }
    blocks
}

/// Folio, then every component it builds on.
fn license_rows() -> Vec<LicenseRow> {
    let folio = LicenseRow { name: "Folio".into(), version: "Copyright © 2026 dombyte".into(), license: "Apache-2.0".into() };
    let others = licenses::components().iter().map(|c| LicenseRow {
        name: c.name.into(),
        version: c.version.into(),
        license: c.under.iter().map(|(l, ..)| l.id).collect::<Vec<_>>().join(", ").into(),
    });
    std::iter::once(folio).chain(others).collect()
}

fn pick_license(app: &App, index: i32) {
    let ui = app.global::<Settings>();
    let blocks = usize::try_from(index).map(license_blocks).unwrap_or_default();
    ui.set_license_text(model(blocks));
    ui.set_license(index);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Settings>();
    {
        let state = lock(shared);
        ui.set_date_style(i32::from(state.prefs.date_style.min(format::DATE_STYLES - 1)));
    }
    ui.set_date_styles(date_styles());
    publish_preview(app);
    publish_fonts(app, &lock(shared).prefs);
    ui.set_mac(cfg!(target_os = "macos"));
    publish_menu(app);
    let found = desktop::appimage().zip(desktop::data_dir());
    ui.set_menu_asking(found.is_some_and(|(_, data)| !desktop::is_installed(&data)) && lock(shared).prefs.app_menu == 0);
    ui.set_components(number(licenses::components().len()));
    ui.set_licenses(model(license_rows()));
    callbacks!($ ui, shared, app);
    on!(on_opened, |s, app| {
        if app.global::<Settings>().get_fonts().row_count() == 0 {
            list_fonts(s, &app);
        }
    });
    on!(on_pick_font, |s, app, index| {
        if let Some(family) = picked_family(&app, index, &[""]) {
            restyle(s, &app, |p| p.font = family);
        }
    });
    on!(on_pick_pdf_font, |s, app, index| {
        if let Some(family) = picked_family(&app, index, &["", fonts::DEFAULT]) {
            restyle(s, &app, |p| p.pdf_font = family);
        }
    });
    on!(on_pick_text_size, |s, app, index| {
        if let Ok(size @ 0..=2) = i8::try_from(index) {
            restyle(s, &app, |p| p.text_size = size - 1);
        }
    });
    on!(on_pick_start_page, |s, app, index| {
        if let Ok(page @ 0..=4) = u8::try_from(index) {
            restyle(s, &app, |p| p.start_page = page);
        }
    });
    on!(on_pick_date_style, |s, app, index| {
        let Ok(style) = u8::try_from(index) else { return };
        format::set_date_style(style);
        app.global::<folio_ui::Dates>().set_style(style.into());
        let ui = app.global::<Settings>();
        ui.set_date_style(index);
        publish_preview(&app);
        let mut state = lock(s);
        state.prefs.date_style = style;
        save_prefs(&state);
    });
    on!(on_cancel, |_s, app| cancel(&app));
    on!(on_check_data, |s, app| check_data(s, &app));
    // Ending the session writes the last version.
    on!(on_close_workspace, |_s, app| app.global::<Gate>().invoke_close_workspace());
    on!(on_show_backups, |s, app| read(s, &app));
    on!(on_save_version, |s, app| change(s, &app, ToastKind::VersionSaved, |v| wf::save_version(v, wf::Reason::Manual).map(drop)));
    on!(on_choose_mirror, |s, app| pick_folder(s, &app, |s, app, dir| {
        change(s, app, ToastKind::MirrorSet, move |v| {
            wf::set_backup_mirror(v, Some(&dir))?;
            wf::save_backup(v).map(drop)
        });
    }));
    on!(on_ask_remove_mirror, |_s, app| open_dialog(&app, SettingsDialog::RemoveMirror));
    on!(on_remove_mirror, |s, app| {
        close_dialog(&app);
        change(s, &app, ToastKind::MirrorRemoved, |v| wf::set_backup_mirror(v, None).map(drop));
    });
    on!(on_back_up, |s, app| change(s, &app, ToastKind::BackedUp, |v| wf::save_backup(v).map(drop)));
    on!(on_pick_frequency, |s, app, index| set_backup(s, &app, |settings, _| {
        if let Some(f) = usize::try_from(index).ok().and_then(|i| FREQUENCIES.get(i)) {
            settings.frequency = *f;
        }
    }));
    on!(on_pick_keep, |s, app, index| set_backup(s, &app, |settings, offered| {
        if let Some(n) = usize::try_from(index).ok().and_then(|i| offered.get(i)) {
            settings.keep = *n;
        }
    }));
    on!(on_ask_version, |s, app, index| {
        let target = picked(&lock(s).settings.versions, index);
        ask(s, &app, SettingsDialog::RestoreVersion, target);
    });
    on!(on_restore_version, |s, app| restore_version(s, &app));
    on!(on_ask_backup, |s, app, index| {
        let target = picked(&lock(s).settings.backups, index);
        ask(s, &app, SettingsDialog::RestoreBackup, target);
    });
    on!(on_answer_menu, |s, app, add| answer_menu(s, &app, add));
    on!(on_add_to_menu, |s, app| change_menu(s, &app, true));
    on!(on_remove_from_menu, |s, app| change_menu(s, &app, false));
    on!(on_ask_zip, |_s, app| open_dialog(&app, SettingsDialog::ExportZip));
    on!(on_export_zip, |s, app, word, headers, kinds| export_zip(s, &app, &word, headers.iter().collect(), kinds.iter().collect()));
    on!(on_ask_profile, |_s, app| show_parts(&app, false, [true; 3]));
    on!(on_read_profile, |s, app| read_profile(s, &app));
    on!(on_apply_profile, |s, app, name| apply_profile(s, &app, name.into()));
    on!(on_show_licenses, |_s, app| open_dialog(&app, SettingsDialog::Licenses));
    on!(on_pick_license, |_s, app, index| pick_license(&app, index));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_license_has_a_readable_text() {
        for index in 0..=licenses::components().len() {
            let blocks = license_blocks(index);
            assert!(blocks.iter().any(|b| !b.heading), "{index}");
        }
        assert!(license_blocks(licenses::components().len() + 1).is_empty());
    }
}
