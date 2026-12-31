// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The repository ports of one transaction, and how rows become domain values.

use folio_core::ports::{
    AccountRepository, AttachmentRepository, BudgetRepository, CategoryRepository, CategoryUse, EntryRepository, GoalRepository,
    ImportRepository, RateRepository, RecurringRepository, RepoError, RepoResult, SettingRepository, ValuationRepository,
};
use folio_core::{
    Account, AccountKind, Attachment, BankProfile, Budget, Category, Color, Contract, Currency, Entry, EntryKind, GoalSource, ImportRule,
    ImportRun, Interval, Line, NoticeUnit, Posting, Rate, Recurring, RuleField, RuleOperator, SavingsGoal, Split, Valuation,
};
use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;
use time::Date;
use uuid::Uuid;

use crate::db::{Tx, UNVERSIONED, repo};

impl Tx<'_> {
    /// `table` and `column` are always literals from this file.
    fn delete(&mut self, table: &str, column: &str, id: Uuid) -> RepoResult<()> {
        self.exec(&format!("DELETE FROM {table} WHERE {column} = ?1"), [id]).map(drop)
    }

    fn exec(&mut self, sql: &str, values: impl rusqlite::Params) -> RepoResult<usize> {
        self.tx.prepare_cached(sql).and_then(|mut stmt| stmt.execute(values)).map_err(repo)
    }

    /// Every row of `sql`, made into values by `row`.
    pub(crate) fn all<T>(
        &mut self,
        sql: &str,
        values: impl rusqlite::Params,
        row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> RepoResult<Vec<T>> {
        let mut stmt = self.tx.prepare_cached(sql).map_err(repo)?;
        stmt.query_map(values, row).and_then(Iterator::collect).map_err(repo)
    }

    fn query_entries(&mut self, where_clause: &str, arg: Uuid) -> RepoResult<Vec<Entry>> {
        let sql = format!("SELECT {ENTRY_COLUMNS} FROM entry WHERE {where_clause} ORDER BY date, seq");
        let mut entries = self.all(&sql, [arg], entry_from_row)?;
        let lines = self.all(
            &format!(
                "SELECT account_id, category_id, value, quantity, import_key, entry_id FROM line \
                 WHERE entry_id IN (SELECT id FROM entry WHERE {where_clause}) ORDER BY entry_id, position"
            ),
            [arg],
            |r| {
                let line = Line {
                    account_id: parse_opt(r, 0)?,
                    category_id: parse_opt(r, 1)?,
                    value: r.get(2)?,
                    quantity: r.get(3)?,
                    import_key: r.get(4)?,
                };
                Ok((parse::<Uuid>(r, 5)?, line))
            },
        )?;
        let mut of: HashMap<Uuid, Vec<Line>> = HashMap::new();
        for (entry, line) in lines {
            of.entry(entry).or_default().push(line);
        }
        for e in &mut entries {
            e.lines = of.remove(&e.id).unwrap_or_default();
        }
        Ok(entries)
    }
}

/// How a column becomes a domain value: ids from their 16 bytes, everything else parsed from text.
pub(crate) trait Column: Sized {
    fn read(v: ValueRef<'_>, i: usize) -> rusqlite::Result<Self>;
}

impl Column for Uuid {
    fn read(v: ValueRef<'_>, i: usize) -> rusqlite::Result<Self> {
        Uuid::from_slice(v.as_blob()?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, Type::Blob, Box::new(e)))
    }
}

macro_rules! text_column {
    ($($t:ty),* $(,)?) => {$(
        impl Column for $t {
            fn read(v: ValueRef<'_>, i: usize) -> rusqlite::Result<Self> {
                v.as_str()?.parse().map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, Type::Text, Box::new(e)))
            }
        }
    )*};
}

text_column!(AccountKind, Currency, EntryKind, Color, Interval, NoticeUnit, RuleField, RuleOperator);

pub(crate) fn parse<T: Column>(r: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    T::read(r.get_ref(i)?, i)
}

pub(crate) fn parse_opt<T: Column>(r: &Row<'_>, i: usize) -> rusqlite::Result<Option<T>> {
    match r.get_ref(i)? {
        ValueRef::Null => Ok(None),
        v => T::read(v, i).map(Some),
    }
}

