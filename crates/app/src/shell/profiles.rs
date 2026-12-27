// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The bank profiles of the import page: their list, the editor with the sample table, and the rules.
//!
//! The editor works on the stored profile and rules and changes only what a control shows.

use super::chart::index;
use super::chart::int as number;
use super::chart::model;
use super::german;
use super::with_picked;
use std::path::PathBuf;
use std::sync::Arc;

use folio_core::{
    AccountKind, BankProfile, Columns, DATE_FORMATS, EntryKind, ImportRow, ImportRule, RuleField, RuleOperator, SkippedField, SkippedRow,
};
use folio_ui::{
    App, ImportFailure, Importer, PreviewLine, ProfileEditor, RuleRow, SampleColumn, SampleLine, SkippedLine, TestResult, ToastKind,
};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use uuid::Uuid;

use super::import::{self, Kept};
use super::rows;
use super::{Shared, detail, lock};
use crate::format;

/// Data rows shown in the table and the preview.
const SAMPLE_ROWS: usize = 6;

const DELIMITERS: [char; 4] = [';', ',', '\t', '|'];
/// What the encoding list stores.
const ENCODINGS: [&str; 3] = ["UTF-8", "windows-1252", "ISO-8859-1"];
const DECIMALS: [char; 2] = [',', '.'];

/// The open editor.
#[derive(Debug)]
pub struct Draft {
    profile: BankProfile,
    rules: Vec<ImportRule>,
    /// The rules for every profile are edited, not a profile.
    global: bool,
    exists: bool,
    /// Date and amount that name no column yet.
    unset: [bool; 2],
    sample: Sample,
    /// An example file picked in the editor, with its name; without one the wizard's statement shows.
    file: Option<(String, Arc<Vec<u8>>)>,
    /// Rules whose extras were unfolded by hand; a rule that uses them shows them anyway.
    unfolded: Vec<Uuid>,
}

/// The picked statement as the draft reads it.
#[derive(Debug, Default)]
struct Sample {
    records: Vec<Vec<String>>,
    /// Every data row, no rules applied.
    rows: Vec<ImportRow>,
    skipped: Vec<SkippedRow>,
    failed: bool,
}

/// A column and what it holds: 0 date, 1 amount, 2 description, 3 counterparty, 4 reference, 5 balance, 6 IBAN,
/// 7 bank category, 8 nothing. Date and amount name one column, so picking them moves them; the others may name
/// several, e.g. sender and recipient.
fn assign(c: &mut Columns, unset: &mut [bool; 2], column: usize, role: i32) {
    let held = [!unset[0] && c.date == column, !unset[1] && c.amount == column];
    let lists = [&mut c.description, &mut c.counterparty, &mut c.reference, &mut c.balance, &mut c.counterparty_iban, &mut c.bank_category];
    for list in lists {
        list.retain(|x| *x != column);
    }
    // What the column held before is free again.
    unset[0] |= held[0] && role != 0;
    unset[1] |= held[1] && role != 1;
    let list = match role {
        0 => {
            (c.date, unset[0]) = (column, false);
            return;
        }
        1 => {
            (c.amount, unset[1]) = (column, false);
            return;
        }
        2 => &mut c.description,
        3 => &mut c.counterparty,
        4 => &mut c.reference,
        5 => &mut c.balance,
        6 => &mut c.counterparty_iban,
        7 => &mut c.bank_category,
        _ => return,
    };
    list.push(column);
    list.sort_unstable();
}

/// Takes the columns from the names in the header line; what no name fits stays unset or empty.
fn detect(draft: &mut Draft) {
    let header = usize::try_from(draft.profile.header_lines).unwrap_or(0);
    let Some(names) = header.checked_sub(1).and_then(|h| draft.sample.records.get(h)) else { return };
    let (found, unset) = wf::detect_columns(names);
    let old = std::mem::take(&mut draft.profile.columns);
    draft.profile.columns = Columns { counterparty_iban: old.counterparty_iban, bank_category: old.bank_category, ..found };
    draft.unset = unset;
}

