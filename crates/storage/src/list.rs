// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The transaction list, read by filter and page: what a day adds up to, and the rows themselves.
//! Both queries share one WHERE clause, so counts and sums always fit the rows.

use folio_core::ports::RepoResult;
use folio_core::{Attachment, Currency, EntryKind, Posting, subscription};
use rusqlite::types::Value;
use rusqlite::{Row, params, params_from_iter};
use time::Date;
use uuid::Uuid;

use crate::db::{Tx, repo};
use crate::repos::{POSTING_COLUMNS, attach_splits, parse, parse_date, parse_opt, posting_from_row};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Categories {
    #[default]
    Any,
    /// Income and expenses, or parts of them, without a category.
    None,
    /// Entries or parts in one of these.
    In(Vec<Uuid>),
}

/// Which entries the list shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// First and last day, both included; `None` is open.
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub account: Option<Uuid>,
    /// Only what this import made, edited versions included.
    pub import_run: Option<Uuid>,
    pub categories: Categories,
    /// Every term must be in the description, the payee or the IBAN, unless the category matches.
    pub terms: Vec<String>,
    /// The categories whose name holds every term.
    pub named: Vec<Uuid>,
}

/// One day in one currency. Under a category filter only the parts in it are counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaySum {
    pub date: Date,
    pub currency: Currency,
    /// Rows, transfers included.
    pub count: usize,
    /// Transfers are neither income nor expense; `expense_cents` is zero or negative.
    pub income_cents: i64,
    pub expense_cents: i64,
    /// What transfers moved into (or out of) the accounts counted.
    pub transfer_cents: i64,
}

/// The expenses under one name, as written, in one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeeSum {
    pub date: Date,
    pub currency: Currency,
    /// The counterparty, else the description.
    pub name: String,
    /// Without reversals and what they reverse.
    pub payments: usize,
    /// Zero or negative once reversals are netted.
    pub cents: i64,
}

/// What the entries of one category add up to in one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategorySum {
    pub category: Option<Uuid>,
    pub currency: Currency,
    pub cents: i64,
}

/// How many listed entries name a category: itself, and itself or one of its sub-categories.
/// A split counts once, however many of its parts match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryCount {
    pub category: Uuid,
    pub own: usize,
    pub with_subs: usize,
}

/// One import run in the history. `live` counts the imported rows that were not deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    pub id: Uuid,
    /// UTC, RFC 3339.
    pub imported_at: String,
    /// The bank profile's name; empty once it is deleted.
    pub profile: String,
    pub rows: usize,
    pub live: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    /// Without `import_hash`.
    pub entry: Posting,
    pub cancelled_by: Option<Uuid>,
    /// The account on the other side of a transfer.
    pub other_account: Option<Uuid>,
    /// What the transfer changes there, in that account's currency.
    pub other_amount: Option<i64>,
    pub attachments: usize,
}

/// Versions an edit replaced, and their cancellations, are not listed.
const VISIBLE: &str = "NOT EXISTS (SELECT 1 FROM entry n WHERE n.replaces = e.id) \
     AND (e.cancels IS NULL OR NOT EXISTS (SELECT 1 FROM entry n WHERE n.replaces = e.cancels))";

/// Builds SQL with `?` placeholders in the order their values are pushed.
#[derive(Default)]
struct Sql {
    values: Vec<Value>,
}

