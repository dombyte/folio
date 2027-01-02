// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The import page: a bank statement through file, bank profile and review into the workspace. The bank profiles
//! themselves are in [`super::profiles`].

use super::chart::int as number;
use super::chart::model;
use super::editor;
use super::german;
use super::showing;
use super::with_picked;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use folio_core::{Account, BankProfile, Category, ImportRow, ImportRule, RuleField, RuleOperator, SkippedField};
use folio_ui::{
    App, ImportFailure, ImportStep, Importer, Main, Page, PickedRule, ProfileChoice, ReviewRow, RunRow, SkippedLine, ToastKind,
};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use uuid::Uuid;

use super::rows;
use super::{Shared, State, detail, lock, main_window, profiles, transactions};
use crate::format;

/// Far above any bank statement; a bigger file was picked by mistake.
const MAX_STATEMENT: u64 = 32 * 1024 * 1024;

/// What a row count belongs to: which picked file, and the profile that reads it.
type Counted = (u64, BankProfile);

/// The wizard between its steps. It holds the statement, so it goes with the workspace.
#[derive(Debug, Default)]
pub struct Kept {
    accounts: Vec<(Account, i64)>,
    profiles: Vec<(BankProfile, Vec<ImportRule>)>,
    pub(super) categories: Vec<Category>,
    /// What the review's category lists offer, in their order.
    offered: Vec<(Uuid, String)>,
    account: Option<Uuid>,
    /// The account the file's own number named.
    detected: Option<Uuid>,
    file: Option<(String, Arc<Vec<u8>>)>,
    /// The file's data rows as a profile reads them, -1 while a job counts them.
    counted: Option<(Counted, i32)>,
    /// Counts the files taken.
    files: u64,
    profile: Option<Uuid>,
    preview: Option<wf::Preview>,
    /// The rules for every profile.
    pub(super) globals: Vec<ImportRule>,
    /// The open profile editor.
    pub(super) draft: Option<profiles::Draft>,
    history: Vec<wf::ImportSummary>,
    /// The import a question is about to roll back.
    pub(super) rolling: Option<Uuid>,
    /// The profile a question is about to delete.
    pub(super) doomed: Option<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
    /// The day whose balance is asked for after a first import.
    balance_on: Option<time::Date>,
}

impl Kept {
    pub(super) fn file_name(&self) -> Option<&str> {
        self.file.as_ref().map(|(name, _)| name.as_str())
    }

    pub(super) fn file_bytes(&self) -> Option<Arc<Vec<u8>>> {
        self.file.as_ref().map(|(_, bytes)| Arc::clone(bytes))
    }

    pub(super) fn accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().map(|(a, _)| a)
    }

    pub(super) fn account_name(&self, id: Uuid) -> Option<SharedString> {
        self.accounts.iter().find(|(a, _)| a.id == id).map(|(a, _)| a.name.as_str().into())
    }

    /// The currency of the account picked in the wizard.
    pub(super) fn currency(&self) -> folio_core::Currency {
        self.account().map_or(folio_core::Currency::EUR, |(a, _)| a.currency)
    }

    pub(super) fn profile_at(&self, i: usize) -> Option<(Uuid, String)> {
        self.profiles.get(i).map(|(b, _)| (b.id, b.name.clone()))
    }

    pub(super) fn profile(&self, id: Uuid) -> Option<&BankProfile> {
        self.profiles.iter().map(|(b, _)| b).find(|b| b.id == id)
    }

    pub(super) fn profile_with_rules(&self, i: usize) -> Option<(BankProfile, Vec<ImportRule>)> {
        self.profiles.get(i).cloned()
    }

    pub(super) fn picked_profile(&self) -> Option<BankProfile> {
        self.profiles.iter().find(|(b, _)| Some(b.id) == self.profile).map(|(b, _)| b.clone())
    }

    pub(super) fn pick_profile(&mut self, id: Uuid) {
        self.profile = Some(id);
    }

    /// The accounts a statement can go to.
    fn open(&self) -> impl Iterator<Item = &(Account, i64)> {
        self.accounts.iter().filter(|(a, _)| !a.archived)
    }

    fn account(&self) -> Option<&(Account, i64)> {
        self.open().find(|(a, _)| Some(a.id) == self.account)
    }

    /// Takes the file; the account whose number it names is picked.
    fn take(&mut self, name: String, bytes: Vec<u8>, detected: Option<Uuid>) {
        self.detected = detected;
        let before = self.account;
        self.account = self.detected.or(self.account);
        // A profile picked by hand stays unless the file names another account.
        if self.account != before {
            self.usual_profile();
        }
        self.file = Some((name, Arc::new(bytes)));
        self.files += 1;
    }

    /// The profile the picked account was imported with before.
    fn usual_profile(&mut self) {
        self.profile = self.account().and_then(|(a, _)| a.bank_profile_id).or(self.profile);
    }

    /// What a row count would belong to now.
    fn counts(&self) -> Option<Counted> {
        self.file.as_ref()?;
        Some((self.files, self.picked_profile()?))
    }

    /// Keeps the picks among what there is, and works out what the category lists offer.
    fn settle(&mut self) {
        if self.account().is_none() {
            let paid_from = self.open().find(|(a, _)| editor::spends(a.kind));
            let first = paid_from.or_else(|| self.open().next()).map(|(a, _)| a.id);
            self.account = first;
            self.usual_profile();
        }
        if !self.profiles.iter().any(|(b, _)| Some(b.id) == self.profile) {
            self.profile = self.profiles.first().map(|(b, _)| b.id);
        }
        let named = rows::category_names(&self.categories);
        let targets: Vec<Uuid> = self.open().map(|(a, _)| a.id).collect();
        if let Some(preview) = &mut self.preview {
            // A category or account deleted or archived meanwhile cannot be recorded.
            let usable = |id: &Uuid| self.categories.iter().any(|c| c.id == *id && !c.archived);
            for item in &mut preview.recurring {
                item.category_id = item.category_id.filter(usable);
            }
            for row in &mut preview.rows {
                row.category_id = row.category_id.filter(usable);
                row.transfer_account_id = row.transfer_account_id.filter(|id| targets.contains(id));
            }
        }
        self.offered = named.into_iter().filter(|(c, _)| !c.archived).map(|(c, name)| (c.id, name)).collect();
    }
}