/// A date stored as its Julian day number.
pub(crate) fn parse_date(r: &Row<'_>, i: usize) -> rusqlite::Result<Date> {
    let day =
        i32::try_from(r.get_ref(i)?.as_i64()?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, Type::Integer, Box::new(e)))?;
    Date::from_julian_day(day).map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, Type::Integer, Box::new(e)))
}

fn parse_opt_date(r: &Row<'_>, i: usize) -> rusqlite::Result<Option<Date>> {
    if r.get_ref(i)? == ValueRef::Null { Ok(None) } else { parse_date(r, i).map(Some) }
}

const ACCOUNT_COLUMNS: &str = "id, name, kind, currency, opening_balance_cents, archived, bank_profile_id, number, yearly_rate_bp";

fn account_from_row(r: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: parse(r, 0)?,
        name: r.get(1)?,
        kind: parse(r, 2)?,
        currency: parse(r, 3)?,
        opening_balance_cents: r.get(4)?,
        archived: r.get(5)?,
        bank_profile_id: parse_opt(r, 6)?,
        number: r.get(7)?,
        yearly_rate_bp: r.get(8)?,
    })
}

const ENTRY_COLUMNS: &str =
    "id, thread, date, currency, description, counterparty, counterparty_iban, cancels, replaces, import_run_id, recurring_id";

/// The header; the lines are read separately.
fn entry_from_row(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: parse(r, 0)?,
        thread: parse(r, 1)?,
        date: parse_date(r, 2)?,
        currency: parse(r, 3)?,
        description: r.get(4)?,
        counterparty: r.get(5)?,
        counterparty_iban: r.get(6)?,
        cancels: parse_opt(r, 7)?,
        replaces: parse_opt(r, 8)?,
        import_run: parse_opt(r, 9)?,
        recurring: parse_opt(r, 10)?,
        lines: Vec::new(),
    })
}

pub(crate) const POSTING_COLUMNS: &str = "id, account_id, date, amount_cents, currency, kind, description, category_id, counterparty, cancels, import_hash, replaces, import_run_id, counterparty_iban, recurring_id";

pub(crate) fn posting_from_row(r: &Row<'_>) -> rusqlite::Result<Posting> {
    Ok(Posting {
        id: parse(r, 0)?,
        account_id: parse(r, 1)?,
        date: parse_date(r, 2)?,
        amount_cents: r.get(3)?,
        currency: parse(r, 4)?,
        kind: parse(r, 5)?,
        description: r.get(6)?,
        category_id: parse_opt(r, 7)?,
        counterparty: r.get(8)?,
        counterparty_iban: r.get(13)?,
        cancels: parse_opt(r, 9)?,
        import_hash: r.get(10)?,
        replaces: parse_opt(r, 11)?,
        import_run: parse_opt(r, 12)?,
        recurring: parse_opt(r, 14)?,
        splits: Default::default(),
    })
}

/// Fills in the parts of the split ones among `entries`, each looked up by its key: the `split`
/// view read whole would visit every category line there is.
pub(crate) fn attach_splits(conn: &Connection, entries: &mut [Posting]) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached("SELECT category_id, amount_cents FROM split WHERE entry_id = ?1 ORDER BY position")?;
    for e in entries {
        let part = |r: &Row<'_>| Ok(Split { category_id: parse_opt(r, 0)?, amount_cents: r.get(1)? });
        e.splits = stmt.query_map([e.id], part)?.collect::<Result<_, _>>()?;
    }
    Ok(())
}

