// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The cards of the overview as they are stored: in the workspace, as JSON.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One card of the overview. Missing fields take their defaults, so newer ones can be added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    pub card: u8,
    pub hidden: bool,
    /// Width in sixths of a row.
    pub span: u8,
    /// Its own period, coded like the page's; 0 follows the page.
    pub period: u8,
    /// Currencies it leaves out.
    pub off: Vec<String>,
    /// Accounts it does not count; new ones count.
    pub accounts_off: Vec<Uuid>,
    /// Top-level categories it does not count (income and expenses).
    pub categories_off: Vec<Uuid>,
    /// Several currencies in one frame instead of one each.
    pub together: bool,
    /// Its second look: lines for the cash flow, a ring for the spending.
    pub other_look: bool,
    /// 8 categories instead of 5, 10 recent rows instead of 5.
    pub more: bool,
    /// What the plan card shows: 0 both, 1 budgets, 2 goals.
    pub plan: u8,
    // The rest is for the cards the user adds (numbers from 8).
    pub name: String,
    /// 0 balance, 1 income, 2 expenses, 3 net.
    pub shows: u8,
    pub currency: String,
    /// 0 the value, 1 with a line, 2 bars, 3 a ring.
    pub style: u8,
    /// It counts the categories in `picked` instead of accounts (without `accounts_off`).
    pub by_category: bool,
    /// The categories it counts.
    pub picked: Vec<Uuid>,
    /// Kept so that its number is not given out again.
    pub removed: bool,
}

/// The cards of `text`; none if it cannot be read.
pub fn decode(text: &str) -> Vec<Card> {
    serde_json::from_str(text).unwrap_or_default()
}

pub fn encode(cards: &[Card]) -> Result<String, crate::Error> {
    serde_json::to_string(cards).map_err(crate::Error::Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_read_back_and_nonsense_reads_as_none() {
        let cards = vec![Card { card: 3, span: 6, off: vec!["USD".into()], ..Card::default() }];
        assert_eq!(decode(&encode(&cards).unwrap()), cards);
        assert_eq!(decode(r#"[{"card":1,"newer":true}]"#), [Card { card: 1, ..Card::default() }]);
        assert!(decode("{").is_empty() && decode("").is_empty());
    }
}