/// Whether the review's filter shows the row: all, new, duplicates, without category.
fn listed(filter: i32, r: &ImportRow) -> bool {
    match filter {
        1 => !r.duplicate,
        2 => r.duplicate,
        // A transfer has no category, so it never lacks one.
        3 => !r.duplicate && r.category_id.is_none() && r.transfer_account_id.is_none(),
        _ => true,
    }
}

fn review_row(kept: &Kept, index: usize, r: &ImportRow, german: bool) -> ReviewRow {
    let currency = kept.account().map_or(folio_core::Currency::EUR, |(a, _)| a.currency);
    let (title, detail) = match &r.counterparty {
        Some(c) => (c.as_str(), r.description.as_str()),
        None => (r.description.as_str(), ""),
    };
    let category = r.category_id.and_then(|id| kept.offered.iter().position(|(c, _)| *c == id));
    let item = r.pays.and_then(|(id, _)| kept.preview.as_ref()?.recurring.iter().find(|x| x.id == id));
    // A regular transfer says where the money goes, also where the file does not.
    let other =
        item.filter(|_| !r.keep_open).and_then(|x| if x.to_account_id == kept.account { Some(x.account_id) } else { x.to_account_id });
    let transfer = r.transfer_account_id.or(other).and_then(|id| kept.accounts.iter().find(|(a, _)| a.id == id));
    ReviewRow {
        index: number(index),
        date: format::date(r.date).into(),
        title: title.into(),
        detail: detail.into(),
        amount: format::money(r.amount_cents, currency, german).into(),
        positive: r.amount_cents > 0,
        include: r.include,
        duplicate: r.duplicate,
        category: category.map_or(0, |i| number(i + 1)),
        transfer: transfer.map(|(a, _)| a.name.as_str().into()).unwrap_or_default(),
        pays: item.map(|r| r.description.as_str().into()).unwrap_or_default(),
        keep_open: r.keep_open,
    }
}

/// What the ticked rows add up to, and what the account holds afterwards.
fn publish_sums(kept: &Kept, app: &App) {
    let ui = app.global::<Importer>();
    let Some(preview) = &kept.preview else { return };
    let german = german(app);
    let (currency, balance) = kept.account().map_or((folio_core::Currency::EUR, 0), |(a, b)| (a.currency, *b));
    let sum = |positive: bool| {
        preview.rows.iter().filter(|r| r.include && (r.amount_cents > 0) == positive).fold(0i64, |s, r| s.saturating_add(r.amount_cents))
    };
    let (money_in, money_out) = (sum(true), sum(false));
    let after = balance.saturating_add(money_in).saturating_add(money_out);
    ui.set_counts(model((0..4).map(|f| number(preview.rows.iter().filter(|r| listed(f, r)).count())).collect()));
    ui.set_selected(number(preview.rows.iter().filter(|r| r.include).count()));
    ui.set_money_in(format::money(money_in, currency, german).into());
    ui.set_money_out(format::money(money_out, currency, german).into());
    ui.set_balance_after(format::balance(after, currency, german).into());
    ui.set_balance_negative(after < 0);
    let gap = preview.balance_gap();
    let written = |cents| SharedString::from(format::balance(cents, currency, german));
    ui.set_gap_date(gap.map(|g| format::date(g.0).into()).unwrap_or_default());
    ui.set_gap_file(gap.map(|g| written(g.1)).unwrap_or_default());
    ui.set_gap_held(gap.map(|g| written(g.2)).unwrap_or_default());
    ui.set_gap(gap.map(|g| written(g.2.saturating_sub(g.1).saturating_abs())).unwrap_or_default());
}