impl AccountRepository for Tx<'_> {
    fn insert_account(&mut self, a: &Account) -> RepoResult<()> {
        self.exec(
            &format!("INSERT INTO account ({ACCOUNT_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"),
            params![
                a.id,
                a.name,
                a.kind.as_str(),
                a.currency.as_str(),
                a.opening_balance_cents,
                a.archived,
                a.bank_profile_id,
                a.number,
                a.yearly_rate_bp
            ],
        )
        .map(drop)
    }

    fn update_account(&mut self, a: &Account) -> RepoResult<()> {
        let changed = self.exec(
            "UPDATE account SET name = ?2, kind = ?3, opening_balance_cents = ?4, archived = ?5, bank_profile_id = ?6, number = ?7, \
                 yearly_rate_bp = ?8 WHERE id = ?1",
            params![a.id, a.name, a.kind.as_str(), a.opening_balance_cents, a.archived, a.bank_profile_id, a.number, a.yearly_rate_bp],
        )?;
        if changed != 1 {
            return Err(RepoError::Conflict(format!("account {} not found", a.id)));
        }
        Ok(())
    }

    fn account(&mut self, id: Uuid) -> RepoResult<Option<Account>> {
        self.tx.query_row(&format!("SELECT {ACCOUNT_COLUMNS} FROM account WHERE id = ?1"), [id], account_from_row).optional().map_err(repo)
    }

    fn delete_account(&mut self, id: Uuid) -> RepoResult<()> {
        // A transfer rule to this account falls back to income or expense by sign.
        self.exec("UPDATE import_rule SET transfer_account_id = NULL, kind = NULL WHERE transfer_account_id = ?1", [id])?;
        self.delete("savings_goal", "account_id", id)?;
        self.delete("valuation", "account_id", id)?;
        let gone = "account_id = ?1 OR to_account_id = ?1";
        self.exec(&format!("DELETE FROM contract WHERE recurring_id IN (SELECT id FROM recurring WHERE {gone})"), [id])?;
        self.exec(&format!("DELETE FROM recurring WHERE {gone}"), [id])?;
        self.delete("account", "id", id)
    }

    fn accounts(&mut self) -> RepoResult<Vec<Account>> {
        self.all(&format!("SELECT {ACCOUNT_COLUMNS} FROM account ORDER BY name, id"), [], account_from_row)
    }
}

impl EntryRepository for Tx<'_> {
    fn insert_entry(&mut self, e: &Entry) -> RepoResult<()> {
        self.exec(
            &format!("INSERT INTO entry ({ENTRY_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"),
            params![
                e.id,
                e.thread,
                e.date.to_julian_day(),
                e.currency.as_str(),
                e.description,
                e.counterparty,
                e.counterparty_iban,
                e.cancels,
                e.replaces,
                e.import_run,
                e.recurring,
            ],
        )?;
        for (position, l) in (0i64..).zip(&e.lines) {
            self.exec(
                // An account's line counts its quantity in the account's currency, which an exchange makes another one.
                "INSERT INTO line (entry_id, position, date, currency, account_id, category_id, value, quantity, import_key) \
                 VALUES (?1, ?2, ?3, coalesce((SELECT currency FROM account WHERE id = ?5), ?4), ?5, ?6, ?7, ?8, ?9)",
                params![
                    e.id,
                    position,
                    e.date.to_julian_day(),
                    e.currency.as_str(),
                    l.account_id,
                    l.category_id,
                    l.value,
                    l.quantity,
                    l.import_key,
                ],
            )?;
        }
        Ok(())
    }

    fn all_entries(&mut self) -> RepoResult<Vec<Entry>> {
        let mut all = self.query_entries("?1 IS NOT NULL", Uuid::nil())?;
        all.sort_by_key(|e| e.id);
        Ok(all)
    }

    fn entry(&mut self, id: Uuid) -> RepoResult<Option<Entry>> {
        Ok(self.query_entries("id = ?1", id)?.pop())
    }

    fn thread(&mut self, thread: Uuid) -> RepoResult<Vec<Entry>> {
        self.query_entries("thread = ?1", thread)
    }

    fn account_threads(&mut self, account_id: Uuid) -> RepoResult<Vec<Entry>> {
        self.query_entries("thread IN (SELECT e.thread FROM line l JOIN entry e ON e.id = l.entry_id WHERE l.account_id = ?1)", account_id)
    }

    fn cancelled_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>> {
        self.tx.query_row("SELECT id FROM entry WHERE cancels = ?1", [id], |r| parse(r, 0)).optional().map_err(repo)
    }

    fn replaced_by(&mut self, id: Uuid) -> RepoResult<Option<Uuid>> {
        self.tx.query_row("SELECT id FROM entry WHERE replaces = ?1", [id], |r| parse(r, 0)).optional().map_err(repo)
    }

    fn amount_total(&mut self, account_id: Uuid) -> RepoResult<i64> {
        // SUM stays an integer and fails on overflow, so no amount is lost to rounding.
        self.tx.query_row("SELECT COALESCE(SUM(quantity), 0) FROM line WHERE account_id = ?1", [account_id], |r| r.get(0)).map_err(repo)
    }

    fn amount_until(&mut self, account_id: Uuid, until: Date) -> RepoResult<i64> {
        let sql = "SELECT COALESCE(SUM(quantity), 0) FROM line WHERE account_id = ?1 AND date <= ?2";
        self.tx.query_row(sql, params![account_id, until.to_julian_day()], |r| r.get(0)).map_err(repo)
    }

    fn account_days(&mut self, until: Date) -> RepoResult<Vec<(Uuid, Date, i64)>> {
        self.all(
            "SELECT account_id, date, SUM(quantity) FROM line WHERE account_id IS NOT NULL AND date <= ?1
             GROUP BY account_id, date ORDER BY account_id, date",
            [until.to_julian_day()],
            |r| Ok((parse(r, 0)?, parse_date(r, 1)?, r.get(2)?)),
        )
    }

    fn delete_entry(&mut self, id: Uuid) -> RepoResult<()> {
        self.delete("line", "entry_id", id)?;
        self.delete("entry", "id", id)
    }

    fn unassign_category(&mut self, category_id: Uuid) -> RepoResult<usize> {
        self.exec("UPDATE line SET category_id = NULL WHERE category_id = ?1", [category_id])
    }

    fn entries_in_category(&mut self, category_id: Uuid) -> RepoResult<Vec<CategoryUse>> {
        self.all("SELECT entry_id, position FROM line WHERE category_id = ?1 ORDER BY entry_id, position", [category_id], |r| {
            Ok(CategoryUse { entry_id: parse(r, 0)?, position: r.get(1)? })
        })
    }

    fn set_entry_category(&mut self, at: CategoryUse, category_id: Option<Uuid>) -> RepoResult<()> {
        self.exec(
            "UPDATE line SET category_id = ?3 WHERE entry_id = ?1 AND position = ?2 AND account_id IS NULL",
            params![at.entry_id, at.position, category_id],
        )
        .map(drop)
    }
}

