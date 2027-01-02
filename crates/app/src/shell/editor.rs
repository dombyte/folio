// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The dialog for a new or edited transaction. The texts typed live in the UI; choices, sums and
//! saving are here.

use super::chart::index;
use super::chart::model;
use super::german;
use super::with_picked;
use std::path::PathBuf;

use folio_core::{Account, AccountKind, Attachment, Category, Currency, EntryDraft, EntryKind, Posting, Recurring, Split, TransferDraft};
use folio_ui::{AmountHint, App, Detail, Editor, EditorFile, EditorPart, SplitHint, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use time::Date;
use uuid::Uuid;

use super::detail::{failed, run, toast};
use super::{Shared, lock, transactions};
use super::{dates, rows};
use crate::format;

const EXPENSE: i32 = 0;
const INCOME: i32 = 1;
const TRANSFER: i32 = 2;

#[derive(Debug, Clone, Default, PartialEq)]
struct Part {
    category: Option<Uuid>,
    amount: String,
}

/// The choices of the open dialog.
#[derive(Debug)]
pub struct Draft {
    /// The transaction being edited.
    editing: Option<Uuid>,
    /// What saving it would write before anything is changed.
    original: Option<wf::TransactionDraft>,
    /// The form as it opened, to tell whether closing it would lose input.
    start: Option<Form>,
    /// The recurring item and due date being recorded.
    due: Option<(Uuid, Date)>,
    kind: i32,
    /// The open accounts, and the ones the edited transaction uses.
    accounts: Vec<Account>,
    /// With the names the menus show.
    categories: Vec<(Category, String)>,
    account: Uuid,
    to: Option<Uuid>,
    category: Option<Uuid>,
    date: Date,
    /// The month the date picker shows.
    month: Date,
    /// Empty while not split.
    parts: Vec<Part>,
    files: Vec<PathBuf>,
    bad_file: bool,
    /// The edited transaction's files, each with whether saving removes it.
    kept: Vec<(Attachment, bool)>,
    /// Kept from an imported transaction; the form does not show it.
    iban: Option<String>,
    german: bool,
}

/// Everything in the form that can be changed.
#[derive(Debug, PartialEq)]
struct Form {
    texts: [SharedString; 4],
    kind: i32,
    account: Uuid,
    to: Option<Uuid>,
    category: Option<Uuid>,
    date: Date,
    parts: Vec<Part>,
    files: Vec<PathBuf>,
    dropped: Vec<bool>,
}

/// How the typed parts compare with the typed amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parts {
    /// No amount yet, or a part without one.
    Open,
    Left(i64),
    Over(i64),
    Complete,
}

fn compare(total: &str, parts: &[Part]) -> Parts {
    let Some(total) = format::parse_amount(total) else { return Parts::Open };
    let amounts: Vec<Option<i64>> = parts.iter().map(|p| format::parse_amount(&p.amount)).collect();
    let left = amounts.iter().flatten().fold(total, |left, a| left.saturating_sub(*a));
    match left {
        ..0 => Parts::Over(left.saturating_neg()),
        1.. => Parts::Left(left),
        0 if amounts.len() < 2 || amounts.contains(&None) => Parts::Open,
        0 => Parts::Complete,
    }
}

impl Draft {
    fn currency(&self, account: Uuid) -> Option<Currency> {
        self.accounts.iter().find(|a| a.id == account).map(|a| a.currency)
    }

    /// Where money can go: any other account.
    fn targets(&self) -> Vec<&Account> {
        self.accounts.iter().filter(|a| a.id != self.account).collect()
    }

    /// The currency arriving, where a transfer changes it.
    fn exchange(&self) -> Option<Currency> {
        let to = self.to.filter(|_| self.kind == TRANSFER).and_then(|id| self.currency(id));
        to.filter(|to| self.currency(self.account) != Some(*to))
    }

    fn fix_target(&mut self) {
        let targets = self.targets();
        let same = || targets.iter().find(|a| Some(a.currency) == self.currency(self.account)).or(targets.first());
        let to = self.to.filter(|to| targets.iter().any(|a| a.id == *to)).or_else(|| same().map(|a| a.id));
        self.to = to;
    }

    /// Makes this a transfer between `account` and the money to spend, of its currency if there is some;
    /// `false` without any.
    fn transfer(&mut self, account: Uuid, out: bool, preferred: Option<Uuid>) -> bool {
        let currency = self.currency(account);
        let money = |a: &&Account| spends(a.kind) && a.id != account;
        let own = |a: &&Account| money(a) && Some(a.currency) == currency;
        let preferred = preferred.and_then(|id| self.accounts.iter().find(|a| a.id == id)).filter(own);
        // A card only when nothing else is there: moving money off it is borrowing.
        let held = |a: &&Account| own(a) && a.kind != AccountKind::CreditCard;
        let found = preferred.filter(held).or_else(|| self.accounts.iter().find(held));
        let found = found.or_else(|| self.accounts.iter().find(own)).or_else(|| self.accounts.iter().find(money));
        let Some(money) = found.map(|a| a.id) else { return false };
        (self.account, self.to) = if out { (account, Some(money)) } else { (money, Some(account)) };
        self.kind = TRANSFER;
        true
    }

