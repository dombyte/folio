// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The categories page: its two levels, the form, and merging, archiving and deleting.

use std::collections::HashSet;

use folio_core::{Category, Color};
use folio_ui::{App, ArchivedCategory, Categories, CategoriesState, CategoryDialog, CategoryGroup, Main, Page, SubCategory, ToastKind};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use uuid::Uuid;

use super::rows;
use super::showing;
use super::{Shared, detail, lock, main_window, transactions};

/// The colours the form offers: the design's category colours, as light mode shows them.
pub(super) const COLOURS: [Color; 12] = [
    Color([0x1D, 0x6F, 0xD6]),
    Color([0x12, 0x80, 0x5A]),
    Color([0xB7, 0x79, 0x1F]),
    Color([0x7C, 0x5C, 0xD6]),
    Color([0xC2, 0x41, 0x0C]),
    Color([0x6B, 0x72, 0x80]),
    Color([0x0E, 0x74, 0x90]),
    Color([0xBE, 0x18, 0x5D]),
    Color([0x4D, 0x7C, 0x0F]),
    Color([0x43, 0x38, 0xCA]),
    Color([0x9F, 0x12, 0x39]),
    Color([0x92, 0x40, 0x0E]),
];
/// The icons of the suggested categories, in their order.
const STARTER_ICONS: [&str; 8] = ["cart", "home", "car", "film", "medical", "bag", "shield", "coins"];

/// What the page keeps between reads.
#[derive(Debug, Default)]
pub struct Kept {
    all: Vec<Category>,
    counts: Vec<wf::CategoryCount>,
    /// `counts` is the answer of the last count asked for.
    counted: bool,
    /// The change just made moved no transaction: the next read need not count again.
    keep_counts: bool,
    /// The top categories whose sub-categories are folded away.
    folded: HashSet<Uuid>,
    /// The category of the open form or question; none for a new one.
    target: Option<Uuid>,
    /// The colours of the open form, and what the parent list and the merge list stand for.
    colours: Vec<Color>,
    parents: Vec<Uuid>,
    targets: Vec<Uuid>,
    /// Counts reads; the answer to an overtaken one is dropped.
    query: u64,
}

impl Kept {
    fn find(&self, id: Uuid) -> Option<&Category> {
        self.all.iter().find(|c| c.id == id)
    }

    fn count(&self, id: Uuid) -> (usize, usize) {
        self.counts.iter().find(|c| c.category == id).map_or((0, 0), |c| (c.own, c.with_subs))
    }

    /// The categories by name.
    fn sorted(&self) -> Vec<&Category> {
        let mut all: Vec<&Category> = self.all.iter().collect();
        all.sort_by_key(|c| c.name.to_lowercase());
        all
    }

    /// "Parent › Child" for sub-categories, the plain name otherwise.
    fn qualified(&self, c: &Category) -> String {
        match c.parent_id.and_then(|id| self.find(id)) {
            Some(parent) => format!("{} › {}", parent.name, c.name),
            None => c.name.clone(),
        }
    }

    /// The colour a category shows: its top category's.
    fn colour(&self, c: &Category) -> (slint::Color, bool) {
        let colour = c.parent_id.and_then(|id| self.find(id)).map_or(c.color, |p| p.color);
        (colour.map(rows::rgb).unwrap_or_default(), colour.is_some())
    }

    /// The icon a category wears: its top category's.
    fn icon(&self, c: &Category) -> i32 {
        let top = c.parent_id.and_then(|id| self.find(id));
        rows::icon_number(top.map_or(c.icon.as_deref(), |p| p.icon.as_deref()))
    }

    /// Where `from` can be merged into: no archived one, itself or its own sub-category; with
    /// sub-categories of its own only into a top category.
    fn merge_targets(&self, from: Uuid) -> Vec<&Category> {
        let has_subs = self.all.iter().any(|c| c.parent_id == Some(from));
        let mut targets: Vec<&Category> = self
            .all
            .iter()
            .filter(|c| !c.archived && c.id != from && c.parent_id != Some(from) && !(has_subs && c.parent_id.is_some()))
            .collect();
        targets.sort_by_key(|c| self.qualified(c).to_lowercase());
        targets
    }

