// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! How this copy of Folio replaces itself with a downloaded one. Nothing here downloads or checks: the file given
//! to [`Pending::run`] is already verified, and the workspace is already closed.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::desktop;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// Replaces this AppImage file.
    AppImage(PathBuf),
    /// Runs the new Windows setup.
    Setup,
    /// Replaces this `Folio.app`.
    Bundle(PathBuf),
    /// Opens the new disk image on macOS; the user drags the app across. For an app that cannot be replaced.
    Dmg,
    /// A package of the system or a plain binary: the user fetches the new one.
    Manual,
}

/// What this copy is.
pub fn this_install() -> Install {
    let exe = std::env::current_exe().ok();
    if cfg!(target_os = "linux") {
        return desktop::appimage().map_or(Install::Manual, appimage);
    }
    if cfg!(windows) {
        // The setup puts its uninstaller beside the program.
        let installed = exe.and_then(|e| e.parent().map(|d| d.join("uninstall.exe").exists())).unwrap_or(false);
        return if installed { Install::Setup } else { Install::Manual };
    }
    if cfg!(target_os = "macos") {
        return exe.as_deref().map_or(Install::Manual, mac);
    }
    Install::Manual
}

/// One in a protected folder is fetched by hand: an update could not put the new one there.
fn appimage(image: PathBuf) -> Install {
    if image.parent().is_some_and(writable) { Install::AppImage(image) } else { Install::Manual }
}

fn writable(folder: &Path) -> bool {
    tempfile::tempdir_in(folder).is_ok()
}

fn mac(exe: &Path) -> Install {
    if !exe.ancestors().any(|a| a.extension().is_some_and(|e| e == "app")) {
        return Install::Manual;
    }
    bundle(exe).map_or(Install::Dmg, Install::Bundle)
}

/// Whether another Folio of this user runs: the Windows setup ends every one, saved or not.
pub fn others_running() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let mut list = Command::new("tasklist");
    list.args(["/FI", "IMAGENAME eq folio.exe", "/FO", "CSV", "/NH"]);
    if let Ok(user) = std::env::var("USERNAME") {
        list.args(["/FI", &format!("USERNAME eq {user}")]);
    }
    // No console window.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut list, 0x0800_0000);
    // shortcut: a list that cannot be read counts as nobody else; the setup then ends them as it always does.
    list.output().is_ok_and(|o| others_in(&String::from_utf8_lossy(&o.stdout), std::process::id()))
}

/// Lines like `"folio.exe","1234",…`.
fn others_in(tasklist: &str, own: u32) -> bool {
    let own = own.to_string();
    tasklist.lines().any(|line| {
        let mut fields = line.split("\",\"");
        fields.next().is_some_and(|name| name.eq_ignore_ascii_case("\"folio.exe")) && fields.next().is_some_and(|pid| pid != own)
    })
}

/// The app `exe` runs from, if its folder can be written to. macOS runs a freshly downloaded app from a read-only
/// copy (app translocation), which is not the one to replace.
fn bundle(exe: &Path) -> Option<PathBuf> {
    let app = exe.ancestors().find(|a| a.extension().is_some_and(|e| e == "app"))?;
    if app.to_string_lossy().contains("/AppTranslocation/") {
        return None;
    }
    writable(app.parent()?).then(|| app.to_path_buf())
}

impl Install {
    /// The name of this kind's file in the release list.
    pub fn package(&self) -> Option<String> {
        let arch = std::env::consts::ARCH;
        match self {
            Install::AppImage(_) => Some(format!("linux-{arch}")),
            Install::Setup => Some(format!("windows-{arch}")),
            Install::Bundle(_) => Some("macos".to_owned()),
            Install::Dmg => Some("macos-dmg".to_owned()),
            Install::Manual => None,
        }
    }