/// Reads the sample as the draft's format and columns say. Without date and amount there are no rows, only records.
fn read(bytes: &[u8], profile: &BankProfile, unset: [bool; 2]) -> Sample {
    let records = match wf::read_records(bytes, profile) {
        Ok(mut records) => {
            records.truncate(usize::try_from(profile.header_lines).unwrap_or(0).saturating_add(SAMPLE_ROWS));
            records
        }
        Err(_) => return Sample { failed: true, ..Sample::default() },
    };
    if unset != [false; 2] {
        return Sample { records, ..Sample::default() };
    }
    match wf::sample_rows(bytes, profile, &[], usize::MAX) {
        Ok((rows, skipped)) => Sample { records, rows, skipped, failed: false },
        Err(_) => Sample { records, failed: true, ..Sample::default() },
    }
}

// shortcut: the sample is read and its matches counted on the UI thread; move both to a job if a statement of
// many thousand rows makes typing stall.
fn reread(kept: &mut Kept) {
    let wizard = kept.file_bytes();
    if let Some(draft) = &mut kept.draft {
        let bytes = draft.file.as_ref().map(|(_, b)| Arc::clone(b)).or(wizard);
        draft.sample = bytes.map(|b| read(&b, &draft.profile, draft.unset)).unwrap_or_default();
    }
}

/// The categories a rule list offers: the open ones, and archived ones a rule already names.
fn offered(kept: &Kept, rules: &[ImportRule]) -> Vec<(Uuid, String)> {
    rows::category_names(&kept.categories)
        .into_iter()
        .filter(|(c, _)| !c.archived || rules.iter().any(|r| r.category_id == Some(c.id)))
        .map(|(c, name)| (c.id, name))
        .collect()
}

const FIELDS: [RuleField; 4] = [RuleField::Description, RuleField::Counterparty, RuleField::CounterpartyIban, RuleField::BankCategory];
const OPERATORS: [RuleOperator; 3] = [RuleOperator::Contains, RuleOperator::StartsWith, RuleOperator::Equals];

fn place<T: PartialEq>(all: &[T], value: &T) -> i32 {
    all.iter().position(|v| v == value).map_or(0, number)
}

/// The accounts a transfer rule can name: the open ones, and archived ones a rule already names.
fn others(kept: &Kept, rules: &[ImportRule]) -> Vec<(Uuid, String, AccountKind)> {
    kept.accounts()
        .filter(|a| !a.archived || rules.iter().any(|r| r.transfer_account_id == Some(a.id)))
        .map(|a| (a.id, a.name.clone(), a.kind))
        .collect()
}

/// `accounts` are the [`others`] a rule can transfer to.
fn rule_row(draft: &Draft, offered: &[(Uuid, String)], accounts: &[(Uuid, String, AccountKind)], rule: &ImportRule) -> RuleRow {
    let category = rule.category_id.and_then(|id| offered.iter().position(|(c, _)| *c == id));
    let account = rule.transfer_account_id.and_then(|id| accounts.iter().position(|a| a.0 == id));
    let used = rule.transfer_account_id.is_some() || rule.kind.is_some() || rule.description.is_some();
    RuleRow {
        field: place(&FIELDS, &rule.field),
        operator: place(&OPERATORS, &rule.operator),
        pattern: rule.pattern.as_str().into(),
        kind: match (rule.transfer_account_id, rule.kind) {
            (Some(_), _) => 3,
            (None, Some(EntryKind::Income)) => 1,
            (None, Some(EntryKind::Expense)) => 2,
            _ => 0,
        },
        account: account.map_or(0, number),
        used,
        open: used || draft.unfolded.contains(&rule.id),
        category: category.map_or(0, |i| number(i + 1)),
        replaces: rule.description.as_deref().unwrap_or_default().into(),
        matches: if rule.pattern.trim().is_empty() {
            0
        } else {
            number(draft.sample.rows.iter().filter(|r| wf::rule_matches(rule, r)).count())
        },
    }
}

/// How many rows of the sample some rule of the draft decides.
fn assigned(draft: &Draft) -> i32 {
    let rules: Vec<&ImportRule> = draft.rules.iter().filter(|r| !r.pattern.trim().is_empty()).collect();
    number(draft.sample.rows.iter().filter(|row| rules.iter().any(|r| wf::rule_matches(r, row))).count())
}