const CATEGORY_COLUMNS: &str = "id, name, parent_id, color, archived, icon";

fn category_from_row(r: &Row<'_>) -> rusqlite::Result<Category> {
    Ok(Category {
        id: parse(r, 0)?,
        name: r.get(1)?,
        parent_id: parse_opt(r, 2)?,
        color: parse_opt(r, 3)?,
        archived: r.get(4)?,
        icon: r.get(5)?,
    })
}

impl CategoryRepository for Tx<'_> {
    fn insert_category(&mut self, c: &Category) -> RepoResult<()> {
        self.exec(
            &format!("INSERT INTO category ({CATEGORY_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"),
            params![c.id, c.name, c.parent_id, c.color.map(|x| x.to_string()), c.archived, c.icon],
        )
        .map(drop)
    }

    fn update_category(&mut self, c: &Category) -> RepoResult<()> {
        let changed = self.exec(
            "UPDATE category SET name = ?2, color = ?3, archived = ?4, parent_id = ?5, icon = ?6 WHERE id = ?1",
            params![c.id, c.name, c.color.map(|x| x.to_string()), c.archived, c.parent_id, c.icon],
        )?;
        if changed != 1 {
            return Err(RepoError::Conflict(format!("category {} not found", c.id)));
        }
        Ok(())
    }

    fn category(&mut self, id: Uuid) -> RepoResult<Option<Category>> {
        self.tx
            .query_row(&format!("SELECT {CATEGORY_COLUMNS} FROM category WHERE id = ?1"), [id], category_from_row)
            .optional()
            .map_err(repo)
    }

    /// Rules and plans of the category lose it; its budgets and savings goals go with it.
    fn delete_category(&mut self, id: Uuid) -> RepoResult<()> {
        for table in ["recurring", "import_rule"] {
            self.exec(&format!("UPDATE {table} SET category_id = NULL WHERE category_id = ?1"), [id])?;
        }
        self.delete("budget", "category_id", id)?;
        self.delete("savings_goal", "category_id", id)?;
        self.delete("category", "id", id)
    }

    fn categories(&mut self) -> RepoResult<Vec<Category>> {
        self.all(&format!("SELECT {CATEGORY_COLUMNS} FROM category ORDER BY name, id"), [], category_from_row)
    }
}

