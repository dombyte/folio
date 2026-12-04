// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! A new workspace from elsewhere: a plain ZIP export or a backup folder. The source is not changed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use folio_core::ports::{
    AccountRepository, AttachmentRepository, BudgetRepository, CategoryRepository, EntryRepository, GoalRepository, ImportRepository,
    RecurringRepository, SettingRepository, UnitOfWork,
};
use folio_core::{Attachment, DomainError, Entry};
use folio_export::archive::{self, WorkspaceData};
use folio_storage::version;
use folio_storage::{Db, Layout, backup, blob};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::export::{LOCAL_SETTINGS, export_error, workspace_data};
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
            let newest = backup::snapshots(source)?.into_iter().next().ok_or_else(|| refused("no backup in this folder"))?;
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
    for a in &d.accounts {
        if a.name.trim().is_empty() {
            return Err(DomainError::EmptyName.into());
        }
        folio_core::check_amount(a.opening_balance_cents)?;
    }
    // The same rules as for attaching a file; a name is never a path.
    for r in &d.attachments {
        let plain_name = !r.file_name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'));
        if !plain_name || crate::attachment_type(&r.file_name, r.size).ok() != Some(r.mime.as_str()) {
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
        };
        folio_core::SavingsGoal::new(g.id, &g.name, g.target_cents, g.target_date, g.source, g.start)?;
        if !known {
            return Err(bad("savings goal"));
        }
    }
    for r in &d.recurring {
        r.check()?;
        if !accounts.contains_key(&r.account_id) || !r.category_id.is_none_or(category) {
            return Err(bad("recurring entry"));
        }
    }
    for e in &d.entries {
        e.check()?;
        for l in &e.lines {
            if let Some(id) = l.account_id {
                if accounts.get(&id).ok_or_else(|| bad("entry without account"))?.currency != e.currency {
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
            let back = |e: &Entry| e.lines.iter().map(|l| (l.account_id, l.value)).collect::<Vec<_>>();
            if back(original) != e.lines.iter().map(|l| (l.account_id, -l.value)).collect::<Vec<_>>() {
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
    let folder = Layout::new(source);
    folio_storage::check_links(&folder)?;
    let newest = backup::snapshots(source)?.into_iter().enumerate().find(|(_, s)| version::verify_version(&s.path).is_ok());
    let (skipped, newest) = newest.ok_or(Error::NoValidVersion)?;
    std::fs::copy(newest.path, unpacked.db())?;
    // Before anything runs the file's SQL: only Folio's own tables, indexes and triggers.
    version::verify_schema(&unpacked.db())?;
    let data = workspace_data(&mut Db::open(&unpacked)?)?;
    let read = move |r: &Attachment| blob::get(&folder, &r.blob).ok();
    Ok((data, Box::new(read), skipped > 0))
}

/// Makes a new workspace at `root` (absent or empty) from `source`, with the same ids. On any error
/// nothing is left behind.
pub fn import_workspace(source: &Path, root: &Path) -> Result<Imported> {
    if root.exists() && std::fs::read_dir(root)?.next().is_some() {
        return Err(Error::AlreadyExists(root.to_owned()));
    }
    let kind = kind_of(source)?;
    let _running = Running::new(root)?;
    let mut checked;
    let staging;
    let (mut data, mut content, older_backup): Read<'_> = if kind == SourceKind::Plain {
        checked = archive::read_export(source, MAX_ATTACHMENT_BYTES).map_err(export_error)?;
        let data = checked.data.clone();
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
        match content(r) {
            Some(plain) => r.blob = blob::put(&workspace.layout, &plain)?,
            None => lost_attachments += 1,
        }
    }
    workspace.transaction(|tx| -> Result<()> {
        for p in &data.bank_profiles {
            tx.save_bank_profile(p)?;
        }
        // Parents before children: the foreign key on parent_id is checked at once.
        let mut categories: Vec<_> = data.categories.iter().collect();
        categories.sort_by_key(|c| c.parent_id.is_some());
        for c in categories {
            tx.insert_category(c)?;
        }
        for b in &data.budgets {
            tx.save_budget(b)?;
        }
        for a in &data.accounts {
            tx.insert_account(a)?;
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
        // A reversal or a new version is always younger (UUIDv7) than what it points to.
        let mut entries: Vec<_> = data.entries.iter().collect();
        entries.sort_by_key(|b| b.id);
        for b in entries {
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
