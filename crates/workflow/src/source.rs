// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! A new workspace from elsewhere: a plain ZIP export or a backup folder. The source is not changed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use folio_core::ports::{
    AccountRepository, AttachmentRepository, BudgetRepository, CategoryRepository, EntryRepository, GoalRepository, ImportRepository,
    RateRepository, RecurringRepository, SettingRepository, UnitOfWork, ValuationRepository,
};
use folio_core::{Attachment, DomainError, Entry};
use folio_export::archive::{self, WorkspaceData};
use folio_storage::version;
use folio_storage::{Db, Layout, backup, blob};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::export::{LOCAL_SETTINGS, export_error, workspace_data};
use crate::worth::yearly_rate;
use crate::{Error, MAX_ATTACHMENT_BYTES, Result, Workspace};

/// What kind of source a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// The plain ZIP export.
    Plain,
    /// The folder of one workspace at a backup location.
    Backup,
}

/// What the check step shows. Counts are 0 where a backup does not tell before it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub kind: SourceKind,
    /// UTC, RFC 3339.
    pub created_at: String,
    pub accounts: usize,
    pub entries: usize,
    pub categories: usize,
    pub attachments: usize,
    /// Attachments that were already missing or damaged when a plain export was made.
    pub missing_attachments: usize,
}

fn refused(part: &'static str) -> Error {
    Error::Invalid(part)
}

fn kind_of(source: &Path) -> Result<SourceKind> {
    Ok(if source.is_dir() { SourceKind::Backup } else { SourceKind::Plain })
}

/// The check step: opens the source and verifies it.
pub fn check_source(source: &Path) -> Result<SourceInfo> {
    let kind = kind_of(source)?;
    let mut info =
        SourceInfo { kind, created_at: String::new(), accounts: 0, entries: 0, categories: 0, attachments: 0, missing_attachments: 0 };
    match kind {
        SourceKind::Plain => {
            let checked = archive::read_export(source, MAX_ATTACHMENT_BYTES).map_err(export_error)?;
            validate(&checked.data)?;
            let d = &checked.data;
            info = SourceInfo {
                created_at: checked.manifest.created_at.clone(),
                accounts: d.accounts.len(),
                entries: d.entries.len(),
                categories: d.categories.len(),
                attachments: d.attachments.len(),
                missing_attachments: checked.manifest.missing_attachments.len(),
                ..info
            };
        }
        SourceKind::Backup => {
            let all = backup::snapshots(source)?;
            if all.is_empty() {
                return Err(refused("no backup in this folder"));
            }
            let newest = all.into_iter().find(|s| version::verify_version(&s.path).is_ok()).ok_or(Error::NoValidVersion)?;
            info.created_at = OffsetDateTime::from(newest.created).format(&Rfc3339).unwrap_or_default();
            info.attachments = blob::list(&Layout::new(source))?.len();
        }
    }
    Ok(info)
}

