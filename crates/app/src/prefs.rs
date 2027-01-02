// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Preferences of this device, as JSON in the config folder; nothing in them comes from inside a workspace.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use folio_workflow as wf;
use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub path: PathBuf,
    /// Seconds since 1970 of the last time it was opened.
    pub used: u64,
    /// Seconds since 1970 of the last download of exchange rates into it; 0 for never.
    #[serde(default)]
    pub rates_checked: u64,
    /// Of the last try, also a failed one.
    #[serde(default)]
    pub rates_tried: u64,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// 0 follows the system, 1 light, 2 dark.
    pub theme: i32,
    /// 0 follows the system, 1 German, 2 English.
    pub language: i32,
    /// The app's font family; empty for the one that comes with Folio.
    pub font: String,
    /// The family PDFs are written in; empty for the app's.
    pub pdf_font: String,
    /// -1 small, 0 normal, 1 large.
    pub text_size: i8,
    /// How dates written in numbers look; below `format::DATE_STYLES`.
    pub date_style: u8,
    /// Recently opened workspace folders, newest first.
    pub recent: Vec<Recent>,
    /// Where exchange rates are downloaded from: 0 nowhere, 1 Frankfurter, 2 a custom address.
    pub rate_source: u8,
    /// The Frankfurter server; empty for the public one.
    pub rate_server: String,
    /// The custom address and where its answer has dates and rates (`folio_online::Source`). May hold a key.
    pub rate_url: String,
    pub rate_dates: String,
    pub rate_values: String,
    /// Looking for new versions: 0 not asked yet, 1 once a day, 2 no.
    pub update_check: u8,
    /// Seconds since 1970 of the last check that worked, and of the last try.
    pub update_checked: u64,
    pub update_tried: u64,
    /// The version an install was started for; the next start says so if it is not running.
    pub update_to: String,
    /// The AppImage in the app menu: 0 not asked yet, 1 yes, 2 no.
    pub app_menu: u8,
    /// Up to 0.5: the question was answered. Read once into `app_menu`.
    #[serde(skip_serializing)]
    pub menu_asked: bool,
    /// Where an opened workspace starts: 0 Home, 1 Month, 2 Transactions, 3 Plan, 4 Wealth.
    pub start_page: u8,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn file() -> Option<PathBuf> {
    // `FOLIO_CONFIG` keeps development runs away from the real preferences.
    if let Some(dir) = std::env::var_os("FOLIO_CONFIG") {
        return Some(PathBuf::from(dir).join("preferences.json"));
    }
    directories::ProjectDirs::from("io.github", "dombyte", "folio").map(|d| d.config_dir().join("preferences.json"))
}

impl Prefs {
    /// A missing or unreadable file gives the defaults. Workspaces that are gone are left out of the list.
    pub fn load(file: &Path) -> Self {
        let mut prefs: Self = std::fs::read(file)
            .ok()
            .and_then(|b| {
                // One that cannot be understood is kept beside: the next save would replace it.
                serde_json::from_slice(&b).inspect_err(|_| drop(std::fs::rename(file, file.with_extension("bad")))).ok()
            })
            .unwrap_or_default();
        // One whose parent folder is missing too may be on a drive that is not plugged in.
        prefs.recent.retain(|r| r.path.join("folio.db").exists() || !r.path.parent().is_some_and(Path::exists));
        // Edited by hand: the date controls and the written dates must agree.
        prefs.date_style = prefs.date_style.min(crate::format::DATE_STYLES - 1);
        prefs.text_size = prefs.text_size.clamp(-1, 1);
        prefs.start_page = prefs.start_page.min(4);
        if prefs.menu_asked && prefs.app_menu == 0 {
            // Whether it was added or declined does not matter: either way it is not asked again.
            prefs.app_menu = 2;
        }
        prefs
    }

    pub fn save(&self, file: &Path) -> wf::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        Ok(wf::write_atomic(file, &bytes)?)
    }

    /// The family PDFs are written in; empty for the default font.
    pub fn pdf_family(&self) -> &str {
        if self.pdf_font.is_empty() { &self.font } else { &self.pdf_font }
    }

    /// How much larger than normal the app's text is.
    pub fn text_scale(&self) -> f32 {
        match self.text_size {
            -1 => 0.9,
            1 => 1.15,
            _ => 1.,
        }
    }

    pub fn remember(&mut self, path: &Path) {
        // JSON holds text only, and one such path would keep everything else from being saved.
        if path.to_str().is_none() {
            return;
        }
        let (rates_checked, rates_tried) = self.recent.iter().find(|r| r.path == path).map_or((0, 0), |r| (r.rates_checked, r.rates_tried));
        self.forget(path);
        self.recent.insert(0, Recent { path: path.to_owned(), used: now(), rates_checked, rates_tried });
        self.recent.truncate(MAX_RECENT);
    }

    pub fn forget(&mut self, path: &Path) {
        self.recent.retain(|r| r.path != path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answered_app_menu_question_of_an_older_version_stays_answered() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        std::fs::write(&file, br#"{"menu_asked":true}"#).unwrap();
        assert_eq!(Prefs::load(&file).app_menu, 2);
    }

    #[test]
    fn saved_preferences_come_back_without_vanished_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/preferences.json");
        assert_eq!(Prefs::load(&file), Prefs::default());
        let workspace = dir.path().join("Workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("folio.db"), "").unwrap();
        let mut prefs = Prefs { theme: 2, language: 1, ..Prefs::default() };
        let away = dir.path().join("unplugged/Workspace");
        prefs.remember(&away);
        prefs.remember(&dir.path().join("gone"));
        prefs.remember(&workspace);
        prefs.remember(&workspace);
        prefs.save(&file).unwrap();
        let back = Prefs::load(&file);
        assert_eq!((back.theme, back.language), (2, 1));
        assert_eq!(back.recent.iter().map(|r| &r.path).collect::<Vec<_>>(), [&workspace, &away]);

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            prefs.remember(Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff")));
            prefs.save(&file).unwrap();
        }
        std::fs::write(&file, "{").unwrap();
        assert_eq!(Prefs::load(&file), Prefs::default());
        assert_eq!(std::fs::read(file.with_extension("bad")).unwrap(), b"{");
    }
}
