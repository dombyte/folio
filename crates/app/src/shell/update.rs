// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Wires the `Update` global: asking once, checking at most daily, downloading on a thread of its own, and handing
//! the verified file to [`Shell::shutdown`](super::Shell::shutdown).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use folio_online::update::{self as online, Error, Release};
use folio_ui::{App, Update, UpdateDialog, UpdateStatus};
use slint::{ComponentHandle, Timer, TimerMode};

use super::{Shared, german, lock, save_prefs};
use crate::update::{Install, Pending, others_running, this_install};
use crate::{desktop, files, format, prefs};

const FEED: &str = match option_env!("FOLIO_UPDATE_FEED") {
    Some(feed) => feed,
    None => online::FEED,
};
const PAGE: &str = "https://github.com/dombyte/folio/releases/latest";

/// What `make build` and releases name it; anything but `X.Y.Z` is never updated.
fn current() -> &'static str {
    option_env!("FOLIO_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The keys built in; a test build can add one.
fn keys() -> Vec<&'static str> {
    let built_in = include_str!("../../../online/update-keys.txt").lines();
    built_in.chain(option_env!("FOLIO_UPDATE_KEY")).map(str::trim).filter(|k| !k.is_empty() && !k.starts_with('#')).collect()
}

fn offered() -> bool {
    online::version(current()).is_some() && !keys().is_empty()
}

#[derive(Default)]
pub struct Kept {
    release: Option<Release>,
    /// The version whose notice was put away with "Not now", until the next start.
    hidden: Option<String>,
    run: Option<Arc<Run>>,
    /// Downloaded and verified, not yet cleared to be installed.
    ready: Option<Pending>,
    pending: Option<Pending>,
}

impl Kept {
    /// What to install now that Folio closes. A download the user put off is deleted: closing installs nothing.
    pub fn take_pending(&mut self) -> Option<Pending> {
        if let Some(ready) = self.ready.take() {
            let _ = std::fs::remove_file(ready.file);
        }
        self.pending.take()
    }
}

/// One download, shared with its threads.
#[derive(Default)]
struct Run {
    done: AtomicU64,
    cancel: AtomicBool,
    finished: AtomicBool,
}

/// Speed and time left, from how much had arrived over the last few seconds.
#[derive(Default)]
struct Speed {
    seen: VecDeque<(f64, u64)>,
    changed: f64,
}

impl Speed {
    const WINDOW: f64 = 5.0;

    /// Bytes per second and seconds left, none while too little is known, and whether nothing arrives.
    fn sample(&mut self, at: f64, done: u64, total: u64) -> (Option<u64>, Option<u64>, bool) {
        if self.seen.back().is_none_or(|&(_, last)| done > last) {
            self.changed = at;
        }
        self.seen.push_back((at, done));
        while self.seen.front().is_some_and(|&(t, _)| at - t > Self::WINDOW) {
            self.seen.pop_front();
        }
        let speed = self.seen.front().and_then(|&(t, first)| {
            // Too short a stretch says nothing yet.
            (at - t >= 2.0 && done > first).then(|| ((done - first) as f64 / (at - t)) as u64)
        });
        let left = speed.filter(|&s| s > 0).map(|s| total.saturating_sub(done).div_ceil(s));
        (speed, left, at - self.changed >= Self::WINDOW)
    }
}