/// Which rule decides the typed test text: the draft's own, then the global ones if the profile uses them.
fn tested(kept: &Kept, draft: &Draft, offered: &[(Uuid, String)], text: &str) -> TestResult {
    if text.trim().is_empty() {
        return TestResult::default();
    }
    let mut rules: Vec<ImportRule> = draft.rules.iter().filter(|r| !r.pattern.trim().is_empty()).cloned().collect();
    if !draft.global && draft.profile.global_rules {
        rules.extend(kept.globals.iter().cloned());
    }
    let Some(hit) = wf::rule_test(text, &rules) else { return TestResult { state: 2, ..TestResult::default() } };
    let global = !draft.global && hit.bank_profile_id.is_none();
    // The number the rule shows in its own list.
    let list = if global { &kept.globals } else { &draft.rules };
    let at = list.iter().position(|r| r.id == hit.id).unwrap_or(0);
    TestResult {
        state: 1,
        global,
        number: number(at + 1),
        operator: place(&OPERATORS, &hit.operator),
        pattern: hit.pattern.as_str().into(),
        category: hit.category_id.and_then(|id| offered.iter().find(|(c, _)| *c == id)).map(|(_, n)| n.into()).unwrap_or_default(),
        transfer: hit.transfer_account_id.and_then(|id| kept.account_name(id)).unwrap_or_default(),
    }
}

/// Whether the columns every profile needs are named: date, amount and description. The global rules have none.
fn complete(draft: &Draft) -> bool {
    draft.global || (draft.unset == [false; 2] && !draft.profile.columns.description.is_empty())
}

/// What follows from the rules and the typed texts, without rebuilding the rule list, so a field keeps the focus.
fn publish_results(kept: &Kept, app: &App) {
    let ui = app.global::<Importer>();
    let Some(draft) = &kept.draft else { return };
    let offered = offered(kept, &draft.rules);
    let accounts = others(kept, &draft.rules);
    let rows = ui.get_rules();
    for (i, rule) in draft.rules.iter().enumerate() {
        let row = rule_row(draft, &offered, &accounts, rule);
        if rows.row_data(i).is_some_and(|old| old != row) {
            rows.set_row_data(i, row);
        }
    }
    publish_totals(kept, app, draft, &offered);
}

/// The counts and the test below the rules.
fn publish_totals(kept: &Kept, app: &App, draft: &Draft, offered: &[(Uuid, String)]) {
    let ui = app.global::<Importer>();
    ui.set_assigned(assigned(draft));
    ui.set_tested(tested(kept, draft, offered, &ui.get_test()));
    let named = !ui.get_name().trim().is_empty();
    ui.set_ready(named && complete(draft));
}

fn publish_rules(kept: &Kept, app: &App) {
    let ui = app.global::<Importer>();
    let Some(draft) = &kept.draft else { return };
    let offered = offered(kept, &draft.rules);
    ui.set_rule_categories(model(offered.iter().map(|(_, name)| SharedString::from(name.as_str())).collect()));
    ui.set_rule_category_leads(rows::category_leads(kept.categories.iter(), offered.iter().map(|(id, _)| *id)));
    let others = others(kept, &draft.rules);
    ui.set_rule_accounts(model(others.iter().map(|a| SharedString::from(a.1.as_str())).collect()));
    ui.set_rule_account_leads(rows::account_leads(others.iter().map(|a| a.2)));
    ui.set_general_rules(draft.profile.global_rules);
    ui.set_rules(model(draft.rules.iter().map(|r| rule_row(draft, &offered, &others, r)).collect()));
    publish_totals(kept, app, draft, &offered);
}

/// The choice of a list of fixed values; an odd value is offered after them.
fn choice<T: PartialEq>(fixed: &[T], value: &T, shown: impl Fn(&T) -> String) -> (i32, ModelRc<SharedString>) {
    match fixed.iter().position(|f| f == value) {
        Some(i) => (number(i), ModelRc::default()),
        None => (number(fixed.len()), model(vec![shown(value).into()])),
    }
}