    /// The draft to save; `None` while something is missing.
    fn complete(&self, amount: &str, received: &str, payee: &str, description: &str) -> Option<wf::TransactionDraft> {
        let amount_cents = format::parse_amount(amount)?;
        // Pasted text may bring line breaks; a description is one line in every list.
        let description = description.trim().replace(['\r', '\n'], " ");
        if self.kind == TRANSFER {
            let to_account_id = self.to?;
            return Some(wf::TransactionDraft::Transfer(TransferDraft {
                from_account_id: self.account,
                to_account_id,
                date: self.date,
                amount_cents,
                received_cents: match self.exchange() {
                    Some(_) => Some(format::parse_amount(received)?),
                    None => None,
                },
                description,
            }));
        }
        let splits = if self.parts.is_empty() {
            Vec::new()
        } else {
            if compare(amount, &self.parts) != Parts::Complete {
                return None;
            }
            self.parts
                .iter()
                .map(|p| Some(Split { category_id: p.category, amount_cents: format::parse_amount(&p.amount)? }))
                .collect::<Option<_>>()?
        };
        Some(wf::TransactionDraft::Entry(EntryDraft {
            account_id: self.account,
            date: self.date,
            kind: if self.kind == INCOME { EntryKind::Income } else { EntryKind::Expense },
            amount_cents,
            description,
            category_id: self.category.filter(|_| splits.is_empty()),
            counterparty: Some(payee.trim().to_owned()).filter(|p| !p.is_empty()),
            counterparty_iban: self.iban.clone(),
            splits,
        }))
    }

    fn form(&self, ui: &Editor<'_>) -> Form {
        Form {
            texts: [ui.get_amount(), ui.get_received(), ui.get_payee(), ui.get_description()],
            kind: self.kind,
            account: self.account,
            to: self.to,
            category: self.category,
            date: self.date,
            parts: self.parts.clone(),
            files: self.files.clone(),
            dropped: self.kept.iter().map(|k| k.1).collect(),
        }
    }

    /// The category's place in the menu, after "No category".
    fn category_index(&self, id: Option<Uuid>) -> i32 {
        id.and_then(|id| self.categories.iter().position(|(c, _)| c.id == id)).and_then(|i| i32::try_from(i + 1).ok()).unwrap_or(0)
    }

    fn category_at(&self, index: i32) -> Option<Uuid> {
        usize::try_from(index).ok()?.checked_sub(1).and_then(|i| self.categories.get(i)).map(|(c, _)| c.id)
    }
}

fn names(accounts: &[&Account]) -> ModelRc<SharedString> {
    model(accounts.iter().map(|a| SharedString::from(a.name.as_str())).collect::<Vec<_>>())
}

fn position(accounts: &[&Account], id: Option<Uuid>) -> i32 {
    accounts.iter().position(|a| Some(a.id) == id).and_then(|i| i32::try_from(i).ok()).unwrap_or(0)
}

/// Whether the dialog may save, and where a split stands.
fn judge(draft: &Draft, app: &App) {
    let ui = app.global::<Editor>();
    let amount = ui.get_amount();
    let received = ui.get_received();
    ui.set_valid(draft.complete(&amount, &received, "", "").is_some());
    let arriving = draft.exchange().zip(format::parse_amount(&received)).filter(|_| format::groups_thousands(&received));
    let text = arriving.map(|(c, cents)| format::money(cents, c, draft.german).trim_start_matches('+').to_owned());
    ui.set_received_read(text.unwrap_or_default().into());
    // Says how the amount was read where it may not be what was meant, and why saving is off.
    let (read, text) = match format::parse_amount(&amount) {
        Some(c) if format::groups_thousands(&amount) => {
            let signed = if draft.kind == EXPENSE { -c } else { c };
            let text = draft.currency(draft.account).map(|cur| format::money(signed, cur, draft.german)).unwrap_or_default();
            // A transfer has no sign.
            let text = if draft.kind == TRANSFER { text.trim_start_matches('+').to_owned() } else { text };
            (AmountHint::Reads, text)
        }
        None if !amount.trim().is_empty() => (AmountHint::Unreadable, format::amount_input(1250, draft.german)),
        _ => (AmountHint::None, String::new()),
    };
    ui.set_amount_hint(read);
    ui.set_amount_read(text.into());
    let (hint, cents) = match compare(&amount, &draft.parts) {
        Parts::Left(c) if !draft.parts.is_empty() => (SplitHint::Left, c),
        Parts::Over(c) if !draft.parts.is_empty() => (SplitHint::Over, c),
        _ => (SplitHint::None, 0),
    };
    ui.set_split_hint(hint);
    let text = draft.currency(draft.account).map(|c| format::money(cents, c, draft.german));
    // The hint says which way it is off; the sign would only confuse.
    ui.set_split_amount(text.unwrap_or_default().trim_start_matches(['+', '−']).into());
}