/// The data comes from a file: beyond the database constraints, the entry rules must hold.
fn validate(d: &WorkspaceData) -> Result<()> {
    let bad = refused;
    let accounts: HashMap<_, _> = d.accounts.iter().map(|a| (a.id, a)).collect();
    let entries: HashMap<_, _> = d.entries.iter().map(|b| (b.id, b)).collect();
    let category = |id| d.categories.iter().any(|c| c.id == id);
    if !d.bank_profiles.iter().all(|p| p.columns.in_reach()) {
        return Err(bad("a bank profile names a column no file has"));
    }
    for a in &d.accounts {
        if a.name.trim().is_empty() {
            return Err(DomainError::EmptyName.into());
        }
        folio_core::check_amount(a.opening_balance_cents)?;
        yearly_rate(a.kind, a.yearly_rate_bp)?;
    }
    let mut days = std::collections::HashSet::new();
    for v in &d.valuations {
        folio_core::Valuation::new(v.account_id, v.date, v.value_cents)?;
        if !accounts.contains_key(&v.account_id) || !days.insert((v.account_id, v.date)) {
            return Err(bad("value"));
        }
    }
    let mut days = std::collections::HashSet::new();
    for r in &d.rates {
        r.check()?;
        if !days.insert((r.currency, r.date)) {
            return Err(bad("rate"));
        }
    }
    // The same rules as for attaching a file; the name itself is cleaned on import.
    for r in &d.attachments {
        if crate::attachment_type(&r.file_name, r.size).ok() != Some(r.mime.as_str()) {
            return Err(bad("attachment"));
        }
    }
    for c in &d.categories {
        if c.name.trim().is_empty() {
            return Err(DomainError::EmptyName.into());
        }
        let parent = c.parent_id.map(|p| d.categories.iter().find(|x| x.id == p).ok_or_else(|| bad("category parent")));
        if parent.transpose()?.is_some_and(|p| p.parent_id.is_some()) {
            return Err(DomainError::CategoryTooDeep.into());
        }
    }
    for b in &d.budgets {
        folio_core::check_amount(b.amount_cents)?;
        if !category(b.category_id) || b.amount_cents < 0 || b.valid_from.day() != 1 {
            return Err(bad("budget"));
        }
    }
    for g in &d.goals {
        let known = match g.source {
            folio_core::GoalSource::Account(id) => accounts.contains_key(&id),
            folio_core::GoalSource::Category(id) => category(id),
            folio_core::GoalSource::NetWorth => true,
        };
        folio_core::SavingsGoal::new(g.id, &g.name, g.target_cents, g.target_date, g.source, g.start)?;
        if !known {
            return Err(bad("savings goal"));
        }
    }
    for r in &d.recurring {
        r.check()?;
        let currency = |id: &uuid::Uuid| accounts.get(id).map(|a| a.currency);
        let target = r.to_account_id.is_none_or(|to| currency(&to).is_some() && currency(&to) == currency(&r.account_id));
        if !accounts.contains_key(&r.account_id) || !r.category_id.is_none_or(category) || !target {
            return Err(bad("recurring entry"));
        }
    }
    for e in &d.entries {
        e.check()?;
        for (i, l) in e.lines.iter().enumerate() {
            if let Some(id) = l.account_id {
                // Only a transfer's receiving side may hold another currency than the entry's.
                let own = accounts.get(&id).ok_or_else(|| bad("entry without account"))?.currency == e.currency;
                if (!own && i == 0) || (own && l.quantity != l.value) {
                    return Err(DomainError::CurrencyMismatch.into());
                }
            } else if !l.category_id.is_none_or(category) {
                return Err(bad("entry category"));
            }
        }
        let related = |id: Option<uuid::Uuid>| -> Result<Option<&Entry>> {
            let Some(id) = id else { return Ok(None) };
            let other = entries.get(&id).copied().filter(|o| o.thread == e.thread);
            other.map(Some).ok_or_else(|| bad("version without its original"))
        };
        related(e.replaces)?;
        if let Some(original) = related(e.cancels)? {
            let back = |e: &Entry| e.lines.iter().map(|l| (l.account_id, l.value, l.quantity)).collect::<Vec<_>>();
            if back(original) != e.lines.iter().map(|l| (l.account_id, -l.value, -l.quantity)).collect::<Vec<_>>() {
                return Err(bad("reversal"));
            }
        }
    }
    Ok(())
}

/// A folder next to `root` that goes again when dropped (unless it was renamed away).
struct Temp(PathBuf);

