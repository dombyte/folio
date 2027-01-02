// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! One search over names, regular payments and transactions of all years. Names forgive typos;
//! free text in transactions is matched as typed.

use folio_core::ports::{CategoryRepository, RecurringRepository, UnitOfWork};
use folio_core::recurring::Recurring;
use time::Date;
use uuid::Uuid;

use crate::list::resolve;
use crate::{ListFilter, ListRow, Result, Workspace};

/// How many of each kind a search returns.
const SHOWN: usize = 5;

#[derive(Debug, Default)]
pub struct Hits {
    pub categories: Vec<(Uuid, String)>,
    pub recurring: Vec<Recurring>,
    /// The newest matching transactions.
    pub rows: Vec<ListRow>,
    /// What the transactions were searched for: the query, or the name it was taken to mean.
    pub term: String,
}

/// Letters to add, drop or change to turn `a` into the start of `b`.
fn off(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (diagonal + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row.into_iter().min().unwrap_or(a.len())
}

/// The part of `name` that `query` means: the whole name if it holds the query, else the word that starts
/// like it with a typo, two in a long one.
fn meant<'a>(name: &'a str, query: &str) -> Option<&'a str> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    if name.to_lowercase().contains(&query) {
        return Some(name);
    }
    let typed: Vec<char> = query.chars().collect();
    let forgiven = match typed.len() {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    };
    name.split_whitespace().find(|word| off(&typed, &word.to_lowercase().chars().collect::<Vec<_>>()) <= forgiven)
}

/// Whether `query` means `name`.
pub fn name_matches(name: &str, query: &str) -> bool {
    meant(name, query).is_some()
}

pub fn search(workspace: &mut Workspace, query: &str) -> Result<Hits> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Hits::default());
    }
    workspace.transaction(|tx| {
        let categories = tx.categories()?;
        let mut recurring = tx.recurring()?;
        let names: Vec<(Uuid, String)> =
            categories.iter().filter(|c| !c.archived && name_matches(&c.name, query)).map(|c| (c.id, c.name.clone())).collect();
        recurring.retain(|r| name_matches(&r.description, query));
        let selection = |term: &str| resolve(&ListFilter { search: term.to_owned(), ..ListFilter::default() }, &categories);
        let mut term = query.to_owned();
        let mut rows = tx.entry_page(&selection(&term), Date::MAX, 0, SHOWN)?;
        if rows.is_empty() {
            // Nothing holds the text as typed: a payee, category or payment it may mean.
            let payees = tx.payee_names()?;
            let found = (payees.iter().map(String::as_str))
                .chain(names.iter().map(|(_, n)| n.as_str()))
                .chain(recurring.iter().map(|r| r.description.as_str()))
                .find_map(|name| meant(name, query));
            if let Some(word) = found {
                term = word.to_owned();
                rows = tx.entry_page(&selection(&term), Date::MAX, 0, SHOWN)?;
            }
        }
        let mut names = names;
        names.truncate(SHOWN);
        recurring.truncate(SHOWN);
        Ok(Hits { categories: names, recurring, rows, term })
    })
}

#[cfg(test)]
mod tests {
    use super::{meant, name_matches};

    #[test]
    fn a_typo_means_the_word_not_the_whole_name() {
        assert_eq!(meant("Drogerie 90", "drogrie"), Some("Drogerie"));
        assert_eq!(meant("Drogerie 90", "gerie 9"), Some("Drogerie 90"));
    }

    #[test]
    fn a_name_is_found_despite_a_typo() {
        for (name, query) in [("Groceries", "gro"), ("Groceries", "grocries"), ("Stadtwerke Nord", "stadwerke"), ("Miete", "miet")] {
            assert!(name_matches(name, query), "{query} -> {name}");
        }
        for (name, query) in [("Groceries", ""), ("Miete", "Mast"), ("Rent", "rxt"), ("Groceries", "garage")] {
            assert!(!name_matches(name, query), "{query} -> {name}");
        }
    }
}