/// Puts every choice of the draft on screen.
fn show(draft: &Draft, app: &App) {
    let ui = app.global::<Editor>();
    ui.set_entry_kind(draft.kind);
    let (first, last) = match draft.editing {
        // A due payment is money in or out, like the item it comes from.
        None if draft.due.is_some() && draft.kind == TRANSFER => (TRANSFER, TRANSFER),
        None if draft.due.is_some() => (EXPENSE, INCOME),
        None => (EXPENSE, TRANSFER),
        // An edit keeps a transfer a transfer and a single entry single.
        Some(_) if draft.kind == TRANSFER => (TRANSFER, TRANSFER),
        Some(_) => (EXPENSE, INCOME),
    };
    ui.set_first_kind(first);
    ui.set_last_kind(last);
    ui.set_editing(draft.editing.is_some());
    ui.set_recording(draft.due.is_some());
    let accounts: Vec<&Account> = draft.accounts.iter().collect();
    ui.set_accounts(names(&accounts));
    ui.set_account_leads(rows::account_leads(accounts.iter().map(|a| a.kind)));
    ui.set_account(position(&accounts, Some(draft.account)));
    let targets = draft.targets();
    ui.set_to_accounts(names(&targets));
    ui.set_to_account_leads(rows::account_leads(targets.iter().map(|a| a.kind)));
    ui.set_to_account(position(&targets, draft.to));
    let currency = draft.currency(draft.account);
    ui.set_currency(currency.map(|c| SharedString::from(format::symbol(&c))).unwrap_or_default());
    ui.set_received_currency(draft.exchange().map(|c| SharedString::from(format::symbol(&c))).unwrap_or_default());
    ui.set_categories(model(draft.categories.iter().map(|(_, n)| SharedString::from(n.as_str())).collect::<Vec<_>>()));
    let all = draft.categories.iter().map(|(c, _)| c);
    ui.set_category_leads(rows::category_leads(all, draft.categories.iter().map(|(c, _)| c.id)));
    ui.set_category(draft.category_index(draft.category));
    ui.set_date(dates::parts(draft.date));
    ui.set_date_key(dates::key(draft.date));
    ui.set_today(dates::key(dates::today()));
    ui.set_month(dates::month_of(draft.month));
    ui.set_split(!draft.parts.is_empty());
    let parts = draft.parts.iter().map(|p| EditorPart { category: draft.category_index(p.category), amount: p.amount.as_str().into() });
    let parts: Vec<EditorPart> = parts.collect();
    // As many as before are changed where they are: new fields would take the keyboard with them.
    let shown = ui.get_parts();
    if shown.row_count() == parts.len() {
        for (i, part) in parts.into_iter().enumerate() {
            if shown.row_data(i).as_ref() != Some(&part) {
                shown.set_row_data(i, part);
            }
        }
    } else {
        ui.set_parts(model(parts));
    }
    let files = draft.files.iter().map(|f| EditorFile {
        name: f.file_name().map_or_else(SharedString::default, |n| n.to_string_lossy().as_ref().into()),
        image: !f.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")),
        dropped: false,
    });
    ui.set_files(model(files.collect::<Vec<_>>()));
    ui.set_bad_file(draft.bad_file);
    let kept = draft.kept.iter().map(|(f, dropped)| EditorFile {
        name: f.file_name.as_str().into(),
        image: !f.file_name.to_lowercase().ends_with(".pdf"),
        dropped: *dropped,
    });
    ui.set_kept(model(kept.collect::<Vec<_>>()));
    ui.set_dropping(i32::try_from(draft.kept.iter().filter(|k| k.1).count()).unwrap_or(i32::MAX));
    judge(draft, app);
}

/// The transaction, the account on its other side, its files, and what it changes there.
type Edited = (Posting, Option<Uuid>, Vec<Attachment>, Option<i64>);

/// What the dialog starts from, read from the workspace.
struct Opened {
    accounts: Vec<Account>,
    categories: Vec<Category>,
    edited: Option<Edited>,
}

fn read(workspace: &mut wf::Workspace, edit: Option<Uuid>) -> wf::Result<Opened> {
    let edited = match edit {
        Some(id) => wf::transaction_detail(workspace, id, None)?
            .map(|d| (d.row.entry, d.row.other_account, d.attachments.into_iter().map(|(f, _)| f).collect(), d.row.other_amount)),
        None => None,
    };
    Ok(Opened { accounts: wf::accounts(workspace)?, categories: wf::categories(workspace)?, edited })
}

