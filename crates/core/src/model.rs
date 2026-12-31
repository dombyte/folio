// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::DomainError;

/// ISO 4217 currency code, three uppercase ASCII letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Currency([u8; 3]);

impl Currency {
    /// Euro, the default currency of a new account.
    pub const EUR: Self = Self(*b"EUR");

    /// The code as a string slice.
    pub fn as_str(&self) -> &str {
        // Constructors only admit ASCII uppercase, so this never fails.
        std::str::from_utf8(&self.0).unwrap_or("???")
    }
}

impl FromStr for Currency {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.as_bytes() {
            &[a, b, c] if [a, b, c].iter().all(u8::is_ascii_uppercase) => Ok(Self([a, b, c])),
            _ => Err(DomainError::InvalidCurrency(s.to_owned())),
        }
    }
}

impl TryFrom<String> for Currency {
    type Error = DomainError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Currency> for String {
    fn from(c: Currency) -> Self {
        c.as_str().to_owned()
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An RGB colour, stored as `#RRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color(pub [u8; 3]);

impl FromStr for Color {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || DomainError::InvalidColor(s.to_owned());
        let hex = s.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(invalid)?;
        let byte = |i: usize| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()).ok_or_else(invalid);
        Ok(Self([byte(0)?, byte(2)?, byte(4)?]))
    }
}

impl TryFrom<String> for Color {
    type Error = DomainError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Color> for String {
    fn from(c: Color) -> Self {
        c.to_string()
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [r, g, b] = self.0;
        write!(f, "#{r:02X}{g:02X}{b:02X}")
    }
}

/// Account type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// Giro.
    Checking,
    /// Sparen.
    Savings,
    /// Bargeld.
    Cash,
    /// Kreditkarte.
    CreditCard,
    /// Shares, funds and the like, as one value.
    Investment,
    /// Property, a car or another thing of value.
    Asset,
    /// Money owed: a negative balance.
    Loan,
}

impl AccountKind {
    /// Whether its worth is what the user says, not only what was paid in.
    pub fn is_valued(self) -> bool {
        matches!(self, Self::Investment | Self::Asset)
    }
}
text_enum!(AccountKind { Checking => "checking", Savings => "savings", Cash => "cash", CreditCard => "credit_card",
    Investment => "investment", Asset => "asset", Loan => "loan" });

/// Entry type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// Einnahme, positive amount.
    Income,
    /// Ausgabe, negative amount.
    Expense,
    /// One half of a transfer (transfer group).
    Transfer,
}
text_enum!(EntryKind { Income => "income", Expense => "expense", Transfer => "transfer" });

/// An account. Its balance is computed, never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
    pub kind: AccountKind,
    pub currency: Currency,
    pub opening_balance_cents: i64,
    pub archived: bool,
    pub bank_profile_id: Option<Uuid>,
    /// IBAN, account or (masked) card number as the bank's exports print it; picks the account
    /// for an import and turns payments to it into transfers. Never cash.
    pub number: Option<String>,
    /// How an asset's value changes a year, in hundredths of a percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yearly_rate_bp: Option<i32>,
}

impl Account {
    /// A new, unarchived account with a fresh UUIDv7.
    pub fn new(name: impl Into<String>, kind: AccountKind, currency: Currency, opening_balance_cents: i64) -> Result<Self, DomainError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(DomainError::EmptyName);
        }
        crate::check_amount(opening_balance_cents)?;
        Ok(Self {
            id: Uuid::now_v7(),
            name,
            kind,
            currency,
            opening_balance_cents,
            archived: false,
            bank_profile_id: None,
            number: None,
            yearly_rate_bp: None,
        })
    }
}

/// An account or IBAN number in the form compared on import: no spaces, upper case.
pub fn normalize_number(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_uppercase).collect()
}

/// A category: two levels and a colour; archived instead of deleted.
/// Unlike entries, categories may be renamed, recoloured and archived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: Uuid,
    pub name: String,
    pub parent_id: Option<Uuid>,
    pub color: Option<Color>,
    /// The name of one of the app's icons.
    pub icon: Option<String>,
    pub archived: bool,
}

impl Category {
    /// A new category under `parent` (if any) with a fresh UUIDv7.
    pub fn new(name: impl Into<String>, parent: Option<&Category>, color: Option<Color>) -> Result<Self, DomainError> {
        let name = name.into().trim().to_owned();
        if name.is_empty() {
            return Err(DomainError::EmptyName);
        }
        if let Some(p) = parent {
            if p.parent_id.is_some() {
                return Err(DomainError::CategoryTooDeep);
            }
            if p.archived {
                return Err(DomainError::CategoryArchived(p.id));
            }
        }
        Ok(Self { id: Uuid::now_v7(), name, parent_id: parent.map(|p| p.id), color, icon: None, archived: false })
    }
}

/// One line of an entry. It names an account or a category, never both; with neither it is
/// uncategorised. `value` is in the entry's currency, `quantity` in the account's unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub account_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub value: i64,
    pub quantity: i64,
    /// Duplicate-candidate key of an imported account line, deliberately not unique.
    pub import_key: Option<String>,
}

impl Line {
    pub fn account(id: Uuid, value: i64) -> Self {
        Self { account_id: Some(id), category_id: None, value, quantity: value, import_key: None }
    }

    pub fn category(id: Option<Uuid>, value: i64) -> Self {
        Self { account_id: None, category_id: id, value, quantity: value, import_key: None }
    }
}

/// A transaction: its header and lines (double-entry). Immutable; a correction is a reversal plus
/// a new entry. The values of the lines add up to zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: Uuid,
    /// The id of the first version, shared by every edit and reversal.
    pub thread: Uuid,
    pub date: Date,
    pub currency: Currency,
    pub description: String,
    /// The other party: the recipient of an expense, the sender of income.
    pub counterparty: Option<String>,
    /// The other party's IBAN as the bank's export gave it.
    pub counterparty_iban: Option<String>,
    /// The entry this reversal reverses.
    pub cancels: Option<Uuid>,
    /// Set on the new entry of an edit: the entry it replaces.
    pub replaces: Option<Uuid>,
    /// The import run that recorded it; an edit keeps it.
    pub import_run: Option<Uuid>,
    /// The recurring item whose payment it records; the item may be deleted since.
    pub recurring: Option<Uuid>,
    /// The account lines first.
    pub lines: Vec<Line>,
}

impl Entry {
    /// The rules SQLite cannot check. Two account lines make a transfer; else one account line
    /// stands against one or more category lines.
    pub fn check(&self) -> Result<(), DomainError> {
        let sum = self.lines.iter().try_fold(0i64, |sum, l| sum.checked_add(l.value)).ok_or(DomainError::Overflow)?;
        let accounts = self.lines.iter().take_while(|l| l.account_id.is_some()).count();
        // A transfer's receiving account may hold another currency than the entry's, so its quantity may differ.
        let exchange = |i: usize, l: &Line| i == 1 && accounts == 2 && l.quantity.signum() == l.value.signum();
        let amounts = self
            .lines
            .iter()
            .enumerate()
            .all(|(i, l)| l.value != 0 && l.value != i64::MIN && l.quantity != i64::MIN && (l.quantity == l.value || exchange(i, l)));
        self.lines.iter().try_for_each(|l| crate::check_amount(l.value).and(crate::check_amount(l.quantity)))?;
        let categories = &self.lines[accounts..];
        let shape = match accounts {
            1 => !categories.is_empty() && categories.iter().all(|l| l.account_id.is_none() && l.import_key.is_none()),
            2 => categories.is_empty() && self.lines[0].account_id != self.lines[1].account_id,
            _ => false,
        };
        // The parts of a split all go the same way.
        let one_way = categories.iter().all(|l| l.value.signum() == categories[0].value.signum());
        let neither = self.lines.iter().all(|l| l.account_id.is_none() || l.category_id.is_none());
        if sum == 0 && amounts && shape && one_way && neither { Ok(()) } else { Err(DomainError::Unbalanced) }
    }

    /// One row per account line, as the lists show them. The currency is the entry's: an exchange's receiving
    /// account has its own, which only the account knows.
    pub fn postings(&self) -> Vec<Posting> {
        let parts: Vec<&Line> = self.lines.iter().filter(|l| l.account_id.is_none()).collect();
        let transfer = parts.is_empty();
        self.lines
            .iter()
            .filter_map(|l| {
                let account_id = l.account_id?;
                // A reversal keeps the kind of what it reverses.
                let kind = match (transfer, (l.value > 0) != self.cancels.is_some()) {
                    (true, _) => EntryKind::Transfer,
                    (false, true) => EntryKind::Income,
                    (false, false) => EntryKind::Expense,
                };
                Some(Posting {
                    id: self.id,
                    account_id,
                    date: self.date,
                    amount_cents: l.quantity,
                    currency: self.currency,
                    kind,
                    description: self.description.clone(),
                    category_id: if let [one] = parts[..] { one.category_id } else { None },
                    counterparty: self.counterparty.clone(),
                    counterparty_iban: self.counterparty_iban.clone(),
                    cancels: self.cancels,
                    import_hash: l.import_key.clone(),
                    replaces: self.replaces,
                    import_run: self.import_run,
                    recurring: self.recurring,
                    splits: match parts.len() {
                        0 | 1 => Vec::new(),
                        _ => parts.iter().map(|p| Split { category_id: p.category_id, amount_cents: -p.value }).collect(),
                    },
                })
            })
            .collect()
    }
}

/// What an entry does to one account: the row of the lists, reports and exports. A transfer has
/// two, with the same `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posting {
    pub id: Uuid,
    pub account_id: Uuid,
    pub date: Date,
    /// Signed cents: income positive, expense negative.
    pub amount_cents: i64,
    pub currency: Currency,
    pub kind: EntryKind,
    pub description: String,
    pub category_id: Option<Uuid>,
    /// The other party: the recipient of an expense, the sender of income.
    pub counterparty: Option<String>,
    /// The other party's IBAN as the bank's export gave it.
    pub counterparty_iban: Option<String>,
    /// The entry this cancellation cancels.
    pub cancels: Option<Uuid>,
    /// Duplicate-candidate key, deliberately not unique.
    pub import_hash: Option<String>,
    /// Set on the new entry of an edit (cancellation plus new entry): the entry it
    /// replaces. Its UUIDv7 id carries the time of the edit.
    pub replaces: Option<Uuid>,
    /// The import run that recorded it; an edit keeps it.
    pub import_run: Option<Uuid>,
    /// The recurring item whose payment it records; the item may be deleted since.
    pub recurring: Option<Uuid>,
    /// The parts of a split entry, in order; empty for any other. A split entry has no
    /// `category_id` of its own, and the parts add up to `amount_cents`.
    pub splits: Vec<Split>,
}

/// One part of a split entry. Signed like the entry; a positive magnitude in an [`EntryDraft`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
    pub category_id: Option<Uuid>,
    pub amount_cents: i64,
}

impl Posting {
    /// Amount by category: the parts of a split, else the whole entry. Everything that counts by
    /// category reads this, never `category_id` alone.
    pub fn parts(&self) -> impl Iterator<Item = Split> + Clone + '_ {
        let whole = self.splits.is_empty().then_some(Split { category_id: self.category_id, amount_cents: self.amount_cents });
        whole.into_iter().chain(self.splits.iter().copied())
    }
}

/// Input for a single income or expense entry. `amount_cents` is the positive magnitude.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryDraft {
    pub account_id: Uuid,
    pub date: Date,
    pub kind: EntryKind,
    pub amount_cents: i64,
    pub description: String,
    pub category_id: Option<Uuid>,
    pub counterparty: Option<String>,
    pub counterparty_iban: Option<String>,
    /// Parts with positive magnitudes; empty unless the entry is split.
    pub splits: Vec<Split>,
}

/// Input for a transfer between two accounts. The amounts are positive magnitudes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDraft {
    pub from_account_id: Uuid,
    pub to_account_id: Uuid,
    pub date: Date,
    /// What leaves `from`, in its currency.
    pub amount_cents: i64,
    /// What arrives at `to`, in its currency; needed only where the two differ.
    pub received_cents: Option<i64>,
    pub description: String,
}

/// Metadata of an attachment. Its content is the blob `blob`, which rows may share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub file_name: String,
    pub mime: String,
    pub size: u64,
    pub blob: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_is_six_hex_digits() {
        assert!("#16A34A".parse::<Color>().is_ok());
        assert!("#+1+2+3".parse::<Color>().is_err());
    }
}
