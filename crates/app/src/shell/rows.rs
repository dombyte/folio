// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! How accounts, categories and transactions show in lists.

use folio_core::{Account, AccountKind, Category, EntryKind};
use folio_ui::{Lead, RowKind, TxRow};
use folio_workflow as wf;
use slint::{ModelRc, SharedString};
use uuid::Uuid;

use super::chart::model;
use crate::format;

/// "Parent › Child" for a sub-category, the plain name otherwise.
pub(super) fn qualified(c: &Category, all: &[Category]) -> String {
    let parent = c.parent_id.and_then(|id| all.iter().find(|p| p.id == id));
    parent.map_or_else(|| c.name.clone(), |p| format!("{} › {}", p.name, c.name))
}

/// The qualified names, ordered so that children follow their parent.
pub(super) fn category_names(all: &[Category]) -> Vec<(Category, String)> {
    let mut named: Vec<(Category, String)> = all.iter().map(|c| (c.clone(), qualified(c, all))).collect();
    named.sort_by_key(|(_, name)| name.to_lowercase());
    named
}

/// The filter for a place in a category menu: 0 every category, 1 none, then the `offered` ones.
pub(super) fn category_filter(place: i32, offered: impl IntoIterator<Item = Uuid>) -> wf::CategoryFilter {
    let offered = usize::try_from(place - 2).ok().and_then(|i| offered.into_iter().nth(i));
    match (place, offered) {
        (1, _) => wf::CategoryFilter::None,
        (_, Some(id)) => wf::CategoryFilter::Only(id),
        _ => wf::CategoryFilter::Any,
    }
}

/// The place of a filter in that menu; one that is not offered shows as every category.
pub(super) fn category_place(filter: wf::CategoryFilter, offered: impl IntoIterator<Item = Uuid>) -> i32 {
    match filter {
        wf::CategoryFilter::Any => 0,
        wf::CategoryFilter::None => 1,
        wf::CategoryFilter::Only(id) => offered.into_iter().position(|o| o == id).and_then(|i| i32::try_from(i + 2).ok()).unwrap_or(0),
    }
}

/// `Parent › Child` and the colour of the top category.
pub(super) fn category(categories: &[(Category, String)], id: Option<Uuid>) -> (Option<SharedString>, Option<slint::Color>) {
    let category = id.and_then(|id| categories.iter().find(|(c, _)| c.id == id));
    let colour = category.and_then(|(c, _)| {
        let top = c.parent_id.and_then(|p| categories.iter().find(|(x, _)| x.id == p)).map_or(c, |(x, _)| x);
        top.color
    });
    (category.map(|(_, name)| name.as_str().into()), colour.map(rgb))
}

/// The names categories store their icons as, in the order of `CategoryIcons.all` in `ui/design`.
pub(super) const CATEGORY_ICONS: [&str; 40] = [
    "cart", "home", "car", "train", "cup", "heart", "gift", "bolt", "phone", "book", "plane", "ticket", "paw", "tool", "bank", "tag",
    "food", "bag", "shirt", "fuel", "bike", "bus", "medical", "dumbbell", "music", "film", "game", "screen", "wifi", "drop", "flame",
    "leaf", "umbrella", "school", "work", "wallet", "coins", "shield", "scissors", "globe",
];

/// An icon's place as Slint counts: 0 none, else one past its index. A name this version lacks shows none.
pub(super) fn icon_number(name: Option<&str>) -> i32 {
    name.and_then(|n| CATEGORY_ICONS.iter().position(|i| *i == n)).and_then(|i| i32::try_from(i + 1).ok()).unwrap_or(0)
}

/// The category a sub-category stands under, else itself.
fn top<'a>(mut all: impl Iterator<Item = &'a Category> + Clone, id: Uuid) -> Option<(&'a Category, &'a Category)> {
    let own = all.clone().find(|c| c.id == id)?;
    Some((own, own.parent_id.and_then(|p| all.find(|c| c.id == p)).unwrap_or(own)))
}

/// What leads each category of `ids` in a list: the icon and colour of its top category, and a
/// sub-category's own name, which stands indented below it.
pub(super) fn category_leads<'a>(all: impl Iterator<Item = &'a Category> + Clone, ids: impl Iterator<Item = Uuid>) -> ModelRc<Lead> {
    let lead = |id| {
        let Some((own, look)) = top(all.clone(), id) else { return Lead::default() };
        Lead {
            account: 0,
            category: true,
            icon: icon_number(look.icon.as_deref()),
            coloured: look.color.is_some(),
            color: look.color.map(rgb).unwrap_or_default(),
            under: if own.id == look.id { SharedString::new() } else { own.name.as_str().into() },
            ..Lead::default()
        }
    };
    model(ids.map(lead).collect::<Vec<_>>())
}

