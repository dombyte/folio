// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The fake-data workspace of `make dev` under the git-ignored `target/dev/`. Never real data.
#![allow(clippy::unwrap_used)]

use std::path::Path;

use folio_core::ports::{EntryRepository, UnitOfWork};
use folio_core::{AccountKind, Contract, Currency, EntryDraft, EntryKind, Interval, NoticeUnit, Recurring, Split, TransferDraft, ledger};
use folio_workflow as wf;
use time::{Date, Duration as Days, OffsetDateTime};
use uuid::Uuid;

fn main() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dev/Demo");
    if !path.exists() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seed_at(&path, 2_000);
        showcase(&path);
    }
    // The app's preferences in development (`FOLIO_CONFIG`), with the workspace in the recent list.
    let config = path.with_file_name("config");
    if !config.exists() {
        std::fs::create_dir_all(&config).unwrap();
        // Debug formatting quotes the path as JSON needs it.
        let json = format!(
            r#"{{"recent":[{{"path":{:?},"used":{}}}]}}"#,
            path.canonicalize().unwrap().display().to_string(),
            OffsetDateTime::now_utc().unix_timestamp()
        );
        wf::write_atomic(&config.join("preferences.json"), json.as_bytes()).unwrap();
    }
}

/// What the screens should show at the top: a contract whose notice deadline is near, and today an
/// income, a split with an attachment and a reversed transaction.
fn showcase(path: &Path) {
    let mut v = wf::open_workspace(path).unwrap();
    wf::load_workspace(&mut v).unwrap();
    let account = wf::accounts(&mut v).unwrap()[0].id;
    let today = OffsetDateTime::now_utc().date();
    let gym = Recurring {
        to_account_id: None,
        payee: Some("Fitnessstudio Nord".into()),
        note: String::new(),
        id: Uuid::now_v7(),
        account_id: account,
        amount_cents: -2_990,
        interval: Interval::Monthly,
        start: today,
        end: None,
        category_id: None,
        description: "Fitnessstudio".into(),
        settled_until: None,
        contract: Some(Contract {
            term_until: today + Days::days(75),
            notice: Some((1, NoticeUnit::Month)),
            renewal_months: Some(12),
            reminder_days: 60,
        }),
    };
    wf::save_recurring(&mut v, gym.clone(), today).unwrap();
    record(&mut v, wf::due_draft(&gym, today), Some((gym.id, today)), None);

    let categories = wf::categories(&mut v).unwrap();
    let id = |name: &str| categories.iter().find(|c| c.name == name).map(|c| c.id);
    let draft = |kind, cents, payee: &str, category_id, splits| EntryDraft {
        account_id: account,
        date: today,
        kind,
        amount_cents: cents,
        description: String::new(),
        category_id,
        counterparty: Some(payee.into()),
        counterparty_iban: None,
        splits,
    };
    let part = |category_id, amount_cents| Split { category_id, amount_cents };
    let parts = vec![part(id("Lebensmittel"), 2_310), part(id("Wohnen"), 1_840), part(None, 1_150)];
    record(&mut v, draft(EntryKind::Income, 348_000, "Nordwind GmbH", None, Vec::new()), None, None);
    let receipt = wf::NewFile { name: "receipt.pdf".into(), content: b"%PDF".to_vec() };
    record(&mut v, draft(EntryKind::Expense, 5_300, "Drogerie Beispiel", None, parts), None, Some(receipt));
    let wrong = record(&mut v, draft(EntryKind::Expense, 2_999, "Versandhaus Beispiel", id("Wohnen"), Vec::new()), None, None);
    wf::cancel_entry(&mut v, wrong).unwrap();
    // Money in another currency: an exchange, a rate for it and a purchase there.
    let usd: Currency = "USD".parse().unwrap();
    let dollars = wf::create_account(&mut v, "Reisekasse", AccountKind::Cash, usd, 0, None).unwrap();
    wf::save_downloaded_rates(&mut v, &[(usd, today - Days::days(30), 108_000_000)]).unwrap();
    let exchange = TransferDraft {
        from_account_id: wf::accounts(&mut v).unwrap().iter().find(|a| a.name == "Girokonto").unwrap().id,
        to_account_id: dollars,
        date: today,
        amount_cents: 20_000,
        received_cents: Some(21_600),
        description: "Urlaubsgeld".into(),
    };
    let save = wf::SaveTransaction {
        draft: wf::TransactionDraft::Transfer(exchange),
        editing: None,
        due: None,
        add: Vec::new(),
        remove: Vec::new(),
    };
    wf::save_transaction(&mut v, save).unwrap();
    record(
        &mut v,
        EntryDraft { account_id: dollars, ..draft(EntryKind::Expense, 4_320, "Diner", id("Lebensmittel"), Vec::new()) },
        None,
        None,
    );
}

