// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The arrangement of the overview's cards: order, width, visibility, own period and left-out
//! currencies. Kept in the workspace.

use folio_core::{Account, Category, Currency};
use folio_workflow as wf;
use folio_workflow::Card;
use uuid::Uuid;

pub const WORTH: u8 = 0;
pub const INCOME: u8 = 1;
pub const EXPENSES: u8 = 2;
pub const RATE: u8 = 3;
pub const FLOW: u8 = 4;
pub const SPENDING: u8 = 5;
pub const RECENT: u8 = 6;
pub const PLAN: u8 = 7;
/// "What you own".
pub const OWNED: u8 = 8;
/// Widths in sixths of a row: narrow, half, full.
pub const SPANS: [u8; 3] = [2, 3, 6];
/// How many standard cards there are; their numbers run from 0, those of the user's own from here on.
pub const COUNT: u8 = wf::OWN_CARDS;
/// What a card of the user's own can show.
pub const BALANCE: u8 = 0;
pub const NET: u8 = 3;
/// Every card in its first place, with its first width. The numbers are the page's codes.
const CARDS: [(u8, u8); COUNT as usize] =
    [(WORTH, 6), (INCOME, 2), (EXPENSES, 2), (RATE, 2), (OWNED, 3), (FLOW, 3), (SPENDING, 3), (RECENT, 3), (PLAN, 3)];

/// Whether a card counts over a period and per currency, so it can have its own of both.
pub fn has_figures(card: u8) -> bool {
    card <= SPENDING || card >= COUNT
}

pub fn standard() -> Vec<Card> {
    CARDS.iter().map(|&(card, span)| Card { card, span, ..Card::default() }).collect()
}

/// The standard arrangement again; the user's own cards stay, after the standard ones.
pub fn reset(cards: &[Card]) -> Vec<Card> {
    let own = cards.iter().filter(|c| c.card >= COUNT).map(|c| Card { hidden: false, ..c.clone() });
    standard().into_iter().chain(own).collect()
}

/// The number of the next card the user adds; none left after 247 of them.
pub fn next_number(cards: &[Card]) -> Option<u8> {
    cards.iter().map(|c| c.card).max().map_or(Some(COUNT), |most| most.max(COUNT - 1).checked_add(1))
}

/// Every card once, in the saved order. Unknown and repeated ones are dropped, missing standard ones appended.
pub fn normalise(saved: &[Card]) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    for pref in saved.iter().cloned().chain(standard()) {
        let span = CARDS.iter().find(|(card, _)| *card == pref.card).map_or(SPANS[0], |c| c.1);
        if out.iter().all(|c| c.card != pref.card) {
            let span = if SPANS.contains(&pref.span) { pref.span } else { span };
            out.push(Card { span, ..pref });
        }
    }
    // An arrangement from before "What you own" gets it beside the cash flow, not at the end.
    let at = |out: &[Card], card| out.iter().position(|c| c.card == card);
    if !saved.iter().any(|c| c.card == OWNED)
        && let (Some(owned), Some(flow)) = (at(&out, OWNED), at(&out, FLOW))
        && owned > flow
    {
        let card = out.remove(owned);
        out.insert(flow, card);
    }
    out
}

pub fn card(cards: &mut [Card], card: u8) -> Option<&mut Card> {
    cards.iter_mut().find(|c| c.card == card)
}

/// Puts `moved` where `target` is; the cards between move one place towards where it was.
pub fn place(cards: &mut Vec<Card>, moved: u8, target: u8) {
    let at = |cards: &[Card], card| cards.iter().position(|c| c.card == card);
    let (Some(from), Some(to)) = (at(cards, moved), at(cards, target)) else { return };
    let moved = cards.remove(from);
    cards.insert(to, moved);
}

/// One place earlier (`-1`) or later (`1`) among the cards on screen (keyboard).
pub fn shift(cards: &mut Vec<Card>, moved: u8, by: i32, shown: &[u8]) {
    let Some(i) = shown.iter().position(|c| *c == moved) else { return };
    let Some(&target) = isize::try_from(by).ok().and_then(|by| i.checked_add_signed(by)).and_then(|j| shown.get(j)) else { return };
    place(cards, moved, target);
}