    fn groups(&self) -> Vec<CategoryGroup> {
        let active: Vec<&Category> = self.sorted().into_iter().filter(|c| !c.archived).collect();
        let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        active
            .iter()
            .filter(|c| c.parent_id.is_none())
            .map(|top| {
                let (colour, coloured) = self.colour(top);
                let subs: Vec<SubCategory> = active
                    .iter()
                    .filter(|c| c.parent_id == Some(top.id))
                    .map(|c| SubCategory {
                        id: c.id.to_string().into(),
                        name: c.name.as_str().into(),
                        count: count(self.count(c.id).1),
                        colour,
                        coloured,
                    })
                    .collect();
                CategoryGroup {
                    id: top.id.to_string().into(),
                    name: top.name.as_str().into(),
                    count: count(self.count(top.id).1),
                    colour,
                    coloured,
                    icon: self.icon(top),
                    open: !self.folded.contains(&top.id),
                    subs: ModelRc::new(VecModel::from(subs)),
                }
            })
            .collect()
    }

    fn archived(&self) -> Vec<ArchivedCategory> {
        let mut all: Vec<ArchivedCategory> = self
            .all
            .iter()
            .filter(|c| c.archived)
            .map(|c| {
                let (colour, coloured) = self.colour(c);
                ArchivedCategory { id: c.id.to_string().into(), name: self.qualified(c).into(), colour, coloured, icon: self.icon(c) }
            })
            .collect();
        all.sort_by_key(|c| c.name.to_lowercase());
        all
    }
}

fn publish(shared: &Shared, app: &App) {
    let (groups, archived) = {
        let state = lock(shared);
        (state.categories.groups(), state.categories.archived())
    };
    let ui = app.global::<Categories>();
    ui.set_folding(groups.iter().any(|g| g.subs.row_count() > 0));
    ui.set_groups(ModelRc::new(VecModel::from(groups)));
    ui.set_archived(ModelRc::new(VecModel::from(archived)));
    ui.set_state(CategoriesState::Ready);
}

/// Reads the page again if it is the one on screen.
pub fn reload(shared: &Shared, app: &App) {
    // Taken even when the page is not shown, so that it cannot outlive its change.
    let keep = std::mem::take(&mut lock(shared).categories.keep_counts);
    if !showing(app, Page::Categories) {
        return;
    }
    let keep = {
        let kept = &mut lock(shared).categories;
        kept.counted &= keep;
        kept.counted
    };
    // Counting reads the whole history.
    let read = move |v: &mut wf::Workspace| Ok((wf::categories(v)?, (!keep).then(|| wf::category_counts(v)).transpose()?));
    detail::latest(
        shared,
        app,
        |s| &mut s.categories.query,
        read,
        move |shared, app, outcome| match outcome {
            Ok((all, counts)) => {
                let mut state = lock(shared);
                state.categories.all = all;
                if let Some(counts) = counts {
                    state.categories.counts = counts;
                    state.categories.counted = true;
                }
                drop(state);
                publish(shared, app);
            }
            Err(e) => {
                let ui = app.global::<Categories>();
                ui.set_error(detail::error_text(app, &e));
                ui.set_state(CategoriesState::Failed);
            }
        },
    );
}

/// Forgets what the closed workspace was showing.
pub fn reset(app: &App) {
    let ui = app.global::<Categories>();
    ui.set_dialog(CategoryDialog::None);
    ui.set_state(CategoriesState::Loading);
    ui.set_groups(ModelRc::default());
    ui.set_archived(ModelRc::default());
    ui.set_parents(ModelRc::default());
    ui.set_parent_leads(ModelRc::default());
    ui.set_targets(ModelRc::default());
    ui.set_target_leads(ModelRc::default());
    ui.set_archive_open(false);
    ui.set_name(SharedString::default());
    ui.set_target(SharedString::default());
}