impl Temp {
    fn new(root: &Path, suffix: &str) -> Result<Self> {
        let mut path = root.as_os_str().to_owned();
        path.push(suffix);
        let path = PathBuf::from(path);
        std::fs::create_dir(&path).map_err(|_| Error::AlreadyExists(path.clone()))?;
        folio_storage::private(&path, 0o700);
        Ok(Self(path))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Held while an import into `root` runs. A lock file that was already there says the last one was
/// killed, so its half-made folders go.
struct Running {
    path: PathBuf,
    lock: std::fs::File,
}

impl Running {
    fn new(root: &Path) -> Result<Self> {
        let beside = |suffix: &str| {
            let mut path = root.as_os_str().to_owned();
            path.push(suffix);
            PathBuf::from(path)
        };
        let path = beside(".import-lock");
        let left = path.exists();
        let lock = std::fs::File::create(&path)?;
        lock.try_lock().map_err(|_| Error::AlreadyOpen)?;
        if left {
            for suffix in [".source", ".importing"] {
                let dir = beside(suffix);
                if folio_storage::is_real_dir(&dir) {
                    std::fs::remove_dir_all(dir)?;
                }
            }
        }
        Ok(Self { path, lock })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // By hand, as for the workspace: a child being started holds a copy of the handle.
        let _ = self.lock.unlock();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The data, the attachment contents, and whether a newer snapshot of a backup had to be passed
/// over.
type Read<'a> = (WorkspaceData, Box<dyn FnMut(&Attachment) -> Option<Vec<u8>> + 'a>, bool);

/// What an import made, and what it could not bring along.
#[derive(Debug)]
pub struct Imported {
    /// Attachments the source names but no longer holds intact.
    pub lost_attachments: usize,
    /// The newest backup is damaged; an older one was taken.
    pub older_backup: bool,
}

/// Reads the newest good snapshot of a backup folder, taken into `staging`.
fn read_backup(source: &Path, staging: &Path) -> Result<Read<'static>> {
    let unpacked = Layout::new(staging);
    // Opening an older database writes a version before it migrates.
    unpacked.create_dirs()?;
    let folder = Layout::new(source);
    folio_storage::check_links(&folder)?;
    let newest = backup::snapshots(source)?.into_iter().enumerate().find(|(_, s)| version::verify_version(&s.path).is_ok());
    let (skipped, newest) = newest.ok_or(Error::NoValidVersion)?;
    std::fs::copy(newest.path, unpacked.db())?;
    // The copy takes the snapshot's mode, which the drive may have changed.
    folio_storage::private(&unpacked.db(), 0o600);
    // Before anything runs the file's SQL: only Folio's own tables, indexes and triggers.
    version::verify_schema(&unpacked.db())?;
    let data = workspace_data(&mut Db::open(&unpacked)?)?;
    let read = move |r: &Attachment| blob::get(&folder, &r.blob).ok();
    Ok((data, Box::new(read), skipped > 0))
}

/// Makes a new workspace at `root` (absent or empty) from `source`, with the same ids. On any error
/// nothing is left behind.
pub fn import_workspace(source: &Path, root: &Path) -> Result<Imported> {
    crate::workspace::refuse_occupied(root)?;
    let kind = kind_of(source)?;
    let _running = Running::new(root)?;
    let mut checked;
    let staging;
    let (mut data, mut content, older_backup): Read<'_> = if kind == SourceKind::Plain {
        checked = archive::read_export(source, MAX_ATTACHMENT_BYTES).map_err(export_error)?;
        let data = std::mem::take(&mut checked.data);
        (data, Box::new(|r: &Attachment| checked.attachment(r).ok().flatten()), false)
    } else {
        staging = Temp::new(root, ".source")?;
        read_backup(source, &staging.0)?
    };
    validate(&data)?;

    let new = Temp::new(root, ".importing")?;
    let mut workspace: Workspace = crate::create_workspace(&new.0)?;
    // A blob that was lost stays lost; its row stays.
    let mut lost_attachments = 0;
    for r in &mut data.attachments {
        r.file_name = crate::plain_name(&r.file_name);
        match content(r) {
            Some(plain) => r.blob = blob::put(&workspace.layout, &plain)?,
            None => lost_attachments += 1,
        }
    }
    workspace.transaction(|tx| -> Result<()> {
        for p in &data.bank_profiles {
            tx.save_bank_profile(p)?;
        }
        for c in &data.categories {
            tx.insert_category(c)?;
        }
        for b in &data.budgets {
            tx.save_budget(b)?;
        }
        for a in &data.accounts {
            tx.insert_account(a)?;
        }
        for v in &data.valuations {
            tx.save_valuation(v)?;
        }
        for r in &data.rates {
            tx.save_rate(r)?;
        }
        for g in &data.goals {
            tx.save_goal(g)?;
        }
        for r in &data.recurring {
            tx.save_recurring(r)?;
        }
        // After the accounts: a transfer rule points to one. `None` are the global rules.
        for owner in data.bank_profiles.iter().map(|p| Some(p.id)).chain([None]) {
            let rules: Vec<_> = data.import_rules.iter().filter(|r| r.bank_profile_id == owner).cloned().collect();
            tx.replace_import_rules(owner, &rules)?;
        }
        for run in &data.import_runs {
            tx.insert_import_run(run)?;
        }
        for b in &data.entries {
            tx.insert_entry(b)?;
        }
        for r in &data.attachments {
            tx.insert_attachment(r)?;
        }
        // Never from a file: it would pick where the new workspace backs itself up.
        for (key, value) in data.settings.iter().filter(|(k, _)| !LOCAL_SETTINGS.contains(&k.as_str())) {
            tx.write_setting(key, value)?;
        }
        Ok(())
    })?;
    drop(workspace);
    if root.exists() {
        std::fs::remove_dir(root)?;
    }
    std::fs::rename(&new.0, root)?;
    Ok(Imported { lost_attachments, older_backup })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use folio_core::{AccountKind, Currency, EntryDraft, EntryKind, TransferDraft};
    use time::macros::date;

    use super::*;
    use crate::export::workspace_data;
    use crate::testing::{create_entry, create_transfer, create_with, edit_entry};
    use crate::{
        account_balances, cancel_entry, check_workspace, create_account, create_category, create_workspace, export_workspace,
        load_workspace, open_workspace, save_backup, set_backup_mirror,
    };

    const STYLE: archive::CsvStyle = archive::CsvStyle {
        delimiter: b';',
        decimal: ',',
        headers: ["date", "account", "kind", "amount", "currency", "description", "category", "counterparty", "iban", "id", "cancels"],
        kinds: ["income", "expense", "transfer"],
    };

    /// A workspace with something of every kind.
    fn filled(root: &Path) -> Workspace {
        let mut v = create_workspace(root).unwrap();
        let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 10_000, None).unwrap();
        let spar = create_account(&mut v, "Spar", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let food = create_category(&mut v, "Essen", None, Default::default()).unwrap();
        let bakery = create_category(&mut v, "Bäcker", Some(food), Default::default()).unwrap();
        let draft = |amount_cents| EntryDraft {
            splits: Vec::new(),
            account_id: giro,
            date: date!(2026 - 11 - 02),
            kind: EntryKind::Expense,
            amount_cents,
            description: "Brot".into(),
            category_id: Some(bakery),
            counterparty: None,
            counterparty_iban: None,
        };
        let bread = create_entry(&mut v, draft(450)).unwrap();
        edit_entry(&mut v, bread, draft(500)).unwrap();
        let coffee = create_with(&mut v, draft(300), "anhang.pdf", b"%PDF attachment").unwrap();
        cancel_entry(&mut v, coffee).unwrap();
        let transfer = TransferDraft {
            from_account_id: giro,
            to_account_id: spar,
            date: date!(2026 - 11 - 03),
            amount_cents: 2000,
            received_cents: None,
            description: "Spar".into(),
        };
        create_transfer(&mut v, transfer).unwrap();
        crate::run_command(&mut v, &crate::Command::Budget { category_id: food, month: date!(2026 - 11 - 01), amount_cents: 40_000 })
            .unwrap();
        let goal = folio_core::SavingsGoal::new(
            uuid::Uuid::now_v7(),
            "Puffer",
            300_000,
            None,
            folio_core::GoalSource::Category(food),
            date!(2026 - 01 - 01),
        );
        crate::save_goal(&mut v, goal.unwrap()).unwrap();
        let worth = folio_core::GoalSource::NetWorth;
        let goal = folio_core::SavingsGoal::new(uuid::Uuid::now_v7(), "Million", 100, None, worth, date!(2026 - 01 - 01));
        crate::save_goal(&mut v, goal.unwrap()).unwrap();
        crate::save_recurring(
            &mut v,
            folio_core::Recurring {
                to_account_id: None,
                payee: None,
                note: String::new(),
                id: uuid::Uuid::now_v7(),
                account_id: giro,
                amount_cents: -2990,
                interval: folio_core::Interval::Monthly,
                start: date!(2026 - 01 - 15),
                end: None,
                category_id: Some(food),
                description: "Kiste".into(),
                settled_until: None,
                contract: Some(folio_core::Contract {
                    term_until: date!(2026 - 12 - 31),
                    notice: Some((1, folio_core::NoticeUnit::Month)),
                    renewal_months: Some(12),
                    reminder_days: 14,
                }),
            },
            date!(2026 - 11 - 24),
        )
        .unwrap();
        let car =
            crate::create_valued_account(&mut v, "Auto", AccountKind::Asset, Currency::EUR, 900_000, date!(2026 - 03 - 01), Some(-1500));
        crate::run_command(&mut v, &crate::Command::Values { account_id: car.unwrap(), set: vec![(date!(2026 - 11 - 01), Some(700_000))] })
            .unwrap();
        crate::run_command(
            &mut v,
            &crate::Command::Rate { currency: "USD".parse().unwrap(), date: date!(2026 - 11 - 01), rate: Some((107_060_000, true)) },
        )
        .unwrap();
        v.transaction(|tx| Ok::<_, Error>(tx.write_setting("overview", "cards")?)).unwrap();
        v
    }

    /// The data without what a new workspace names anew.
    fn data_of(v: &mut Workspace) -> WorkspaceData {
        let mut data = workspace_data(v).unwrap();
        for a in &mut data.attachments {
            a.blob.clear();
        }
        data
    }

    #[test]
    fn every_source_makes_a_workspace_with_the_same_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = filled(&dir.path().join("a"));
        let want = data_of(&mut v);
        let balances = account_balances(&mut v).unwrap();
        let zip = dir.path().join("export.zip");
        assert_eq!(export_workspace(&mut v, &zip, &STYLE).unwrap(), 0);
        let usb = dir.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        set_backup_mirror(&mut v, Some(&usb)).unwrap();
        save_backup(&v).unwrap();
        let folder = std::fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path();

        for (i, (source, kind)) in [(&zip, SourceKind::Plain), (&folder, SourceKind::Backup)].into_iter().enumerate() {
            let info = check_source(source).unwrap();
            assert_eq!((info.kind, info.attachments), (kind, 1));
            let root = dir.path().join(format!("new-{i}"));
            import_workspace(source, &root).unwrap();
            let mut new = open_workspace(&root).unwrap();
            load_workspace(&mut new).unwrap();
            assert_eq!(data_of(&mut new), want, "{kind:?}: same ids, same data");
            assert_eq!(account_balances(&mut new).unwrap(), balances);
            assert!(check_workspace(&mut new).unwrap().is_empty(), "the attachment is there");
            assert!(crate::backup_mirror(&new).unwrap().is_none(), "two workspaces never share a backup folder");
        }

        // A taken folder leaves nothing behind.
        assert_matches!(import_workspace(&zip, &dir.path().join("a")), Err(Error::AlreadyExists(_)));

        let mut broken = workspace_data(&mut v).unwrap();
        broken.entries[0].currency = "USD".parse().unwrap();
        assert_matches!(validate(&broken), Err(Error::Domain(DomainError::CurrencyMismatch)));
        let mut orphan = workspace_data(&mut v).unwrap();
        orphan.categories.clear();
        assert!(validate(&orphan).is_err(), "a budget needs its category");
        let mut half = workspace_data(&mut v).unwrap();
        half.entries[0].lines.pop();
        assert_matches!(validate(&half), Err(Error::Domain(DomainError::Unbalanced)));
    }