pub fn wire(shared: &Shared, app: &App) -> Timer {
    let daily = Timer::default();
    let ui = app.global::<Update>();
    callbacks!($ ui, shared, app);
    let offered = offered();
    ui.set_offered(offered);
    ui.set_current(current().into());
    on!(on_answer, |shared, app, yes| {
        app.global::<Update>().set_asking(false);
        pick_automatic(shared, &app, yes);
    });
    on!(on_pick_automatic, |shared, app, yes| pick_automatic(shared, &app, yes));
    on!(on_check, |shared, app| check(shared, &app, true));
    on!(on_show, |shared, app| {
        let ui = app.global::<Update>();
        if ui.get_ready() {
            ui.set_dialog(UpdateDialog::Ready);
        } else if lock(shared).update.release.is_some() {
            ui.set_dialog(UpdateDialog::Confirm);
        }
    });
    on!(on_start, |shared, app| start(shared, &app));
    on!(on_close, |shared, app| {
        let ui = app.global::<Update>();
        // Once installing there is no way back.
        if ui.get_dialog() != UpdateDialog::Installing {
            let mut state = lock(shared);
            if let Some(run) = state.update.run.take() {
                run.cancel.store(true, Ordering::Relaxed);
            }
            // "Later": the notice stays, to install from.
            if state.update.ready.is_some() {
                state.update.hidden = None;
                ui.set_notice(true);
            }
            drop(state);
            ui.set_dialog(UpdateDialog::None);
        }
    });
    on!(on_install, |shared, app| proceed(shared, &app));
    let weak = app.as_weak();
    ui.on_close_unfinished(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<Update>().set_unfinished(false);
        }
    });
    on!(on_hide_notice, |shared, app| {
        let mut state = lock(shared);
        state.update.hidden = state.update.release.as_ref().map(|r| r.version.clone());
        app.global::<Update>().set_notice(false);
    });
    let weak = app.as_weak();
    ui.on_open_page(move || {
        let Some(app) = weak.upgrade() else { return };
        if let Err(e) = files::open_in_system(std::path::Path::new(PAGE), || {}) {
            eprintln!("folio: {PAGE}: {e}");
        }
        app.global::<Update>().set_dialog(UpdateDialog::None);
        app.global::<Update>().set_unfinished(false);
    });
    if !offered {
        return daily;
    }
    ui.set_unfinished(note_unfinished(shared, current()));
    this_install().remove_leftovers(&data_dir());
    let choice = lock(shared).prefs.update_check;
    ui.set_asking(choice == 0);
    ui.set_automatic(choice == 1);
    publish_checked(shared, app);
    check_if_due(shared, app);
    // For a Folio that stays open for days.
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    daily.start(TimerMode::Repeated, Duration::from_secs(3600), move || {
        if let Some(app) = weak.upgrade() {
            check_if_due(&shared, &app);
        }
    });
    daily
}

pub(super) fn check_if_due(shared: &Shared, app: &App) {
    // An open update dialog is about the release already known: a newer one waits for the next hour.
    if app.global::<Update>().get_dialog() != UpdateDialog::None {
        return;
    }
    let due = {
        let prefs = &lock(shared).prefs;
        prefs.update_check == 1 && prefs::now().saturating_sub(prefs.update_tried) >= 86_400
    };
    if due {
        check(shared, app, false);
    }
}

/// Whether an install was started for a version newer than the running one. Forgotten once said.
pub(super) fn note_unfinished(shared: &Shared, running: &str) -> bool {
    let mut state = lock(shared);
    let wanted = std::mem::take(&mut state.prefs.update_to);
    let Some(wanted) = online::version(&wanted) else { return false };
    let unfinished = online::version(running).is_some_and(|r| r < wanted);
    save_prefs(&state);
    unfinished
}

/// Installs what was downloaded, unless another Folio is in the way.
fn proceed(shared: &Shared, app: &App) {
    let ui = app.global::<Update>();
    // The file can be gone by now: a second Folio took it for a leftover, or a newer version replaced it.
    if !lock(shared).update.ready.as_ref().is_some_and(|p| p.file.is_file()) {
        drop_ready(shared, app);
        let offered = lock(shared).update.release.is_some();
        ui.set_dialog(if offered { UpdateDialog::Confirm } else { UpdateDialog::None });
        return;
    }
    let setup = lock(shared).update.ready.as_ref().is_some_and(|p| p.install == Install::Setup);
    if setup && others_running() {
        ui.set_dialog(UpdateDialog::OtherWindow);
        return;
    }
    {
        let mut state = lock(shared);
        let Some(ready) = state.update.ready.take() else { return };
        state.update.pending = Some(ready);
        state.prefs.update_to = state.update.release.as_ref().map(|r| r.version.clone()).unwrap_or_default();
        save_prefs(&state);
    }
    ui.set_dialog(UpdateDialog::Installing);
    // Long enough to read; then the workspace closes and the new version takes over.
    slint::Timer::single_shot(Duration::from_secs(2), || {
        let _ = slint::quit_event_loop();
    });
}