/// Folds a top category's sub-categories away or back, changing its row in place so that the
/// keyboard stays on the button.
fn toggle(shared: &Shared, app: &App, index: i32) {
    let groups = app.global::<Categories>().get_groups();
    let Ok(index) = usize::try_from(index) else { return };
    let Some(mut group) = groups.row_data(index) else { return };
    group.open = !group.open;
    if let Ok(id) = Uuid::parse_str(&group.id) {
        let folded = &mut lock(shared).categories.folded;
        if group.open {
            folded.remove(&id)
        } else {
            folded.insert(id)
        };
    }
    groups.set_row_data(index, group);
}

fn check(app: &App) {
    let ui = app.global::<Categories>();
    ui.set_valid(!ui.get_name().trim().is_empty());
}

/// The form for `edited`, or for a new category under `parent`.
fn open_form(shared: &Shared, app: &App, edited: Option<Uuid>, parent: Option<Uuid>) {
    let ui = app.global::<Categories>();
    let mut state = lock(shared);
    let kept = &mut state.categories;
    let edited = edited.and_then(|id| kept.find(id).cloned());
    let tops: Vec<(Uuid, SharedString)> =
        kept.sorted().into_iter().filter(|c| !c.archived && c.parent_id.is_none()).map(|c| (c.id, c.name.as_str().into())).collect();
    let mut colours = COLOURS.to_vec();
    let picked = match &edited {
        // A colour from elsewhere stays one of the choices; none stays none.
        Some(c) => c.color.map(|own| {
            colours.iter().position(|x| *x == own).unwrap_or_else(|| {
                colours.push(own);
                colours.len() - 1
            })
        }),
        None => Some(kept.all.iter().filter(|c| c.parent_id.is_none()).count() % COLOURS.len()),
    };
    let parent_index = parent.and_then(|p| tops.iter().position(|(id, _)| *id == p)).map_or(0, |i| i + 1);
    kept.parents = tops.iter().map(|(id, _)| *id).collect();
    let parent_leads = rows::category_leads(kept.all.iter(), kept.parents.iter().copied());
    kept.target = edited.as_ref().map(|c| c.id);
    kept.colours = colours.clone();
    drop(state);
    ui.set_editing(edited.is_some());
    ui.set_child(edited.as_ref().is_some_and(|c| c.parent_id.is_some()));
    ui.set_name(edited.as_ref().map(|c| c.name.as_str()).unwrap_or_default().into());
    ui.set_parents(ModelRc::new(VecModel::from(tops.into_iter().map(|(_, name)| name).collect::<Vec<_>>())));
    ui.set_parent(i32::try_from(parent_index).unwrap_or(0));
    ui.set_colours(ModelRc::new(VecModel::from(colours.into_iter().map(rows::rgb).collect::<Vec<_>>())));
    ui.set_colour(picked.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
    ui.set_icon(rows::icon_number(edited.as_ref().and_then(|c| c.icon.as_deref())));
    ui.set_parent_leads(parent_leads);
    ui.set_saving(false);
    check(app);
    ui.set_dialog(CategoryDialog::Form);
}

fn ask(shared: &Shared, app: &App, id: Uuid, dialog: CategoryDialog) {
    let ui = app.global::<Categories>();
    let mut state = lock(shared);
    let kept = &mut state.categories;
    let Some(c) = kept.find(id).cloned() else { return };
    let subs = kept.all.iter().filter(|x| x.parent_id == Some(id));
    let subs = match dialog {
        CategoryDialog::Archive => subs.filter(|x| !x.archived).count(),
        _ => subs.count(),
    };
    // A merge moves what names the category itself; deleting takes its sub-categories along.
    let (own, with_subs) = kept.count(id);
    let doomed = if dialog == CategoryDialog::Merge { own } else { with_subs };
    let targets: Vec<(Uuid, SharedString)> = kept.merge_targets(id).into_iter().map(|c| (c.id, kept.qualified(c).into())).collect();
    kept.targets = targets.iter().map(|(id, _)| *id).collect();
    kept.target = Some(id);
    let name = c.name;
    drop(state);
    ui.set_target(name.into());
    ui.set_doomed(i32::try_from(doomed).unwrap_or(i32::MAX));
    ui.set_doomed_subs(i32::try_from(subs).unwrap_or(i32::MAX));
    let all = lock(shared).categories.all.clone();
    ui.set_target_leads(rows::category_leads(all.iter(), targets.iter().map(|(id, _)| *id)));
    ui.set_targets(ModelRc::new(VecModel::from(targets.into_iter().map(|(_, name)| name).collect::<Vec<_>>())));
    ui.set_into(0);
    ui.set_saving(false);
    ui.set_dialog(dialog);
}

fn close(app: &App) {
    let ui = app.global::<Categories>();
    ui.set_saving(false);
    ui.set_dialog(CategoryDialog::None);
}

/// Runs a change, then closes the dialog, says so and reads the page again.
fn change<T: Send + 'static>(
    shared: &Shared,
    app: &App,
    said: ToastKind,
    keep_counts: bool,
    job: impl FnOnce(&mut wf::Workspace) -> wf::Result<T> + Send + 'static,
    after: impl FnOnce(&Shared, &App) + Send + 'static,
) {
    app.global::<Categories>().set_saving(true);
    detail::run(shared, app, job, move |shared, app, outcome| match outcome {
        Ok(_) => {
            close(app);
            after(shared, app);
            lock(shared).categories.keep_counts = keep_counts;
            detail::toast(app, said, 0, false, "");
            main_window::changed(shared, app);
        }
        Err(e) => {
            app.global::<Categories>().set_saving(false);
            detail::failed(app, &e);
        }
    });
}