/// Sets the width to the allowed one nearest `sixths`.
pub fn resize(cards: &mut [Card], wanted: u8, sixths: f32) {
    let nearest = SPANS.into_iter().min_by(|a, b| (f32::from(*a) - sixths).abs().total_cmp(&(f32::from(*b) - sixths).abs()));
    if let (Some(c), Some(span)) = (card(cards, wanted), nearest) {
        c.span = span;
    }
}

/// One width narrower (`-1`) or wider (`1`) (keyboard).
pub fn step(cards: &mut [Card], wanted: u8, by: i32) {
    if let Some(c) = card(cards, wanted) {
        let i = SPANS.iter().position(|n| *n == c.span).unwrap_or(1);
        let i = if by < 0 { i.saturating_sub(1) } else { (i + 1).min(SPANS.len() - 1) };
        c.span = SPANS[i];
    }
}

/// The currencies of `all` that the card shows: those not left out, or all if that leaves none.
pub fn currencies(card: &Card, all: &[Currency]) -> Vec<Currency> {
    let shown: Vec<Currency> = all.iter().copied().filter(|c| !card.off.contains(&c.to_string())).collect();
    if shown.is_empty() { all.to_vec() } else { shown }
}

/// Shows a left-out currency again or leaves out a shown one; the last one shown stays.
pub fn toggle(card: &mut Card, currency: Currency, all: &[Currency]) {
    let code = currency.to_string();
    if card.off.contains(&code) {
        card.off.retain(|c| *c != code);
    } else if currencies(card, all).len() > 1 {
        card.off.push(code);
    }
}

/// The accounts the card counts; none means all, also when it would leave out every one on offer.
pub fn counted(card: &Card, accounts: &[(Account, i64)]) -> Vec<Uuid> {
    if card.accounts_off.is_empty() || !accounts.iter().any(|(a, _)| !a.archived && !card.accounts_off.contains(&a.id)) {
        return Vec::new();
    }
    accounts.iter().map(|(a, _)| a.id).filter(|id| !card.accounts_off.contains(id)).collect()
}

/// Forgets left-out and picked accounts and categories that are gone.
pub fn prune(cards: &mut [Card], accounts: &[(Account, i64)], categories: &[Category]) {
    let category = |id: &Uuid| categories.iter().any(|x| x.id == *id);
    for c in cards {
        c.accounts_off.retain(|id| accounts.iter().any(|(a, _)| a.id == *id));
        c.categories_off.retain(category);
        c.picked.retain(category);
    }
}

/// Ticks or unticks `id` in `list`.
pub fn flip(list: &mut Vec<Uuid>, id: Uuid) {
    if list.contains(&id) {
        list.retain(|x| *x != id);
    } else {
        list.push(id);
    }
}

/// Counts a left-out account again or leaves out a counted one; the last counted of the `offered` stays.
pub fn toggle_account(card: &mut Card, id: Uuid, offered: &[Uuid]) {
    // With all of them left out the card counts all, and shows them ticked: that is what a click changes.
    if offered.iter().all(|x| card.accounts_off.contains(x)) {
        card.accounts_off.retain(|x| !offered.contains(x));
    }
    if card.accounts_off.contains(&id) {
        card.accounts_off.retain(|x| *x != id);
    } else if offered.iter().filter(|x| !card.accounts_off.contains(x)).count() > 1 {
        card.accounts_off.push(id);
    }
}

#[cfg(test)]
mod tests {
    use folio_core::AccountKind;

    use super::*;

    fn order(cards: &[Card]) -> Vec<u8> {
        cards.iter().map(|c| c.card).collect()
    }

    #[test]
    fn unticking_when_all_on_offer_are_left_out_leaves_that_one_out() {
        let [a, b] = [Uuid::now_v7(), Uuid::now_v7()];
        let mut card = Card { accounts_off: vec![a, b], ..Card::default() };
        toggle_account(&mut card, a, &[a, b]);
        assert_eq!(card.accounts_off, [a]);
    }