impl BudgetRepository for Tx<'_> {
    fn budgets(&mut self) -> RepoResult<Vec<Budget>> {
        let row = |r: &Row<'_>| {
            Ok(Budget { id: parse(r, 0)?, category_id: parse(r, 1)?, valid_from: parse_date(r, 2)?, amount_cents: r.get(3)? })
        };
        self.all("SELECT id, category_id, valid_from, amount_cents FROM budget ORDER BY valid_from, rowid", [], row)
    }

    fn save_budget(&mut self, b: &Budget) -> RepoResult<()> {
        self.delete_budget(b.category_id, b.valid_from)?;
        self.exec(
            "INSERT INTO budget (id, category_id, valid_from, amount_cents) VALUES (?1, ?2, ?3, ?4)",
            params![b.id, b.category_id, b.valid_from.to_julian_day(), b.amount_cents],
        )
        .map(drop)
    }

    fn delete_budget(&mut self, category_id: Uuid, valid_from: Date) -> RepoResult<()> {
        self.exec("DELETE FROM budget WHERE category_id = ?1 AND valid_from = ?2", params![category_id, valid_from.to_julian_day()])
            .map(drop)
    }
}

impl GoalRepository for Tx<'_> {
    fn goals(&mut self) -> RepoResult<Vec<SavingsGoal>> {
        let row = |r: &Row<'_>| {
            let date = parse_opt_date(r, 3)?;
            let source = match (parse_opt(r, 4)?, parse_opt(r, 5)?) {
                (Some(a), _) => GoalSource::Account(a),
                (None, Some(c)) => GoalSource::Category(c),
                (None, None) => GoalSource::NetWorth,
            };
            let start = parse_date(r, 6)?;
            Ok(SavingsGoal { id: parse(r, 0)?, name: r.get(1)?, target_cents: r.get(2)?, target_date: date, source, start })
        };
        self.all(
            "SELECT id, name, target_cents, target_date, account_id, category_id, start_date FROM savings_goal ORDER BY name, id",
            [],
            row,
        )
    }

    fn save_goal(&mut self, g: &SavingsGoal) -> RepoResult<()> {
        let (account, category) = match g.source {
            GoalSource::Account(a) => (Some(a), None),
            GoalSource::Category(c) => (None, Some(c)),
            GoalSource::NetWorth => (None, None),
        };
        self.exec(
                "INSERT INTO savings_goal (id, name, target_cents, target_date, account_id, category_id, start_date)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name, target_cents = excluded.target_cents,
                 target_date = excluded.target_date, start_date = excluded.start_date, account_id = excluded.account_id, category_id = excluded.category_id",
                params![g.id, g.name, g.target_cents, g.target_date.map(Date::to_julian_day), account, category, g.start.to_julian_day()],
            ).map(drop)
    }

    fn delete_goal(&mut self, id: Uuid) -> RepoResult<()> {
        self.delete("savings_goal", "id", id)
    }
}

impl SettingRepository for Tx<'_> {
    fn settings(&mut self) -> RepoResult<Vec<(String, String)>> {
        self.all("SELECT key, value FROM setting WHERE key <> ?1 ORDER BY key", [UNVERSIONED], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    fn read_setting(&mut self, key: &str) -> RepoResult<Option<String>> {
        let found = self.tx.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0)).optional();
        found.map_err(repo)
    }

    fn write_setting(&mut self, key: &str, value: &str) -> RepoResult<()> {
        let sql_text = "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2";
        self.exec(sql_text, [key, value]).map(drop)
    }

    fn delete_setting(&mut self, key: &str) -> RepoResult<()> {
        self.exec("DELETE FROM setting WHERE key = ?1", [key]).map(drop)
    }
}