/// The rows the filter shows, with their sums.
fn publish_review(kept: &Kept, app: &App) {
    let ui = app.global::<Importer>();
    let Some(preview) = &kept.preview else { return };
    let (german, filter) = (german(app), ui.get_filter());
    ui.set_categories(model(kept.offered.iter().map(|(_, name)| SharedString::from(name.as_str())).collect()));
    ui.set_category_leads(rows::category_leads(kept.categories.iter(), kept.offered.iter().map(|(id, _)| *id)));
    ui.set_rows(model(
        preview.rows.iter().enumerate().filter(|(_, r)| listed(filter, r)).map(|(i, r)| review_row(kept, i, r, german)).collect(),
    ));
    ui.set_skipped(model(
        preview
            .skipped
            .iter()
            .map(|s| SkippedLine {
                line: number(s.line),
                amount: s.field == SkippedField::Amount,
                quote: s.field == SkippedField::Quote,
                value: s.value.as_str().into(),
            })
            .collect(),
    ));
    ui.set_header_differs(preview.header_differs);
    publish_sums(kept, app);
}

/// The rules that decide the picked profile's rows, its own first.
fn picked_rules(kept: &Kept) -> Vec<PickedRule> {
    let Some((profile, own)) = kept.profiles.iter().find(|(b, _)| Some(b.id) == kept.profile) else { return Vec::new() };
    let names = rows::category_names(&kept.categories);
    let globals = kept.globals.iter().filter(|_| profile.global_rules);
    let rule = |r: &ImportRule| PickedRule {
        operator: match r.operator {
            RuleOperator::Contains => 0,
            RuleOperator::StartsWith => 1,
            RuleOperator::Equals => 2,
        },
        pattern: r.pattern.as_str().into(),
        category: names.iter().find(|(c, _)| Some(c.id) == r.category_id).map(|(_, n)| n.as_str().into()).unwrap_or_default(),
        transfer: r.transfer_account_id.is_some(),
    };
    own.iter().chain(globals).map(rule).collect()
}

fn publish(state: &State, app: &App) {
    let kept = &state.import;
    let ui = app.global::<Importer>();
    ui.set_accounts(model(kept.open().map(|(a, _)| SharedString::from(a.name.as_str())).collect()));
    ui.set_account_leads(rows::account_leads(kept.open().map(|(a, _)| a.kind)));
    ui.set_account(kept.open().position(|(a, _)| Some(a.id) == kept.account).map_or(0, number));
    ui.set_account_name(kept.account().map(|(a, _)| a.name.as_str().into()).unwrap_or_default());
    ui.set_detected(kept.detected.is_some() && kept.detected == kept.account);
    let (name, size) = kept.file.as_ref().map_or_else(Default::default, |(name, bytes)| {
        (SharedString::from(name.as_str()), SharedString::from(format::size(bytes.len() as u64, german(app))))
    });
    ui.set_file_name(name);
    ui.set_file_size(size);
    ui.set_file_rows(kept.counted.as_ref().filter(|(of, _)| kept.counts() == Some(of.clone())).map_or(-1, |(_, rows)| *rows));
    let choices = kept.profiles.iter().map(|(b, rules)| ProfileChoice {
        name: b.name.as_str().into(),
        rules: number(rules.len()),
        delimiter: if b.delimiter == '\t' { SharedString::default() } else { b.delimiter.to_string().into() },
        encoding: b.encoding.as_str().into(),
    });
    ui.set_profiles(model(choices.collect()));
    ui.set_profile_names(model(kept.profiles.iter().map(|(b, _)| SharedString::from(b.name.as_str())).collect()));
    ui.set_picked_rules(model(picked_rules(kept)));
    ui.set_profile(kept.profiles.iter().position(|(b, _)| Some(b.id) == kept.profile).map_or(0, number));
    ui.set_profile_name(kept.picked_profile().map(|b| b.name.into()).unwrap_or_default());
    ui.set_global_rules(number(kept.globals.len()));
    publish_review(kept, app);
    profiles::publish(kept, app);
    let run = |h: &wf::ImportSummary| RunRow {
        date: format::date_of(&h.imported_at).into(),
        profile: h.profile.as_str().into(),
        rows: number(h.rows),
        live: number(h.live),
    };
    ui.set_runs(model(kept.history.iter().map(run).collect()));
}

fn step(app: &App, step: ImportStep) {
    let ui = app.global::<Importer>();
    ui.set_failure(ImportFailure::None);
    ui.set_step(step);
}