fn drop_ready(shared: &Shared, app: &App) {
    app.global::<Update>().set_ready(false);
    if let Some(ready) = lock(shared).update.ready.take() {
        let _ = std::fs::remove_file(ready.file);
    }
}

/// A verified download: installed only when the user says so.
pub(super) fn downloaded(shared: &Shared, app: &App, pending: Pending) {
    lock(shared).update.ready = Some(pending);
    let ui = app.global::<Update>();
    ui.set_ready(true);
    ui.set_dialog(UpdateDialog::Ready);
}

fn data_dir() -> PathBuf {
    desktop::data_dir().unwrap_or_else(std::env::temp_dir)
}

fn pick_automatic(shared: &Shared, app: &App, yes: bool) {
    app.global::<Update>().set_automatic(yes);
    {
        let mut state = lock(shared);
        state.prefs.update_check = if yes { 1 } else { 2 };
        save_prefs(&state);
    }
    if yes {
        check(shared, app, false);
    }
}

fn publish_checked(shared: &Shared, app: &App) {
    let at = lock(shared).prefs.update_checked;
    let shown = (at > 0).then(|| format::date_time(UNIX_EPOCH + Duration::from_secs(at)));
    app.global::<Update>().set_checked(shown.unwrap_or_default().into());
}

fn failure(error: Error) -> i32 {
    match error {
        Error::Network | Error::Refused(_) | Error::Cancelled => 1,
        Error::Signature | Error::Data => 2,
        Error::Disk => 3,
        Error::Format => 4,
    }
}

/// Asks for the list. Only when the user asked is a failure shown.
fn check(shared: &Shared, app: &App, asked: bool) {
    let ui = app.global::<Update>();
    if ui.get_status() == UpdateStatus::Checking {
        return;
    }
    ui.set_status(UpdateStatus::Checking);
    {
        let mut state = lock(shared);
        state.prefs.update_tried = prefs::now();
        save_prefs(&state);
    }
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    std::thread::spawn(move || {
        let found = online::check(FEED, &keys(), current());
        // A failed post means the app is shutting down.
        let _ = weak.upgrade_in_event_loop(move |app| show_checked(&shared, &app, found, asked));
    });
}

fn show_checked(shared: &Shared, app: &App, found: Result<Option<Release>, Error>, asked: bool) {
    let ui = app.global::<Update>();
    let release = match found {
        Ok(release) => release,
        Err(e) => {
            // A check nobody asked for fails without a word, and leaves what was known.
            if asked {
                ui.set_failure(failure(e));
                ui.set_status(UpdateStatus::Failed);
            } else {
                let known = lock(shared).update.release.is_some();
                ui.set_status(if known { UpdateStatus::Found } else { UpdateStatus::Unchecked });
            }
            return;
        }
    };
    {
        let mut state = lock(shared);
        state.prefs.update_checked = prefs::now();
        save_prefs(&state);
    }
    publish_checked(shared, app);
    let install = this_install();
    show_release(shared, app, release, &install);
}

fn show_release(shared: &Shared, app: &App, release: Option<Release>, install: &Install) {
    let ui = app.global::<Update>();
    ui.set_status(if release.is_some() { UpdateStatus::Found } else { UpdateStatus::Newest });
    // What was downloaded is no longer what is offered.
    let known = lock(shared).update.release.as_ref().map(|r| r.version.clone());
    if known != release.as_ref().map(|r| r.version.clone()) {
        drop_ready(shared, app);
    }
    let hidden = lock(shared).update.hidden.clone();
    ui.set_notice(release.as_ref().is_some_and(|r| hidden.as_ref() != Some(&r.version)));
    if let Some(release) = &release {
        ui.set_version(release.version.as_str().into());
        ui.set_notes(release.notes(if german(app) { "de" } else { "en" }).into());
        ui.set_manual(install.package().is_none_or(|kind| release.package(&kind).is_none()));
        ui.set_by_hand(*install == Install::Dmg);
        ui.set_may_drag(matches!(install, Install::Bundle(_)));
    }
    lock(shared).update.release = release;
}