/// The draft for `opened`; `None` without an account to record on.
fn draft(opened: Opened, due: Option<&(Recurring, Date)>, preferred: Option<Uuid>, german: bool) -> Option<Draft> {
    let Opened { accounts, categories, edited } = opened;
    let item = due.map(|(r, _)| r);
    let entry = edited.as_ref().map(|(e, ..)| e);
    let mut used_accounts: Vec<Uuid> = edited.iter().flat_map(|(e, other, ..)| [Some(e.account_id), *other]).flatten().collect();
    // An item keeps its account and category, so an archived one is refused rather than swapped.
    used_accounts.extend(item.into_iter().flat_map(|r| [Some(r.account_id), r.to_account_id]).flatten());
    let mut used: Vec<Uuid> = entry.iter().flat_map(|e| e.parts().filter_map(|p| p.category_id)).collect();
    used.extend(item.and_then(|r| r.category_id));
    let accounts: Vec<Account> = accounts.into_iter().filter(|a| !a.archived || used_accounts.contains(&a.id)).collect();
    let categories = rows::category_names(&categories).into_iter().filter(|(c, _)| !c.archived || used.contains(&c.id)).collect();
    // Only what is edited or already due may sit on an investment or asset without one being picked.
    let kept = entry.is_some() || item.is_some();
    let other = || accounts.iter().find(|a| kept || !a.kind.is_valued());
    let fallback = || accounts.iter().find(|a| spends(a.kind)).or_else(other).map(|a| a.id);
    // The last one used or filtered for may be valued: money paid out of it would go unnoticed.
    let usable = |id: &Uuid| accounts.iter().any(|a| a.id == *id && (entry.is_some() || !a.kind.is_valued()));
    let first = preferred.filter(usable).or_else(fallback)?;
    let today = dates::today();
    let mut draft = Draft {
        editing: None,
        original: None,
        start: None,
        due: None,
        kind: EXPENSE,
        accounts,
        categories,
        account: first,
        to: None,
        category: None,
        date: today,
        month: today,
        parts: Vec::new(),
        files: Vec::new(),
        bad_file: false,
        kept: Vec::new(),
        iban: None,
        german,
    };
    if let Some((e, other, files, _)) = edited {
        draft.editing = Some(e.id);
        draft.date = e.date;
        draft.month = e.date;
        draft.category = e.category_id;
        draft.iban = e.counterparty_iban.clone();
        draft.kept = files.into_iter().map(|f| (f, false)).collect();
        draft.parts =
            e.splits.iter().map(|p| Part { category: p.category_id, amount: format::amount_input(p.amount_cents, german) }).collect();
        draft.account = e.account_id;
        draft.kind = match e.kind {
            EntryKind::Expense => EXPENSE,
            EntryKind::Income => INCOME,
            EntryKind::Transfer => {
                // Either half may have been picked; money leaves the one that is negative.
                let (from, to) = if e.amount_cents < 0 { (Some(e.account_id), other) } else { (other, Some(e.account_id)) };
                draft.account = from.unwrap_or(e.account_id);
                draft.to = to;
                TRANSFER
            }
        };
    }
    if let Some((r, date)) = due {
        let suggested = wf::due_draft(r, *date);
        draft.due = Some((r.id, *date));
        draft.account = r.account_id;
        draft.category = r.category_id;
        draft.kind = if suggested.kind == EntryKind::Income { INCOME } else { EXPENSE };
        if r.to_account_id.is_some() {
            (draft.kind, draft.to) = (TRANSFER, r.to_account_id);
        }
        (draft.date, draft.month) = (*date, *date);
    }
    draft.fix_target();
    Some(draft)
}

/// Money that payments are made from.
pub(super) fn spends(kind: AccountKind) -> bool {
    !kind.is_valued() && kind != AccountKind::Loan
}

/// Opens the dialog for a transfer into `account`, or with `out` out of it.
pub(super) fn move_money(shared: &Shared, app: &App, account: Uuid, out: bool, cents: Option<i64>) {
    open(shared, app, None, Some(Seed::Move(account, out, cents)));
}

/// Opens the dialog to record the due date `date` of `item`.
pub(super) fn record(shared: &Shared, app: &App, item: Recurring, date: Date) {
    open(shared, app, None, Some(Seed::Due(item, date)));
}

/// Opens the dialog for a new transaction on `day`.
pub(super) fn new_on(shared: &Shared, app: &App, day: Date) {
    open(shared, app, None, Some(Seed::Day(day)));
}

/// What a new transaction starts from.
enum Seed {
    Due(Recurring, Date),
    Day(Date),
    /// The edited transaction again, as a new one of today and without its files.
    Copy,
    /// A transfer into the account, or with `true` out of it, with the amount where one is suggested.
    Move(Uuid, bool, Option<i64>),
}