    #[test]
    fn a_saved_arrangement_is_made_whole() {
        assert_eq!(normalise(&[]), standard());
        let saved = [
            Card { card: 5, span: 6, hidden: true, ..Card::default() },
            Card { card: 99, ..Card::default() },
            Card { card: 5, ..Card::default() },
            Card { card: 0, span: 4, ..Card::default() },
        ];
        let cards = normalise(&saved);
        // 99 is a card of the user's own.
        assert_eq!(order(&cards), [5, 99, 0, 1, 2, 3, 8, 4, 6, 7]);
        assert_eq!((next_number(&cards), next_number(&standard()), cards[1].span), (Some(100), Some(9), 2));
        let again = reset(&cards);
        assert_eq!((order(&again), again.last().map(|c| c.hidden)), (vec![0, 1, 2, 3, 8, 4, 5, 6, 7, 99], Some(false)));
        assert_eq!((cards[0].span, cards[0].hidden, cards[2].span), (6, true, 6));
    }

    #[test]
    fn cards_move_and_change_width() {
        let mut cards = standard();
        place(&mut cards, 4, 1);
        assert_eq!(order(&cards), [0, 4, 1, 2, 3, 8, 5, 6, 7]);
        place(&mut cards, 4, 3);
        assert_eq!(order(&cards), [0, 1, 2, 3, 4, 8, 5, 6, 7]);
        // Keys skip what is not on screen.
        shift(&mut cards, 6, -1, &[0, 4, 6]);
        assert_eq!(order(&cards), [0, 1, 2, 3, 6, 4, 8, 5, 7]);
        shift(&mut cards, 0, -1, &[0, 4, 6]);
        assert_eq!(cards[0].card, 0);
        resize(&mut cards, 0, 2.4);
        assert_eq!(cards[0].span, 2);
        step(&mut cards, 0, 1);
        step(&mut cards, 0, 1);
        step(&mut cards, 0, 1);
        assert_eq!(cards[0].span, 6);
        step(&mut cards, 0, -1);
        assert_eq!(cards[0].span, 3);
    }

    #[test]
    fn a_card_keeps_one_account_and_forgets_gone_ones() {
        let account = |name| (Account::new(name, AccountKind::Checking, Currency::EUR, 0).unwrap(), 0);
        let accounts = [account("A"), account("B")];
        let [a, b] = [accounts[0].0.id, accounts[1].0.id];
        let mut card = Card::default();
        assert!(counted(&card, &accounts).is_empty());
        toggle_account(&mut card, a, &[a, b]);
        toggle_account(&mut card, b, &[a, b]);
        assert_eq!((card.accounts_off.clone(), counted(&card, &accounts)), (vec![a], vec![b]));
        // The counted one is deleted: all count again.
        assert!(counted(&card, &accounts[..1]).is_empty());
        let mut cards = [card];
        cards[0].categories_off = vec![Uuid::now_v7()];
        cards[0].picked = vec![Uuid::now_v7()];
        prune(&mut cards, &accounts[1..], &[]);
        assert!(cards[0].accounts_off.is_empty() && cards[0].categories_off.is_empty() && cards[0].picked.is_empty());
    }

    #[test]
    fn a_card_keeps_one_currency() {
        let usd = Currency::try_from("USD".to_owned()).unwrap_or(Currency::EUR);
        let all = [Currency::EUR, usd];
        let mut card = Card::default();
        toggle(&mut card, Currency::EUR, &all);
        toggle(&mut card, usd, &all);
        assert_eq!(currencies(&card, &all), [usd]);
        toggle(&mut card, Currency::EUR, &all);
        assert_eq!(currencies(&card, &all), all);
        // The one left out is the only one there is: it shows.
        card.off = vec!["EUR".into()];
        assert_eq!(currencies(&card, &[Currency::EUR]), [Currency::EUR]);
    }
}