fn record(v: &mut wf::Workspace, draft: EntryDraft, due: Option<(Uuid, Date)>, file: Option<wf::NewFile>) -> Uuid {
    let draft = wf::TransactionDraft::Entry(draft);
    let save = wf::SaveTransaction { draft, editing: None, due, add: file.into_iter().collect(), remove: Vec::new() };
    wf::save_transaction(v, save).unwrap().entry
}

/// Ten years of entries, newest today.
const DAYS: i64 = 3650;

/// Small deterministic generator, so every run sees the same workspace.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What is owned and owed beside the money accounts.
fn wealth(v: &mut wf::Workspace) {
    let today = OffsetDateTime::now_utc().date();
    let ago = |days| today - Days::days(days);
    let broker = wf::create_valued_account(v, "Depot", AccountKind::Investment, Currency::EUR, 2_350_000, ago(270), None).unwrap();
    wf::run_command(v, &wf::Command::Values { account_id: broker, set: vec![(ago(6), Some(2_846_000))] }).unwrap();
    wf::create_valued_account(v, "Auto", AccountKind::Asset, Currency::EUR, 2_400_000, ago(400), Some(-1500)).unwrap();
    wf::create_account(v, "Autokredit", AccountKind::Loan, Currency::EUR, -900_000, Some("DE00 0000 0000 0000 0090 01")).unwrap();
}