impl RecurringRepository for Tx<'_> {
    fn recurring(&mut self) -> RepoResult<Vec<Recurring>> {
        let date = parse_opt_date;
        let row = |r: &Row<'_>| {
            let contract = match date(r, 9)? {
                Some(term_until) => Some(Contract {
                    term_until,
                    notice: r.get::<_, Option<u32>>(10)?.zip(parse_opt(r, 11)?),
                    renewal_months: r.get(12)?,
                    reminder_days: r.get(13)?,
                }),
                None => None,
            };
            Ok(Recurring {
                id: parse(r, 0)?,
                account_id: parse(r, 1)?,
                amount_cents: r.get(2)?,
                interval: parse(r, 3)?,
                start: parse_date(r, 4)?,
                end: date(r, 5)?,
                category_id: parse_opt(r, 6)?,
                description: r.get(7)?,
                payee: r.get(14)?,
                note: r.get(15)?,
                settled_until: date(r, 8)?,
                to_account_id: parse_opt(r, 16)?,
                contract,
            })
        };
        self.all(
            "SELECT r.id, r.account_id, r.amount_cents, r.interval, r.start_date, r.end_date, r.category_id, r.description,
                        r.settled_until, c.term_until, c.notice_value, c.notice_unit, c.renewal_months, c.reminder_days, r.payee, r.note,
                        r.to_account_id
                 FROM recurring r LEFT JOIN contract c ON c.recurring_id = r.id ORDER BY r.description, r.id",
            [],
            row,
        )
    }

    fn save_recurring(&mut self, r: &Recurring) -> RepoResult<()> {
        let day = |d: Option<Date>| d.map(Date::to_julian_day);
        self.exec(
            "INSERT INTO recurring (id, account_id, amount_cents, interval, start_date, end_date, category_id, description, settled_until,
                 payee, note, to_account_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT (id) DO UPDATE SET account_id = excluded.account_id, amount_cents = excluded.amount_cents,
                 interval = excluded.interval, start_date = excluded.start_date, end_date = excluded.end_date,
                 category_id = excluded.category_id, description = excluded.description, settled_until = excluded.settled_until,
                 payee = excluded.payee, note = excluded.note, to_account_id = excluded.to_account_id",
            params![
                r.id,
                r.account_id,
                r.amount_cents,
                r.interval.as_str(),
                r.start.to_julian_day(),
                day(r.end),
                r.category_id,
                r.description,
                day(r.settled_until),
                r.payee,
                r.note,
                r.to_account_id
            ],
        )?;
        self.delete("contract", "recurring_id", r.id)?;
        if let Some(c) = &r.contract {
            // The contract shares the id of its recurring entry.
            self.exec(
                "INSERT INTO contract (id, recurring_id, term_until, notice_value, notice_unit, renewal_months, reminder_days)
                     VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    r.id,
                    c.term_until.to_julian_day(),
                    c.notice.map(|n| n.0),
                    c.notice.map(|n| n.1.as_str()),
                    c.renewal_months,
                    c.reminder_days
                ],
            )?;
        }
        Ok(())
    }

    fn delete_recurring(&mut self, id: Uuid) -> RepoResult<()> {
        self.delete("contract", "recurring_id", id)?;
        self.delete("recurring", "id", id)
    }
}

impl AttachmentRepository for Tx<'_> {
    fn insert_attachment(&mut self, rc: &Attachment) -> RepoResult<()> {
        let size = i64::try_from(rc.size).map_err(|e| RepoError::Backend(Box::new(e)))?;
        self.exec(
            "INSERT INTO attachment (id, entry_id, blob, file_name, mime, size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![rc.id, rc.entry_id, rc.blob, rc.file_name, rc.mime, size],
        )
        .map(drop)
    }

    fn move_attachments(&mut self, from: Uuid, to: Uuid) -> RepoResult<()> {
        self.exec("UPDATE attachment SET entry_id = ?2 WHERE entry_id = ?1", [from, to]).map(drop)
    }

    fn delete_attachment(&mut self, id: Uuid) -> RepoResult<()> {
        self.delete("attachment", "id", id)
    }

    fn attachments(&mut self) -> RepoResult<Vec<Attachment>> {
        self.query_attachments("", [])
    }
}

impl Tx<'_> {
    pub(crate) fn query_attachments(&mut self, filter: &str, values: impl rusqlite::Params) -> RepoResult<Vec<Attachment>> {
        let sql = format!("SELECT id, entry_id, blob, file_name, mime, size FROM attachment {filter} ORDER BY rowid");
        self.all(&sql, values, |r| {
            Ok(Attachment {
                id: parse(r, 0)?,
                entry_id: parse(r, 1)?,
                blob: r.get(2)?,
                file_name: r.get(3)?,
                mime: r.get(4)?,
                size: r
                    .get::<_, i64>(5)?
                    .try_into()
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(5, Type::Integer, Box::new(e)))?,
            })
        })
    }
}

const PROFILE_COLUMNS: &str = "id, name, delimiter, encoding, decimal_separator, date_format, header_lines, columns_json, global_rules";

fn one_char(r: &Row<'_>, i: usize) -> rusqlite::Result<char> {
    let s: String = r.get(i)?;
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Ok(c),
        _ => Err(rusqlite::Error::FromSqlConversionFailure(i, Type::Text, format!("expected one character, got {s:?}").into())),
    }
}

