// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Import types: bank profiles, rules and preview rows.
//! Parsing and the rule engine live in the importer crate; these types cross crate boundaries.

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::EntryKind;

/// Which CSV columns hold what. Indices are 0-based.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Columns {
    pub date: usize,
    pub amount: usize,
    /// Joined with a space, e.g. entry text and purpose.
    pub description: Vec<usize>,
    /// The first non-empty one wins, e.g. sender for income and recipient for expenses.
    pub counterparty: Vec<usize>,
    /// The other party's IBAN; the first non-empty one wins.
    pub counterparty_iban: Vec<usize>,
    /// The bank's own category and sub-category, joined with " › "; only rules read it.
    pub bank_category: Vec<usize>,
    /// The bank's own transaction reference; the first non-empty one wins. When a row has one,
    /// it is the duplicate key instead of date, amount and text.
    pub reference: Vec<usize>,
    /// The running balance after each row; the review compares the last one with the account.
    pub balance: Vec<usize>,
    /// The names in the last header line of the file the profile was made from; a file that
    /// names others is laid out differently.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header: Vec<String>,
}

/// How a bank's CSV export looks. Made by the user; the app ships none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankProfile {
    pub id: Uuid,
    pub name: String,
    pub delimiter: char,
    /// An encoding label such as `UTF-8` or `windows-1252`.
    pub encoding: String,
    pub decimal_separator: char,
    /// One of [`DATE_FORMATS`].
    pub date_format: String,
    /// Records skipped before the data starts.
    pub header_lines: u32,
    pub columns: Columns,
    /// Whether the global rules apply after the profile's own.
    pub global_rules: bool,
}

/// No bank writes wider rows; a profile naming a column beyond comes from a broken or planted file.
pub const MAX_COLUMN: usize = 1_000;

impl Columns {
    /// Whether every named column is one a file could have.
    pub fn in_reach(&self) -> bool {
        let lists = [&self.description, &self.counterparty, &self.counterparty_iban, &self.bank_category, &self.reference, &self.balance];
        lists.into_iter().flatten().chain([&self.date, &self.amount]).all(|c| *c < MAX_COLUMN)
    }
}

/// The date layouts a profile can name: D, M and Y stand for the digit groups in that order.
pub const DATE_FORMATS: &[&str] = &["DD.MM.YYYY", "YYYY-MM-DD", "DD/MM/YYYY", "MM/DD/YYYY", "DD.MM.YY"];

impl BankProfile {
    /// A profile with common German defaults and a fresh UUIDv7. The name is checked on save.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::now_v7(),
            name: name.into(),
            delimiter: ';',
            encoding: "UTF-8".into(),
            decimal_separator: ',',
            date_format: DATE_FORMATS[0].into(),
            header_lines: 1,
            columns: Columns::default(),
            global_rules: true,
        }
    }
}

/// Which text of a row a rule looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleField {
    Description,
    Counterparty,
    CounterpartyIban,
    BankCategory,
}

/// How a rule compares; both ignore case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOperator {
    Contains,
    StartsWith,
    /// The whole text, e.g. an IBAN.
    Equals,
}

text_enum!(RuleField {
    Description => "description",
    Counterparty => "counterparty",
    CounterpartyIban => "counterparty_iban",
    BankCategory => "bank_category",
});
text_enum!(RuleOperator { Contains => "contains", StartsWith => "starts_with", Equals => "equals" });

/// An import rule: the first matching rule by position wins; a profile's own rules come
/// before the global ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRule {
    pub id: Uuid,
    /// `None` for a global rule.
    pub bank_profile_id: Option<Uuid>,
    pub position: i64,
    pub field: RuleField,
    pub operator: RuleOperator,
    pub pattern: String,
    /// Replaces the row's description when set.
    pub description: Option<String>,
    pub category_id: Option<Uuid>,
    /// Type "transfer": the row becomes a transfer with this account.
    pub transfer_account_id: Option<Uuid>,
    /// The rule applies only to rows of that sign; `None` to both. Never a transfer.
    pub kind: Option<EntryKind>,
}

/// One parsed CSV row on its way to becoming an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRow {
    /// 1-based record number in the file, for messages.
    pub line: usize,
    pub date: Date,
    /// Signed cents: income positive, expense negative.
    pub amount_cents: i64,
    /// The balance column of the row, if the profile names one and it reads as an amount.
    pub balance_cents: Option<i64>,
    pub description: String,
    pub counterparty: Option<String>,
    /// Normalised with [`crate::normalize_number`].
    pub counterparty_iban: Option<String>,
    /// The bank's category text; read by rules, not saved.
    pub bank_category: Option<String>,
    pub category_id: Option<Uuid>,
    /// Set by a rule of type transfer: recorded as a transfer with this account.
    pub transfer_account_id: Option<Uuid>,
    /// Duplicate-candidate key: over the bank reference when the row has one, else over date,
    /// amount and text. It leaves out the account and is looked up per account.
    pub import_hash: String,
    /// With a bank reference, the date-amount-text key as well: it still finds entries imported
    /// before the reference column was mapped.
    pub text_hash: Option<String>,
    /// An earlier import holds an entry with the same key. Skipped unless chosen.
    pub duplicate: bool,
    /// Whether the row is recorded; starts as `!duplicate`.
    pub include: bool,
    /// The regular payment and due date this row looks like ([`crate::recurring::mark_paid`]).
    pub pays: Option<(Uuid, Date)>,
    /// The user wants that date left open.
    pub keep_open: bool,
    /// The category is the one of what the row pays; matching again takes it back.
    pub paid_category: bool,
    /// The user picked the category, or none: a payment does not fill it.
    pub category_chosen: bool,
}

/// One finished import (Import-Lauf). Its entries point to it, so it can be rolled back as a
/// whole.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportRun {
    pub id: Uuid,
    pub file_hash: String,
    pub bank_profile_id: Option<Uuid>,
    /// UTC, RFC 3339.
    pub imported_at: String,
    pub row_count: u64,
}

/// A record the profile could not read, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRow {
    pub line: usize,
    pub field: SkippedField,
    /// The text that could not be read.
    pub value: String,
}

/// Which required column of a skipped record could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkippedField {
    Date,
    Amount,
    /// A quote that was never closed took the following lines into one field.
    Quote,
}