fn fail(app: &App, error: &wf::Error) {
    let ui = app.global::<Importer>();
    let (failure, detail) = match error {
        wf::Error::AlreadyImported => (ImportFailure::AlreadyImported, String::new()),
        wf::Error::Import(_) => (ImportFailure::Parse, String::new()),
        // The title says it; the system's words would be English.
        wf::Error::Io(_) => (ImportFailure::Unreadable, String::new()),
        other => return detail::failed(app, other),
    };
    ui.set_failure_detail(detail.into());
    ui.set_failure(failure);
}

/// Reads the accounts, profiles and categories again if the wizard is on screen.
pub fn reload(shared: &Shared, app: &App) {
    if !showing(app, Page::Imports) {
        return;
    }
    detail::latest(
        shared,
        app,
        |s| &mut s.import.query,
        |v| Ok((wf::account_balances(v)?, wf::bank_profiles(v)?, wf::categories(v)?, wf::global_rules(v)?, wf::import_history(v)?)),
        move |shared, app, outcome| {
            let mut state = lock(shared);
            match outcome {
                Ok((accounts, profiles, categories, globals, history)) => {
                    let kept = &mut state.import;
                    (kept.accounts, kept.profiles, kept.categories, kept.globals) = (accounts, profiles, categories, globals);
                    kept.history = history;
                    // The account under review is gone: its preview means nothing any more.
                    if kept.preview.is_some() && kept.account().is_none() {
                        kept.preview = None;
                        step(app, ImportStep::File);
                    }
                    kept.settle();
                    publish(&state, app);
                    drop(state);
                    count_rows(shared, app);
                }
                Err(e) => {
                    drop(state);
                    detail::failed(app, &e);
                }
            }
        },
    );
}

/// Counts the file's rows for the picked profile, off the UI thread, unless that is done or under way.
fn count_rows(shared: &Shared, app: &App) {
    let (of, bytes) = {
        let kept = &mut lock(shared).import;
        let (Some(of), Some(bytes)) = (kept.counts(), kept.file_bytes()) else { return };
        if kept.counted.as_ref().is_some_and(|(done, _)| *done == of) {
            return;
        }
        kept.counted = Some((of.clone(), -1));
        (of, bytes)
    };
    let profile = of.1.clone();
    let job = move |_: &mut wf::Workspace| {
        let header = usize::try_from(profile.header_lines).unwrap_or(0);
        Ok(wf::read_records(&bytes, &profile).map_or(-1, |records| number(records.len().saturating_sub(header))))
    };
    detail::run(shared, app, job, move |shared, app, outcome| {
        let kept = &mut lock(shared).import;
        let Ok(rows) = outcome else { return };
        if kept.counts() == Some(of.clone()) {
            kept.counted = Some((of, rows));
            app.global::<Importer>().set_file_rows(rows);
        }
    });
}

/// Forgets what the closed workspace was importing.
pub fn reset(app: &App) {
    step(app, ImportStep::File);
    let ui = app.global::<Importer>();
    ui.set_tab(0);
    ui.set_editor(folio_ui::ProfileEditor::None);
    ui.set_doomed(SharedString::default());
    ui.set_saving(false);
    ui.set_global_rules(0);
    ui.set_rolling(SharedString::default());
    ui.set_runs(ModelRc::default());
    profiles::reset_models(&ui);
    ui.set_busy(false);
    ui.set_filter(0);
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_profiles(ModelRc::default());
    ui.set_rows(ModelRc::default());
    ui.set_categories(ModelRc::default());
    ui.set_category_leads(ModelRc::default());
    ui.set_skipped(ModelRc::default());
    ui.set_counts(model(vec![0; 4]));
    for clear in [
        Importer::set_file_name,
        Importer::set_file_size,
        Importer::set_failure_detail,
        Importer::set_money_in,
        Importer::set_money_out,
        Importer::set_balance_after,
        Importer::set_gap,
        Importer::set_gap_date,
        Importer::set_gap_file,
        Importer::set_gap_held,
        Importer::set_account_name,
        Importer::set_profile_name,
    ] {
        clear(&ui, SharedString::default());
    }
}

/// The bytes of a statement; `None` for a file over [`MAX_STATEMENT`].
pub(super) fn read_statement(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MAX_STATEMENT + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_STATEMENT).then_some(bytes))
}