/// The whole editor.
pub fn publish(kept: &Kept, app: &App) {
    let ui = app.global::<Importer>();
    let Some(draft) = &kept.draft else { return };
    let (p, c, unset) = (&draft.profile, &draft.profile.columns, draft.unset);
    let (delimiter, other) = choice(&DELIMITERS, &p.delimiter, char::to_string);
    ui.set_delimiter(delimiter);
    ui.set_other_delimiter(other);
    let known = ENCODINGS.iter().find(|e| e.eq_ignore_ascii_case(&p.encoding)).copied().unwrap_or(&p.encoding);
    let (encoding, other) = choice(&ENCODINGS, &known, |e| (*e).to_owned());
    ui.set_encoding(encoding);
    ui.set_other_encoding(other);
    let (decimal, other) = choice(&DECIMALS, &p.decimal_separator, char::to_string);
    ui.set_decimal(decimal);
    ui.set_other_decimal(other);
    let mut formats: Vec<&str> = DATE_FORMATS.to_vec();
    if !formats.contains(&p.date_format.as_str()) {
        formats.push(&p.date_format);
    }
    ui.set_date_format(formats.iter().position(|f| *f == p.date_format).map_or(0, number));
    ui.set_date_formats(model(formats.into_iter().map(SharedString::from).collect()));

    ui.set_has_date(!unset[0]);
    ui.set_has_amount(!unset[1]);
    ui.set_has_description(!c.description.is_empty());
    ui.set_has_counterparty(!c.counterparty.is_empty());
    ui.set_has_reference(!c.reference.is_empty());
    ui.set_has_balance(!c.balance.is_empty());

    let sample = &draft.sample;
    let example = draft.file.as_ref().map(|(name, _)| name.as_str()).or_else(|| kept.file_name());
    ui.set_has_sample(example.is_some());
    ui.set_sample_name(example.unwrap_or_default().into());
    ui.set_sample_failure(if sample.failed { ImportFailure::Parse } else { ImportFailure::None });
    let lists = [&c.description, &c.counterparty, &c.reference, &c.balance, &c.counterparty_iban, &c.bank_category];
    // Without a sample: the columns the profile names, and a few more to name others.
    let named = lists.iter().flat_map(|l| l.iter().copied()).fold(c.date.max(c.amount), usize::max) + 1;
    let width = sample.records.iter().map(Vec::len).max().unwrap_or_else(|| named.max(4));
    let header = usize::try_from(p.header_lines).unwrap_or(0);
    let names = header.checked_sub(1).and_then(|h| sample.records.get(h));
    let column = |i: usize| SampleColumn {
        number: number(i + 1),
        name: names.and_then(|n| n.get(i)).map(Into::into).unwrap_or_default(),
        date: !unset[0] && c.date == i,
        amount: !unset[1] && c.amount == i,
        description: c.description.contains(&i),
        counterparty: c.counterparty.contains(&i),
        reference: c.reference.contains(&i),
        balance: c.balance.contains(&i),
        iban: c.counterparty_iban.contains(&i),
        bank_category: c.bank_category.contains(&i),
    };
    ui.set_columns(model((0..width).map(column).collect()));
    let line = |(n, record): (usize, &Vec<String>)| SampleLine {
        number: number(n + 1),
        cells: model((0..width).map(|i| record.get(i).map(Into::into).unwrap_or_default()).collect()),
        header: n + 1 == header,
        skipped: n + 1 < header,
    };
    ui.set_lines(model(sample.records.iter().enumerate().map(line).collect()));

    let german = german(app);
    let currency = kept.currency();
    let preview = sample.rows.iter().take(SAMPLE_ROWS).map(|r| {
        let (title, detail) = match &r.counterparty {
            Some(name) => (name.as_str(), r.description.as_str()),
            None => (r.description.as_str(), ""),
        };
        PreviewLine {
            date: format::date(r.date).into(),
            title: title.into(),
            detail: detail.into(),
            amount: format::money(r.amount_cents, currency, german).into(),
            positive: r.amount_cents > 0,
        }
    });
    ui.set_preview(model(preview.collect()));
    let unread = sample.skipped.iter().take(SAMPLE_ROWS).map(|s| SkippedLine {
        line: number(s.line),
        amount: s.field == SkippedField::Amount,
        quote: s.field == SkippedField::Quote,
        value: s.value.as_str().into(),
    });
    ui.set_unread(model(unread.collect()));
    ui.set_sample_rows(number(sample.rows.len()));
    publish_rules(kept, app);
}

