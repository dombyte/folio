// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The transaction list: what the filters ask for, and a model that loads the rows in view page by page.

use super::chart::model;
use super::german;
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use folio_core::{Account, Category, Currency};
use folio_ui::{App, Expense, ListState, Page, RangePick, RowKind, Transactions, TxRow};
use folio_workflow as wf;
use folio_workflow::jobs::Priority;
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString};
use time::Date;
use uuid::Uuid;

use super::dates::{Period, day, key, today};
use super::figures::{self, marked};
use super::rows::{category, category_filter, category_leads, category_names, category_place, entry_row};
use super::{Shared, back, detail, lock, showing};
use crate::format;

/// Rows per page, and how many pages stay in memory.
const PAGE: usize = 100;
const KEPT: usize = 6;
/// How long typing pauses before a search runs.
pub(super) const DEBOUNCE: Duration = Duration::from_millis(250);

/// What the user picked; kept while the workspace is open.
#[derive(Debug, Clone, Default)]
pub struct Picked {
    account: Option<Uuid>,
    category: wf::CategoryFilter,
    period: Period,
    /// Set by the search in the top bar; it covers all history.
    search: String,
    /// Only what one import made, over all history, with what the page calls it.
    import: Option<(Uuid, String)>,
}

impl Picked {
    fn filter(&self, today: Date) -> wf::ListFilter {
        let (from, to) = if !self.search.trim().is_empty() || self.import.is_some() { (None, None) } else { self.period.bounds(today) };
        let (account, category, search) = (self.account, self.category, self.search.clone());
        let import_run = self.import.as_ref().map(|(id, _)| *id);
        wf::ListFilter { from, to, account, category, search, import_run }
    }
}

/// Stops filtering by categories that are gone, or follows them into the one that took them over.
pub(super) fn forget_categories(shared: &Shared, app: &App, gone: &[Uuid], into: Option<Uuid>) {
    let mut state = lock(shared);
    let wf::CategoryFilter::Only(id) = state.picked.category else { return };
    if !gone.contains(&id) {
        return;
    }
    state.picked.category = into.map_or(wf::CategoryFilter::Any, wf::CategoryFilter::Only);
    let picked = state.picked.clone();
    drop(state);
    show_picked(app, &picked);
}

/// Stops filtering by an account that is gone.
pub(super) fn forget_account(shared: &Shared, app: &App, id: Uuid) {
    let mut state = lock(shared);
    if state.picked.account != Some(id) {
        return;
    }
    state.picked.account = None;
    let picked = state.picked.clone();
    drop(state);
    show_picked(app, &picked);
}

/// Starts the list afresh on one account, or on one category, over `days` if given.
pub(super) fn pick_only(shared: &Shared, app: &App, account: Option<Uuid>, category: Option<(Uuid, Option<(Date, Date)>)>) {
    let mut picked = Picked { account, ..Picked::default() };
    if let Some((id, days)) = category {
        picked.category = wf::CategoryFilter::Only(id);
        if let Some((from, to)) = days {
            picked.period = Period::Custom(from, to);
        }
    }
    start_over(shared, app, picked);
}

/// Starts the list afresh on the days `from` to `to`, narrowed to an account and categories.
pub(super) fn pick_within(shared: &Shared, app: &App, account: Option<Uuid>, category: wf::CategoryFilter, from: Date, to: Date) {
    start_over(shared, app, Picked { account, category, period: Period::Custom(from, to), ..Picked::default() });
}

/// Starts the list afresh on what `term` finds in all history.
pub(super) fn pick_search(shared: &Shared, app: &App, term: String) {
    start_over(shared, app, Picked { search: term, ..Picked::default() });
}

/// Starts the list afresh on what one import made; `label` names it.
pub(super) fn pick_import(shared: &Shared, app: &App, run: Uuid, label: String) {
    start_over(shared, app, Picked { import: Some((run, label)), ..Picked::default() });
}