fn start(shared: &Shared, app: &App) {
    drop_ready(shared, app);
    let install = this_install();
    let found = lock(shared).update.release.as_ref().and_then(|r| r.package(&install.package()?).cloned());
    let (Some(package), Some(into)) = (found, install.download_to(&data_dir())) else { return };
    let ui = app.global::<Update>();
    let german_shown = german(app);
    let name = package.url.rsplit('/').next().unwrap_or_default();
    let server = package.url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or_default();
    ui.set_file(name.into());
    ui.set_server(server.into());
    ui.set_total(format::size(package.size, german_shown).into());
    ui.set_received(format::size(0, german_shown).into());
    ui.set_fraction(0.0);
    ui.set_speed("".into());
    ui.set_remaining(-1);
    ui.set_stalled(false);
    ui.set_dialog(UpdateDialog::Downloading);

    let run = Arc::new(Run::default());
    if let Some(old) = lock(shared).update.run.replace(Arc::clone(&run)) {
        old.cancel.store(true, Ordering::Relaxed);
    }
    let (ticking, weak, total) = (Arc::clone(&run), app.as_weak(), package.size);
    std::thread::spawn(move || {
        let (started, mut speed) = (Instant::now(), Speed::default());
        while !ticking.finished.load(Ordering::Relaxed) && !ticking.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            let done = ticking.done.load(Ordering::Relaxed);
            let (rate, left, stalled) = speed.sample(started.elapsed().as_secs_f64(), done, total);
            let shown = Arc::clone(&ticking);
            let posted = weak.upgrade_in_event_loop(move |app| {
                if shown.finished.load(Ordering::Relaxed) || shown.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let (ui, german) = (app.global::<Update>(), german(&app));
                ui.set_received(format::size(done, german).into());
                ui.set_fraction((done as f64 / total.max(1) as f64) as f32);
                ui.set_speed(rate.map(|r| format::size(r, german)).unwrap_or_default().into());
                ui.set_remaining(left.map_or(-1, |s| i32::try_from(s).unwrap_or(i32::MAX)));
                ui.set_stalled(stalled);
            });
            if posted.is_err() {
                break;
            }
        }
    });
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    std::thread::spawn(move || {
        let made = into.parent().map_or(Ok(()), std::fs::create_dir_all).map_err(|_| Error::Disk);
        let got = made.and_then(|()| {
            online::download(FEED, &package, &into, |done| {
                run.done.store(done, Ordering::Relaxed);
                !run.cancel.load(Ordering::Relaxed)
            })
        });
        run.finished.store(true, Ordering::Relaxed);
        let _ = weak.upgrade_in_event_loop(move |app| {
            if run.cancel.load(Ordering::Relaxed) {
                // Only its own file: a later download writes to the same place.
                if got.is_ok() && lock(&shared).update.ready.is_none() {
                    let _ = std::fs::remove_file(&into);
                }
                return;
            }
            let ui = app.global::<Update>();
            match got {
                Ok(()) => downloaded(&shared, &app, Pending { install, file: into }),
                Err(e) => {
                    ui.set_failure(failure(e));
                    ui.set_dialog(UpdateDialog::Failed);
                }
            }
        });
    });
}

/// For the headless tests: a release as if one had been found.
#[cfg(test)]
pub fn found(shared: &Shared, app: &App, release: Release) {
    show_release(shared, app, Some(release), &Install::Manual);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_and_time_left_wait_for_enough_and_a_standstill_is_named() {
        let mut speed = Speed::default();
        assert_eq!(speed.sample(0.5, 500, 10_000), (None, None, false));
        assert_eq!(speed.sample(2.5, 2_500, 10_000), (Some(1_000), Some(8), false));
        for at in [4.0, 6.0, 7.0] {
            assert!(!speed.sample(at, 2_500 + (at as u64), 10_000).2);
        }
        for at in [9.0, 11.0] {
            speed.sample(at, 2_507, 10_000);
        }
        assert_eq!(speed.sample(12.5, 2_507, 10_000), (None, None, true));
    }
}