fn open(kept: &mut Kept, app: &App, profile: BankProfile, rules: Vec<ImportRule>, global: bool, exists: bool) {
    let unset = [!exists && !global; 2];
    kept.draft = Some(Draft { profile, rules, global, exists, unset, sample: Sample::default(), file: None, unfolded: Vec::new() });
    reread(kept);
    let ui = app.global::<Importer>();
    if let Some(draft) = &mut kept.draft {
        ui.set_name(draft.profile.name.as_str().into());
        // A new profile starts from what the sample's names say.
        if !exists && !global {
            detect(draft);
        }
    }
    if !exists && !global {
        reread(kept);
    }
    ui.set_test(SharedString::default());
    ui.set_exists(exists);
    ui.set_saving(false);
    ui.set_editor(if global { ProfileEditor::Rules } else { ProfileEditor::Profile });
    publish(kept, app);
}

/// Closes the editor and drops what it held.
pub fn close(kept: &mut Kept, app: &App) {
    kept.draft = None;
    let ui = app.global::<Importer>();
    ui.set_editor(ProfileEditor::None);
    ui.set_doomed(SharedString::default());
    reset_models(&ui);
}

pub fn reset_models(ui: &Importer) {
    ui.set_columns(ModelRc::default());
    ui.set_lines(ModelRc::default());
    ui.set_preview(ModelRc::default());
    ui.set_unread(ModelRc::default());
    ui.set_rules(ModelRc::default());
    ui.set_rule_categories(ModelRc::default());
    ui.set_rule_category_leads(ModelRc::default());
    ui.set_rule_accounts(ModelRc::default());
    ui.set_rule_account_leads(ModelRc::default());
    ui.set_name(SharedString::default());
    ui.set_test(SharedString::default());
    ui.set_tested(TestResult::default());
    ui.set_sample_failure(ImportFailure::None);
    ui.set_sample_name(SharedString::default());
}

/// Reads a picked file as the open editor's example. A new profile whose columns nobody set yet takes them from
/// the file's names, as one made during an import does.
pub(super) fn take_sample(shared: &Shared, app: &App, path: PathBuf) {
    let name = super::name_of(&path);
    detail::run(
        shared,
        app,
        move |_| Ok(import::read_statement(&path)?),
        move |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_failure(ImportFailure::None);
            let bytes = match outcome {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return ui.set_sample_failure(ImportFailure::TooLarge),
                Err(e) => return detail::failed(app, &e),
            };
            let mut state = lock(shared);
            let Some(draft) = &mut state.import.draft else { return };
            draft.file = Some((name, Arc::new(bytes)));
            let fresh = !draft.exists && !draft.global && draft.unset == [true; 2];
            reread(&mut state.import);
            if let Some(draft) = state.import.draft.as_mut().filter(|_| fresh) {
                detect(draft);
                reread(&mut state.import);
            }
            publish(&state.import, app);
        },
    );
}

fn choose_sample(shared: &Shared, app: &App) {
    let dialog = async { rfd::AsyncFileDialog::new().add_filter("CSV", &["csv", "txt"]).pick_file().await };
    with_picked(shared, app, dialog, |shared, app, file| take_sample(shared, app, file.path().to_owned()));
}

/// Changes the draft; `format` says the sample has to be read again.
fn change(shared: &Shared, app: &App, format: bool, edit: impl FnOnce(&mut Draft)) {
    let mut state = lock(shared);
    let Some(draft) = &mut state.import.draft else { return };
    edit(draft);
    if format {
        reread(&mut state.import);
        publish(&state.import, app);
    } else {
        publish_rules(&state.import, app);
    }
}

