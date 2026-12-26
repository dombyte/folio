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
    // The rest is for the cards the user adds (numbers from [`FIRST_OWN`]).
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

/// The first number of the user's own cards; the standard ones have those below.
pub const FIRST_OWN: u8 = 9;

/// Up to v0.1.0 the user's own cards were numbered from 8, which is a standard card now. Only they have a name or
/// were removed.
pub fn is_old_own(card: &Card) -> bool {
    card.card == FIRST_OWN - 1 && (card.removed || !card.name.is_empty())
}

/// The cards of `text`; none if it cannot be read.
pub fn decode(text: &str) -> Vec<Card> {
    let mut cards: Vec<Card> = serde_json::from_str(text).unwrap_or_default();
    // Such a card moves behind all others.
    let most = cards.iter().map(|c| c.card).max().unwrap_or(0).max(FIRST_OWN - 1);
    if let Some(next) = most.checked_add(1)
        && let Some(card) = cards.iter_mut().find(|c| is_old_own(c))
    {
        card.card = next;
    }
    cards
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

    #[test]
    fn an_own_card_of_before_makes_room_for_the_ninth_standard_one() {
        let numbers = |text| decode(text).iter().map(|c| c.card).collect::<Vec<_>>();
        assert_eq!(numbers(r#"[{"card":8,"name":"Giro"},{"card":12,"name":"x"},{"card":0}]"#), [13, 12, 0]);
        assert_eq!(numbers(r#"[{"card":8,"removed":true}]"#), [9]);
        assert_eq!(numbers(r#"[{"card":8,"span":6}]"#), [8], "the standard card itself");
    }
}