/// Reads a picked file into the wizard.
pub(super) fn take_file(shared: &Shared, app: &App, path: PathBuf) {
    // A second file dialog that answers late: what is under review belongs to the first file.
    if app.global::<Importer>().get_step() != ImportStep::File {
        return;
    }
    let name = super::name_of(&path);
    app.global::<Importer>().set_busy(true);
    detail::run(
        shared,
        app,
        move |workspace| {
            let accounts = wf::account_balances(workspace)?;
            // Searching a large file for an account number takes a while: not on the UI thread.
            Ok(read_statement(&path)?.map(|bytes| (wf::account_in_file(&bytes, accounts.iter().map(|(a, _)| a)), bytes)))
        },
        move |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_busy(false);
            ui.set_failure(ImportFailure::None);
            match outcome {
                Ok(Some((detected, bytes))) => {
                    let mut state = lock(shared);
                    state.import.take(name, bytes, detected);
                    publish(&state, app);
                    drop(state);
                    count_rows(shared, app);
                }
                Ok(None) => ui.set_failure(ImportFailure::TooLarge),
                Err(e) => fail(app, &e),
            }
        },
    );
}

fn choose_file(shared: &Shared, app: &App) {
    let dialog = async { rfd::AsyncFileDialog::new().add_filter("CSV", &["csv", "txt"]).pick_file().await };
    with_picked(shared, app, dialog, |shared, app, file| take_file(shared, app, file.path().to_owned()));
}

fn review(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let (account, profile, bytes) = {
        let kept = &lock(shared).import;
        let (Some(account), Some(profile), Some((_, bytes))) = (kept.account, kept.profile, &kept.file) else { return };
        (account, profile, Arc::clone(bytes))
    };
    if ui.get_busy() {
        return;
    }
    ui.set_busy(true);
    ui.set_failure(ImportFailure::None);
    detail::run(
        shared,
        app,
        move |v| wf::preview_import(v, account, profile, &bytes),
        move |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_busy(false);
            match outcome {
                Ok(preview) => {
                    let mut state = lock(shared);
                    // Gone back meanwhile.
                    if ui.get_step() != ImportStep::File || state.import.profile != Some(profile) {
                        return;
                    }
                    state.import.preview = Some(preview);
                    state.import.settle();
                    // What still needs a category comes first; `import` puts the file's order back.
                    if let Some(preview) = &mut state.import.preview {
                        preview.rows.sort_by_key(|r| !listed(3, r));
                    }
                    ui.set_filter(0);
                    step(app, ImportStep::Review);
                    publish(&state, app);
                }
                Err(e) => fail(app, &e),
            }
        },
    );
}

/// Changes one row of the preview and shows it in place, so the list stays where it is.
fn change(shared: &Shared, app: &App, index: i32, edit: impl FnOnce(&Kept, &mut ImportRow)) {
    let german = german(app);
    let mut state = lock(shared);
    let kept = &mut state.import;
    let Ok(i) = usize::try_from(index) else { return };
    let Some(mut row) = kept.preview.as_ref().and_then(|p| p.rows.get(i)).cloned() else { return };
    edit(kept, &mut row);
    let account = kept.account;
    if let (Some(preview), Some(account)) = (&mut kept.preview, account) {
        preview.rows[i] = row;
        // A row left out frees its due date for another one.
        folio_core::recurring::mark_paid(&preview.recurring, account, &mut preview.rows);
    }
    // In place, so the list stays where it is.
    let rows = app.global::<Importer>().get_rows();
    for (at, shown) in rows.iter().enumerate() {
        let Ok(i) = usize::try_from(shown.index) else { continue };
        if let Some(row) = kept.preview.as_ref().and_then(|p| p.rows.get(i)) {
            let now = review_row(kept, i, row, german);
            if now != shown {
                rows.set_row_data(at, now);
            }
        }
    }
    publish_sums(kept, app);
}

/// A text up to its first word that starts a number or a date, which differs from row to row. A text
/// that starts with one stays whole.
fn stem(text: &str) -> &str {
    let text = text.trim();
    let cut = text
        .match_indices(char::is_whitespace)
        .find(|(i, space)| text[i + space.len()..].starts_with(|c: char| c.is_ascii_digit() || c == '#'))
        .map_or(text.len(), |(i, _)| i);
    text[..cut].trim_end()
}

fn unassigned(row: &ImportRow) -> bool {
    row.category_id.is_none() && row.transfer_account_id.is_none()
}

/// The rows under review that say nothing yet take what a new rule says.
fn apply_to_review(shared: &Shared, app: &App, rule: &ImportRule, lines: &HashSet<usize>) {
    let german = german(app);
    let mut state = lock(shared);
    let kept = &mut state.import;
    let Some(preview) = &mut kept.preview else { return };
    let mut taken = Vec::new();
    for (i, row) in preview.rows.iter_mut().enumerate().filter(|(_, row)| unassigned(row) && lines.contains(&row.line)) {
        (row.category_id, row.transfer_account_id) = (rule.category_id, rule.transfer_account_id);
        taken.push(i);
    }
    // One pass over what is shown, however many rows the rule takes.
    let rows = app.global::<Importer>().get_rows();
    for (at, shown) in rows.iter().enumerate() {
        let Ok(i) = usize::try_from(shown.index) else { continue };
        if taken.binary_search(&i).is_ok()
            && let Some(row) = kept.preview.as_ref().and_then(|p| p.rows.get(i))
        {
            rows.set_row_data(at, review_row(kept, i, row, german));
        }
    }
    publish_sums(kept, app);
}