impl Sql {
    fn value(&mut self, v: Value) -> &'static str {
        self.values.push(v);
        "?"
    }

    fn id(&mut self, id: Uuid) -> &'static str {
        self.value(Value::Blob(id.as_bytes().to_vec()))
    }

    fn day(&mut self, d: Date) -> &'static str {
        self.value(Value::Integer(d.to_julian_day().into()))
    }

    fn ids(&mut self, ids: &[Uuid]) -> String {
        ids.iter().map(|id| self.id(*id)).collect::<Vec<_>>().join(", ")
    }

    fn filter(&mut self, s: &Selection) -> String {
        let mut all = vec![VISIBLE.to_owned()];
        if let Some(d) = s.from {
            all.push(format!("e.date >= {}", self.day(d)));
        }
        if let Some(d) = s.to {
            all.push(format!("e.date <= {}", self.day(d)));
        }
        if let Some(id) = s.import_run {
            all.push(format!("e.import_run_id = {}", self.id(id)));
        }
        if let Some(id) = s.account {
            all.push(format!("e.account_id = {}", self.id(id)));
        }
        match &s.categories {
            Categories::Any => {}
            Categories::None => all.push(
                "e.kind <> 'transfer' AND e.category_id IS NULL AND (NOT EXISTS (SELECT 1 FROM split p WHERE p.entry_id = e.id) \
                 OR EXISTS (SELECT 1 FROM split p WHERE p.entry_id = e.id AND p.category_id IS NULL))"
                    .into(),
            ),
            Categories::In(ids) => all.push(self.in_categories(ids)),
        }
        if !s.terms.is_empty() {
            let text = self.text(&s.terms);
            all.push(if s.named.is_empty() { text } else { format!("(({text}) OR {})", self.in_categories(&s.named)) });
        }
        all.join(" AND ")
    }

    fn in_categories(&mut self, ids: &[Uuid]) -> String {
        let own = self.ids(ids);
        let part = self.ids(ids);
        format!("(e.category_id IN ({own}) OR EXISTS (SELECT 1 FROM split p WHERE p.entry_id = e.id AND p.category_id IN ({part})))")
    }

    /// Terms of three characters and more come from the FTS5 trigram index; it cannot answer
    /// shorter ones, which are compared row by row.
    fn text(&mut self, terms: &[String]) -> String {
        let (long, short): (Vec<&String>, Vec<&String>) = terms.iter().partition(|t| t.chars().count() >= 3);
        let mut all = Vec::new();
        if !long.is_empty() {
            // Each term becomes a quoted phrase, so FTS5 syntax in user input stays literal.
            let query = long.iter().map(|t| format!("\"{}\"", t.replace('"', "\"\""))).collect::<Vec<_>>().join(" AND ");
            all.push(format!("e.seq IN (SELECT rowid FROM entry_fts WHERE entry_fts MATCH {})", self.value(Value::Text(query))));
        }
        for term in short {
            // shortcut: LIKE ignores case for ASCII only, so "ö" misses "Ö"; register a Rust
            // function if that is noticed.
            let like = format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            let fields = ["description", "counterparty", "counterparty_iban"]
                .map(|f| format!("e.{f} LIKE {} ESCAPE '\\'", self.value(Value::Text(like.clone()))));
            all.push(format!("({})", fields.join(" OR ")));
        }
        all.join(" AND ")
    }

    /// An entry's amount as far as the category filter counts it.
    fn amount(&mut self, categories: &Categories) -> String {
        let parts = "(SELECT sum(p.amount_cents) FROM split p WHERE p.entry_id = e.id AND p.category_id";
        match categories {
            Categories::Any => "e.amount_cents".into(),
            Categories::None => format!("coalesce({parts} IS NULL), e.amount_cents)"),
            Categories::In(ids) => {
                let own = self.ids(ids);
                let part = self.ids(ids);
                format!("CASE WHEN e.category_id IN ({own}) THEN e.amount_cents ELSE {parts} IN ({part})) END")
            }
        }
    }
}

fn count_of(r: &Row<'_>, i: usize) -> rusqlite::Result<usize> {
    Ok(usize::try_from(r.get::<_, i64>(i)?).unwrap_or(0))
}

