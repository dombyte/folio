// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! App profile use cases: export the chosen parts of a workspace's setup, and
//! import them by merging by name. Nothing existing is changed or removed: categories and bank
//! profiles whose name is taken stay as they are.

use std::path::Path;

use folio_core::ports::{CategoryRepository, ImportRepository, SettingRepository, UnitOfWork};
use folio_core::{BankProfile, Category, DATE_FORMATS, ImportRule};
use folio_export::cards::{self, Card};
use folio_export::profile::{AppProfile, BankProfileEntry, CardEntry, CategoryEntry, ChildEntry, RuleEntry};
use uuid::Uuid;

use crate::overview::KEY;
use crate::{Error, Result};

/// Which workspace parts an export or import covers. Settings are the app's own business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Parts {
    pub categories: bool,
    pub bank_profiles: bool,
    pub overview: bool,
}

/// The first number of the cards the user adds; those below are the standard ones.
pub const OWN_CARDS: u8 = 8;

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The chosen parts as an [`AppProfile`] without settings.
pub fn export_app_profile<U: UnitOfWork>(uow: &mut U, parts: Parts) -> Result<AppProfile> {
    uow.transaction(|tx| {
        let all = tx.categories()?;
        let path = |id: Option<Uuid>| -> Option<Vec<String>> {
            let c = all.iter().find(|c| Some(c.id) == id)?;
            Some(match c.parent_id.and_then(|p| all.iter().find(|x| x.id == p)) {
                Some(parent) => vec![parent.name.clone(), c.name.clone()],
                None => vec![c.name.clone()],
            })
        };
        let mut profile = AppProfile::default();
        if parts.overview {
            let kept = cards::decode(&tx.read_setting(KEY)?.unwrap_or_default());
            let paths = |ids: &[Uuid]| ids.iter().filter_map(|id| path(Some(*id))).collect();
            let entries: Vec<CardEntry> = kept
                .into_iter()
                .filter(|c| !c.removed)
                .map(|c| CardEntry {
                    left_out: paths(&c.categories_off),
                    counted: if c.by_category { paths(&c.picked) } else { Vec::new() },
                    // Accounts stay at home.
                    card: Card { accounts_off: Vec::new(), categories_off: Vec::new(), picked: Vec::new(), ..c },
                })
                .collect();
            // The standard arrangement is no part to hand on.
            profile.overview = (!entries.is_empty()).then_some(entries);
        }
        if parts.categories {
            profile.categories = Some(
                all.iter()
                    .filter(|c| c.parent_id.is_none())
                    .map(|top| CategoryEntry {
                        name: top.name.clone(),
                        color: top.color,
                        icon: top.icon.clone(),
                        archived: top.archived,
                        children: all
                            .iter()
                            .filter(|c| c.parent_id == Some(top.id))
                            .map(|c| ChildEntry { name: c.name.clone(), archived: c.archived })
                            .collect(),
                    })
                    .collect(),
            );
        }
        if parts.bank_profiles {
            let mut entries = Vec::new();
            for b in tx.bank_profiles()? {
                let rules = tx
                    .import_rules(Some(b.id))?
                    .into_iter()
                    // A transfer rule names an account, which no profile carries; without it, it would only swallow rows.
                    .filter(|r| r.transfer_account_id.is_none())
                    .map(|r| RuleEntry {
                        field: r.field,
                        operator: r.operator,
                        pattern: r.pattern,
                        description: r.description,
                        category: path(r.category_id),
                        kind: r.kind,
                    })
                    .collect();
                entries.push(BankProfileEntry {
                    name: b.name,
                    delimiter: b.delimiter,
                    encoding: b.encoding,
                    decimal_separator: b.decimal_separator,
                    date_format: b.date_format,
                    header_lines: b.header_lines,
                    columns: b.columns,
                    global_rules: b.global_rules,
                    rules,
                });
            }
            profile.bank_profiles = Some(entries);
        }
        Ok(profile)
    })
}

