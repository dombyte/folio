// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! App profile: the shareable setup of a workspace as plain JSON, never
//! encrypted and never with entries, accounts or paths. Each part is optional: categories, bank
//! profiles with rules, overview cards, app settings. Rules and cards name their categories by
//! path, not by id, so a profile fits any workspace.

use std::io::Read;
use std::path::Path;

use folio_core::{Color, Columns, EntryKind, RuleField, RuleOperator};
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::cards::Card;

const FORMAT: &str = "folio-app-profile";
/// 2 since card 8 is a standard card: Folio 0.1.0 would take it for one of the user's own.
const VERSION: u32 = 2;
/// Real profiles are a few KB; anything far larger is not one.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppProfile {
    format: String,
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<CategoryEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank_profiles: Option<Vec<BankProfileEntry>>,
    /// The rules for every bank profile; part of the bank profiles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_rules: Vec<RuleEntry>,
    /// The overview's cards in their order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<Vec<CardEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
}

impl Default for AppProfile {
    fn default() -> Self {
        Self {
            format: FORMAT.into(),
            version: VERSION,
            categories: None,
            bank_profiles: None,
            global_rules: Vec::new(),
            overview: None,
            settings: None,
        }
    }
}

/// A card without the ids of its workspace: no accounts, categories by path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardEntry {
    #[serde(flatten)]
    pub card: Card,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counted: Vec<Vec<String>>,
}

/// A top-level category with its sub-categories (two levels).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryEntry {
    pub name: String,
    #[serde(default)]
    pub color: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub children: Vec<ChildEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildEntry {
    pub name: String,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankProfileEntry {
    pub name: String,
    pub delimiter: char,
    pub encoding: String,
    pub decimal_separator: char,
    pub date_format: String,
    pub header_lines: u32,
    pub columns: Columns,
    /// Whether the rules for every profile apply too.
    #[serde(default = "yes")]
    pub global_rules: bool,
    #[serde(default)]
    pub rules: Vec<RuleEntry>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleEntry {
    pub field: RuleField,
    pub operator: RuleOperator,
    pub pattern: String,
    #[serde(default)]
    pub description: Option<String>,
    /// `[top]` or `[top, sub]`.
    #[serde(default)]
    pub category: Option<Vec<String>>,
    /// Income or expense whatever the file says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<EntryKind>,
}

/// App preferences; the app reads and applies them, the workspace never stores them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub date_format: Option<String>,
}

/// Writes `profile` as readable JSON, atomically.
pub fn write_app_profile(path: &Path, profile: &AppProfile) -> Result<(), Error> {
    let json = serde_json::to_vec_pretty(profile).map_err(Error::Json)?;
    folio_fs::write_atomic(path, &json).map_err(Error::Io)
}

/// Reads a profile file; rejects other formats, newer versions and oversized files.
pub fn read_app_profile(path: &Path) -> Result<AppProfile, Error> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes)).map_err(Error::Io)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::Damaged);
    }
    let profile: AppProfile = serde_json::from_slice(&bytes).map_err(Error::Json)?;
    if profile.format != FORMAT || !(1..=VERSION).contains(&profile.version) {
        return Err(Error::Damaged);
    }
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn roundtrip_and_rejects_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        let profile = AppProfile {
            categories: Some(vec![CategoryEntry {
                name: "Wohnen".into(),
                color: Some("#16A34A".parse().unwrap()),
                icon: Some("cart".into()),
                archived: false,
                children: vec![ChildEntry { name: "Miete".into(), archived: true }],
            }]),
            settings: Some(Settings { theme: Some("dark".into()), ..Settings::default() }),
            ..AppProfile::default()
        };
        write_app_profile(&path, &profile).unwrap();
        assert_eq!(read_app_profile(&path).unwrap(), profile);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("bank_profiles"), "absent parts are left out");

        // One of an earlier version is still read.
        std::fs::write(&path, br#"{"format":"folio-app-profile","version":1}"#).unwrap();
        assert!(read_app_profile(&path).is_ok());
        std::fs::write(&path, br#"{"format":"folio-app-profile","version":3}"#).unwrap();
        assert_matches!(read_app_profile(&path), Err(Error::Damaged));
        std::fs::write(&path, br#"{"format":"other","version":1}"#).unwrap();
        assert_matches!(read_app_profile(&path), Err(Error::Damaged));
        std::fs::write(&path, b"[]").unwrap();
        assert_matches!(read_app_profile(&path), Err(Error::Json(_)));
    }

    #[test]
    fn a_missing_switch_is_on_and_a_newer_file_is_refused() {
        let entry: BankProfileEntry = serde_json::from_str(r#"{"name":"x","delimiter":";","encoding":"UTF-8",
            "decimal_separator":",","date_format":"d","header_lines":1,"columns":{"date":0,"amount":1,"description":[2],"counterparty":[],"counterparty_iban":[],"bank_category":[],"reference":[],"balance":[]}}"#).unwrap_or_else(|e| panic!("{e}"));
        assert!(entry.global_rules);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.json");
        let newer = AppProfile { version: VERSION + 1, ..AppProfile::default() };
        write_app_profile(&file, &newer).unwrap();
        assert!(matches!(read_app_profile(&file), Err(Error::Damaged)));
        assert!(!Error::Damaged.to_string().is_empty() && !Error::TooLarge.to_string().is_empty());
    }
}