fn profile_from_row(r: &Row<'_>) -> rusqlite::Result<BankProfile> {
    let columns: String = r.get(7)?;
    Ok(BankProfile {
        id: parse(r, 0)?,
        name: r.get(1)?,
        delimiter: one_char(r, 2)?,
        encoding: r.get(3)?,
        decimal_separator: one_char(r, 4)?,
        date_format: r.get(5)?,
        header_lines: r.get(6)?,
        columns: serde_json::from_str(&columns).map_err(|e| rusqlite::Error::FromSqlConversionFailure(7, Type::Text, Box::new(e)))?,
        global_rules: r.get(8)?,
    })
}

const RULE_COLUMNS: &str = "id, bank_profile_id, position, field, operator, pattern, description, category_id, transfer_account_id, kind";

fn rule_from_row(r: &Row<'_>) -> rusqlite::Result<ImportRule> {
    Ok(ImportRule {
        id: parse(r, 0)?,
        bank_profile_id: parse_opt(r, 1)?,
        position: r.get(2)?,
        field: parse(r, 3)?,
        operator: parse(r, 4)?,
        pattern: r.get(5)?,
        description: r.get(6)?,
        category_id: parse_opt(r, 7)?,
        transfer_account_id: parse_opt(r, 8)?,
        kind: parse_opt::<EntryKind>(r, 9)?.filter(|k| *k != EntryKind::Transfer),
    })
}

impl ImportRepository for Tx<'_> {
    fn bank_profiles(&mut self) -> RepoResult<Vec<BankProfile>> {
        self.all(&format!("SELECT {PROFILE_COLUMNS} FROM bank_profile ORDER BY name, id"), [], profile_from_row)
    }

    fn save_bank_profile(&mut self, b: &BankProfile) -> RepoResult<()> {
        let columns = serde_json::to_string(&b.columns).map_err(|e| RepoError::Backend(Box::new(e)))?;
        self.exec(
            &format!(
                "INSERT INTO bank_profile ({PROFILE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT (id) DO UPDATE SET name = ?2, delimiter = ?3, encoding = ?4, decimal_separator = ?5,
                     date_format = ?6, header_lines = ?7, columns_json = ?8, global_rules = ?9"
            ),
            params![
                b.id,
                b.name,
                b.delimiter.to_string(),
                b.encoding,
                b.decimal_separator.to_string(),
                b.date_format,
                b.header_lines,
                columns,
                b.global_rules
            ],
        )
        .map(drop)
    }

    fn delete_bank_profile(&mut self, id: Uuid) -> RepoResult<()> {
        for table in ["account", "import_run"] {
            self.exec(&format!("UPDATE {table} SET bank_profile_id = NULL WHERE bank_profile_id = ?1"), [id])?;
        }
        self.delete("import_rule", "bank_profile_id", id)?;
        self.delete("bank_profile", "id", id)
    }

    fn import_rules(&mut self, profile_id: Option<Uuid>) -> RepoResult<Vec<ImportRule>> {
        // `IS` also matches NULL: `None` lists the global rules.
        self.all(
            &format!("SELECT {RULE_COLUMNS} FROM import_rule WHERE bank_profile_id IS ?1 ORDER BY position, rowid"),
            [profile_id],
            rule_from_row,
        )
    }

    fn replace_import_rules(&mut self, profile_id: Option<Uuid>, rules: &[ImportRule]) -> RepoResult<()> {
        self.exec("DELETE FROM import_rule WHERE bank_profile_id IS ?1", [profile_id])?;
        for r in rules {
            self.exec(
                &format!("INSERT INTO import_rule ({RULE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
                params![
                    r.id,
                    profile_id,
                    r.position,
                    r.field.as_str(),
                    r.operator.as_str(),
                    r.pattern,
                    r.description,
                    r.category_id,
                    r.transfer_account_id,
                    r.transfer_account_id.map_or_else(|| r.kind.map(|k| k.as_str()), |_| Some("transfer"))
                ],
            )?;
        }
        Ok(())
    }

    fn import_keys(&mut self, account_id: Uuid) -> RepoResult<Vec<String>> {
        self.all(
            "SELECT l.import_key FROM line l WHERE l.account_id = ?1 AND l.import_key IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.replaces = l.entry_id)",
            [account_id],
            |r| r.get(0),
        )
    }

    fn transfer_halves(&mut self, account_id: Uuid) -> RepoResult<Vec<(Date, i64)>> {
        self.all(
            "SELECT l.date, l.quantity FROM line l JOIN entry e ON e.id = l.entry_id \
             WHERE l.account_id = ?1 AND l.import_key IS NULL AND e.import_run_id IS NOT NULL AND e.cancels IS NULL \
             AND EXISTS (SELECT 1 FROM line o WHERE o.entry_id = l.entry_id AND o.position <> l.position AND o.account_id IS NOT NULL) \
             AND NOT EXISTS (SELECT 1 FROM entry n WHERE n.replaces = e.id OR n.cancels = e.id)",
            [account_id],
            |r| Ok((parse_date(r, 0)?, r.get(1)?)),
        )
    }

    fn file_imported(&mut self, file_hash: &str) -> RepoResult<bool> {
        self.tx.query_row("SELECT EXISTS (SELECT 1 FROM import_run WHERE file_hash = ?1)", [file_hash], |r| r.get(0)).map_err(repo)
    }

    fn insert_import_run(&mut self, run: &ImportRun) -> RepoResult<()> {
        self.exec(
            "INSERT INTO import_run (id, file_hash, bank_profile_id, imported_at, row_count) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run.id, run.file_hash, run.bank_profile_id, run.imported_at, i64::try_from(run.row_count).unwrap_or(i64::MAX)],
        )
        .map(drop)
    }

    fn import_runs(&mut self) -> RepoResult<Vec<ImportRun>> {
        self.all(
            "SELECT id, file_hash, bank_profile_id, imported_at, row_count FROM import_run ORDER BY imported_at DESC, id DESC",
            [],
            |r| {
                Ok(ImportRun {
                    id: parse(r, 0)?,
                    file_hash: r.get(1)?,
                    bank_profile_id: parse_opt(r, 2)?,
                    imported_at: r.get(3)?,
                    row_count: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                })
            },
        )
    }

    fn entries_of_run(&mut self, run_id: Uuid) -> RepoResult<Vec<Entry>> {
        self.query_entries("import_run_id = ?1", run_id)
    }

    fn delete_import_run(&mut self, run_id: Uuid) -> RepoResult<()> {
        self.delete("import_run", "id", run_id)
    }
}