/// A workspace with accounts and `n` entries over ten years: everyday spending at a few hundred
/// shops, salary and rent, monthly subscriptions, transfers to savings, cancellations and edits.
pub fn seed_at(path: &Path, n: usize) {
    let mut v = wf::create_workspace(path).unwrap();
    let giro = wf::create_account(&mut v, "Girokonto", AccountKind::Checking, Currency::EUR, 250_000, None).unwrap();
    let card = wf::create_account(&mut v, "Kreditkarte", AccountKind::CreditCard, Currency::EUR, 0, None).unwrap();
    let spar = wf::create_account(&mut v, "Tagesgeld", AccountKind::Savings, Currency::EUR, 1_200_000, None).unwrap();
    wealth(&mut v);
    let colour = |hex: &str| Some(hex.parse().unwrap());
    let food = wf::create_category(&mut v, "Lebensmittel", None, (colour("#1D6FD6"), Some("cart".into()))).unwrap();
    let home = wf::create_category(&mut v, "Wohnen", None, (colour("#B7791F"), Some("home".into()))).unwrap();
    let accounts = wf::accounts(&mut v).unwrap();
    let account = |id: Uuid| accounts.iter().find(|a| a.id == id).unwrap().clone();
    let (giro_a, card_a, spar_a) = (account(giro), account(card), account(spar));
    let categories = wf::categories(&mut v).unwrap();
    let category = |id: Uuid| categories.iter().find(|c| c.id == id).unwrap().clone();
    let (food_c, home_c) = (category(food), category(home));
    let today = OffsetDateTime::now_utc().date();
    let mut rng = Lcg(0x5eed);
    let shops =
        ["Supermarkt", "Discounter", "Wochenmarkt", "Hofladen", "Bäckerei", "Tankstelle", "Apotheke", "Drogerie", "Kantine", "Baumarkt"];
    let subscriptions = ["Streaming", "Mobilfunk", "Fitnessstudio", "Zeitung"];
    let mut made = 0;
    while made < n {
        let batch = (n - made).min(20_000);
        let mut list = Vec::with_capacity(batch + 16);
        while list.len() < batch {
            // Spread evenly over the ten years, oldest first, like imported statements.
            let i = (made + list.len()) as i64;
            let date = today - Days::days(DAYS - 1 - i * DAYS / n as i64);
            let draft = |account_id, kind, cents: i64, text: String, category_id, counterparty: Option<String>| EntryDraft {
                splits: Vec::new(),
                account_id,
                date,
                kind,
                amount_cents: cents,
                description: text,
                category_id,
                counterparty,
                counterparty_iban: None,
            };
            match rng.below(100) {
                // Salary and rent, a few per month at most at this density.
                0 => list.push(
                    ledger::new_entry(
                        &giro_a,
                        None,
                        draft(giro, EntryKind::Income, 324_000, "Gehalt".into(), None, Some("Arbeitgeber GmbH".into())),
                    )
                    .unwrap(),
                ),
                1 => list.push(
                    ledger::new_entry(
                        &giro_a,
                        Some(&home_c),
                        draft(giro, EntryKind::Expense, 95_000, "Miete".into(), Some(home), Some("Hausverwaltung".into())),
                    )
                    .unwrap(),
                ),
                2 => {
                    let moved = ledger::transfer(
                        &giro_a,
                        &spar_a,
                        TransferDraft {
                            from_account_id: giro,
                            to_account_id: spar,
                            date,
                            amount_cents: 20_000,
                            received_cents: None,
                            description: "Sparrate".into(),
                        },
                    )
                    .unwrap();
                    list.push(moved);
                }
                3 => {
                    let name = subscriptions[rng.below(subscriptions.len() as u64) as usize];
                    list.push(
                        ledger::new_entry(&card_a, None, draft(card, EntryKind::Expense, 1_299, name.into(), None, Some(name.into())))
                            .unwrap(),
                    );
                }
                r => {
                    let shop = shops[rng.below(shops.len() as u64) as usize];
                    let (acc, id) = if r < 75 { (&giro_a, giro) } else { (&card_a, card) };
                    let cents = 100 + rng.below(15_000) as i64;
                    let cat = (r % 3 == 0).then_some(&food_c);
                    let e = ledger::new_entry(
                        acc,
                        cat,
                        draft(
                            id,
                            EntryKind::Expense,
                            cents,
                            format!("{shop} Filiale {}", rng.below(400)),
                            cat.map(|c| c.id),
                            Some(format!("{shop} {}", rng.below(97))),
                        ),
                    )
                    .unwrap();
                    // About one in 200 is cancelled, one in 200 edited (cancellation plus new version).
                    match rng.below(200) {
                        0 => {
                            let reversed = ledger::reversal(&e).unwrap();
                            list.push(e);
                            list.push(reversed);
                        }
                        1 => {
                            let new = ledger::new_entry(
                                acc,
                                None,
                                draft(id, EntryKind::Expense, cents + 1, format!("{shop} korrigiert"), None, None),
                            )
                            .unwrap();
                            let (reversed, new) = ledger::edit(&e, new).unwrap();
                            list.push(e);
                            list.push(reversed);
                            list.push(new);
                        }
                        _ => list.push(e),
                    }
                }
            }
        }
        made += list.len();
        v.transaction(|tx| {
            for e in &list {
                tx.insert_entry(e)?;
            }
            Ok::<_, wf::Error>(())
        })
        .unwrap();
    }
}
