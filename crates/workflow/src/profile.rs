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
pub const OWN_CARDS: u8 = cards::FIRST_OWN;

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
            let entries_of = |rules: Vec<ImportRule>| -> Vec<RuleEntry> {
                rules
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
                    .collect()
            };
            profile.global_rules = entries_of(tx.import_rules(None)?);
            let mut entries = Vec::new();
            for b in tx.bank_profiles()? {
                let rules = entries_of(tx.import_rules(Some(b.id))?);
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
        if !e.columns.in_reach() {
            return Err(Error::Profile(folio_export::Error::Damaged));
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
                let own = e.card.card >= OWN_CARDS || cards::is_old_own(&e.card);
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
        let rule = |r: &RuleEntry, bank_profile_id, position| ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id,
            position,
            field: r.field,
            operator: r.operator,
            pattern: r.pattern.trim().to_owned(),
            description: r.description.clone(),
            category_id: r.category.as_deref().and_then(find),
            transfer_account_id: None,
            kind: r.kind.filter(|k| *k != folio_core::EntryKind::Transfer),
        };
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
                let rules: Vec<ImportRule> =
                    e.rules.iter().filter(|r| !r.pattern.trim().is_empty()).zip(0..).map(|(r, at)| rule(r, Some(b.id), at)).collect();
                added.push(b.id);
                tx.save_bank_profile(&b)?;
                tx.replace_import_rules(Some(b.id), &rules)?;
            }
            // Global rules have no name: one that compares the same is taken already.
            let mut global = tx.import_rules(None)?;
            let before = global.len();
            for r in profile.global_rules.iter().filter(|r| !r.pattern.trim().is_empty()) {
                let taken =
                    global.iter().any(|g| (g.field, g.operator, g.kind) == (r.field, r.operator, r.kind) && same(&g.pattern, &r.pattern));
                if !taken {
                    let next = global.iter().map(|g| g.position + 1).max().unwrap_or(0);
                    global.push(rule(r, None, next));
                }
            }
            if global.len() > before {
                tx.replace_import_rules(None, &global)?;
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

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Color, Columns, Currency, RuleField, RuleOperator};
    use std::assert_matches;

    use super::*;
    use crate::entry::tests::Mem;
    use crate::{bank_profiles, create_account, create_category, global_rules, save_bank_profile, save_global_rules};

    const ALL: Parts = Parts { categories: true, bank_profiles: true, overview: true };

    #[test]
    fn cards_travel_without_accounts_and_keep_a_set_up_overview() {
        let mut a = Mem::default();
        let food = create_category(&mut a, "Food", None, Default::default()).unwrap();
        let account = Uuid::now_v7();
        let own = |card, name: &str| Card { card, name: name.into(), by_category: true, picked: vec![food], ..Card::default() };
        let spending = Card { card: 5, accounts_off: vec![account], categories_off: vec![food], ..Card::default() };
        let giro = Card { card: 10, name: "Giro".into(), picked: vec![account], ..Card::default() };
        let gone = Card { removed: true, ..own(9, "Gone") };
        let text = cards::encode(&[own(8, "Food"), spending, gone, giro]).unwrap();
        a.settings.insert(KEY.into(), text);
        let exported = export_app_profile(&mut a, ALL).unwrap();
        assert!(!format!("{exported:?}").contains(&format!("{account:?}")), "no account leaves the workspace");

        let read = |m: &Mem| cards::decode(m.settings.get(KEY).unwrap());
        let mut fresh = Mem::default();
        import_app_profile(&mut fresh, &exported, ALL).unwrap();
        let new_food = fresh.categories[0].id;
        let got = read(&fresh);
        assert_eq!(got.iter().map(|c| c.card).collect::<Vec<_>>(), [9, 5, 10], "the order stays, own cards are numbered anew");
        assert_eq!((&got[0].picked, &got[1].categories_off), (&vec![new_food], &vec![new_food]));
        assert!(got[1].accounts_off.is_empty() && got[2].picked.is_empty());

        // A set-up overview keeps its arrangement and only gets the cards it does not have.
        let mut set_up = Mem::default();
        let mine = Card { card: 12, name: "food".into(), ..Card::default() };
        set_up.settings.insert(KEY.into(), cards::encode(std::slice::from_ref(&mine)).unwrap());
        import_app_profile(&mut set_up, &exported, ALL).unwrap();
        let got = read(&set_up);
        assert_eq!(got.iter().map(|c| (c.card, c.name.as_str())).collect::<Vec<_>>(), [(12, "food"), (13, "Giro")]);
    }

    #[test]
    fn profile_moves_setup_between_workspaces_and_never_overwrites() {
        let mut a = Mem::default();
        create_account(&mut a, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let green: Color = "#16A34A".parse().unwrap();
        let food = create_category(&mut a, "Lebensmittel", None, (Some(green), Some("cart".into()))).unwrap();
        let bakery = create_category(&mut a, "Bäckerei", Some(food), Default::default()).unwrap();
        let bank = BankProfile {
            columns: Columns { date: 0, amount: 4, description: vec![3], counterparty: vec![], ..Columns::default() },
            global_rules: false,
            ..BankProfile::new("Bank 1")
        };
        let rule = ImportRule {
            id: Uuid::now_v7(),
            bank_profile_id: Some(bank.id),
            position: 0,
            field: RuleField::Description,
            operator: RuleOperator::Contains,
            pattern: "bäcker".into(),
            description: None,
            category_id: Some(bakery),
            transfer_account_id: None,
            kind: None,
        };
        let income = ImportRule { id: Uuid::now_v7(), pattern: "gehalt".into(), kind: Some(folio_core::EntryKind::Income), ..rule.clone() };
        let transfer =
            ImportRule { id: Uuid::now_v7(), pattern: "sparen".into(), transfer_account_id: Some(Uuid::now_v7()), ..rule.clone() };
        let global = ImportRule { id: Uuid::now_v7(), bank_profile_id: None, pattern: "nordmarkt".into(), ..rule.clone() };
        save_global_rules(&mut a, vec![global]).unwrap();
        save_bank_profile(&mut a, bank, vec![rule, income, transfer]).unwrap();
        let exported = export_app_profile(&mut a, ALL).unwrap();
        assert!(export_app_profile(&mut a, Parts::default()).unwrap().categories.is_none());

        // The target already has "lebensmittel" (other case) and a profile named like the export.
        let mut b = Mem::default();
        let own = create_category(&mut b, "lebensmittel", None, Default::default()).unwrap();
        save_bank_profile(&mut b, BankProfile::new("Andere"), Vec::new()).unwrap();
        import_app_profile(&mut b, &exported, ALL).unwrap();
        assert_eq!(b.categories.len(), 2, "existing top kept, sub-category added");
        assert_eq!(b.categories.iter().find(|c| c.id == own).unwrap().color, None, "existing stays unchanged");
        let profiles = bank_profiles(&mut b).unwrap();
        let imported = profiles.iter().find(|(p, _)| p.name == "Bank 1").unwrap();
        assert_eq!(imported.0.columns.amount, 4);
        assert!(!imported.0.global_rules, "the switch for the global rules travels");
        let new_bakery = b.categories.iter().find(|c| c.name == "Bäckerei").unwrap().id;
        assert_eq!(imported.1[0].category_id, Some(new_bakery), "rule follows its category by name");
        assert_eq!(imported.1.len(), 2, "the transfer rule stays at home");
        assert_eq!(imported.1[1].kind, Some(folio_core::EntryKind::Income));
        assert!(b.accounts.is_empty() && b.entries.is_empty(), "no accounts, no entries");
        let global = global_rules(&mut b).unwrap();
        assert_eq!((global[0].pattern.as_str(), global[0].category_id), ("nordmarkt", Some(new_bakery)));

        import_app_profile(&mut b, &exported, ALL).unwrap();
        assert_eq!((b.categories.len(), bank_profiles(&mut b).unwrap().len()), (2, 2), "importing twice adds nothing");
        assert_eq!(global_rules(&mut b).unwrap().len(), 1);

        let mut only_categories = Mem::default();
        import_app_profile(&mut only_categories, &exported, Parts { categories: true, bank_profiles: false, overview: false }).unwrap();
        assert!(only_categories.profiles.is_empty() && only_categories.categories.len() == 2);
        assert!(only_categories.categories.iter().any(|c| c.icon.as_deref() == Some("cart")), "the icon travels");

        let mut bad = exported.clone();
        bad.bank_profiles.as_mut().unwrap()[0].date_format = "whenever".into();
        let mut c = Mem::default();
        assert_matches!(import_app_profile(&mut c, &bad, ALL), Err(Error::DateFormat(_)));
        bad.bank_profiles.as_mut().unwrap()[0] =
            BankProfileEntry { encoding: "klingon".into(), ..exported.bank_profiles.clone().unwrap()[0].clone() };
        assert!(import_app_profile(&mut c, &bad, ALL).is_err());
        bad.bank_profiles.as_mut().unwrap()[0] = exported.bank_profiles.clone().unwrap()[0].clone();
        bad.bank_profiles.as_mut().unwrap()[0].columns.date = 1_000_000_000;
        assert_matches!(import_app_profile(&mut c, &bad, ALL), Err(Error::Profile(_)));
        assert!(c.categories.is_empty(), "a rejected profile writes nothing");
    }
}