/// Merges the chosen parts in one transaction: missing categories, profiles and own cards are added,
/// taken names are skipped; the arrangement of the cards is only taken where there is none. A rule or
/// card whose category does not exist after the merge goes without it.
pub fn import_app_profile<U: UnitOfWork>(uow: &mut U, profile: &AppProfile, parts: Parts) -> Result<Vec<Uuid>> {
    let probe = |e: &BankProfileEntry| -> Result<()> {
        if !DATE_FORMATS.contains(&e.date_format.as_str()) {
            return Err(Error::DateFormat(e.date_format.clone()));
        }
        crate::read_records(&[], &BankProfile { encoding: e.encoding.clone(), ..BankProfile::new("") }).map(drop)
    };
    if parts.bank_profiles {
        profile.bank_profiles.iter().flatten().try_for_each(probe)?;
    }
    uow.transaction(|tx| {
        // The categories and bank profiles it added.
        let mut added = Vec::new();
        if parts.categories {
            for entry in profile.categories.iter().flatten() {
                let existing = tx.categories()?.into_iter().find(|c| c.parent_id.is_none() && same(&c.name, &entry.name));
                let top = match existing {
                    Some(c) => c,
                    None => {
                        let c = Category {
                            archived: entry.archived,
                            icon: entry.icon.clone(),
                            ..Category::new(&entry.name, None, entry.color)?
                        };
                        tx.insert_category(&c)?;
                        added.push(c.id);
                        c
                    }
                };
                for child in &entry.children {
                    let taken = tx.categories()?.iter().any(|c| c.parent_id == Some(top.id) && same(&c.name, &child.name));
                    if !taken {
                        // Built from an active parent so the domain check passes, then archived as exported.
                        let c = Category::new(&child.name, Some(&Category { archived: false, ..top.clone() }), None)?;
                        added.push(c.id);
                        tx.insert_category(&Category { archived: child.archived || top.archived, ..c })?;
                    }
                }
            }
        }
        let all = tx.categories()?;
        let find = |path: &[String]| -> Option<Uuid> {
            let first = path.first()?;
            let top = all.iter().find(|c| c.parent_id.is_none() && same(&c.name, first))?;
            match path.get(1) {
                Some(sub) => all.iter().find(|c| c.parent_id == Some(top.id) && same(&c.name, sub)).map(|c| c.id),
                None => Some(top.id),
            }
        };
        if parts.overview
            && let Some(entries) = &profile.overview
        {
            let ids = |paths: &[Vec<String>]| paths.iter().filter_map(|p| find(p)).collect::<Vec<_>>();
            let mut kept = cards::decode(&tx.read_setting(KEY)?.unwrap_or_default());
            let arranged = !kept.is_empty();
            for e in entries {
                let own = e.card.card >= OWN_CARDS;
                if arranged && (!own || kept.iter().any(|c| !c.removed && c.card >= OWN_CARDS && same(&c.name, &e.card.name))) {
                    continue;
                }
                let mut card = Card {
                    accounts_off: Vec::new(),
                    categories_off: ids(&e.left_out),
                    picked: ids(&e.counted),
                    removed: false,
                    ..e.card.clone()
                };
                if own {
                    let most = kept.iter().map(|c| c.card).max().unwrap_or(0).max(OWN_CARDS - 1);
                    let Some(next) = most.checked_add(1) else { continue };
                    card.card = next;
                }
                kept.push(card);
            }
            let text = cards::encode(&kept).map_err(Error::Export)?;
            tx.write_setting(KEY, &text)?;
        }
        if parts.bank_profiles {
            let taken: Vec<String> = tx.bank_profiles()?.into_iter().map(|b| b.name).collect();
            for e in profile.bank_profiles.iter().flatten() {
                if e.name.trim().is_empty() {
                    return Err(folio_core::DomainError::EmptyName.into());
                }
                if taken.iter().any(|n| same(n, &e.name)) {
                    continue;
                }
                let b = BankProfile {
                    delimiter: e.delimiter,
                    encoding: e.encoding.clone(),
                    decimal_separator: e.decimal_separator,
                    date_format: e.date_format.clone(),
                    header_lines: e.header_lines,
                    columns: e.columns.clone(),
                    global_rules: e.global_rules,
                    ..BankProfile::new(e.name.trim())
                };
                let rules: Vec<ImportRule> = e
                    .rules
                    .iter()
                    .filter(|r| !r.pattern.trim().is_empty())
                    .zip(0..)
                    .map(|(r, position)| ImportRule {
                        id: Uuid::now_v7(),
                        bank_profile_id: Some(b.id),
                        position,
                        field: r.field,
                        operator: r.operator,
                        pattern: r.pattern.trim().to_owned(),
                        description: r.description.clone(),
                        category_id: r.category.as_deref().and_then(find),
                        transfer_account_id: None,
                        kind: r.kind.filter(|k| *k != folio_core::EntryKind::Transfer),
                    })
                    .collect();
                added.push(b.id);
                tx.save_bank_profile(&b)?;
                tx.replace_import_rules(Some(b.id), &rules)?;
            }
        }
        Ok(added)
    })
}

/// Writes the profile file atomically.
pub fn write_app_profile(path: &Path, profile: &AppProfile) -> Result<()> {
    folio_export::profile::write_app_profile(path, profile).map_err(Error::Profile)
}

/// Reads a profile file (trust boundary: size, format and version are checked).
pub fn read_app_profile(path: &Path) -> Result<AppProfile> {
    folio_export::profile::read_app_profile(path).map_err(Error::Profile)
}