fn save(shared: &Shared, app: &App) {
    let ui = app.global::<Categories>();
    if !ui.get_valid() || ui.get_saving() {
        return;
    }
    let name = ui.get_name().to_string();
    let (target, parent, colour, icon) = {
        let state = lock(shared);
        let kept = &state.categories;
        let parent = usize::try_from(ui.get_parent()).ok().and_then(|i| i.checked_sub(1)).and_then(|i| kept.parents.get(i).copied());
        let colour = usize::try_from(ui.get_colour()).ok().and_then(|i| kept.colours.get(i).copied());
        let icon = usize::try_from(ui.get_icon() - 1).ok().and_then(|i| rows::CATEGORY_ICONS.get(i)).map(|n| (*n).to_owned());
        (kept.target, parent, colour, icon)
    };
    let nothing = |_: &Shared, _: &App| {};
    if ui.get_editing() {
        let Some(id) = target else { return };
        // A sub-category keeps whatever it has: the form offers it no look of its own.
        let own = || lock(shared).categories.find(id).map_or_else(Default::default, |c| (c.color, c.icon.clone()));
        let look = if ui.get_child() { own() } else { (colour, icon) };
        change(shared, app, ToastKind::CategorySaved, true, move |v| wf::edit_category(v, id, &name, look), nothing);
    } else {
        let look = if parent.is_none() { (colour, icon) } else { Default::default() };
        change(shared, app, ToastKind::CategoryCreated, true, move |v| wf::create_category(v, &name, parent, look), nothing);
    }
}

fn confirm(shared: &Shared, app: &App) {
    let ui = app.global::<Categories>();
    if ui.get_saving() {
        return;
    }
    let (target, into) = {
        let state = lock(shared);
        let into = usize::try_from(ui.get_into()).ok().and_then(|i| state.categories.targets.get(i).copied());
        (state.categories.target, into)
    };
    let Some(id) = target else { return };
    match ui.get_dialog() {
        CategoryDialog::Merge => {
            let Some(into) = into else { return };
            close(app);
            transactions::forget_categories(shared, app, &[id], Some(into));
            detail::command(shared, app, wf::Command::Merge { from: id, into }, ToastKind::CategoryMerged);
        }
        CategoryDialog::Archive => {
            change(shared, app, ToastKind::CategoryArchived, true, move |v| wf::set_category_archived(v, id, true), |_, _| {});
        }
        CategoryDialog::Delete => {
            let mut gone: Vec<Uuid> = lock(shared).categories.all.iter().filter(|c| c.parent_id == Some(id)).map(|c| c.id).collect();
            gone.push(id);
            change(
                shared,
                app,
                ToastKind::CategoryDeleted,
                false,
                move |v| wf::delete_category(v, id),
                move |shared, app| {
                    // What could be undone may name the category.
                    detail::forget(shared, app);
                    transactions::forget_categories(shared, app, &gone, None);
                },
            );
        }
        _ => {}
    }
}