    /// Removes what an earlier update or a download that was cut off left behind.
    pub fn remove_leftovers(&self, data: &Path) {
        let Some(into) = self.download_to(data) else { return };
        // A younger file may belong to a second Folio: no download runs longer than an hour.
        let old =
            |m: io::Result<std::fs::Metadata>| m.and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 3600));
        if old(std::fs::metadata(&into)) {
            let _ = std::fs::remove_file(&into);
        }
        let Some(entries) = into.parent().and_then(|d| std::fs::read_dir(d).ok()) else { return };
        for entry in entries.flatten() {
            if old(entry.metadata()) && entry.file_name().to_string_lossy().starts_with(".folio-update-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Where the download goes: beside what it replaces, so that the last step is a rename. `data` is for the setup.
    pub fn download_to(&self, data: &Path) -> Option<PathBuf> {
        match self {
            Install::AppImage(image) => Some(beside(image, ".new")),
            // Not below `folio`: Windows ignores case, and that is where the setup installs.
            Install::Setup => Some(data.join("io.github.dombyte.folio-update/folio-setup.exe")),
            Install::Bundle(app) => Some(beside(app, ".update.tar.gz")),
            Install::Dmg => Some(data.join("io.github.dombyte.folio-update/Folio.dmg")),
            Install::Manual => None,
        }
    }
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// A verified download waiting for Folio to close.
#[derive(Debug)]
pub struct Pending {
    pub install: Install,
    pub file: PathBuf,
}

impl Pending {
    /// Starts what is installed again, after [`run`](Self::run) failed and Folio has already closed.
    pub fn restart_old(&self) -> io::Result<()> {
        let program = match &self.install {
            Install::AppImage(image) => image.clone(),
            _ => std::env::current_exe()?,
        };
        Command::new(program).spawn().map(drop)
    }

    /// Puts the new version in place and starts it. On an error the old one is still there. A macOS app that cannot
    /// be replaced is shown to the user to drag across instead.
    pub fn run(&self) -> io::Result<()> {
        match &self.install {
            Install::AppImage(image) => {
                replace_appimage(&self.file, image, desktop::data_dir().as_deref())?;
                Command::new(image).spawn()?;
            }
            // Passive: a progress bar and no questions; start Folio again; leave the shortcuts as they are.
            Install::Setup => {
                Command::new(&self.file).args(["/P", "/R", "/NS"]).spawn()?;
            }
            Install::Bundle(app) => match swap_bundle(&self.file, app) {
                Ok(()) => {
                    Command::new("/usr/bin/open").arg("-n").arg(app).spawn()?;
                }
                // Not restarted then: Finder does not replace an app that runs.
                Err(e) => {
                    eprintln!("folio: update: {e}");
                    Command::new("/usr/bin/open").arg(for_dragging(&self.file, app)?).spawn()?;
                }
            },
            Install::Dmg => {
                Command::new("/usr/bin/open").arg(&self.file).spawn()?;
            }
            Install::Manual => return Err(io::ErrorKind::Unsupported.into()),
        }
        Ok(())
    }
}

/// Renames the new image over the old one, which the running process keeps open until it ends, and updates the
/// copy the app menu starts.
fn replace_appimage(new: &Path, image: &Path, data: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(new, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    std::fs::rename(new, image)?;
    // Best effort: the new version is in place, whatever this says.
    if let Some(dir) = image.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    // The menu's copy failing must not undo the update that is already in place.
    if let Some(data) = data.filter(|d| desktop::is_installed(d))
        && let Err(e) = desktop::install(image, data)
    {
        eprintln!("folio: app menu copy: {e}");
    }
    Ok(())
}

fn unpack(archive: &Path, into: &Path) -> io::Result<PathBuf> {
    let status = Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(into).status()?;
    let new = into.join("Folio.app");
    if !status.success() || !new.join("Contents/MacOS").is_dir() {
        return Err(io::Error::other("the archive holds no Folio.app"));
    }
    Ok(new)
}

/// A folder with the new app and a link to the folder of the old one, as a disk image shows it.
fn for_dragging(archive: &Path, app: &Path) -> io::Result<PathBuf> {
    let folder = tempfile::Builder::new().prefix("Folio-new-version-").tempdir()?;
    unpack(archive, folder.path())?;
    #[cfg(unix)]
    if let Some(target) = app.parent()
        && let Some(name) = target.file_name()
    {
        std::os::unix::fs::symlink(target, folder.path().join(name))?;
    }
    Ok(folder.keep())
}

/// Unpacks `archive` (`Folio.app/…`) beside `app` and puts it in its place; the old one comes back if that fails.
fn swap_bundle(archive: &Path, app: &Path) -> io::Result<()> {
    let parent = app.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let unpacked = tempfile::tempdir_in(parent)?;
    let new = unpack(archive, unpacked.path())?;
    let old = unpacked.path().join("old.app");
    std::fs::rename(app, &old)?;
    if let Err(e) = std::fs::rename(&new, app) {
        if std::fs::rename(&old, app).is_err() {
            // The only copy left: keep the folder it is in.
            let kept = unpacked.keep();
            return Err(io::Error::other(format!("{e}; the previous app is in {}", kept.display())));
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(archive);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_appimage_and_its_menu_copy_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (image, data) = (dir.path().join("Folio.AppImage"), dir.path().join("share"));
        std::fs::write(&image, "old").unwrap();
        desktop::install(&image, &data).unwrap();
        let install = Install::AppImage(image.clone());
        let new = install.download_to(&data).unwrap();
        assert_eq!(new, dir.path().join("Folio.AppImage.new"));
        std::fs::write(&new, "new").unwrap();
        replace_appimage(&new, &image, Some(&data)).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), b"new");
        assert_eq!(std::fs::read(desktop::installed_copy(&data)).unwrap(), b"new");
        assert!(!new.exists());
    }

    #[test]
    fn a_second_folio_is_seen_and_this_one_is_not() {
        let own = "\"folio.exe\",\"41\",\"Console\",\"1\",\"9,000 K\"\r\n";
        assert!(!others_in(own, 41));
        assert!(others_in(&format!("{own}\"Folio.exe\",\"7\",\"Console\"\r\n"), 41));
        assert!(!others_in("INFO: No tasks are running which match the specified criteria.\r\n", 41));
    }

    #[test]
    fn what_cannot_be_replaced_is_fetched_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Folio.app/Contents/MacOS/folio");
        assert_eq!(mac(&exe), Install::Bundle(dir.path().join("Folio.app")));
        let translocated = dir.path().join("AppTranslocation/x/Folio.app/Contents/MacOS/folio");
        assert_eq!(mac(&translocated), Install::Dmg);
        assert_eq!(mac(&dir.path().join("folio")), Install::Manual);
        let image = dir.path().join("Folio.AppImage");
        assert_eq!(appimage(image.clone()), Install::AppImage(image));
        assert_eq!(appimage(dir.path().join("gone/Folio.AppImage")), Install::Manual);
    }

    #[test]
    fn leftovers_go_and_a_running_download_stays() {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::AppImage(dir.path().join("Folio.AppImage"));
        for name in ["Folio.AppImage", "Folio.AppImage.new", ".folio-update-old", ".folio-update-new", "other"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        for name in ["Folio.AppImage", "Folio.AppImage.new", ".folio-update-old", "other"] {
            std::fs::File::options().write(true).open(dir.path().join(name)).unwrap().set_modified(long_ago).unwrap();
        }
        install.remove_leftovers(dir.path());
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [".folio-update-new", "Folio.AppImage", "other"]);
    }

    #[cfg(unix)]
    #[test]
    fn an_app_is_swapped_whole_or_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Folio.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/MacOS/folio"), "old").unwrap();
        assert_eq!(bundle(&app.join("Contents/MacOS/folio")), Some(app.clone()));
        let archive = Install::Bundle(app.clone()).download_to(dir.path()).unwrap();

        std::fs::write(&archive, "broken").unwrap();
        assert!(swap_bundle(&archive, &app).is_err());
        assert_eq!(std::fs::read(app.join("Contents/MacOS/folio")).unwrap(), b"old");

        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("Folio.app/Contents/MacOS")).unwrap();
        std::fs::write(source.join("Folio.app/Contents/MacOS/folio"), "new").unwrap();
        let packed = Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&source).arg("Folio.app").status().unwrap();
        assert!(packed.success());
        let shown = for_dragging(&archive, &app).unwrap();
        assert_eq!(std::fs::read(shown.join("Folio.app/Contents/MacOS/folio")).unwrap(), b"new");
        assert_eq!(std::fs::read_link(shown.join(dir.path().file_name().unwrap())).unwrap(), dir.path());
        std::fs::remove_dir_all(shown).unwrap();
        swap_bundle(&archive, &app).unwrap();
        assert_eq!(std::fs::read(app.join("Contents/MacOS/folio")).unwrap(), b"new");
        assert!(!archive.exists());
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Folio.app", "source"]);
    }
}