fn pick_format(draft: &mut Draft, which: i32, picked: usize) {
    let p = &mut draft.profile;
    match which {
        0 => p.delimiter = DELIMITERS.get(picked).copied().unwrap_or(p.delimiter),
        1 => p.encoding = ENCODINGS.get(picked).map_or_else(|| p.encoding.clone(), |e| (*e).to_owned()),
        2 => p.decimal_separator = DECIMALS.get(picked).copied().unwrap_or(p.decimal_separator),
        _ => p.date_format = DATE_FORMATS.get(picked).map_or_else(|| p.date_format.clone(), |f| (*f).to_owned()),
    }
}

pub(super) fn new_rule(owner: Option<Uuid>) -> ImportRule {
    ImportRule {
        id: Uuid::now_v7(),
        bank_profile_id: owner,
        position: 0,
        field: RuleField::Counterparty,
        operator: RuleOperator::Contains,
        pattern: String::new(),
        description: None,
        category_id: None,
        transfer_account_id: None,
        kind: None,
    }
}

/// The type of a rule: 0 as the file says, 1 income, 2 expense, 3 a transfer with `other`.
fn set_kind(rule: &mut ImportRule, kind: i32, other: Option<Uuid>) {
    rule.kind = match kind {
        1 => Some(EntryKind::Income),
        2 => Some(EntryKind::Expense),
        _ => None,
    };
    rule.transfer_account_id = other.filter(|_| kind == 3);
    if rule.transfer_account_id.is_some() {
        rule.category_id = None;
    }
}

/// The list order is the rule order.
fn number_rules(rules: &mut [ImportRule]) {
    for (rule, position) in rules.iter_mut().zip(0..) {
        rule.position = position;
    }
}

fn save(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let name = ui.get_name().trim().to_owned();
    let (profile, rules, global) = {
        let kept = &lock(shared).import;
        let Some(draft) = &kept.draft else { return };
        if !draft.global && (name.is_empty() || !complete(draft)) {
            return;
        }
        let mut profile = BankProfile { name, ..draft.profile.clone() };
        // Without a sample the names the profile had stay.
        let line = usize::try_from(profile.header_lines).unwrap_or(0).checked_sub(1);
        let needed = profile.columns.date.max(profile.columns.amount);
        // A sample too narrow for the columns was not read with this profile's format.
        // The statement picked for an import may be another bank's: a saved profile takes its names only from a
        // file picked here, or when the way it reads files changed.
        let stored = kept.profile(profile.id);
        let reads = |p: &BankProfile| (p.delimiter, p.encoding.clone(), p.header_lines, p.columns.clone());
        let own_sample = draft.file.is_some() || stored.is_none_or(|p| reads(p) != reads(&draft.profile));
        if let Some(names) = line.and_then(|i| draft.sample.records.get(i)).filter(|r| own_sample && r.len() > needed) {
            profile.columns.header.clone_from(names);
        }
        (profile, draft.rules.clone(), draft.global)
    };
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    let id = profile.id;
    detail::run(
        shared,
        app,
        move |v| if global { wf::save_global_rules(v, rules).map(drop) } else { wf::save_bank_profile(v, profile, rules).map(drop) },
        move |shared, app, outcome| {
            app.global::<Importer>().set_saving(false);
            if let Err(e) = outcome {
                return detail::failed(app, &e);
            }
            {
                let kept = &mut lock(shared).import;
                close(kept, app);
                if !global {
                    kept.pick_profile(id);
                }
            }
            import::drop_review(shared, app);
            detail::toast(app, if global { ToastKind::RulesSaved } else { ToastKind::ProfileSaved }, 0, false, "");
            import::reload(shared, app);
        },
    );
}

/// Asks before a profile goes: the one at `at` in the list, else the edited one.
fn ask_delete(shared: &Shared, app: &App, at: i32) {
    let mut state = lock(shared);
    let found = match index(at) {
        Some(i) => state.import.profile_at(i),
        None => state.import.draft.as_ref().filter(|d| d.exists && !d.global).map(|d| (d.profile.id, d.profile.name.clone())),
    };
    let Some((id, name)) = found else { return };
    state.import.doomed = Some(id);
    let ui = app.global::<Importer>();
    ui.set_saving(false);
    ui.set_doomed(name.into());
}