/// What leads each account in a list: the icon of its kind.
pub(super) fn account_leads(kinds: impl Iterator<Item = AccountKind>) -> ModelRc<Lead> {
    let lead = |kind| Lead { account: super::accounts::kind_code(kind) + 1, ..Lead::default() };
    model(kinds.map(lead).collect::<Vec<_>>())
}

/// The order of the account filter: everyday accounts, then the others by what they are.
fn group(kind: AccountKind) -> i32 {
    match kind {
        AccountKind::Checking | AccountKind::Cash | AccountKind::CreditCard => 1,
        AccountKind::Savings => 2,
        AccountKind::Investment => 3,
        AccountKind::Asset => 4,
        AccountKind::Loan => 5,
    }
}

/// Puts the accounts of a group together, each group keeping its order.
pub(super) fn by_group<T>(accounts: &mut [T], account: impl Fn(&T) -> &Account) {
    accounts.sort_by_key(|a| group(account(a).kind));
}

/// The entries of the account filter: each with its balance, a heading where a group starts.
pub(super) fn filter_leads<'a>(accounts: impl Iterator<Item = (&'a Account, i64)>, german: bool) -> ModelRc<Lead> {
    let mut last = 0;
    let lead = |(a, balance): (&Account, i64)| {
        let head = group(a.kind);
        let value = format::balance(balance, a.currency, german).into();
        Lead { value, head: if std::mem::replace(&mut last, head) == head { 0 } else { head }, ..Lead::default() }
    };
    model(accounts.map(lead).collect::<Vec<_>>())
}

pub(super) fn rgb(c: folio_core::Color) -> slint::Color {
    slint::Color::from_rgb_u8(c.0[0], c.0[1], c.0[2])
}

/// A transaction as the lists show it. `filter` marks how much of a split is in the picked category.
pub(super) fn entry_row(
    row: &wf::ListRow,
    accounts: &[Account],
    categories: &[(Category, String)],
    filter: wf::CategoryFilter,
    german: bool,
    last: bool,
) -> TxRow {
    let e = &row.entry;
    let account = |id: Option<Uuid>| -> SharedString {
        id.and_then(|id| accounts.iter().find(|a| a.id == id)).map(|a| a.name.as_str()).unwrap_or_default().into()
    };
    let transfer = e.kind == EntryKind::Transfer;
    let (own, other) = (account(Some(e.account_id)), account(row.other_account));
    // A transfer reads from where the money leaves to where it arrives.
    let (from, to) = if transfer && e.amount_cents > 0 { (other, own) } else { (own, other) };
    let (category, colour) = category(categories, e.category_id);
    let in_filter = |id| filter != wf::CategoryFilter::Any && filter.matches(categories.iter().map(|(c, _)| c), id);
    let share: Vec<i64> = e.splits.iter().filter(|p| in_filter(p.category_id)).map(|p| p.amount_cents).collect();
    let title = e.counterparty.as_deref().filter(|p| !p.is_empty()).unwrap_or(&e.description);
    TxRow {
        kind: RowKind::Entry,
        last,
        entry_kind: match e.kind {
            EntryKind::Expense => 0,
            EntryKind::Income => 1,
            EntryKind::Transfer => 2,
        },
        title: title.into(),
        date: format::date(e.date).into(),
        categorised: category.is_some(),
        category: category.unwrap_or_default(),
        coloured: colour.is_some(),
        category_color: colour.unwrap_or_default(),
        parts: i32::try_from(e.splits.len()).unwrap_or(i32::MAX),
        share: if share.is_empty() { SharedString::new() } else { format::money(share.iter().sum(), e.currency, german).into() },
        account: from,
        other: to,
        attachments: i32::try_from(row.attachments).unwrap_or(i32::MAX),
        reversed: row.cancelled_by.is_some(),
        reversal: e.cancels.is_some(),
        recurring: e.recurring.is_some(),
        id: e.id.to_string().into(),
        edited: e.replaces.is_some(),
        amount: format::money(e.amount_cents, e.currency, german).into(),
        positive: !transfer && e.amount_cents > 0,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn stored_icon_names_match_the_drawn_icons_in_order() {
        let drawn = include_str!("../../../../ui/design/category-icons.slint");
        let names: Vec<&str> = drawn.split("icons/category/").skip(1).filter_map(|s| s.split(".svg").next()).collect();
        assert_eq!(names, super::CATEGORY_ICONS);
        assert_eq!((super::icon_number(Some("cart")), super::icon_number(Some("unknown")), super::icon_number(None)), (1, 0, 0));
    }
}