/// A rule for rows like this one, added to the profile's own: on the payee, else on the description.
fn rule_from(shared: &Shared, app: &App, index: i32) {
    let (profile, row, bytes) = {
        let kept = &lock(shared).import;
        let row = usize::try_from(index).ok().and_then(|i| kept.preview.as_ref()?.rows.get(i));
        let (Some(row), Some(profile)) = (row, kept.profile) else { return };
        // First match wins: a rule that sets nothing would hide every later one.
        if unassigned(row) {
            return;
        }
        let Some(bytes) = kept.file_bytes() else { return };
        (profile, row.clone(), bytes)
    };
    detail::run(
        shared,
        app,
        move |v| {
            // Read here, so nothing saved meanwhile is lost.
            let (found, mut rules) =
                wf::bank_profiles(v)?.into_iter().find(|(b, _)| b.id == profile).ok_or(wf::Error::NotFound(profile))?;
            // As the file has it: a rule under review may have replaced the text, which no rule would find again.
            let raw = wf::sample_rows(&bytes, &found, &[], usize::MAX)?.0;
            let own = raw.iter().find(|r| r.line == row.line).unwrap_or(&row);
            let (field, pattern) = match &own.counterparty {
                Some(c) => (RuleField::Counterparty, c),
                None => (RuleField::Description, &own.description),
            };
            let pattern = stem(pattern).to_owned();
            if pattern.trim().is_empty() {
                return Ok(None);
            }
            let rule = ImportRule {
                field,
                pattern,
                category_id: row.category_id,
                transfer_account_id: row.transfer_account_id,
                ..profiles::new_rule(Some(profile))
            };
            // The lines it decides, and its place: before the first one that would take the row from it.
            let lines: HashSet<usize> = raw.iter().filter(|r| wf::rule_matches(&rule, r)).map(|r| r.line).collect();
            let at = rules.iter().position(|r| wf::rule_matches(r, own)).unwrap_or(rules.len());
            rules.insert(at, rule.clone());
            wf::save_bank_profile(v, found, rules)?;
            Ok(Some((rule, lines)))
        },
        |shared, app, outcome| match outcome {
            Ok(Some((rule, lines))) => {
                detail::toast(app, ToastKind::RuleAdded, 0, false, &rule.pattern);
                apply_to_review(shared, app, &rule, &lines);
                reload(shared, app);
            }
            Ok(None) => {}
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn import(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let (account, profile, preview) = {
        let kept = &lock(shared).import;
        let (Some(account), Some(profile), Some(preview)) = (kept.account, kept.profile, &kept.preview) else { return };
        let mut preview = preview.clone();
        preview.rows.sort_by_key(|r| r.line);
        (account, profile, preview)
    };
    if ui.get_busy() || !preview.rows.iter().any(|r| r.include) {
        return;
    }
    ui.set_busy(true);
    ui.set_failure(ImportFailure::None);
    detail::run(
        shared,
        app,
        move |v| {
            // The first history of an account that started at nothing: its balance is worth asking for.
            let only = wf::ListFilter { account: Some(account), ..wf::ListFilter::default() };
            let fresh = wf::transaction_days(v, &only)?.is_empty()
                && wf::accounts(v)?.iter().any(|a| a.id == account && a.opening_balance_cents == 0);
            let last = preview.rows.iter().filter(|r| r.include).map(|r| r.date).max();
            let count = wf::import_statement(v, account, profile, &preview)?;
            Ok((count, fresh, last))
        },
        |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_busy(false);
            match outcome {
                Ok((count, fresh, last)) => {
                    ui.set_ask_balance(fresh);
                    ui.set_balance_on(last.map(format::date).unwrap_or_default().into());
                    lock(shared).import.balance_on = last;
                    ui.set_balance(SharedString::default());
                    ui.set_balance_read(SharedString::default());
                    ui.set_balance_valid(false);
                    {
                        let kept = &mut lock(shared).import;
                        (kept.preview, kept.file, kept.detected) = (None, None, None);
                    }
                    ui.set_rows(ModelRc::default());
                    ui.set_imported(number(count));
                    step(app, ImportStep::Done);
                    main_window::changed(shared, app);
                }
                Err(e) => fail(app, &e),
            }
        },
    );
}

/// Whether what is typed as today's balance can be saved, and how it was read.
fn typed_balance(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let text = ui.get_balance();
    let cents = (!text.trim().is_empty()).then(|| format::parse_balance(&text)).flatten();
    let currency = lock(shared).import.account().map_or(folio_core::Currency::EUR, |(a, _)| a.currency);
    let read = cents.filter(|_| format::groups_thousands(&text)).map(|c| format::balance(c, currency, german(app)));
    ui.set_balance_read(read.unwrap_or_default().into());
    ui.set_balance_valid(cents.is_some());
}

fn save_balance(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let (account, on) = {
        let kept = &lock(shared).import;
        (kept.account, kept.balance_on)
    };
    let (Some(account), Some(on), Some(cents)) = (account, on, format::parse_balance(&ui.get_balance())) else { return };
    detail::run(
        shared,
        app,
        move |v| wf::set_balance(v, account, cents, on),
        |shared, app, outcome| match outcome {
            Ok(_) => {
                app.global::<Importer>().set_ask_balance(false);
                main_window::changed(shared, app);
            }
            Err(e) => detail::failed(app, &e),
        },
    );
}

fn back(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    if ui.get_busy() {
        return;
    }
    if ui.get_step() == ImportStep::Review {
        lock(shared).import.preview = None;
        ui.set_rows(ModelRc::default());
    }
    step(app, ImportStep::File);
}

fn ask_roll_back(shared: &Shared, app: &App, at: i32) {
    let mut state = lock(shared);
    let kept = &mut state.import;
    let Some(run) = usize::try_from(at).ok().and_then(|i| kept.history.get(i)) else { return };
    kept.rolling = Some(run.id);
    let ui = app.global::<Importer>();
    ui.set_saving(false);
    ui.set_rolling_live(number(run.live));
    ui.set_rolling(format::date_of(&run.imported_at).into());
}

fn roll_back(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let Some(id) = lock(shared).import.rolling else { return };
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    detail::run(
        shared,
        app,
        move |v| wf::roll_back_import(v, id),
        |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_saving(false);
            ui.set_rolling(SharedString::default());
            if let Err(e) = outcome {
                return detail::failed(app, &e);
            }
            // Its transactions are gone: nothing may still point at them, and a review under way
            // marked its duplicates against them.
            detail::forget(shared, app);
            drop_review(shared, app);
            ui.set_failure(ImportFailure::None);
            detail::toast(app, ToastKind::ImportRolledBack, 0, false, "");
            main_window::changed(shared, app);
        },
    );
}

/// Throws away the rows under review, which no longer are what reading the file again would give.
pub(super) fn drop_review(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    if ui.get_step() == ImportStep::Review {
        lock(shared).import.preview = None;
        ui.set_rows(ModelRc::default());
        step(app, ImportStep::File);
    }
}

/// The transactions of one import, in the transaction list.
fn show_run(shared: &Shared, app: &App, at: i32) {
    let run = usize::try_from(at)
        .ok()
        .and_then(|i| lock(shared).import.history.get(i).map(|h| (h.id, format::date_of(&h.imported_at), h.profile.clone())));
    let Some((id, date, profile)) = run else { return };
    let label = if profile.is_empty() { date } else { format!("{date} · {profile}") };
    transactions::pick_import(shared, app, id, label);
    app.global::<Main>().invoke_go(Page::Transactions);
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    ui.set_counts(model(vec![0; 4]));
    callbacks!($ ui, shared, app);
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_show_run, |s, app, at| show_run(s, &app, at));
    on!(on_ask_roll_back, |s, app, at| ask_roll_back(s, &app, at));
    on!(on_roll_back, |s, app| roll_back(s, &app));
    on!(on_pick_tab, |s, app, tab| {
        // The tabs are hidden while a profile is edited: a link from elsewhere must not drop it.
        if app.global::<Importer>().get_editor() != folio_ui::ProfileEditor::None {
            return;
        }
        profiles::close(&mut lock(s).import, &app);
        app.global::<Importer>().set_tab(tab);
    });
    on!(on_pick_account, |s, app, index| {
        let mut state = lock(s);
        let picked = usize::try_from(index).ok().and_then(|i| state.import.open().nth(i)).map(|(a, _)| a.id);
        state.import.account = picked.or(state.import.account);
        state.import.usual_profile();
        publish(&state, &app);
        drop(state);
        count_rows(s, &app);
    });
    on!(on_choose_file, |s, app| choose_file(s, &app));
    on!(on_remove_file, |s, app| {
        let mut state = lock(s);
        (state.import.file, state.import.detected) = (None, None);
        app.global::<Importer>().set_failure(ImportFailure::None);
        publish(&state, &app);
    });
    on!(on_back, |s, app| back(s, &app));
    on!(on_pick_profile, |s, app, index| {
        let mut state = lock(s);
        let picked = usize::try_from(index).ok().and_then(|i| state.import.profiles.get(i)).map(|(b, _)| b.id);
        state.import.profile = picked.or(state.import.profile);
        app.global::<Importer>().set_failure(ImportFailure::None);
        publish(&state, &app);
        drop(state);
        count_rows(s, &app);
    });
    on!(on_review, |s, app| review(s, &app));
    on!(on_pick_filter, |s, app, filter| {
        app.global::<Importer>().set_filter(filter);
        publish_review(&lock(s).import, &app);
    });
    on!(on_toggle_paid, |s, app, index| change(s, &app, index, |_, row| row.keep_open = !row.keep_open));
    on!(on_toggle, |s, app, index| change(s, &app, index, |_, row| row.include = !row.include));
    on!(on_pick_category, |s, app, index, picked| change(s, &app, index, |kept, row| {
        row.category_id = usize::try_from(picked - 1).ok().and_then(|i| kept.offered.get(i)).map(|(id, _)| *id);
        row.paid_category = false;
        row.category_chosen = true;
    }));
    on!(on_rule_from, |s, app, index| rule_from(s, &app, index));
    on!(on_run, |s, app| import(s, &app));
    on!(on_typed_balance, |s, app| typed_balance(s, &app));
    on!(on_save_balance, |s, app| save_balance(s, &app));
    on!(on_again, |s, app| {
        step(&app, ImportStep::File);
        publish(&lock(s), &app);
    });
    on!(on_show_imported, |s, app| {
        let account = lock(s).import.account;
        step(&app, ImportStep::File);
        transactions::pick_only(s, &app, account, None);
        app.global::<Main>().invoke_go(Page::Transactions);
    });
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Currency};

    use super::*;

    #[test]
    fn a_statement_starts_on_an_account_that_is_paid_from() {
        let account = |name, kind| (Account::new(name, kind, Currency::EUR, 0).unwrap(), 0);
        let mut kept =
            Kept { accounts: vec![account("Auto", AccountKind::Asset), account("Giro", AccountKind::Checking)], ..Kept::default() };
        kept.settle();
        assert_eq!(kept.account, Some(kept.accounts[1].0.id));
        kept.accounts.pop();
        kept.settle();
        assert_eq!(kept.account, Some(kept.accounts[0].0.id), "better than none");
    }

    #[test]
    fn a_rule_text_ends_before_numbers() {
        let cases = [
            ("NORDMARKT SAGT DANKE 123 PROBESTADT", "NORDMARKT SAGT DANKE"),
            ("Miete 12.2026", "Miete"),
            ("1&1 Telecom", "1&1 Telecom"),
            (" Kiosk ", "Kiosk"),
            ("Shop #44", "Shop"),
        ];
        for (text, want) in cases {
            assert_eq!(super::stem(text), want);
        }
    }

    #[test]
    fn statement_files_have_a_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (small, big) = (dir.path().join("a.csv"), dir.path().join("b.csv"));
        std::fs::write(&small, b"Datum;Betrag\n").unwrap();
        std::fs::File::create(&big).unwrap().set_len(super::MAX_STATEMENT + 1).unwrap();
        assert_eq!(super::read_statement(&small).unwrap().as_deref(), Some(&b"Datum;Betrag\n"[..]));
        assert_eq!(super::read_statement(&big).unwrap(), None);
    }

    #[test]
    fn a_review_drops_a_transfer_to_an_account_archived_meanwhile() {
        use folio_core::{Account, AccountKind, Currency, ImportRow};
        let account = |name: &str| (Account::new(name, AccountKind::Checking, Currency::EUR, 0).unwrap(), 0);
        let (giro, savings, mut old) = (account("Giro"), account("Savings"), account("Old"));
        old.0.archived = true;
        let row = |target| ImportRow {
            pays: None,
            keep_open: false,
            paid_category: false,
            category_chosen: false,
            line: 1,
            date: time::macros::date!(2026 - 01 - 02),
            amount_cents: -100,
            balance_cents: None,
            description: String::new(),
            counterparty: None,
            counterparty_iban: None,
            bank_category: None,
            category_id: None,
            transfer_account_id: Some(target),
            import_hash: String::new(),
            text_hash: None,
            duplicate: false,
            include: true,
        };
        let preview = super::wf::Preview {
            recurring: Vec::new(),
            file_hash: String::new(),
            rows: vec![row(savings.0.id), row(old.0.id)],
            skipped: Vec::new(),
            closing: None,
            header_differs: false,
        };
        let savings_id = savings.0.id;
        let mut kept =
            super::Kept { account: Some(giro.0.id), accounts: vec![giro, savings, old], preview: Some(preview), ..Default::default() };
        kept.settle();
        let targets: Vec<_> = kept.preview.iter().flat_map(|p| &p.rows).map(|r| r.transfer_account_id).collect();
        assert_eq!(targets, [Some(savings_id), None]);
    }
}