/// Opens the dialog, empty, filled with the transaction `edit`, or started from `seed`.
fn open(shared: &Shared, app: &App, edit: Option<Uuid>, seed: Option<Seed>) {
    if app.global::<Editor>().get_open() {
        return;
    }
    let preferred = {
        let state = lock(shared);
        transactions::picked_account(&state).or(state.last_account)
    };
    let german = german(app);
    run(
        shared,
        app,
        move |workspace| read(workspace, edit),
        move |shared, app, outcome| {
            let ui = app.global::<Editor>();
            if ui.get_open() {
                return;
            }
            let opened = match outcome {
                Ok(opened) => opened,
                Err(e) => return failed(app, &e),
            };
            if edit.is_some() && opened.edited.is_none() {
                return;
            }
            // Either half of a transfer may be edited; the form asks what left first.
            let halves = opened.edited.as_ref().map(|(e, .., other)| match other.filter(|_| e.amount_cents > 0) {
                Some(left) => (left, e.amount_cents),
                None => (e.amount_cents, other.unwrap_or_default()),
            });
            let mut received = halves.map(|(_, arrived)| format::amount_input(arrived, german)).unwrap_or_default();
            let (amount, payee, description) = opened.edited.as_ref().map_or_else(Default::default, |(e, ..)| {
                let amount = format::amount_input(halves.map_or(e.amount_cents, |(left, _)| left), german);
                (amount, e.counterparty.clone().unwrap_or_default(), e.description.clone())
            });
            let copy = matches!(seed, Some(Seed::Copy));
            let (due, day, moved) = match seed {
                Some(Seed::Due(item, date)) => (Some((item, date)), None, None),
                Some(Seed::Day(day)) => (None, Some(day), None),
                Some(Seed::Move(account, out, cents)) => (None, None, Some((account, out, cents))),
                Some(Seed::Copy) | None => (None, None, None),
            };
            // A due date fills the dialog as its item says.
            let (amount, payee, description) = due.as_ref().map_or((amount, payee, description), |(r, date)| {
                let suggested = wf::due_draft(r, *date);
                let amount = format::amount_input(r.amount_cents.saturating_abs(), german);
                (amount, suggested.counterparty.unwrap_or_default(), suggested.description)
            });
            let Some(mut draft) = draft(opened, due.as_ref(), preferred, german) else {
                return super::accounts::add_first(shared, app, true);
            };
            // The dialog offers this only where there is money of the currency; it may be gone meanwhile.
            let mut amount = amount;
            if let Some((account, out, cents)) = moved {
                if !draft.transfer(account, out, preferred) {
                    return;
                }
                if let Some(cents) = cents {
                    // Between currencies the gap is the target's: what arrives, while what leaves is still open.
                    let field = if !out && draft.exchange().is_some() { &mut received } else { &mut amount };
                    *field = format::amount_input(cents, german);
                }
            }
            if let Some(day) = day {
                (draft.date, draft.month) = (day, day);
            }
            if copy {
                (draft.editing, draft.date, draft.month) = (None, dates::today(), dates::today());
                draft.kept.clear();
            }
            // Only an exchange has a figure of its own for what arrives.
            if draft.exchange().is_none() {
                received.clear();
            }
            draft.original = draft.editing.and_then(|_| draft.complete(&amount, &received, &payee, &description));
            ui.set_received(received.into());
            ui.set_amount(amount.into());
            ui.set_payee(payee.into());
            ui.set_description(description.into());
            ui.set_saving(false);
            show(&draft, app);
            draft.start = Some(draft.form(&ui));
            lock(shared).editor = Some(draft);
            ui.set_open(true);
        },
    );
}

fn close(shared: &Shared, app: &App) {
    lock(shared).editor = None;
    forget(app);
}

/// Empties the dialog; also for a closed workspace.
pub fn forget(app: &App) {
    let ui = app.global::<Editor>();
    ui.set_open(false);
    ui.set_saving(false);
    ui.set_discarding(false);
    ui.set_amount(Default::default());
    ui.set_received(Default::default());
    ui.set_received_read(Default::default());
    ui.set_received_currency(Default::default());
    ui.set_payee(Default::default());
    ui.set_account_leads(Default::default());
    ui.set_to_account_leads(Default::default());
    ui.set_category_leads(Default::default());
    ui.set_categories(Default::default());
    ui.set_accounts(Default::default());
    ui.set_to_accounts(Default::default());
    ui.set_description(Default::default());
    ui.set_parts(ModelRc::default());
    ui.set_files(ModelRc::default());
}