fn delete(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    let Some(id) = lock(shared).import.doomed else { return };
    if ui.get_saving() {
        return;
    }
    ui.set_saving(true);
    detail::run(
        shared,
        app,
        move |v| wf::delete_bank_profile(v, id),
        |shared, app, outcome| {
            let ui = app.global::<Importer>();
            ui.set_saving(false);
            ui.set_doomed(SharedString::default());
            if let Err(e) = outcome {
                return detail::failed(app, &e);
            }
            close(&mut lock(shared).import, app);
            import::drop_review(shared, app);
            detail::toast(app, ToastKind::ProfileDeleted, 0, false, "");
            import::reload(shared, app);
        },
    );
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Importer>();
    callbacks!($ ui, shared, app);
    on!(on_new_profile, |s, app| open(&mut lock(s).import, &app, BankProfile::new(""), Vec::new(), false, false));
    on!(on_edit_profile, |s, app, at| {
        let kept = &mut lock(s).import;
        if let Some((profile, rules)) = index(at).and_then(|i| kept.profile_with_rules(i)) {
            open(kept, &app, profile, rules, false, true);
        }
    });
    on!(on_edit_rules, |s, app| {
        let kept = &mut lock(s).import;
        let rules = kept.globals.to_vec();
        // The profile only gives the sample a format: the one picked in the wizard.
        let profile = kept.picked_profile().unwrap_or_else(|| BankProfile::new(""));
        open(kept, &app, profile, rules, true, true);
    });
    on!(on_close_editor, |s, app| close(&mut lock(s).import, &app));
    on!(on_choose_sample, |s, app| choose_sample(s, &app));
    on!(on_save_editor, |s, app| save(s, &app));
    on!(on_typed, |s, app| publish_results(&lock(s).import, &app));
    on!(on_pick_format, |s, app, which, picked| change(s, &app, true, |d| {
        if let Some(i) = index(picked) {
            pick_format(d, which, i);
        }
    }));
    on!(on_assign, |s, app, column, role| change(s, &app, true, |d| {
        if let Some(i) = index(column) {
            assign(&mut d.profile.columns, &mut d.unset, i, role);
        }
    }));
    // The line already picked, picked again: the file names no columns.
    on!(on_pick_header, |s, app, line| change(s, &app, true, |d| {
        let line = u32::try_from(line).unwrap_or(0);
        d.profile.header_lines = if d.profile.header_lines == line { 0 } else { line };
    }));
    on!(on_detect, |s, app| change(s, &app, true, detect));
    on!(on_add_rule, |s, app| change(s, &app, false, |d| {
        d.rules.push(new_rule((!d.global).then_some(d.profile.id)));
        number_rules(&mut d.rules);
    }));
    on!(on_rule_field, |s, app, at, field| change(s, &app, false, |d| {
        if let Some(r) = index(at).and_then(|i| d.rules.get_mut(i)) {
            r.field = index(field).and_then(|f| FIELDS.get(f)).copied().unwrap_or(r.field);
        }
    }));
    on!(on_rule_operator, |s, app, at, operator| change(s, &app, false, |d| {
        if let Some(r) = index(at).and_then(|i| d.rules.get_mut(i)) {
            r.operator = index(operator).and_then(|o| OPERATORS.get(o)).copied().unwrap_or(r.operator);
        }
    }));
    on!(on_rule_category, |s, app, at, picked| {
        let mut state = lock(s);
        let kept = &mut state.import;
        let Some(draft) = &kept.draft else { return };
        let category = index(picked - 1).and_then(|i| offered(kept, &draft.rules).get(i).map(|(id, _)| *id));
        if let Some(r) = kept.draft.as_mut().and_then(|d| d.rules.get_mut(index(at)?)) {
            r.category_id = category;
        }
        publish_rules(kept, &app);
    });
    // A transfer needs an account at once; the first open one until another is picked.
    on!(on_rule_kind, |s, app, at, kind| {
        let mut state = lock(s);
        let kept = &mut state.import;
        let first = kept.accounts().find(|a| !a.archived).map(|a| a.id);
        if let Some(r) = kept.draft.as_mut().and_then(|d| d.rules.get_mut(index(at)?)) {
            let other = r.transfer_account_id.or(first);
            set_kind(r, kind, other);
        }
        publish_rules(kept, &app);
    });
    on!(on_rule_account, |s, app, at, picked| {
        let mut state = lock(s);
        let kept = &mut state.import;
        let Some(draft) = &kept.draft else { return };
        let other = index(picked).and_then(|i| others(kept, &draft.rules).get(i).map(|a| a.0));
        if let Some(r) = kept.draft.as_mut().and_then(|d| d.rules.get_mut(index(at)?)) {
            set_kind(r, 3, other.or(r.transfer_account_id));
        }
        publish_rules(kept, &app);
    });
    on!(on_rule_replace, |s, app, at, text| {
        let mut state = lock(s);
        if let Some(d) = state.import.draft.as_mut() {
            let Some(r) = index(at).and_then(|i| d.rules.get_mut(i)) else { return };
            r.description = Some(String::from(text.as_str())).filter(|t| !t.is_empty());
            // Emptying the field must not fold it away under the cursor.
            if !d.unfolded.contains(&r.id) {
                d.unfolded.push(r.id);
            }
        }
        publish_results(&state.import, &app);
    });
    on!(on_rule_extras, |s, app, at| change(s, &app, false, |d| {
        if let Some(id) = index(at).and_then(|i| d.rules.get(i)).map(|r| r.id) {
            match d.unfolded.iter().position(|u| *u == id) {
                Some(i) => drop(d.unfolded.remove(i)),
                None => d.unfolded.push(id),
            }
        }
    }));
    on!(on_general_rules_toggled, |s, app| change(s, &app, false, |d| d.profile.global_rules = !d.profile.global_rules));
    on!(on_rule_pattern, |s, app, at, text| {
        let mut state = lock(s);
        if let Some(r) = state.import.draft.as_mut().and_then(|d| d.rules.get_mut(index(at)?)) {
            r.pattern = text.into();
        }
        publish_results(&state.import, &app);
    });
    on!(on_move_rule, |s, app, at, by| change(s, &app, false, |d| {
        let (from, to) = (index(at), index(at.saturating_add(by)));
        if let (Some(from), Some(to)) = (from, to)
            && from < d.rules.len()
            && to < d.rules.len()
        {
            d.rules.swap(from, to);
            number_rules(&mut d.rules);
        }
    }));
    on!(on_delete_rule, |s, app, at| change(s, &app, false, |d| {
        if let Some(i) = index(at).filter(|i| *i < d.rules.len()) {
            d.rules.remove(i);
            number_rules(&mut d.rules);
        }
    }));
    on!(on_ask_delete, |s, app, at| ask_delete(s, &app, at));
    on!(on_delete_profile, |s, app| delete(s, &app));
    on!(on_keep, |s, app| {
        let kept = &mut lock(s).import;
        (kept.doomed, kept.rolling) = (None, None);
        let ui = app.global::<Importer>();
        ui.set_doomed(SharedString::default());
        ui.set_rolling(SharedString::default());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_move_or_add_up() {
        let (mut c, mut unset) = (Columns::default(), [true; 2]);
        assign(&mut c, &mut unset, 0, 0);
        assign(&mut c, &mut unset, 4, 1);
        assign(&mut c, &mut unset, 2, 3);
        assign(&mut c, &mut unset, 3, 3);
        assert_eq!((c.date, c.amount, unset, c.counterparty.clone()), (0, 4, [false; 2], vec![2, 3]));
        // Another role for the date's column frees the date.
        assign(&mut c, &mut unset, 0, 2);
        assert_eq!((unset, c.description.clone()), ([true, false], vec![0]));
        assign(&mut c, &mut unset, 3, 6);
        assert_eq!((c.counterparty.clone(), c.counterparty_iban.clone()), (vec![2], vec![3]));
        assign(&mut c, &mut unset, 3, 7);
        assert_eq!((c.counterparty_iban.clone(), c.bank_category.clone()), (vec![], vec![3]), "a column's role is replaced");
        assign(&mut c, &mut unset, 3, 8);
        assert!(c.bank_category.is_empty());
    }
}