/// Starts the list afresh on the days `from` to `to`.
pub(super) fn pick_days(shared: &Shared, app: &App, from: Date, to: Date) {
    start_over(shared, app, Picked { period: Period::Custom(from, to), ..Picked::default() });
}

fn start_over(shared: &Shared, app: &App, picked: Picked) {
    lock(shared).picked = picked.clone();
    show_picked(app, &picked);
    let ui = app.global::<Transactions>();
    ui.set_epoch(ui.get_epoch().wrapping_add(1));
}

/// One day of the list, its currencies merged.
#[derive(Debug, Clone, PartialEq)]
struct Day {
    date: Date,
    /// Rows of the day, and of all days before it in the list.
    entries: usize,
    before: usize,
}

fn days_of(sums: &[wf::DaySum]) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for s in sums {
        if days.last().is_none_or(|d| d.date != s.date) {
            let before = days.last().map_or(0, |d| d.before + d.entries);
            days.push(Day { date: s.date, entries: 0, before });
        }
        if let Some(day) = days.last_mut() {
            day.entries += s.count;
        }
    }
    days
}

fn joined(sums: &[(Currency, i64)], separator: &str, german: bool) -> SharedString {
    sums.iter().map(|(c, cents)| format::money(*cents, *c, german)).collect::<Vec<_>>().join(separator).into()
}

#[derive(Debug, Default)]
struct Totals {
    income: Vec<(Currency, i64)>,
    expenses: Vec<(Currency, i64)>,
    net: Vec<(Currency, i64)>,
    count: usize,
}

impl Totals {
    fn of(sums: &[wf::DaySum]) -> Self {
        let mut t = Self::default();
        for s in sums {
            figures::add(&mut t.income, s.currency, s.income_cents);
            figures::add(&mut t.expenses, s.currency, s.expense_cents);
            figures::add(&mut t.net, s.currency, s.income_cents.saturating_add(s.expense_cents));
            t.count += s.count;
        }
        t
    }
}

/// Expenses the panel names while nothing is selected.
const LARGEST: usize = 3;

/// What the worker read for one filter.
struct Loaded {
    sums: Vec<wf::DaySum>,
    first: Vec<wf::ListRow>,
    accounts: Vec<Account>,
    /// Beside `accounts`, for the filter.
    balances: Vec<i64>,
    categories: Vec<Category>,
    largest: Vec<wf::ListRow>,
    /// The workspace holds no transaction at all.
    empty: bool,
    /// The totals hold converted amounts.
    converted: bool,
}

fn load(workspace: &mut wf::Workspace, filter: &wf::ListFilter) -> wf::Result<Loaded> {
    let sums = wf::transaction_days(workspace, filter)?;
    let first = match sums.first() {
        Some(day) => wf::transaction_page(workspace, filter, day.date, 0, PAGE)?,
        None => Vec::new(),
    };
    let empty = sums.is_empty() && wf::transaction_page(workspace, &wf::ListFilter::default(), Date::MAX, 0, 1)?.is_empty();
    let largest = wf::largest_expenses(workspace, filter, LARGEST)?;
    let converted = converted(workspace, filter)?;
    let mut with_balances = wf::account_balances(workspace)?;
    super::rows::by_group(&mut with_balances, |(a, _)| a);
    let (accounts, balances): (Vec<_>, Vec<_>) = with_balances.into_iter().unzip();
    Ok(Loaded { sums, first, largest, accounts, balances, categories: wf::categories(workspace)?, empty, converted })
}

/// Whether the totals under `filter` are in the main currency only by converting.
fn converted(workspace: &mut wf::Workspace, filter: &wf::ListFilter) -> wf::Result<bool> {
    let main = wf::main_currency(workspace)?;
    Ok(filter.account.is_none() && wf::accounts(workspace)?.iter().any(|a| a.currency != main))
}

#[derive(Default)]
struct Cache {
    pages: VecDeque<(usize, Vec<wf::ListRow>)>,
    pending: HashSet<usize>,
}