impl Tx<'_> {
    /// Per day and currency, newest day first.
    pub fn entry_days(&mut self, selection: &Selection) -> RepoResult<Vec<DaySum>> {
        let mut sql = Sql::default();
        let [income, expense, transfer] = std::array::from_fn(|_| sql.amount(&selection.categories));
        let filter = sql.filter(selection);
        let query = format!(
            "SELECT e.date, e.currency, count(*), \
             sum(CASE WHEN e.kind = 'income' THEN {income} ELSE 0 END), \
             sum(CASE WHEN e.kind = 'expense' THEN {expense} ELSE 0 END), \
             sum(CASE WHEN e.kind = 'transfer' THEN {transfer} ELSE 0 END) \
             FROM posting e WHERE {filter} GROUP BY e.date, e.currency ORDER BY e.date DESC, e.currency"
        );
        self.all(&query, params_from_iter(sql.values), |r| {
            Ok(DaySum {
                date: parse_date(r, 0)?,
                currency: parse(r, 1)?,
                count: count_of(r, 2)?,
                income_cents: r.get(3)?,
                expense_cents: r.get(4)?,
                transfer_cents: r.get(5)?,
            })
        })
    }

    /// Sums by category and currency, of expenses only or of everything but transfers; a split counts
    /// with each of its parts, and the category filter picks parts.
    pub fn category_sums(&mut self, selection: &Selection, kind: Option<EntryKind>) -> RepoResult<Vec<(Date, CategorySum)>> {
        let mut sql = Sql::default();
        let filter = sql.filter(selection);
        let part = "coalesce(s.category_id, e.category_id)";
        let counted = match &selection.categories {
            Categories::Any => "1".to_owned(),
            Categories::None => format!("{part} IS NULL"),
            Categories::In(ids) => {
                let ids = sql.ids(ids);
                format!("{part} IN ({ids})")
            }
        };
        let kinds = kind.map_or_else(|| "<> 'transfer'".to_owned(), |k| format!("= '{}'", k.as_str()));
        let query = format!(
            "SELECT coalesce(s.category_id, e.category_id) AS category, e.currency, sum(coalesce(s.amount_cents, e.amount_cents)), e.date \
             FROM posting e LEFT JOIN split s ON s.entry_id = e.id \
             WHERE e.kind {kinds} AND {filter} AND {counted} GROUP BY category, e.currency, e.date"
        );
        self.all(&query, params_from_iter(sql.values), |r| {
            Ok((parse_date(r, 3)?, CategorySum { category: parse_opt(r, 0)?, currency: parse(r, 1)?, cents: r.get(2)? }))
        })
    }

    /// Counts over all time; categories nothing names are left out.
    pub fn category_counts(&mut self) -> RepoResult<Vec<CategoryCount>> {
        let query = format!(
            "WITH used(category, seq) AS (SELECT coalesce(s.category_id, e.category_id), e.seq \
             FROM posting e LEFT JOIN split s ON s.entry_id = e.id WHERE {VISIBLE}) \
             SELECT category, count(DISTINCT CASE WHEN own THEN seq END), count(DISTINCT seq) FROM \
             (SELECT category, seq, 1 AS own FROM used WHERE category IS NOT NULL \
             UNION ALL SELECT c.parent_id, u.seq, 0 FROM used u JOIN category c ON c.id = u.category WHERE c.parent_id IS NOT NULL) \
             GROUP BY category"
        );
        self.all(&query, [], |r| Ok(CategoryCount { category: parse(r, 0)?, own: count_of(r, 1)?, with_subs: count_of(r, 2)? }))
    }

    /// The live expenses since `since`, grouped for the subscription hints; read row by row.
    pub fn payments_since(&mut self, since: Date) -> RepoResult<subscription::Index> {
        let query = format!(
            "SELECT {POSTING_COLUMNS} FROM posting p WHERE kind = 'expense' AND cancels IS NULL AND date >= ?1 \
             AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.cancels = p.id)"
        );
        let mut stmt = self.tx.prepare_cached(&query).map_err(repo)?;
        let mut index = subscription::Index::default();
        for entry in stmt.query_map([since.to_julian_day()], posting_from_row).map_err(repo)? {
            index.add(&entry.map_err(repo)?);
        }
        Ok(index)
    }

    /// The expenses from `from` to `to` summed by name, in the order the names were first written.
    pub fn payee_sums(&mut self, from: Date, to: Date, account: Option<Uuid>) -> RepoResult<Vec<PayeeSum>> {
        let query = "SELECT currency, trim(CASE WHEN trim(coalesce(counterparty, '')) <> '' THEN counterparty ELSE description END) AS name, \
             count(*) FILTER (WHERE cancels IS NULL AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.cancels = p.id)), \
             sum(amount_cents), date FROM posting p WHERE kind = 'expense' AND date BETWEEN ?1 AND ?2 AND (?3 IS NULL OR account_id = ?3) GROUP BY currency, name, date ORDER BY min(seq)";
        self.all(query, params![from.to_julian_day(), to.to_julian_day(), account], |r| {
            Ok(PayeeSum {
                currency: parse(r, 0)?,
                name: r.get(1)?,
                payments: usize::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                cents: r.get(3)?,
                date: parse_date(r, 4)?,
            })
        })
    }

    /// The names money was paid to or came from, the most used first.
    pub fn payee_names(&mut self) -> RepoResult<Vec<String>> {
        let query = format!(
            "SELECT name FROM (SELECT trim(CASE WHEN trim(coalesce(counterparty, '')) <> '' THEN counterparty ELSE description END) AS name \
             FROM posting e WHERE kind <> 'transfer' AND {VISIBLE}) WHERE name <> '' GROUP BY name ORDER BY count(*) DESC, name"
        );
        self.all(&query, [], |r| r.get(0))
    }

    /// The ids of the selected rows of `payee` that are neither split nor reversed and filed under `from`
    /// or nothing. Read row by row.
    pub fn same_payee(&mut self, selection: &Selection, payee: &str, kind: EntryKind, from: Option<Uuid>) -> RepoResult<Vec<Uuid>> {
        let mut sql = Sql::default();
        let filter = sql.filter(selection);
        let kind = sql.value(Value::Text(kind.as_str().to_owned()));
        let from = sql.value(from.map_or(Value::Null, |id| Value::Blob(id.as_bytes().to_vec())));
        let query = format!(
            "SELECT e.id, e.counterparty FROM posting e WHERE {filter} AND e.kind = {kind} AND e.cancels IS NULL \
             AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.cancels = e.id) \
             AND NOT EXISTS (SELECT 1 FROM split p WHERE p.entry_id = e.id) \
             AND (e.category_id IS NULL OR e.category_id = {from}) ORDER BY e.date DESC, e.id DESC"
        );
        let payee = payee.to_lowercase();
        let mut stmt = self.tx.prepare_cached(&query).map_err(repo)?;
        let mut rows = stmt.query(params_from_iter(sql.values)).map_err(repo)?;
        let mut found = Vec::new();
        while let Some(r) = rows.next().map_err(repo)? {
            let name: Option<String> = r.get(1).map_err(repo)?;
            if name.is_some_and(|n| n.to_lowercase() == payee) {
                found.push(parse(r, 0).map_err(repo)?);
            }
        }
        Ok(found)
    }

    /// The import runs, newest first. Both halves of a transfer are one imported row; edits and
    /// reversals do not add to the count.
    pub fn import_history(&mut self) -> RepoResult<Vec<ImportSummary>> {
        self.all(
            "SELECT r.id, r.imported_at, coalesce(p.name, ''), r.row_count, \
                 (SELECT count(*) FROM entry e \
                  WHERE e.import_run_id = r.id AND e.replaces IS NULL AND e.cancels IS NULL) \
                 FROM import_run r LEFT JOIN bank_profile p ON p.id = r.bank_profile_id ORDER BY r.imported_at DESC, r.id DESC",
            [],
            |r| {
                Ok(ImportSummary {
                    id: parse(r, 0)?,
                    imported_at: r.get(1)?,
                    profile: r.get(2)?,
                    rows: count_of(r, 3)?,
                    live: count_of(r, 4)?,
                })
            },
        )
    }

    /// `take` rows of the list, newest first, after skipping `skip` rows from the newest one dated
    /// `newest` or before. Starting at a day keeps `skip` small anywhere in a long list.
    pub fn entry_page(&mut self, selection: &Selection, newest: Date, skip: usize, take: usize) -> RepoResult<Vec<ListRow>> {
        let mut sql = Sql::default();
        let filter = sql.filter(selection);
        let (newest, take, skip) = (
            sql.day(newest),
            sql.value(Value::Integer(i64::try_from(take).unwrap_or(i64::MAX))),
            sql.value(Value::Integer(i64::try_from(skip).unwrap_or(i64::MAX))),
        );
        self.rows(
            &format!("{filter} AND e.date <= {newest} ORDER BY e.date DESC, e.id DESC, e.position DESC LIMIT {take} OFFSET {skip}"),
            sql.values,
        )
    }

    /// (id, date, currency, cents) of the `take` largest expenses of each day and currency that were not
    /// reversed: the largest of all are among them, whatever the rate of each day.
    pub fn expense_candidates(&mut self, selection: &Selection, take: usize) -> RepoResult<Vec<(Uuid, Date, Currency, i64)>> {
        let mut sql = Sql::default();
        let filter = sql.filter(selection);
        let take = sql.value(Value::Integer(i64::try_from(take).unwrap_or(i64::MAX)));
        let standing = "e.kind = 'expense' AND e.cancels IS NULL AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.cancels = e.id)";
        let query = format!(
            "SELECT id, date, currency, amount_cents FROM (SELECT e.id, e.date, e.currency, e.amount_cents, \
             row_number() OVER (PARTITION BY e.date, e.currency ORDER BY e.amount_cents, e.id) AS place \
             FROM posting e WHERE {filter} AND {standing}) WHERE place <= {take}"
        );
        self.all(&query, params_from_iter(sql.values), |r| Ok((r.get(0)?, parse_date(r, 1)?, parse(r, 2)?, r.get(3)?)))
    }

    /// The row of one entry, listed or not: the one on `account`, else a transfer's receiving side.
    pub fn entry_row(&mut self, id: Uuid, account: Option<Uuid>) -> RepoResult<Option<ListRow>> {
        let mut rows = self.rows("e.id = ? ORDER BY e.position", vec![Value::Blob(id.as_bytes().to_vec())])?;
        let at = rows.iter().position(|r| Some(r.entry.account_id) == account);
        Ok(match at {
            Some(i) => Some(rows.swap_remove(i)),
            None => rows.pop(),
        })
    }

    /// The attachments of one entry, oldest first.
    pub fn attachments_of(&mut self, entry: Uuid) -> RepoResult<Vec<Attachment>> {
        self.query_attachments("WHERE entry_id = ?1", [entry])
    }

    fn rows(&mut self, tail: &str, values: Vec<Value>) -> RepoResult<Vec<ListRow>> {
        let columns = POSTING_COLUMNS.replace("import_hash", "NULL");
        let query = format!(
            "SELECT {columns}, \
             (SELECT c.id FROM entry c WHERE c.cancels = e.id), \
             (SELECT o.account_id FROM line o WHERE o.entry_id = e.id AND o.account_id IS NOT NULL AND o.position <> e.position), \
             (SELECT count(*) FROM attachment a WHERE a.entry_id = e.id), \
             (SELECT o.quantity FROM line o WHERE o.entry_id = e.id AND o.account_id IS NOT NULL AND o.position <> e.position) \
             FROM posting e WHERE {tail}"
        );
        let mut stmt = self.tx.prepare_cached(&query).map_err(repo)?;
        let mut found = stmt.query(params_from_iter(values)).map_err(repo)?;
        let (mut entries, mut extras) = (Vec::new(), Vec::new());
        while let Some(r) = found.next().map_err(repo)? {
            let n = POSTING_COLUMNS.split(", ").count();
            entries.push(posting_from_row(r).map_err(repo)?);
            extras.push((
                parse_opt(r, n).map_err(repo)?,
                parse_opt(r, n + 1).map_err(repo)?,
                count_of(r, n + 2).map_err(repo)?,
                r.get(n + 3).map_err(repo)?,
            ));
        }
        attach_splits(&self.tx, &mut entries).map_err(repo)?;
        Ok(entries
            .into_iter()
            .zip(extras)
            .map(|(entry, (cancelled_by, other_account, attachments, other_amount))| ListRow {
                entry,
                cancelled_by,
                other_account,
                other_amount,
                attachments,
            })
            .collect())
    }
}
