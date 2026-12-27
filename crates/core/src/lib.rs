// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Domain core of Folio: entries, accounts, rules and repository ports.
//! No I/O, no UI, no dependency on other workspace crates.

use std::fmt;

use uuid::Uuid;

/// Generates `as_str` / `FromStr` for an enum stored as text in the database.
#[macro_export]
macro_rules! text_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $name {
            /// Stable text form used in the database.
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
        impl std::str::FromStr for $name {
            type Err = $crate::DomainError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok(Self::$variant),)+
                    _ => Err($crate::DomainError::UnknownVariant { kind: stringify!($name), value: s.to_owned() }),
                }
            }
        }
    };
}

pub mod budget;
pub mod goal;
pub mod import;
pub mod ledger;
pub mod model;
pub mod ports;
pub mod recurring;
pub mod subscription;
pub mod worth;

pub use budget::Budget;
pub use goal::{GoalSource, SavingsGoal};
pub use import::{
    BankProfile, Columns, DATE_FORMATS, ImportRow, ImportRule, ImportRun, MAX_COLUMN, RuleField, RuleOperator, SkippedField, SkippedRow,
};
pub use model::{
    Account, AccountKind, Attachment, Category, Color, Currency, Entry, EntryDraft, EntryKind, Line, Posting, Split, TransferDraft,
    normalize_number,
};
pub use recurring::{Contract, ContractStatus, Interval, NoticeUnit, Recurring};
pub use worth::{Rate, Valuation};

/// The largest single amount: 100 billion. Sums of any realistic number of them stay within `i64`.
pub const MAX_CENTS: i64 = 10_000_000_000_000;

pub fn check_amount(cents: i64) -> Result<(), DomainError> {
    if cents.unsigned_abs() <= MAX_CENTS.unsigned_abs() { Ok(()) } else { Err(DomainError::AmountTooLarge) }
}

/// Violation of a domain rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    /// Beyond [`MAX_CENTS`].
    AmountTooLarge,
    /// An exchange rate of the euro, or an exchange or yearly rate out of range.
    InvalidRate,
    /// A value or yearly rate on an account that takes none.
    NotValued,
    /// A value cannot be moved onto a day that has one.
    ValueTaken,
    InvalidCurrency(String),
    UnknownVariant {
        kind: &'static str,
        value: String,
    },
    EmptyName,
    /// The lines of an entry do not make a valid transaction.
    Unbalanced,
    NonPositiveAmount(i64),
    AccountArchived(Uuid),
    AccountMismatch,
    CurrencyMismatch,
    TransferNeedsGroup,
    TransferToSameAccount,
    CannotCancelReversal,
    Overflow,
    InvalidColor(String),
    /// Categories have two levels; a sub-category cannot have children.
    CategoryTooDeep,
    /// Archived categories keep their entries but take no new ones.
    CategoryArchived(Uuid),
    CategoryMismatch,
    InvalidSplit,
    /// A category cannot be merged into itself or into one of its own sub-categories.
    MergeIntoItself,
    /// A recurring entry cannot end before it starts.
    EndBeforeStart,
    /// Only the next open due date of a recurring entry can be recorded or marked done.
    NotDue(time::Date),
    /// A recorded due date cannot be taken back once its transaction was reversed, edited or got a file.
    RecordedChanged,
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCurrency(c) => write!(f, "invalid currency code {c:?}"),
            Self::UnknownVariant { kind, value } => write!(f, "unknown {kind} {value:?}"),
            Self::Unbalanced => f.write_str("the lines of the transaction do not add up"),
            Self::EmptyName => f.write_str("name must not be empty"),
            Self::NotDue(d) => write!(f, "{d} is not the next open due date"),
            Self::RecordedChanged => f.write_str("the recorded transaction was changed since"),
            Self::EndBeforeStart => f.write_str("the end date lies before the start"),
            Self::MergeIntoItself => f.write_str("a category cannot be merged into itself or its sub-category"),
            Self::NonPositiveAmount(a) => write!(f, "amount must be positive, got {a}"),
            Self::AccountArchived(id) => write!(f, "account {id} is archived"),
            Self::AccountMismatch => f.write_str("entry does not belong to the given account"),
            Self::CurrencyMismatch => f.write_str("accounts have different currencies"),
            Self::TransferNeedsGroup => f.write_str("transfers must be created as a group"),
            Self::TransferToSameAccount => f.write_str("transfer source and target are the same account"),
            Self::CannotCancelReversal => f.write_str("a reversal cannot itself be cancelled"),
            Self::Overflow => f.write_str("amount overflow"),
            Self::AmountTooLarge => f.write_str("amount too large"),
            Self::InvalidRate => f.write_str("invalid rate"),
            Self::NotValued => f.write_str("this account takes no value or yearly rate"),
            Self::ValueTaken => f.write_str("there is already a value on this day"),
            Self::InvalidColor(c) => write!(f, "invalid colour {c:?}, expected #RRGGBB"),
            Self::CategoryTooDeep => f.write_str("a sub-category cannot have sub-categories"),
            Self::CategoryArchived(id) => write!(f, "category {id} is archived"),
            Self::CategoryMismatch => f.write_str("entry does not belong to the given category"),
            Self::InvalidSplit => f.write_str("a split needs two or more parts that add up to the amount"),
        }
    }
}

impl std::error::Error for DomainError {}