/// The list as flat rows, one per transaction, read a page at a time.
pub struct ListModel {
    /// The query it answers; pages of an earlier one are not asked for.
    query: u64,
    days: Vec<Day>,
    totals: Totals,
    converted: bool,
    accounts: Vec<Account>,
    /// Beside `accounts`, for the filter.
    balances: Vec<i64>,
    categories: Vec<(Category, String)>,
    filter: wf::ListFilter,
    german: Cell<bool>,
    cache: RefCell<Cache>,
    /// Asks for a page: its number, and where it starts.
    fetch: Box<dyn Fn(usize, Date, usize)>,
    notify: ModelNotify,
}

impl ListModel {
    /// The index of the day holding transaction `n`.
    fn day_of(&self, n: usize) -> usize {
        self.days.partition_point(|d| d.before <= n).saturating_sub(1)
    }

    fn request(&self, page: usize) {
        if !self.cache.borrow_mut().pending.insert(page) {
            return;
        }
        let first = page * PAGE;
        if let Some(day) = self.days.get(self.day_of(first)) {
            (self.fetch)(page, day.date, first - day.before);
        }
    }

    /// Takes a page in. False when it holds fewer rows than the day sums promised: the data changed,
    /// and the page stays asked for until the whole list is read again.
    fn insert(&self, page: usize, rows: Vec<wf::ListRow>) -> bool {
        let count = rows.len();
        if count < self.totals.count.saturating_sub(page * PAGE).min(PAGE) {
            return false;
        }
        {
            let mut cache = self.cache.borrow_mut();
            cache.pending.remove(&page);
            cache.pages.retain(|(p, _)| *p != page);
            cache.pages.push_back((page, rows));
            if cache.pages.len() > KEPT {
                cache.pages.pop_front();
            }
        }
        for n in page * PAGE..page * PAGE + count {
            self.notify.row_changed(n);
        }
        true
    }

    /// `Parent › Child` and the colour of the top category.
    pub fn category(&self, id: Option<Uuid>) -> (Option<SharedString>, Option<slint::Color>) {
        category(&self.categories, id)
    }

    pub fn money(&self, cents: i64, currency: Currency) -> SharedString {
        format::money(cents, currency, self.german.get()).into()
    }

    pub fn entry_row(&self, row: &wf::ListRow, last: bool) -> TxRow {
        entry_row(row, &self.accounts, &self.categories, self.filter.category, self.german.get(), last)
    }

    /// The totals and menus, which live outside the rows.
    fn publish(&self, app: &App) {
        let ui = app.global::<Transactions>();
        let german = self.german.get();
        ui.set_income(marked(joined(&self.totals.income, " · ", german).into(), self.converted));
        ui.set_expenses(marked(joined(&self.totals.expenses, " · ", german).into(), self.converted));
        ui.set_net(marked(joined(&self.totals.net, " · ", german).into(), self.converted));
        ui.set_total(i32::try_from(self.totals.count).unwrap_or(i32::MAX));
        let accounts: Vec<SharedString> = self.accounts.iter().map(|a| a.name.as_str().into()).collect();
        ui.set_accounts(model(accounts));
        ui.set_account_leads(super::rows::filter_leads(self.accounts.iter().zip(self.balances.iter().copied()), self.german.get()));
        let categories: Vec<SharedString> = self.menu_categories().map(|(_, name)| name.as_str().into()).collect();
        ui.set_categories(model(categories));
        let all = self.categories.iter().map(|(c, _)| c);
        ui.set_category_leads(category_leads(all, self.menu_categories().map(|(c, _)| c.id)));
    }

    /// Open ones, and the one the list is filtered by.
    fn menu_categories(&self) -> impl Iterator<Item = &(Category, String)> {
        let picked = self.filter.category;
        self.categories.iter().filter(move |(c, _)| !c.archived || picked == wf::CategoryFilter::Only(c.id))
    }
}

impl Model for ListModel {
    type Data = TxRow;