    #[test]
    fn odd_file_names_and_a_clock_that_was_ahead_still_move() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = create_workspace(&dir.path().join("a")).unwrap();
        let giro = create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let account = v.transaction(|tx| Ok::<_, Error>(tx.accounts()?.remove(0))).unwrap();
        let draft = EntryDraft {
            splits: Vec::new(),
            account_id: giro,
            date: date!(2026 - 11 - 02),
            kind: EntryKind::Expense,
            amount_cents: 100,
            description: "x".into(),
            category_id: None,
            counterparty: None,
            counterparty_iban: None,
        };
        create_with(&mut v, draft.clone(), "a\\b.pdf", b"%PDF").unwrap();
        // Written while the clock was an hour ahead, edited after it was right again.
        let mut ahead = folio_core::ledger::new_entry(&account, None, draft.clone()).unwrap();
        let at = OffsetDateTime::now_utc().unix_timestamp().unsigned_abs() + 3600;
        ahead.id = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, at, 0));
        ahead.thread = ahead.id;
        v.transaction(|tx| Ok::<_, Error>(tx.insert_entry(&ahead)?)).unwrap();
        let new = edit_entry(&mut v, ahead.id, draft).unwrap();

        let zip = dir.path().join("export.zip");
        export_workspace(&mut v, &zip, &STYLE).unwrap();
        import_workspace(&zip, &dir.path().join("b")).unwrap();
        // A name stored before attaching cleaned it is cleaned on import.
        let mut old = workspace_data(&mut v).unwrap();
        assert_eq!(old.attachments[0].file_name, "a_b.pdf");
        old.attachments[0].file_name = "a\\b.pdf".into();
        let crafted = dir.path().join("old.zip");
        archive::write_export(&crafted, &old, &[], &STYLE, "2026-12-16T00:00:00Z", 1, |_| Some(b"%PDF".to_vec())).unwrap();
        import_workspace(&crafted, &dir.path().join("c")).unwrap();
        // The same from a backup folder, with the name stored as it is.
        v.transaction(|tx| {
            let first = tx.attachments()?.remove(0);
            let odd = Attachment { id: uuid::Uuid::now_v7(), file_name: "a\\b.pdf".into(), ..first };
            Ok::<_, Error>(tx.insert_attachment(&odd)?)
        })
        .unwrap();
        let usb = dir.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        set_backup_mirror(&mut v, Some(&usb)).unwrap();
        save_backup(&v).unwrap();
        let folder = std::fs::read_dir(&usb).unwrap().next().unwrap().unwrap().path();
        import_workspace(&folder, &dir.path().join("d")).unwrap();
        let mut d = open_workspace(&dir.path().join("d")).unwrap();
        load_workspace(&mut d).unwrap();
        assert!(workspace_data(&mut d).unwrap().attachments.iter().all(|r| r.file_name == "a_b.pdf"));
        assert_eq!(crate::delete_entry(&mut v, new).unwrap(), 3);
    }

    #[test]
    fn a_crafted_export_cannot_set_where_backups_go() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = filled(&dir.path().join("a"));
        let mut data = workspace_data(&mut v).unwrap();
        data.settings.insert("backup_mirror".into(), dir.path().join("theirs").display().to_string());
        let zip = dir.path().join("crafted.zip");
        archive::write_export(&zip, &data, &[], &STYLE, "2026-12-16T00:00:00Z", 1, |_| None).unwrap();
        import_workspace(&zip, &dir.path().join("b")).unwrap();
        let mut new = open_workspace(&dir.path().join("b")).unwrap();
        load_workspace(&mut new).unwrap();
        assert!(crate::backup_mirror(&new).unwrap().is_none());
    }

    #[test]
    fn every_table_is_exported_or_left_out_on_purpose() {
        // table -> the part of `WorkspaceData` that carries it; `entry_fts*` is rebuilt by triggers.
        let covered = [
            "account",
            "attachment",
            "bank_profile",
            "budget",
            "category",
            "contract",
            "entry",
            "import_rule",
            "import_run",
            "line",
            "rate",
            "recurring",
            "savings_goal",
            "setting",
            "valuation",
        ];
        let dir = tempfile::tempdir().unwrap();
        create_workspace(dir.path()).unwrap();
        let tables = Db::open(&Layout::new(dir.path())).unwrap().tables().unwrap();
        let tables: Vec<_> = tables.iter().filter(|t| !t.starts_with("entry_fts")).map(String::as_str).collect();
        assert_eq!(tables, covered);
    }
}