/// Changes the draft and shows it.
fn change(shared: &Shared, app: &App, f: impl FnOnce(&mut Draft, &Editor<'_>)) {
    let mut state = lock(shared);
    let Some(draft) = &mut state.editor else { return };
    let ui = app.global::<Editor>();
    if ui.get_saving() {
        return;
    }
    f(draft, &ui);
    show(draft, app);
}

/// What was typed changed the sums only: the fields stay as they are.
fn typed(shared: &Shared, app: &App) {
    if let Some(draft) = &lock(shared).editor {
        judge(draft, app);
    }
}

/// Reads the picked files and saves them with the draft.
fn write(
    workspace: &mut wf::Workspace,
    draft: wf::TransactionDraft,
    editing: Option<Uuid>,
    due: Option<(Uuid, Date)>,
    files: &[PathBuf],
    remove: Vec<Uuid>,
) -> wf::Result<wf::Saved> {
    let read = |f: &PathBuf| -> wf::Result<wf::NewFile> {
        // Refused by type or size before it is read.
        wf::check_attachment_file(f)?;
        let name = f.file_name().map_or_default(|n| n.to_string_lossy().into_owned());
        let content = std::fs::read(f).map_err(|_| wf::Error::UnsupportedAttachment(wf::AttachmentRefusal::Unreadable))?;
        Ok(wf::NewFile { name, content })
    };
    let add = files.iter().map(read).collect::<wf::Result<Vec<_>>>()?;
    wf::save_transaction(workspace, wf::SaveTransaction { draft, editing, due, add, remove })
}

/// Saves the dialog. Removing files asks first; `confirmed` is the answer to that.
fn save(shared: &Shared, app: &App, again: bool, confirmed: bool) {
    let ui = app.global::<Editor>();
    if ui.get_saving() || ui.get_discarding() || ui.get_asking() != confirmed {
        return;
    }
    let state = lock(shared);
    let Some(draft) = &state.editor else { return };
    let Some(saved) = draft.complete(&ui.get_amount(), &ui.get_received(), &ui.get_payee(), &ui.get_description()) else { return };
    let (editing, due, files, account) = (draft.editing, draft.due, draft.files.clone(), draft.account);
    let remove: Vec<Uuid> = draft.kept.iter().filter(|k| k.1).map(|k| k.0.id).collect();
    // Nothing changed: writing it would add a reversal and a new version for nothing.
    let unchanged = draft.original.as_ref() == Some(&saved) && files.is_empty() && remove.is_empty();
    // A corrected category of a payee is offered for the others too.
    let corrected = match (&draft.original, &saved) {
        (Some(wf::TransactionDraft::Entry(old)), wf::TransactionDraft::Entry(new))
            if old.splits.is_empty() && new.splits.is_empty() && old.category_id != new.category_id =>
        {
            new.counterparty.clone().zip(new.category_id).map(|(payee, category)| super::detail::Offer {
                payee,
                kind: new.kind,
                from: old.category_id,
                category,
                ids: Vec::new(),
            })
        }
        _ => None,
    };
    drop(state);
    if unchanged {
        return close(shared, app);
    }
    let again = again && editing.is_none() && due.is_none();
    if !remove.is_empty() && !confirmed {
        return ui.set_asking(true);
    }
    ui.set_asking(false);
    ui.set_saving(true);
    run(
        shared,
        app,
        move |workspace| write(workspace, saved, editing, due, &files, remove),
        move |shared, app, outcome| {
            let ui = app.global::<Editor>();
            ui.set_saving(false);
            let wf::Saved { entry, undo } = match outcome {
                Ok(done) => done,
                Err(wf::Error::UnsupportedAttachment(_)) => return toast(app, ToastKind::FileNotAttached, 0, false, ""),
                Err(e) => return failed(app, &e),
            };
            let entry = Some(entry);
            lock(shared).last_account = Some(account);
            if again {
                // Same kind, account and day; everything about the one just saved goes.
                ui.set_amount(Default::default());
                ui.set_received(Default::default());
                ui.set_payee(Default::default());
                ui.set_description(Default::default());
                change(shared, app, |d, ui| {
                    d.category = None;
                    d.parts.clear();
                    d.files.clear();
                    d.bad_file = false;
                    d.start = Some(d.form(ui));
                });
                ui.set_round(ui.get_round().wrapping_add(1));
            } else {
                close(shared, app);
            }
            let kind = if editing.is_some() { ToastKind::Edited } else { ToastKind::Saved };
            let offered = undo.is_some();
            match undo {
                Some(inverse) => super::detail::remember(shared, inverse),
                None => super::detail::forget_history(shared),
            }
            toast(app, kind, 0, offered, "");
            // The details follow an edit to the new version.
            if let (Some(_), Some(new)) = (editing, entry)
                && !app.global::<Detail>().get_selected().is_empty()
            {
                super::detail::select(shared, app, new);
                if let Some(offer) = corrected {
                    super::detail::offer(shared, app, offer);
                }
            }
            super::main_window::changed(shared, app);
        },
    );
}

fn add_files(shared: &Shared, app: &App) {
    let dialog = async { rfd::AsyncFileDialog::new().add_filter("PDF, PNG, JPEG", &["pdf", "png", "jpg", "jpeg"]).pick_files().await };
    with_picked(shared, app, dialog, |shared, app, picked| {
        change(shared, app, |draft, _| {
            draft.bad_file = false;
            for file in picked {
                let path = file.path().to_owned();
                // Checked now, so saving does not fail on it after the entry is written.
                match wf::check_attachment_file(&path) {
                    Ok(_) if !draft.files.contains(&path) => draft.files.push(path),
                    Ok(_) => {}
                    Err(_) => draft.bad_file = true,
                }
            }
        });
    });
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Editor>();
    callbacks!($ ui, shared, app);
    on!(on_new_transaction, |s, app| open(s, &app, None, None));
    on!(on_duplicate, |s, app| {
        if let Ok(id) = Uuid::parse_str(&app.global::<Detail>().get_selected()) {
            open(s, &app, Some(id), Some(Seed::Copy));
        }
    });
    on!(on_edit, |s, app| {
        if let Ok(id) = Uuid::parse_str(&app.global::<Detail>().get_selected()) {
            open(s, &app, Some(id), None);
        }
    });
    on!(on_cancel, |s, app| {
        let ui = app.global::<Editor>();
        if ui.get_saving() {
            return;
        }
        // Typed input is only thrown away on a yes.
        let changed = |d: &Draft| {
            let mut now = d.form(&ui);
            if let (None, Some(start)) = (d.editing, &d.start) {
                now.kind = start.kind;
            }
            d.start != Some(now)
        };
        if lock(s).editor.as_ref().is_some_and(changed) {
            ui.set_discarding(true);
        } else {
            close(s, &app);
        }
    });
    on!(on_discard, |s, app| close(s, &app));
    on!(on_typed, |s, app| typed(s, &app));
    on!(on_pick_kind, |s, app, kind| change(s, &app, |d, _| {
        d.kind = kind;
        if kind == TRANSFER {
            d.parts.clear();
        }
    }));
    on!(on_pick_account, |s, app, i| change(s, &app, |d, _| {
        if let Some(a) = index(i).and_then(|i| d.accounts.get(i)) {
            d.account = a.id;
            d.fix_target();
        }
    }));
    on!(on_pick_to, |s, app, i| change(s, &app, |d, _| {
        d.to = index(i).and_then(|i| d.targets().get(i).map(|a| a.id));
    }));
    on!(on_pick_category, |s, app, i| change(s, &app, |d, _| d.category = d.category_at(i)));
    on!(on_open_date, |s, app| change(s, &app, |d, _| d.month = d.date));
    on!(on_page_month, |s, app, by| change(s, &app, |d, _| d.month = dates::month_from(d.month, by).unwrap_or(d.month)));
    on!(on_pick_date, |s, app, key| change(s, &app, |d, _| d.date = dates::day(key).unwrap_or(d.date)));
    on!(on_toggle_split, |s, app| change(s, &app, |d, ui| {
        if d.parts.is_empty() {
            let amount = format::parse_amount(&ui.get_amount()).map(|c| format::amount_input(c, d.german)).unwrap_or_default();
            d.parts = vec![Part { category: d.category, amount }, Part::default()];
        } else {
            d.category = d.parts.first().and_then(|p| p.category);
            d.parts.clear();
        }
    }));
    on!(on_part_typed, |s, app, i, text| {
        if let Some(d) = &mut lock(s).editor
            && let Some(p) = index(i).and_then(|i| d.parts.get_mut(i))
        {
            p.amount = text.into();
        }
        typed(s, &app);
    });
    on!(on_part_category, |s, app, i, category| change(s, &app, |d, _| {
        let id = d.category_at(category);
        if let Some(p) = index(i).and_then(|i| d.parts.get_mut(i)) {
            p.category = id;
        }
    }));
    on!(on_add_part, |s, app| change(s, &app, |d, ui| {
        // A new part starts with what is left, so the last one needs no typing.
        let amount = match compare(&ui.get_amount(), &d.parts) {
            Parts::Left(left) => format::amount_input(left, d.german),
            _ => String::new(),
        };
        d.parts.push(Part { category: None, amount });
    }));
    on!(on_remove_part, |s, app, i| change(s, &app, |d, _| {
        if let Some(i) = index(i).filter(|i| *i < d.parts.len() && d.parts.len() > 2) {
            d.parts.remove(i);
        }
    }));
    on!(on_add_files, |s, app| add_files(s, &app));
    on!(on_remove_file, |s, app, i| change(s, &app, |d, _| {
        if let Some(i) = index(i).filter(|i| *i < d.files.len()) {
            d.files.remove(i);
        }
    }));
    on!(on_save, |s, app, again| save(s, &app, again, false));
    on!(on_save_confirmed, |s, app| save(s, &app, false, true));
    on!(on_toggle_kept, |s, app, i| change(s, &app, |d, _| {
        if let Some(k) = index(i).and_then(|i| d.kept.get_mut(i)) {
            k.1 = !k.1;
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_is_complete_only_when_the_parts_add_up() {
        let of = |total: &str, parts: &[&str]| {
            compare(total, &parts.iter().map(|a| Part { category: None, amount: (*a).to_owned() }).collect::<Vec<_>>())
        };
        assert_eq!(of("", &["1", "2"]), Parts::Open);
        assert_eq!(of("80", &["52", ""]), Parts::Left(2800));
        assert_eq!(of("80", &["52", "30"]), Parts::Over(200));
        assert_eq!(of("80", &["80", ""]), Parts::Open);
        assert_eq!(of("80", &["80"]), Parts::Open);
        assert_eq!(of("80", &["52", "28,00"]), Parts::Complete);
        // Beyond what `f32` holds exactly.
        assert_eq!(of("200000,01", &["200000", "0,01"]), Parts::Complete);
    }

    #[test]
    fn a_new_transaction_starts_on_money_to_spend() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = wf::create_workspace(&dir.path().join("v")).unwrap();
        let day = dates::today();
        wf::create_valued_account(&mut v, "Auto", AccountKind::Asset, Currency::EUR, 100, day, None).unwrap();
        wf::create_account(&mut v, "Bank loan", AccountKind::Loan, Currency::EUR, -100, None).unwrap();
        let giro = wf::create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        assert_eq!(draft(read(&mut v, None).unwrap(), None, None, false).unwrap().account, giro);
        // Nor on the asset that was used or filtered for last.
        let car = wf::accounts(&mut v).unwrap().iter().find(|a| a.name == "Auto").unwrap().id;
        assert_eq!(draft(read(&mut v, None).unwrap(), None, Some(car), false).unwrap().account, giro);
    }

    #[test]
    fn paying_in_and_taking_out_go_opposite_ways() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = wf::create_workspace(&dir.path().join("v")).unwrap();
        let day = dates::today();
        let car = wf::create_valued_account(&mut v, "Car", AccountKind::Asset, Currency::EUR, 100, day, None).unwrap();
        let giro = wf::create_account(&mut v, "Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        for (out, from, to) in [(false, giro, car), (true, car, giro)] {
            let mut d = draft(read(&mut v, None).unwrap(), None, None, false).unwrap();
            assert!(d.transfer(car, out, None));
            assert_eq!((d.kind, d.account, d.to), (TRANSFER, from, Some(to)));
        }
    }

    #[test]
    fn a_transfer_is_edited_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = wf::create_workspace(&dir.path().join("v")).unwrap();
        let kind = folio_core::AccountKind::Checking;
        let from = wf::create_account(&mut workspace, "A", kind, Currency::EUR, 0, None).unwrap();
        let to = wf::create_account(&mut workspace, "B", kind, Currency::EUR, 0, None).unwrap();
        wf::create_account(&mut workspace, "C", kind, Currency::try_from("USD".to_owned()).unwrap(), 0, None).unwrap();
        let date = dates::today();
        let new = TransferDraft {
            from_account_id: from,
            to_account_id: to,
            date,
            amount_cents: 500,
            received_cents: None,
            description: "x".into(),
        };
        let moved = write(&mut workspace, wf::TransactionDraft::Transfer(new), None, None, &[], Vec::new()).unwrap().entry;

        let d = draft(read(&mut workspace, Some(moved)).unwrap(), None, None, true).unwrap();
        assert_eq!((d.kind, d.account, d.to), (TRANSFER, from, Some(to)));
        assert_eq!(d.targets().len(), 2, "also into another currency");
        let saved = d.complete("7,50", "", "", "y").unwrap();
        let shown = write(&mut workspace, saved, d.editing, None, &[], Vec::new()).unwrap().entry;
        let row = wf::transaction_detail(&mut workspace, shown, Some(to)).unwrap().unwrap().row;
        assert!(row.entry.account_id == to && row.entry.amount_cents == 750);
        // Into another currency the form needs both amounts.
        let mut d = draft(read(&mut workspace, Some(shown)).unwrap(), None, None, true).unwrap();
        let dollars = d.targets().iter().find(|a| a.currency != Currency::EUR).unwrap().id;
        d.to = Some(dollars);
        assert!(d.complete("7,50", "", "", "y").is_none());
        let saved = d.complete("7,50", "8,10", "", "y").unwrap();
        let exchanged = write(&mut workspace, saved, d.editing, None, &[], Vec::new()).unwrap().entry;
        let row = wf::transaction_detail(&mut workspace, exchanged, Some(dollars)).unwrap().unwrap().row;
        assert_eq!((row.entry.amount_cents, row.other_amount), (810, Some(-750)));
    }

    #[test]
    fn an_edit_keeps_what_the_form_does_not_show() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = wf::create_workspace(&dir.path().join("v")).unwrap();
        let account = wf::create_account(&mut workspace, "A", folio_core::AccountKind::Checking, Currency::EUR, 0, None).unwrap();
        let bill = dir.path().join("bill.pdf");
        std::fs::write(&bill, b"%PDF-1.7").unwrap();
        let first = EntryDraft {
            account_id: account,
            date: dates::today(),
            kind: EntryKind::Expense,
            amount_cents: 100,
            description: "x".into(),
            category_id: None,
            counterparty: Some("Shop".into()),
            counterparty_iban: Some("DE89370400440532013000".into()),
            splits: Vec::new(),
        };
        let first = || wf::TransactionDraft::Entry(first.clone());
        // All or nothing: a file that cannot be read leaves no transaction behind.
        let gone = dir.path().join("gone.pdf");
        assert!(write(&mut workspace, first(), None, None, &[bill.clone(), gone], Vec::new()).is_err());
        assert_eq!(wf::account_balances(&mut workspace).unwrap()[0].1, 0);
        let id = write(&mut workspace, first(), None, None, std::slice::from_ref(&bill), Vec::new()).unwrap().entry;
        let d = draft(read(&mut workspace, Some(id)).unwrap(), None, None, false).unwrap();
        assert_eq!(d.kept.len(), 1);
        let new = write(&mut workspace, d.complete("2", "", "Shop", "x").unwrap(), d.editing, None, &[], Vec::new()).unwrap().entry;
        let found = wf::transaction_detail(&mut workspace, new, None).unwrap().unwrap();
        assert_eq!(found.row.entry.counterparty_iban.as_deref(), Some("DE89370400440532013000"));
        assert_eq!(found.attachments.len(), 1);
    }
}