    fn row_count(&self) -> usize {
        self.days.last().map_or(0, |d| d.before + d.entries)
    }

    fn row_data(&self, row: usize) -> Option<TxRow> {
        if row >= self.row_count() {
            return None;
        }
        let last = row + 1 == self.row_count();
        let page = row / PAGE;
        let found = {
            let cache = self.cache.borrow();
            cache.pages.iter().find(|(p, _)| *p == page).and_then(|(_, rows)| rows.get(row % PAGE)).map(|r| self.entry_row(r, last))
        };
        Some(found.unwrap_or_else(|| {
            self.request(page);
            TxRow { kind: RowKind::Loading, last, ..TxRow::default() }
        }))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Runs `f` on the list that is shown, if there is one.
pub fn with_list<R>(app: &App, f: impl FnOnce(&ListModel) -> R) -> Option<R> {
    app.global::<Transactions>().get_rows().as_any().downcast_ref::<ListModel>().map(f)
}

/// Reads the list again for what is picked now. The rows shown stay until the answer is there.
pub fn reload(shared: &Shared, app: &App) {
    // Going to the page reads it again, so nothing is read for a list nobody sees.
    if !showing(app, Page::Transactions) {
        return;
    }
    let state = lock(shared);
    let Some(session) = &state.session else { return };
    let (latest, generation) = (Arc::clone(&state.latest), state.generation);
    let query = latest.fetch_add(1, Ordering::SeqCst) + 1;
    let today = today();
    let filter = state.picked.filter(today);
    app.global::<Transactions>().set_busy(true);
    let (shared, weak) = (Arc::clone(shared), app.as_weak());
    let asked = filter.clone();
    let current = Arc::clone(&latest);
    session.runner.submit_with(
        Priority::User,
        // A search that was overtaken while it waited returns at once, so nothing else waits behind it.
        move |workspace| if current.load(Ordering::SeqCst) == query { load(workspace, &asked).map(Some) } else { Ok(None) },
        move |outcome| {
            back(&shared, &weak, generation, move |shared, app| {
                if latest.load(Ordering::SeqCst) != query {
                    return;
                }
                app.global::<Transactions>().set_busy(false);
                match outcome {
                    Ok(Some(loaded)) => show(shared, app, query, filter, loaded),
                    Ok(None) => {}
                    Err(e) => fail(app, &e),
                }
            });
        },
    );
}

fn fail(app: &App, error: &wf::Error) {
    let ui = app.global::<Transactions>();
    ui.set_error(detail::error_text(app, error));
    ui.set_state(ListState::Failed);
}

fn show(shared: &Shared, app: &App, query: u64, filter: wf::ListFilter, loaded: Loaded) {
    let (s, weak, asked) = (Arc::clone(shared), app.as_weak(), filter.clone());
    let fetch = move |page, newest, skip| fetch_page(&s, &weak, query, asked.clone(), page, newest, skip);
    let days = days_of(&loaded.sums);
    let de = german(app);
    let largest = loaded.largest.iter().map(|r| {
        let e = &r.entry;
        let title = e.counterparty.as_deref().filter(|p| !p.is_empty()).unwrap_or(&e.description);
        Expense {
            id: e.id.to_string().into(),
            title: title.into(),
            date: format::date(e.date).into(),
            amount: format::money(e.amount_cents, e.currency, de).into(),
        }
    });
    app.global::<Transactions>().set_largest(model(largest.collect()));
    let state = match (days.is_empty(), loaded.empty) {
        (false, _) => ListState::Ready,
        (true, false) => ListState::NothingFound,
        (true, true) => ListState::NoTransactions,
    };
    let model = ListModel {
        query,
        totals: Totals::of(&loaded.sums),
        converted: loaded.converted,
        categories: category_names(&loaded.categories),
        accounts: loaded.accounts,
        balances: loaded.balances,
        days,
        filter,
        german: Cell::new(german(app)),
        cache: RefCell::new(Cache { pages: VecDeque::from([(0, loaded.first)]), pending: HashSet::new() }),
        fetch: Box::new(fetch),
        notify: ModelNotify::default(),
    };
    let ui = app.global::<Transactions>();
    model.publish(app);
    let position = |at: Option<usize>, offset: usize| at.and_then(|i| i32::try_from(i + offset).ok()).unwrap_or(0);
    let picked = lock(shared).picked.clone();
    ui.set_account(position(model.accounts.iter().position(|a| Some(a.id) == picked.account), 1));
    ui.set_category(category_place(picked.category, model.menu_categories().map(|(c, _)| c.id)));
    ui.set_rows(ModelRc::from(Rc::new(model)));
    ui.set_state(state);
}

fn fetch_page(shared: &Shared, app: &slint::Weak<App>, query: u64, filter: wf::ListFilter, page: usize, newest: Date, skip: usize) {
    let state = lock(shared);
    let Some(session) = &state.session else { return };
    let (latest, generation) = (Arc::clone(&state.latest), state.generation);
    let (shared, app) = (Arc::clone(shared), app.clone());
    session.runner.submit_with(
        Priority::User,
        move |workspace| {
            if latest.load(Ordering::SeqCst) != query {
                return Ok(None);
            }
            wf::transaction_page(workspace, &filter, newest, skip, PAGE).map(Some)
        },
        move |outcome| {
            back(&shared, &app, generation, move |shared, app| {
                // A page stays marked as asked for after a failure or for a list about to be replaced,
                // so it is not asked for in a loop.
                match outcome {
                    Ok(Some(rows)) => {
                        if with_list(app, |list| list.query != query || list.insert(page, rows)) == Some(false) {
                            reload(shared, app);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => fail(app, &e),
                }
            });
        },
    );
}

/// Formats what is shown again after the language changed.
pub fn retranslate(app: &App) {
    let german = german(app);
    with_list(app, |list| {
        list.german.set(german);
        list.publish(app);
        list.notify.reset();
    });
}

/// Income and expenses as the tiles total them, one line per currency.
pub(super) fn sums(workspace: &mut wf::Workspace, filter: &wf::ListFilter, german: bool) -> wf::Result<[String; 2]> {
    let converted = converted(workspace, filter)?;
    let t = Totals::of(&wf::transaction_days(workspace, filter)?);
    Ok([t.income, t.expenses].map(|s| marked(joined(&s, "\n", german).into(), converted).into()))
}

/// The account the list is filtered to.
pub(super) fn picked_account(state: &super::State) -> Option<Uuid> {
    state.picked.account
}

/// The filter of what is listed now.
pub(super) fn filter(shared: &Shared) -> wf::ListFilter {
    lock(shared).picked.filter(today())
}

/// Forgets the list and the picked filters of a closed workspace.
pub fn reset(app: &App) {
    let ui = app.global::<Transactions>();
    ui.set_rows(ModelRc::default());
    ui.set_state(ListState::Loading);
    ui.set_total(0);
    ui.set_asked(folio_ui::PlainExport::None);
    ui.set_busy(false);
    ui.set_accounts(ModelRc::default());
    ui.set_account_leads(ModelRc::default());
    ui.set_categories(ModelRc::default());
    ui.set_category_leads(ModelRc::default());
    ui.set_largest(ModelRc::default());
    show_picked(app, &Picked::default());
    ui.set_account(0);
    ui.set_category(0);
}

fn show_picked(app: &App, picked: &Picked) {
    let ui = app.global::<Transactions>();
    ui.set_period(picked.period.index());
    ui.set_period_at(picked.period.at(today()));
    let (from, to) = match picked.period {
        Period::Custom(from, to) => (key(from), key(to)),
        // The picker marks what has passed of it.
        Period::Since(from) => (key(from), key(today())),
        _ => (0, 0),
    };
    ui.set_custom_from(from);
    ui.set_custom_to(to);
    ui.set_search(picked.search.as_str().into());
    ui.set_import(picked.import.as_ref().map(|(_, label)| label.as_str()).unwrap_or_default().into());
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Transactions>();
    callbacks!($ ui, shared, app);
    // Changes what is picked, then reads the list for it.
    fn pick(shared: &Shared, app: &App, change: impl FnOnce(&mut Picked)) {
        let mut state = lock(shared);
        change(&mut state.picked);
        let picked = state.picked.clone();
        drop(state);
        show_picked(app, &picked);
        let ui = app.global::<Transactions>();
        ui.set_epoch(ui.get_epoch().wrapping_add(1));
        reload(shared, app);
    }
    on!(on_shown, |s, app| {
        pick(s, &app, |_| {});
        // The details name accounts and categories as the list does.
        detail::refresh(s, &app);
    });
    on!(on_pick_account, |s, app, index| {
        let at = usize::try_from(index - 1).ok();
        let id = with_list(&app, |list| at.and_then(|i| list.accounts.get(i)).map(|a| a.id)).flatten();
        pick(s, &app, |p| p.account = id);
    });
    on!(on_pick_category, |s, app, index| {
        let listed = with_list(&app, |list| category_filter(index, list.menu_categories().map(|(c, _)| c.id)));
        // Before the first list there are only the two fixed places.
        let category = listed.unwrap_or_else(|| category_filter(index, []));
        pick(s, &app, |p| p.category = category);
    });
    on!(on_pick_period, |s, app, index| {
        let period = usize::try_from(index).ok().and_then(|i| Period::ALL.get(i).copied()).unwrap_or_default();
        // A picked period is meant, also the one already set: it ends the look at one import.
        pick(s, &app, |p| {
            (p.period, p.import) = (period, None);
            p.search.clear();
        });
    });
    on!(on_step_period, |s, app, by| pick(s, &app, |p| {
        (p.period, p.import) = (p.period.step(by), None);
        p.search.clear();
    }));
    on!(on_include_earlier, |s, app| pick(s, &app, |p| {
        let today = today();
        let (from, to) = (p.period.step(-1).bounds(today).0, p.period.bounds(today).1);
        // The running month has no end.
        if let Some(from) = from {
            p.period = to.map_or(Period::Since(from), |to| Period::Custom(from, to));
        }
    }));
    on!(on_apply_range, |s, app| {
        let range = app.global::<RangePick>();
        let (from, to) = (range.get_from(), range.get_to());
        // One click alone means that day.
        if let (Some(from), Some(to)) = (day(from), day(if to == 0 { from } else { to })) {
            pick(s, &app, |p| {
                (p.period, p.import) = (Period::Custom(from, to), None);
                p.search.clear();
            });
        }
    });
    on!(on_clear, |s, app| pick(s, &app, |p| *p = Picked::default()));
    on!(on_clear_search, |s, app| pick(s, &app, |p| p.search.clear()));
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn a_short_page_is_not_asked_for_again() {
        let asked = Rc::new(Cell::new(0));
        let counted = Rc::clone(&asked);
        let list = ListModel {
            query: 1,
            days: vec![Day { date: date!(2026 - 01 - 15), entries: 150, before: 0 }],
            totals: Totals { count: 150, ..Totals::default() },
            converted: false,
            accounts: Vec::new(),
            balances: Vec::new(),
            categories: Vec::new(),
            filter: wf::ListFilter::default(),
            german: Cell::new(false),
            cache: RefCell::default(),
            fetch: Box::new(move |_, _, _| counted.set(counted.get() + 1)),
            notify: ModelNotify::default(),
        };
        assert!(list.row_data(0).unwrap().kind == RowKind::Loading);
        assert!(!list.insert(0, Vec::new()), "fewer rows than the day holds");
        for _ in 0..3 {
            assert!(list.row_data(0).unwrap().kind == RowKind::Loading);
        }
        assert_eq!(asked.get(), 1);
    }
}
