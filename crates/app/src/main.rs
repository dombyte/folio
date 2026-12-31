// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Folio desktop app: the thin shell around the Slint UI.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod files;
mod fonts;
mod format;
mod licenses;
mod pdf;
mod prefs;
mod shell;
mod update;
mod viewer;

use folio_ui as ui;
use slint::ComponentHandle;

fn run() -> Result<(), slint::PlatformError> {
    #[cfg(debug_assertions)]
    if std::env::args().any(|a| a == "--gallery") {
        return ui::Gallery::new()?.run();
    }
    viewer::remove_leftovers();
    let app = ui::App::new()?;
    // As large as the screen allows, not fullscreen.
    app.window().set_maximized(true);
    // Wayland and X11 match the window to `folio.desktop` (and its icon) by this id.
    slint::set_xdg_app_id("folio")?;
    let shell = shell::Shell::new(&app, prefs::file());
    #[cfg(unix)]
    if let Err(e) = quit_on_signals() {
        eprintln!("folio: signals: {e}");
    }
    let ran = app.run();
    // Writes the last version and releases the workspace, also before a restart with the other renderer.
    if let Some(update) = shell.shutdown()
        && let Err(e) = update.run()
    {
        eprintln!("folio: update: {e}");
        if let Err(e) = update.restart_old() {
            eprintln!("folio: restart: {e}");
        }
    }
    ran
}

/// Logout, shutdown and Ctrl+C end the event loop, so the last version is written and the workspace
/// released as on closing the window. The same signal a second time exits at once.
#[cfg(unix)]
fn quit_on_signals() -> std::io::Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    use signal_hook::flag;
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        let seen = std::sync::Arc::default();
        flag::register_conditional_shutdown(signal, 1, std::sync::Arc::clone(&seen))?;
        flag::register(signal, seen)?;
    }
    let mut signals = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    std::thread::Builder::new().name("folio-signals".into()).spawn(move || {
        for _ in signals.forever() {
            // Fails only once the event loop is gone, and then the app is ending anyway.
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        }
    })?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    let Err(error) = run() else { return std::process::ExitCode::SUCCESS };
    eprintln!("folio: {error}");
    // Slint falls back to software only when a renderer cannot be built; a GL failure when the window opens ends
    // `run`, and the platform cannot be replaced in this process. So start once more with the software renderer.
    // shortcut: any platform error restarts, also one after the window was up; narrow it if that ever happens.
    if std::env::var_os("SLINT_BACKEND").is_none()
        && let Ok(exe) = std::env::current_exe()
        && let Ok(status) =
            std::process::Command::new(exe).args(std::env::args_os().skip(1)).env("SLINT_BACKEND", "winit-software").status()
        && status.success()
    {
        return std::process::ExitCode::SUCCESS;
    }
    std::process::ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "run by `starts_and_ends_on_a_signal`, in a process of its own"]
    fn run_until_told_to_quit() {
        // A run of all ignored tests must not reach the user's preferences and folders.
        if std::env::var_os("FOLIO_CONFIG").is_none() {
            return;
        }
        i_slint_backend_testing::init_integration_test_with_system_time();
        #[cfg(unix)]
        slint::Timer::single_shot(std::time::Duration::from_millis(500), || {
            signal_hook::low_level::raise(signal_hook::consts::SIGTERM).unwrap();
        });
        super::run().unwrap();
    }

    /// The whole start and end, with folders of its own so nothing of the user's is read or removed.
    #[cfg(unix)]
    #[test]
    fn starts_and_ends_on_a_signal() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::run_until_told_to_quit", "--ignored"])
            .envs(["FOLIO_CONFIG", "XDG_RUNTIME_DIR", "TMPDIR", "HOME"].map(|key| (key, dir.path())))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
}
