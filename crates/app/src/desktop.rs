// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Optional app-menu integration for the AppImage. Wayland takes the window icon only from
//! the `.desktop` file named like the app id ("folio"); winit 0.30 cannot set it on the window.
//! Installing copies the running AppImage to a fixed place, so the download can be deleted.
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DESKTOP: &str = include_str!("../assets/icons/linux/folio.desktop");
const PNG: &[u8] = include_bytes!("../assets/icons/linux/hicolor/256x256/apps/folio.png");
const SVG: &[u8] = include_bytes!("../assets/icons/linux/scalable/apps/folio.svg");

/// The AppImage file the app runs from; the AppImage runtime sets `APPIMAGE`.
pub fn appimage() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    own_image(std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR"), std::env::current_exe().ok())
}

/// `image` only if `exe` runs from inside it: a program started by another AppImage inherits its variables.
fn own_image(image: Option<OsString>, mounted: Option<OsString>, exe: Option<PathBuf>) -> Option<PathBuf> {
    let mounted = PathBuf::from(mounted.filter(|d| !d.is_empty())?);
    image.filter(|_| exe.is_some_and(|e| e.starts_with(mounted))).map(PathBuf::from)
}

/// `$XDG_DATA_HOME`, usually `~/.local/share`.
pub fn data_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.data_local_dir().to_path_buf())
}

/// The installed AppImage, the menu entry and the two icons, below `data`.
fn files(data: &Path) -> [PathBuf; 4] {
    [
        data.join("folio/Folio.AppImage"),
        data.join("applications/folio.desktop"),
        data.join("icons/hicolor/256x256/apps/folio.png"),
        data.join("icons/hicolor/scalable/apps/folio.svg"),
    ]
}

pub fn installed_copy(data: &Path) -> PathBuf {
    files(data)[0].clone()
}

pub fn is_installed(data: &Path) -> bool {
    files(data)[..2].iter().all(|f| f.exists())
}

/// Copies `appimage` into `data` (unless it already runs from there) and writes the menu entry
/// and icons. Running it again from a newer download updates the copy.
pub fn install(appimage: &Path, data: &Path) -> io::Result<()> {
    let [target, desktop, png, svg] = files(data);
    for f in [&target, &desktop, &png, &svg] {
        if let Some(dir) = f.parent() {
            fs::create_dir_all(dir)?;
        }
    }
    if appimage != target {
        // Copy beside the target, then rename: a failed copy never leaves half an AppImage.
        let part = target.with_extension("part");
        fs::copy(appimage, &part)?;
        fs::rename(&part, &target)?;
    }
    #[cfg(unix)]
    fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    fs::write(&png, PNG)?;
    fs::write(&svg, SVG)?;
    let exec = format!("Exec={}", exec_arg(&target));
    let entry: Vec<&str> =
        DESKTOP.lines().filter(|l| !l.starts_with('#')).map(|l| if l.starts_with("Exec=") { exec.as_str() } else { l }).collect();
    fs::write(&desktop, entry.join("\n") + "\n")
}

/// Removes everything `install` wrote; files already gone are fine.
pub fn uninstall(data: &Path) -> io::Result<()> {
    for f in files(data) {
        match fs::remove_file(&f) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// A path as one quoted `Exec` argument (Desktop Entry Specification, "The Exec key"): `"`, `` ` ``,
/// `$` and `\` are escaped inside the quotes, then every `\` once more for the string value.
fn exec_arg(path: &Path) -> String {
    let mut out = String::from("\"");
    for c in path.to_string_lossy().chars() {
        match c {
            '"' | '`' | '$' => out.extend(['\\', '\\', c]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_copies_registers_and_uninstall_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let download = dir.path().join("Folio-1.0.AppImage");
        fs::write(&download, b"appimage").unwrap();
        let data = dir.path().join("share");

        install(&download, &data).unwrap();
        assert!(is_installed(&data));
        assert_eq!(fs::read(installed_copy(&data)).unwrap(), b"appimage");
        let entry = fs::read_to_string(data.join("applications/folio.desktop")).unwrap();
        assert!(entry.contains(&format!("Exec=\"{}\"\n", installed_copy(&data).display())));
        assert!(entry.contains("Icon=folio\n") && !entry.contains('#'));

        // Running from the installed copy reinstalls in place.
        install(&installed_copy(&data), &data).unwrap();
        assert_eq!(fs::read(installed_copy(&data)).unwrap(), b"appimage");

        uninstall(&data).unwrap();
        assert!(!is_installed(&data) && !installed_copy(&data).exists());
        assert!(!data.join("icons/hicolor/scalable/apps/folio.svg").exists());
        uninstall(&data).unwrap();
    }

    #[test]
    fn another_programs_appimage_is_not_folio() {
        let var = |s: &str| Some(OsString::from(s));
        let own = |dir, exe: &str| own_image(var("/x/Term.AppImage"), dir, Some(PathBuf::from(exe)));
        assert_eq!(own(var("/tmp/.mount_a"), "/usr/bin/folio"), None);
        assert_eq!(own(None, "/usr/bin/folio"), None);
        assert_eq!(own(var(""), "/usr/bin/folio"), None);
        assert_eq!(own(var("/tmp/.mount_a"), "/tmp/.mount_a/usr/bin/folio"), Some("/x/Term.AppImage".into()));
    }

    #[test]
    fn exec_arg_escapes_reserved_characters() {
        assert_eq!(exec_arg(Path::new("/home/a b/x")), "\"/home/a b/x\"");
        assert_eq!(exec_arg(Path::new("/a$\"`\\%")), r#""/a\\$\\"\\`\\\\%%""#);
    }
}
