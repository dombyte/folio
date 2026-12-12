// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Files the user asked for: private files and PDFs opened to print.

use std::path::Path;

use folio_core::{EntryKind, Posting};

use crate::format;
use crate::pdf::{Align, Column, MUTED, Pdf, Style, WIDTH};

/// Writes a file only the user can read (0600 on Unix).
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // An existing file keeps its mode on open.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::io::Write::write_all(&mut file, bytes)
}

/// Opens `path` with the system's program for it. The name must be ours: it goes on a command line.
pub fn open_in_system(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    let mut child = command.arg(path).spawn()?;
    // Reaps the launcher so it leaves no zombie behind.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The texts of the printed transaction list, in the language shown.
pub struct ListWords {
    pub title: String,
    /// How many transactions and when it was printed.
    pub summary: String,
    /// Date, account, description, category, amount.
    pub heads: [String; 5],
    pub transfer: String,
    /// Label and sums per currency, one line each.
    pub totals: [(String, String); 2],
}

/// `rows` are (entry, account name, category name) in the order listed.
pub fn list_pdf(words: &ListWords, rows: &[(Posting, String, String)], german: bool) -> std::io::Result<Vec<u8>> {
    let mut pdf = Pdf::new()?;
    pdf.paragraph(&words.title, Style::new(16.).bold());
    pdf.paragraph(&words.summary, Style::new(9.).colour(MUTED));
    pdf.y += 10.;
    let column = |width, align| Column { width, align };
    let columns = [
        column(62., Align::Left),
        column(85., Align::Left),
        column(WIDTH - 62. - 85. - 95. - 90., Align::Left),
        column(95., Align::Left),
        column(90., Align::Right),
    ];
    let line = |(e, account, category): &(Posting, String, String)| {
        let category = if e.kind == EntryKind::Transfer { &words.transfer } else { category };
        let text = [Some(e.description.as_str()), e.counterparty.as_deref()].into_iter().flatten().filter(|s| !s.is_empty());
        let text = text.collect::<Vec<_>>().join(" · ");
        vec![format::date(e.date), account.clone(), text, category.clone(), format::money(e.amount_cents, e.currency, german)]
    };
    let rows: Vec<Vec<String>> = rows.iter().map(line).collect();
    let totals: Vec<Vec<String>> = words
        .totals
        .iter()
        .filter(|(_, sum)| !sum.is_empty())
        .map(|(label, sum)| vec![String::new(), String::new(), label.clone(), String::new(), sum.clone()])
        .collect();
    pdf.table(&columns, &words.heads, &rows, &totals, 8.5);
    pdf.finish(&words.title, &words.summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_printed_list_is_a_pdf() {
        let account = folio_core::Account::new("Giro", folio_core::AccountKind::Checking, folio_core::Currency::EUR, 0).unwrap();
        let draft = folio_core::EntryDraft {
            splits: Vec::new(),
            account_id: account.id,
            date: time::macros::date!(2026 - 11 - 24),
            kind: EntryKind::Expense,
            amount_cents: 1250,
            description: "Bread".into(),
            category_id: None,
            counterparty: Some("A&B".into()),
            counterparty_iban: None,
        };
        let rows =
            vec![
                (folio_core::ledger::new_entry(&account, None, draft).unwrap().postings()[0].clone(), "Giro".to_owned(), String::new());
                200
            ];
        let text = |s: &str| s.to_owned();
        let words = ListWords {
            title: text("Buchungen"),
            summary: text("200 Buchungen"),
            heads: ["d", "a", "b", "c", "e"].map(text),
            transfer: text("Umbuchung"),
            totals: [(text("Einnahmen"), String::new()), (text("Ausgaben"), text("−2.500,00 €\n−1,00 $"))],
        };
        assert!(list_pdf(&words, &rows, true).unwrap().starts_with(b"%PDF-"));
        assert!(list_pdf(&words, &[], true).unwrap().starts_with(b"%PDF-"));
    }
}
