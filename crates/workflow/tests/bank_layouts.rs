// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Import of two made-up bank exports: Bank 1 (giro account and credit card) and Bank 2. They
//! differ in separator, BOM, quoting, amount formats and the empty posting day of pending card
//! payments. Toni Testperson is the account holder, so money to or from them is a transfer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test helpers outside #[test] fns
mod common;

use std::assert_matches;

use common::entries_of;
use folio_core::{AccountKind, BankProfile, Columns, Currency, ImportRule, RuleField, RuleOperator};
use folio_workflow::*;
use uuid::Uuid;

const BANK1_GIRO: &str = concat!(
    "\u{feff}",
    r#"Datum;Valuta;Art;Notiz;Summe;Waehrung;Eigenes Konto;Gruppe;Von;An;Zweck
21.10.2026;21.10.2026;Sofortzahlung;Info;230;EUR;DE00000000000000000000;;Toni Testperson;;
14.10.2026;14.10.2026;Überweisung;Info;17;EUR;DE00000000000000000000;;Kim Probe;;für Konzertkarte
14.10.2026;12.10.2026;Sofortzahlung;Info;61,35;EUR;DE00000000000000000000;;Toni Testperson;;Kino
06.10.2026;06.10.2026;Lastschrift;Info;-87,40;EUR;DE00000000000000000000;;;Kreditbank Beispiel AG;Kartenabrechnung
02.10.2026;02.10.2026;Lastschrift;Info;-36,8;EUR;DE00000000000000000000;;;Energiewerk Probestadt;Abschlag Oktober
"#
);

const BANK1_CARD: &str = concat!(
    "\u{feff}",
    r#"Gebucht;Gekauft;Haendler;Summe;Waehrung;Originalsumme;Originalwaehrung;Karte;Gruppe
;21.10.2026;Tiefgarage Nord ;-4;EUR;;;0000 00XX XXXX XXXX;
16.10.2026;15.10.2026;Tiefgarage Nord ;-2,5;EUR;-2,5;EUR;0000 00XX XXXX XXXX;
11.10.2026;10.10.2026;Imbiss, Probestadt, DE;-13,60;EUR;-13,60;EUR;0000 00XX XXXX XXXX;
06.10.2026;05.10.2026;Ausgleich;87,40;EUR;;;0000 00XX XXXX XXXX;
"#
);

const BANK2: &str = concat!(
    "\u{feff}",
    r#"Art,Datum,Kartenzeit,Summe,Partner,Partnerkonto,Partnerbank,Zweck,Text,Konto,Kontobezeichnung,Gruppe,Untergruppe,Automat
Sofortzahlung,21.10.2026,,"-230,00 €",Toni Testperson,,TESTDEFFXXX,,,0000000002,Girokonto,Sonstiges,Sonstiges,
Einzug,18.10.2026,,"-12,00 €",Funknetz Probe,,TESTDEMMXXX,,Funknetz Probe GmbH,0000000002,Girokonto,Haushalt,Telefon,
Kartenkauf,16.10.2026,16.10.2026 08:12,"-2,49 €",MEDIENLADEN,,,,MEDIENLADEN/ABO,0000000002,Girokonto,Freizeit,Medien,
Sofortzahlung,12.10.2026,,"-61,35 €",Toni Testperson,,TESTDEFFXXX,,,0000000002,Girokonto,Sonstiges,Sonstiges,
"#
);

fn rule(field: RuleField, pattern: &str, category_id: Option<Uuid>, transfer_account_id: Option<Uuid>) -> ImportRule {
    ImportRule {
        id: Uuid::now_v7(),
        bank_profile_id: None,
        position: 0,
        field,
        operator: RuleOperator::Contains,
        pattern: pattern.into(),
        description: None,
        category_id,
        transfer_account_id,
        kind: None,
    }
}

fn profile(v: &mut Workspace, name: &str, delimiter: char, columns: Columns, rules: Vec<ImportRule>) -> Uuid {
    let profile = BankProfile { delimiter, columns, ..BankProfile::new(name) };
    save_bank_profile(v, profile.clone(), rules).unwrap();
    profile.id
}

/// (included, duplicate) per row.
fn marks(p: &Preview) -> Vec<(bool, bool)> {
    p.rows.iter().map(|r| (r.include, r.duplicate)).collect()
}