/// Creates the suggested categories under the names the page shows them with.
fn add_starters(shared: &Shared, app: &App) {
    let ui = app.global::<Categories>();
    if ui.get_saving() {
        return;
    }
    let set: Vec<(String, Vec<String>)> = ui
        .get_starters()
        .iter()
        .map(|s| (s.name.to_string(), s.subs.split(',').map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned).collect()))
        .collect();
    let job = move |v: &mut wf::Workspace| {
        let subs: Vec<Vec<&str>> = set.iter().map(|(_, subs)| subs.iter().map(String::as_str).collect()).collect();
        let looks = COLOURS.iter().zip(STARTER_ICONS).cycle();
        let seeds: Vec<(&str, Color, &str, &[&str])> =
            set.iter().zip(&subs).zip(looks).map(|(((name, _), subs), (c, icon))| (name.as_str(), *c, icon, subs.as_slice())).collect();
        wf::create_categories(v, &seeds)
    };
    change(shared, app, ToastKind::CategoriesAdded, true, job, |_, _| {});
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Categories>();
    callbacks!($ ui, shared, app);
    macro_rules! on_id {
        ($method:ident, |$s:ident, $a:ident, $id:ident| $body:expr) => {
            on!($method, |$s, $a, text| {
                if let Ok($id) = Uuid::parse_str(&text) {
                    $body;
                }
            })
        };
    }
    on!(on_shown, |s, app| reload(s, &app));
    on!(on_add, |s, app| open_form(s, &app, None, None));
    on_id!(on_add_sub, |s, app, id| open_form(s, &app, None, Some(id)));
    on_id!(on_edit, |s, app, id| open_form(s, &app, Some(id), None));
    on_id!(on_show_transactions, |s, app, id| {
        transactions::pick_only(s, &app, None, Some((id, None)));
        app.global::<Main>().invoke_go(Page::Transactions);
    });
    on!(on_toggle, |s, app, index| toggle(s, &app, index));
    on_id!(on_ask_merge, |s, app, id| ask(s, &app, id, CategoryDialog::Merge));
    on_id!(on_ask_archive, |s, app, id| ask(s, &app, id, CategoryDialog::Archive));
    on_id!(on_ask_delete, |s, app, id| ask(s, &app, id, CategoryDialog::Delete));
    on_id!(on_restore, |s, app, id| {
        change(s, &app, ToastKind::CategoryRestored, true, move |v| wf::set_category_archived(v, id, false), |_, _| {})
    });
    on!(on_pick_parent, |_s, app, index| app.global::<Categories>().set_parent(index));
    on!(on_pick_colour, |_s, app, index| app.global::<Categories>().set_colour(index));
    on!(on_pick_icon, |_s, app, icon| app.global::<Categories>().set_icon(icon));
    on!(on_typed, |_s, app| check(&app));
    on!(on_save, |s, app| save(s, &app));
    on!(on_confirm, |s, app| confirm(s, &app));
    on!(on_cancel, |_s, app| close(&app));
    on!(on_add_starters, |s, app| add_starters(s, &app));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_offers_only_targets_the_workspace_accepts() {
        let top = Category::new("Food", None, None).unwrap();
        let sub = Category::new("Bakery", Some(&top), None).unwrap();
        let other = Category::new("Home", None, None).unwrap();
        let under = Category::new("Rent", Some(&other), None).unwrap();
        let kept = Kept { all: vec![top.clone(), sub.clone(), other.clone(), under], ..Kept::default() };
        let names = |from| kept.merge_targets(from).into_iter().map(|c| kept.qualified(c)).collect::<Vec<_>>();
        assert_eq!(names(top.id), ["Home"]);
        assert_eq!(names(sub.id), ["Food", "Home", "Home › Rent"]);
        assert_eq!(names(other.id), ["Food"]);
    }
}