impl ValuationRepository for Tx<'_> {
    fn valuations(&mut self) -> RepoResult<Vec<Valuation>> {
        self.all("SELECT account_id, date, value_cents FROM valuation ORDER BY account_id, date", [], |r| {
            Ok(Valuation { account_id: parse(r, 0)?, date: parse_date(r, 1)?, value_cents: r.get(2)? })
        })
    }

    fn save_valuation(&mut self, v: &Valuation) -> RepoResult<()> {
        self.exec(
            "INSERT OR REPLACE INTO valuation (account_id, date, value_cents) VALUES (?1, ?2, ?3)",
            params![v.account_id, v.date.to_julian_day(), v.value_cents],
        )
        .map(drop)
    }

    fn delete_valuation(&mut self, account_id: Uuid, date: Date) -> RepoResult<()> {
        self.exec("DELETE FROM valuation WHERE account_id = ?1 AND date = ?2", params![account_id, date.to_julian_day()]).map(drop)
    }
}

impl RateRepository for Tx<'_> {
    fn rates(&mut self) -> RepoResult<Vec<Rate>> {
        self.all("SELECT currency, date, per_eur, by_hand FROM rate ORDER BY currency, date", [], |r| {
            Ok(Rate { currency: parse(r, 0)?, date: parse_date(r, 1)?, per_eur: r.get(2)?, by_hand: r.get(3)? })
        })
    }

    fn save_rate(&mut self, rate: &Rate) -> RepoResult<()> {
        self.exec(
            "INSERT INTO rate (currency, date, per_eur, by_hand) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (currency, date) DO UPDATE SET per_eur = excluded.per_eur, by_hand = excluded.by_hand \
             WHERE excluded.by_hand OR NOT rate.by_hand",
            params![rate.currency.as_str(), rate.date.to_julian_day(), rate.per_eur, rate.by_hand],
        )
        .map(drop)
    }

    fn delete_rate(&mut self, currency: Currency, date: Date) -> RepoResult<()> {
        self.exec("DELETE FROM rate WHERE currency = ?1 AND date = ?2", params![currency.as_str(), date.to_julian_day()]).map(drop)
    }
}