#[test]
fn bank_files_import_with_rules_duplicates_and_transfers() {
    let dir = tempfile::tempdir().unwrap();
    let v = &mut create_workspace(&dir.path().join("t")).unwrap();
    let giro = create_account(v, "Bank 1 Giro", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let card = create_account(v, "Bank 1 Karte", AccountKind::CreditCard, Currency::EUR, 0, None).unwrap();
    let bank2 = create_account(v, "Bank 2", AccountKind::Checking, Currency::EUR, 0, None).unwrap();
    let home = create_category(v, "Wohnen", None, Default::default()).unwrap();
    let car = create_category(v, "Auto", None, Default::default()).unwrap();
    let phone = create_category(v, "Telefon", None, Default::default()).unwrap();
    let cp = RuleField::Counterparty;

    // Bank 1 giro: sender for income, recipient for expenses.
    let giro_profile = profile(
        v,
        "Bank 1 Giro",
        ';',
        Columns { date: 0, amount: 4, description: vec![2, 10], counterparty: vec![8, 9], ..Columns::default() },
        vec![
            rule(cp, "Toni Testperson", None, Some(bank2)),
            rule(cp, "Kreditbank", None, Some(card)),
            rule(cp, "Energiewerk", Some(home), None),
        ],
    );
    // Bank 1 card: pending payments have no posting day, so the purchase day is the date.
    let card_profile = profile(
        v,
        "Bank 1 Karte",
        ';',
        Columns { date: 1, amount: 3, description: vec![2], counterparty: vec![], ..Columns::default() },
        vec![rule(RuleField::Description, "tiefgarage", Some(car), None)],
    );
    let bank2_profile = profile(
        v,
        "Bank 2",
        ',',
        Columns { date: 1, amount: 3, description: vec![0, 8], counterparty: vec![4], ..Columns::default() },
        vec![rule(cp, "Toni Testperson", None, Some(giro)), rule(cp, "Funknetz", Some(phone), None)],
    );

    let giro_file = BANK1_GIRO.as_bytes().to_vec();
    let p = preview_import(v, giro, giro_profile, &giro_file).unwrap();
    assert!(p.skipped.is_empty());
    let assigned: Vec<_> = p.rows.iter().map(|r| (r.counterparty.as_deref(), r.category_id, r.transfer_account_id)).collect();
    assert_eq!(
        assigned,
        [
            (Some("Toni Testperson"), None, Some(bank2)),
            (Some("Kim Probe"), None, None),
            (Some("Toni Testperson"), None, Some(bank2)),
            (Some("Kreditbank Beispiel AG"), None, Some(card)),
            (Some("Energiewerk Probestadt"), Some(home), None),
        ]
    );
    assert_eq!(import_statement(v, giro, giro_profile, &p).unwrap(), 5);

    // The same file a second time is refused and changes nothing.
    let before = entries_of(v, giro).unwrap().len();
    assert_matches!(preview_import(v, giro, giro_profile, &giro_file), Err(Error::AlreadyImported));
    assert_matches!(import_statement(v, giro, giro_profile, &p), Err(Error::AlreadyImported));
    assert_eq!(entries_of(v, giro).unwrap().len(), before);

    // Bank 2 already holds both transfers from the giro import, one dated two days apart.
    let p = preview_import(v, bank2, bank2_profile, BANK2.as_bytes()).unwrap();
    assert_eq!(marks(&p), [(false, true), (true, false), (true, false), (false, true)]);
    assert_eq!(p.rows[1].category_id, Some(phone));
    assert_eq!(p.rows[2].amount_cents, -249);
    assert_eq!(import_statement(v, bank2, bank2_profile, &p).unwrap(), 2);

    // The card: the pending payment counts, the settlement is the giro's transfer.
    let p = preview_import(v, card, card_profile, BANK1_CARD.as_bytes()).unwrap();
    assert!(p.skipped.is_empty());
    assert_eq!(marks(&p), [(true, false), (true, false), (true, false), (false, true)]);
    assert_eq!((p.rows[0].category_id, p.rows[0].amount_cents), (Some(car), -400));
    assert_eq!(import_statement(v, card, card_profile, &p).unwrap(), 3);

    // A later, overlapping giro export: recorded rows are candidates, and still choosable.
    let mut later = giro_file.clone();
    later.extend_from_slice("22.10.2026;22.10.2026;Lastschrift;Info;-9,8;EUR;DE00;;;Backstube Probe;\n".as_bytes());
    let mut p = preview_import(v, giro, giro_profile, &later).unwrap();
    assert_eq!(marks(&p).iter().filter(|(_, d)| *d).count(), 5);
    assert!(p.rows[5].include && !p.rows[5].duplicate);
    p.rows[1].include = true; // a second 17 € from Kim, on purpose
    assert_eq!(import_statement(v, giro, giro_profile, &p).unwrap(), 2);

    // Every cent once: giro 230 + 17 + 17 + 61,35 − 87,40 − 36,80 − 9,80; Bank 2 −230 − 12 − 2,49
    // − 61,35; card 87,40 − 4 − 2,50 − 13,60.
    let balances: Vec<(String, i64)> = account_balances(v).unwrap().into_iter().map(|(a, b)| (a.name, b)).collect();
    assert_eq!(balances, [("Bank 1 Giro".into(), 19135), ("Bank 1 Karte".into(), 6730), ("Bank 2".into(), -30584)]);
}
