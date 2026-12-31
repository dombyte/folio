// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Plain export of a workspace: one ZIP with `data/` (everything, machine-readable), `transactions.csv`
//! (for spreadsheets), the attachments under readable names and a `manifest.json` that lists every
//! file with size and SHA-256. Plain on purpose: it is the way out of Folio. Reading
//! checks the manifest before anything is used.
//!
//! Reading is a trust boundary: entry count, sizes and paths are capped and checked, every file
//! must be listed in the manifest with a matching hash, and nothing is ever extracted to disk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use folio_core::{
    Account, Attachment, BankProfile, Budget, Category, Entry, EntryKind, ImportRule, ImportRun, Posting, Rate, Recurring, SavingsGoal,
    Valuation,
};
use folio_fs::sha256_hex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, put_in_place};

const FORMAT: &str = "folio-export";
const VERSION: u32 = 3;
/// Still read: it has no values and no rates.
const WITHOUT_VALUES: u32 = 2;
/// Written only when it holds what an older version would misread: a regular transfer (as an expense) or a
/// transfer between currencies (as damage).
const WITH_NEW_TRANSFERS: u32 = 4;
pub(crate) const MANIFEST: &str = "manifest.json";
const README: &str = "README.txt";
const ACCOUNTS: &str = "data/accounts.json";
const VALUATIONS: &str = "data/valuations.json";
const RATES: &str = "data/rates.json";
const CATEGORIES: &str = "data/categories.json";
const TRANSACTIONS: &str = "data/transactions.jsonl";
const ATTACHMENT_LIST: &str = "data/attachments.json";
const BUDGETS: &str = "data/budgets.json";
const GOALS: &str = "data/goals.json";
const RECURRING: &str = "data/recurring.json";
const IMPORT: &str = "data/import.json";
const SETTINGS: &str = "data/settings.json";
const CSV: &str = "transactions.csv";
const ATTACHMENTS: &str = "attachments";

const README_TEXT: &str = "Folio export. Plain, unencrypted files.

transactions.csv           transactions, for spreadsheets
data/accounts.json         accounts
data/valuations.json       what investments and assets were worth, in cents
data/rates.json            exchange rates: units for one euro, in 1e-8
data/categories.json       categories
data/transactions.jsonl    one transaction per line, with its lines; amounts in cents,
                           the lines of a transaction add up to zero
data/attachments.json      which transaction has which file (\"blob\" is its path here)
data/budgets.json          budgets
data/goals.json            savings goals
data/recurring.json        recurring payments and contracts
data/import.json           bank profiles, rules and import history
data/settings.json         settings of the workspace
attachments/<year>/        the attached files
manifest.json              size and SHA-256 of every file

Folio can read this file back into a new workspace.
";
pub(crate) const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
const MAX_DATA: u64 = 512 * 1024 * 1024;
/// A line is about 600 bytes, so this holds well over a million transactions.
const MAX_TRANSACTIONS: u64 = 2 * MAX_DATA;
const _: () = assert!(MAX_TRANSACTIONS >= 1_500_000 * 700);

/// The most a file of the export may hold, written or read.
fn max_size(name: &str) -> u64 {
    if name == TRANSACTIONS { MAX_TRANSACTIONS } else { MAX_DATA }
}
/// More entries than this are not a Folio export.
const MAX_ENTRIES: usize = 200_000;

/// Everything a workspace holds, as plain data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceData {
    pub accounts: Vec<Account>,
    pub categories: Vec<Category>,
    pub entries: Vec<Entry>,
    pub bank_profiles: Vec<BankProfile>,
    pub import_rules: Vec<ImportRule>,
    pub import_runs: Vec<ImportRun>,
    pub attachments: Vec<Attachment>,
    pub budgets: Vec<Budget>,
    pub goals: Vec<SavingsGoal>,
    pub recurring: Vec<Recurring>,
    pub valuations: Vec<Valuation>,
    pub rates: Vec<Rate>,
    pub settings: BTreeMap<String, String>,
}

/// `data/import.json`.
#[derive(Serialize, Deserialize)]
struct Imports<T, U, V> {
    bank_profiles: T,
    rules: U,
    runs: V,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub(crate) format: String,
    pub(crate) version: u32,
    /// UTC, RFC 3339.
    pub created_at: String,
    pub schema_version: u32,
    pub files: Vec<ManifestFile>,
    /// Attachments whose file was missing or damaged at export time.
    pub missing_attachments: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Column titles and kind names of the CSV, in the user's language.
#[derive(Debug, Clone, Copy)]
pub struct CsvStyle<'a> {
    pub delimiter: u8,
    pub decimal: char,
    /// date, account, kind, amount, currency, description, category, counterparty, IBAN, id,
    /// cancels
    pub headers: [&'a str; 11],
    /// income, expense, transfer
    pub kinds: [&'a str; 3],
}

/// One CSV line: the entry with the names it refers to.
#[derive(Debug, Clone, Copy)]
pub struct CsvRow<'a> {
    pub entry: &'a Posting,
    pub account: &'a str,
    pub category: &'a str,
}

/// A spreadsheet cell that starts like a formula is written with a leading apostrophe, so
/// opening the file never runs one (CSV injection).
fn cell(text: &str) -> String {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{text}") } else { text.to_owned() }
}

fn amount(cents: i64, decimal: char) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    format!("{sign}{}{decimal}{:02}", abs / 100, abs % 100)
}

/// The rows as CSV, in the given order.
pub fn entries_csv(rows: &[CsvRow<'_>], style: &CsvStyle) -> Result<Vec<u8>, Error> {
    let mut w = csv::WriterBuilder::new().delimiter(style.delimiter).from_writer(Vec::new());
    let io = |e: csv::Error| Error::Io(std::io::Error::other(e));
    w.write_record(style.headers).map_err(io)?;
    for r in rows {
        let b = r.entry;
        let kind = match b.kind {
            EntryKind::Income => style.kinds[0],
            EntryKind::Expense => style.kinds[1],
            EntryKind::Transfer => style.kinds[2],
        };
        w.write_record([
            b.date.to_string(),
            cell(r.account),
            kind.to_owned(),
            amount(b.amount_cents, style.decimal),
            b.currency.as_str().to_owned(),
            cell(&b.description),
            cell(r.category),
            cell(b.counterparty.as_deref().unwrap_or("")),
            cell(b.counterparty_iban.as_deref().unwrap_or("")),
            b.id.to_string(),
            b.cancels.map_or_default(|c| c.to_string()),
        ])
        .map_err(io)?;
    }
    w.into_inner().map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

/// A report table for CSV: a title line, the headers, the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTable {
    pub title: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<ReportCell>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportCell {
    Text(String),
    /// An amount in cents, written with the style's decimal mark.
    Cents(i64),
    /// A whole number: plain in the CSV, grouped on screen.
    Count(usize),
}

/// The tables one after another in one CSV (Excel opens it), a blank line between.
pub fn report_csv(tables: &[ReportTable], style: &CsvStyle) -> Result<Vec<u8>, Error> {
    let mut w = csv::WriterBuilder::new().delimiter(style.delimiter).flexible(true).from_writer(Vec::new());
    let io = |e: csv::Error| Error::Io(std::io::Error::other(e));
    for (i, t) in tables.iter().enumerate() {
        if i > 0 {
            w.write_record([""]).map_err(io)?;
        }
        w.write_record([cell(&t.title)]).map_err(io)?;
        w.write_record(t.headers.iter().map(|h| cell(h))).map_err(io)?;
        for row in &t.rows {
            w.write_record(row.iter().map(|c| match c {
                ReportCell::Text(s) => cell(s),
                ReportCell::Cents(v) => amount(*v, style.decimal),
                ReportCell::Count(n) => n.to_string(),
            }))
            .map_err(io)?;
        }
    }
    w.into_inner().map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

/// Where an attachment sits in the ZIP: its name, cleaned of anything that could act as a path,
/// plus a short content hash.
fn attachment_path(r: &Attachment, year: i32, hash: &str) -> String {
    let name: String = r
        .file_name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '?' | '*' | '<' | '>' | '|' | '"') { '_' } else { c })
        .collect();
    let name = name.replace("..", "_");
    let name = name.trim_start_matches('.');
    let (stem, ext) = name.rsplit_once('.').map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    let stem = if stem.is_empty() { "file" } else { stem };
    // File systems stop at 255 bytes, and the hash and ending still follow.
    let stem = &stem[..stem.floor_char_boundary(200)];
    format!("{ATTACHMENTS}/{year}/{stem}-{}{ext}", &hash[..8])
}

/// Whether an older version must refuse the file.
fn needs_newer(data: &WorkspaceData) -> bool {
    data.recurring.iter().any(|r| r.to_account_id.is_some()) || data.entries.iter().flat_map(|e| &e.lines).any(|l| l.quantity != l.value)
}

/// The manifest as written. What the import would refuse is an error.
fn manifest_bytes(manifest: &Manifest) -> Result<Vec<u8>, Error> {
    let bytes = json(manifest)?;
    // The manifest is a file of the ZIP too.
    if bytes.len() as u64 > MAX_MANIFEST || manifest.files.len() >= MAX_ENTRIES {
        return Err(Error::TooLarge);
    }
    Ok(bytes)
}

fn json<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec_pretty(value).map_err(Error::Json)
}

/// Writes the export atomically: a `.part` file next to `path`, synced, then renamed.
/// `attachment` returns the content of an attachment, or `None` if its file is missing or damaged.
pub fn write_export(
    path: &Path,
    data: &WorkspaceData,
    csv_rows: &[CsvRow<'_>],
    style: &CsvStyle,
    created_at: &str,
    schema_version: u32,
    mut attachment: impl FnMut(&Attachment) -> Option<Vec<u8>>,
) -> Result<(), Error> {
    let part = PathBuf::from(format!("{}.part", path.display()));
    let result = (|| {
        let file = crate::create_private(&part)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut manifest = Manifest {
            format: FORMAT.into(),
            version: if needs_newer(data) { WITH_NEW_TRANSFERS } else { VERSION },
            created_at: created_at.into(),
            schema_version,
            files: Vec::new(),
            missing_attachments: Vec::new(),
        };
        let mut add = |zip: &mut zip::ZipWriter<File>, name: &str, bytes: &[u8]| -> Result<(), Error> {
            zip.start_file(name, options).map_err(zip_error)?;
            zip.write_all(bytes).map_err(Error::Io)?;
            manifest.files.push(ManifestFile { path: name.into(), size: bytes.len() as u64, sha256: sha256_hex(bytes) });
            Ok(())
        };
        // Attachments first: the list names their paths. The same content is stored once.
        let years: HashMap<Uuid, i32> = data.entries.iter().map(|e| (e.id, e.date.year())).collect();
        let mut stored: HashMap<String, String> = HashMap::new();
        let mut list = data.attachments.clone();
        let mut missing = Vec::new();
        for r in &mut list {
            let Some(plain) = attachment(r) else {
                missing.push(r.id);
                r.blob = String::new();
                continue;
            };
            let hash = sha256_hex(&plain);
            r.blob = match stored.get(&hash) {
                Some(path) => path.clone(),
                None => {
                    let path = attachment_path(r, years.get(&r.entry_id).copied().unwrap_or_default(), &hash);
                    add(&mut zip, &path, &plain)?;
                    stored.insert(hash, path.clone());
                    path
                }
            };
        }
        // shortcut: the data files are built in memory; stream them if large workspaces need it.
        let mut transactions = Vec::new();
        for e in &data.entries {
            serde_json::to_writer(&mut transactions, e).map_err(Error::Json)?;
            transactions.push(b'\n');
        }
        let imports = Imports { bank_profiles: &data.bank_profiles, rules: &data.import_rules, runs: &data.import_runs };
        for (name, bytes) in [
            (README, README_TEXT.as_bytes().to_vec()),
            (ACCOUNTS, json(&data.accounts)?),
            (VALUATIONS, json(&data.valuations)?),
            (RATES, json(&data.rates)?),
            (CATEGORIES, json(&data.categories)?),
            (TRANSACTIONS, transactions),
            (ATTACHMENT_LIST, json(&list)?),
            (BUDGETS, json(&data.budgets)?),
            (GOALS, json(&data.goals)?),
            (RECURRING, json(&data.recurring)?),
            (IMPORT, json(&imports)?),
            (SETTINGS, json(&data.settings)?),
            (CSV, entries_csv(csv_rows, style)?),
        ] {
            // What the import would refuse is not written.
            if bytes.len() as u64 > max_size(name) {
                return Err(Error::TooLarge);
            }
            add(&mut zip, name, &bytes)?;
        }
        manifest.missing_attachments = missing;
        zip.start_file(MANIFEST, options).map_err(zip_error)?;
        zip.write_all(&manifest_bytes(&manifest)?).map_err(Error::Io)?;
        let file = zip.finish().map_err(zip_error)?;
        file.sync_all().map_err(Error::Io)?;
        put_in_place(&part, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

pub(crate) fn zip_error(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::Io(e) => Error::Io(e),
        _ => Error::Damaged,
    }
}

/// A checked export: the manifest matched every file, and the data files parsed.
#[derive(Debug)]
pub struct Checked<R> {
    pub manifest: Manifest,
    pub data: WorkspaceData,
    archive: zip::ZipArchive<R>,
    sizes: HashMap<String, (u64, String)>,
}

/// Opens and checks an export file.
pub fn read_export(path: &Path, max_attachment: u64) -> Result<Checked<File>, Error> {
    check(File::open(path).map_err(Error::Io)?, max_attachment)
}

/// Reads one entry with at most `limit` bytes; more is an error, never a big allocation.
pub(crate) fn read_entry<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str, limit: u64) -> Result<Vec<u8>, Error> {
    let entry = archive.by_name(name).map_err(|_| Error::Damaged)?;
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes).map_err(|_| Error::Damaged)?;
    if bytes.len() as u64 > limit { Err(Error::Damaged) } else { Ok(bytes) }
}

/// The check step: format and version, no unlisted or missing entries, sizes and SHA-256 of
/// every file, attachments only where `data/attachments.json` names them.
pub fn check<R: Read + Seek>(reader: R, max_attachment: u64) -> Result<Checked<R>, Error> {
    let mut archive = zip::ZipArchive::new(reader).map_err(zip_error)?;
    if archive.len() > MAX_ENTRIES {
        return Err(Error::Damaged);
    }
    let manifest: Manifest = serde_json::from_slice(&read_entry(&mut archive, MANIFEST, MAX_MANIFEST)?).map_err(Error::Json)?;
    if manifest.format == FORMAT && manifest.version > WITH_NEW_TRANSFERS {
        return Err(Error::TooNew);
    }
    if manifest.format != FORMAT || ![WITHOUT_VALUES, VERSION, WITH_NEW_TRANSFERS].contains(&manifest.version) {
        return Err(Error::Damaged);
    }
    let mut sizes = HashMap::new();
    for f in &manifest.files {
        let limit = if f.path.starts_with("attachments/") { max_attachment } else { max_size(&f.path) };
        if f.size > limit || sizes.insert(f.path.clone(), (f.size, f.sha256.clone())).is_some() {
            return Err(Error::Damaged);
        }
    }
    let names: std::collections::HashSet<String> =
        archive.file_names().map(|n| n.map(|n| n.into_owned())).collect::<Result<_, _>>().map_err(zip_error)?;
    if names.iter().any(|n| n != MANIFEST && !sizes.contains_key(n)) || sizes.keys().any(|k| !names.contains(k)) {
        return Err(Error::Damaged);
    }
    for (name, (size, hash)) in &sizes {
        let bytes = read_entry(&mut archive, name, *size)?;
        if bytes.len() as u64 != *size || sha256_hex(&bytes) != *hash {
            return Err(Error::Damaged);
        }
    }
    let mut file = |name: &str| read_entry(&mut archive, name, max_size(name));
    let parse = |bytes: Vec<u8>| serde_json::from_slice(&bytes).map_err(Error::Json);
    let imports: Imports<Vec<BankProfile>, Vec<ImportRule>, Vec<ImportRun>> =
        serde_json::from_slice(&file(IMPORT)?).map_err(Error::Json)?;
    let transactions = file(TRANSACTIONS)?;
    let (valuations, rates) = if manifest.version == WITHOUT_VALUES {
        (Vec::new(), Vec::new())
    } else {
        (serde_json::from_slice(&file(VALUATIONS)?).map_err(Error::Json)?, serde_json::from_slice(&file(RATES)?).map_err(Error::Json)?)
    };
    let data = WorkspaceData {
        valuations,
        rates,
        accounts: serde_json::from_slice(&file(ACCOUNTS)?).map_err(Error::Json)?,
        categories: serde_json::from_slice(&file(CATEGORIES)?).map_err(Error::Json)?,
        entries: transactions
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(serde_json::from_slice)
            .collect::<Result<_, _>>()
            .map_err(Error::Json)?,
        bank_profiles: imports.bank_profiles,
        import_rules: imports.rules,
        import_runs: imports.runs,
        attachments: serde_json::from_slice(&file(ATTACHMENT_LIST)?).map_err(Error::Json)?,
        budgets: serde_json::from_slice(&file(BUDGETS)?).map_err(Error::Json)?,
        goals: serde_json::from_slice(&file(GOALS)?).map_err(Error::Json)?,
        recurring: serde_json::from_slice(&file(RECURRING)?).map_err(Error::Json)?,
        settings: parse(file(SETTINGS)?)?,
    };
    let present = data.attachments.iter().filter(|r| !manifest.missing_attachments.contains(&r.id));
    let expected: HashSet<&str> = present.map(|r| r.blob.as_str()).collect();
    let listed = sizes.keys().filter(|k| k.starts_with("attachments/")).count();
    if listed != expected.len() || expected.iter().any(|p| !p.starts_with("attachments/") || !sizes.contains_key(*p)) {
        return Err(Error::Damaged);
    }
    if data.attachments.iter().any(|r| r.size > max_attachment) {
        return Err(Error::Damaged);
    }
    Ok(Checked { manifest, data, archive, sizes })
}

impl<R: Read + Seek> Checked<R> {
    /// The content of an attachment, checked again against the manifest and its own hash.
    /// `None` if the export left it out as missing.
    pub fn attachment(&mut self, r: &Attachment) -> Result<Option<Vec<u8>>, Error> {
        let Some((size, hash)) = self.sizes.get(&r.blob).cloned() else { return Ok(None) };
        let bytes = read_entry(&mut self.archive, &r.blob, size)?;
        let actual = sha256_hex(&bytes);
        if actual != hash {
            return Err(Error::Damaged);
        }
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_manifest_the_import_would_refuse_is_not_written() {
        let file = |path: &str| ManifestFile { path: path.into(), size: 0, sha256: String::new() };
        let mut m = Manifest {
            format: FORMAT.into(),
            version: VERSION,
            created_at: String::new(),
            schema_version: 1,
            files: vec![file("a")],
            missing_attachments: Vec::new(),
        };
        assert!(manifest_bytes(&m).is_ok());
        m.files = vec![file(""); MAX_ENTRIES];
        assert!(matches!(manifest_bytes(&m), Err(Error::TooLarge)));
        m.files = vec![file(&"x".repeat(MAX_MANIFEST as usize))];
        assert!(matches!(manifest_bytes(&m), Err(Error::TooLarge)));
    }

    #[test]
    fn attachment_names_unpack_everywhere() {
        let r = |name: String| Attachment {
            id: Uuid::nil(),
            entry_id: Uuid::nil(),
            file_name: name,
            mime: String::new(),
            size: 0,
            blob: String::new(),
        };
        let hash = "0123456789";
        assert!(attachment_path(&r("a?*<>|\"b.pdf".into()), 2026, hash).ends_with("/2026/a______b-01234567.pdf"));
        assert!(attachment_path(&r(format!("{}.pdf", "ä".repeat(200))), 2026, hash).rsplit('/').next().unwrap().len() <= 255);
    }

    use std::assert_matches;
    use std::io::Cursor;

    use folio_core::{AccountKind, Currency, EntryDraft, ledger};
    use time::macros::date;

    use super::*;

    const STYLE: CsvStyle = CsvStyle {
        delimiter: b';',
        decimal: ',',
        headers: ["Datum", "Konto", "Art", "Betrag", "Währung", "Beschreibung", "Kategorie", "Gegenpartei", "IBAN", "ID", "Storno von"],
        kinds: ["Einnahme", "Ausgabe", "Umbuchung"],
    };

    /// What Folio 0.1.0 wrote: format 2, without values and rates.
    #[test]
    fn an_export_without_values_and_rates_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let (data, plain) = sample();
        let mut new = zip::ZipArchive::new(File::open(export(dir.path(), &data, &plain)).unwrap()).unwrap();
        let mut old = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut manifest: Manifest = serde_json::from_slice(&read_entry(&mut new, MANIFEST, MAX_MANIFEST).unwrap()).unwrap();
        manifest.version = WITHOUT_VALUES;
        manifest.files.retain(|f| f.path != VALUATIONS && f.path != RATES);
        let options = zip::write::SimpleFileOptions::default();
        for f in &manifest.files {
            old.start_file(&f.path, options).unwrap();
            old.write_all(&read_entry(&mut new, &f.path, f.size).unwrap()).unwrap();
        }
        old.start_file(MANIFEST, options).unwrap();
        old.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        let checked = check(old.finish().unwrap(), 1 << 20).unwrap();
        assert_eq!((checked.data.accounts, checked.data.entries), (data.accounts, data.entries));
        assert!(checked.data.valuations.is_empty() && checked.data.rates.is_empty());
    }

    #[test]
    fn an_export_with_a_regular_transfer_is_refused_by_older_versions() {
        let dir = tempfile::tempdir().unwrap();
        let (mut data, plain) = sample();
        data.recurring = vec![folio_core::recurring::Recurring {
            id: Uuid::now_v7(),
            account_id: Uuid::nil(),
            to_account_id: Some(Uuid::now_v7()),
            amount_cents: -100,
            interval: folio_core::recurring::Interval::Monthly,
            start: time::macros::date!(2026 - 01 - 01),
            end: None,
            category_id: None,
            description: "Saving".into(),
            payee: None,
            note: String::new(),
            settled_until: None,
            contract: None,
        }];
        let checked = check(File::open(export(dir.path(), &data, &plain)).unwrap(), 1 << 20).unwrap();
        assert_eq!((checked.manifest.version, checked.data.recurring), (WITH_NEW_TRANSFERS, data.recurring.clone()));
        data.recurring.clear();
        assert!(!needs_newer(&data));
        data.entries[0].lines[0].quantity += 1;
        assert!(needs_newer(&data));
    }

    #[test]
    fn a_newer_export_says_so() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let manifest = Manifest {
            format: FORMAT.into(),
            version: WITH_NEW_TRANSFERS + 1,
            created_at: String::new(),
            schema_version: 0,
            missing_attachments: Default::default(),
            files: Vec::new(),
        };
        zip.start_file(MANIFEST, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(matches!(check(zip.finish().unwrap(), 1 << 20), Err(Error::TooNew)));
    }

    #[test]
    fn report_csv_writes_tables_with_titles_and_guards_formulas() {
        let tables = [
            ReportTable {
                title: "Monate".into(),
                headers: vec!["Monat".into(), "Ausgaben".into()],
                rows: vec![vec![ReportCell::Text("Nov 26".into()), ReportCell::Cents(-123_456)]],
            },
            ReportTable { title: "Gegenparteien".into(), headers: vec!["Name".into()], rows: vec![vec![ReportCell::Text("=cmd".into())]] },
        ];
        let text = String::from_utf8(report_csv(&tables, &STYLE).unwrap()).unwrap();
        assert_eq!(text, "Monate\nMonat;Ausgaben\nNov 26;-1234,56\n\"\"\nGegenparteien\nName\n'=cmd\n");
    }

    fn sample() -> (WorkspaceData, Vec<u8>) {
        let account = Account::new("Giro", AccountKind::Checking, Currency::EUR, 0).unwrap();
        let draft = EntryDraft {
            splits: Vec::new(),
            account_id: account.id,
            date: date!(2026 - 11 - 23),
            kind: folio_core::EntryKind::Expense,
            amount_cents: 1250,
            description: "=HYPERLINK(\"x\")".into(),
            category_id: None,
            counterparty: Some("Bäckerei; Müller".into()),
            counterparty_iban: None,
        };
        let entry = ledger::new_entry(&account, None, draft).unwrap();
        let plain = b"%PDF-1.7 attachment".to_vec();
        let attachment = Attachment {
            id: Uuid::now_v7(),
            entry_id: entry.id,
            file_name: "../../etc/passwd".into(),
            mime: "application/pdf".into(),
            size: plain.len() as u64,
            blob: sha256_hex(&plain),
        };
        (WorkspaceData { accounts: vec![account], entries: vec![entry], attachments: vec![attachment], ..WorkspaceData::default() }, plain)
    }

    fn export(dir: &Path, data: &WorkspaceData, plain: &[u8]) -> PathBuf {
        let path = dir.join("export.zip");
        let postings: Vec<Posting> = data.entries.iter().flat_map(Entry::postings).collect();
        let rows: Vec<CsvRow<'_>> = postings.iter().map(|b| CsvRow { entry: b, account: "Giro", category: "" }).collect();
        write_export(&path, data, &rows, &STYLE, "2026-11-23T10:00:00Z", 4, |_| Some(plain.to_vec())).unwrap();
        path
    }

    #[test]
    fn export_roundtrips_and_csv_is_safe_for_spreadsheets() {
        let dir = tempfile::tempdir().unwrap();
        let (data, plain) = sample();
        let path = export(dir.path(), &data, &plain);
        assert!(!dir.path().join("export.zip.part").exists());
        let mut checked = read_export(&path, 1024).unwrap();
        let path_in_zip = checked.data.attachments[0].blob.clone();
        assert!(path_in_zip.starts_with("attachments/2026/_") && path_in_zip.len() < 60, "{path_in_zip}");
        let mut same = checked.data.clone();
        same.attachments[0].blob.clone_from(&data.attachments[0].blob);
        assert_eq!(same, data);
        assert_eq!(checked.manifest.schema_version, 4);
        assert_eq!(checked.attachment(&checked.data.attachments[0].clone()).unwrap().unwrap().as_slice(), plain.as_slice());
        assert!(checked.sizes.keys().all(|k| !k.contains("..")), "attachment names cannot climb out");

        let csv = String::from_utf8(read_entry(&mut checked.archive, CSV, 1 << 20).unwrap().to_vec()).unwrap();
        let line = csv.lines().nth(1).unwrap();
        assert!(line.starts_with("2026-11-23;Giro;Ausgabe;-12,50;EUR;"), "{line}");
        assert!(line.contains("'=HYPERLINK"), "formula defused: {line}");
        assert!(line.contains("\"Bäckerei; Müller\""), "delimiter quoted: {line}");
    }

    #[test]
    fn check_rejects_tampering_foreign_entries_and_oversized_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let (data, plain) = sample();
        let good = std::fs::read(export(dir.path(), &data, &plain)).unwrap();
        assert_matches!(check(Cursor::new(good.clone()), 4), Err(Error::Damaged), "attachment larger than allowed");

        // Rewrite the archive with one change at a time.
        type Edit<'a> = &'a dyn Fn(&str, Vec<u8>) -> Option<Vec<u8>>;
        let rewrite = |edit: Edit<'_>, extra: Option<(&str, &[u8])>| {
            let mut src = zip::ZipArchive::new(Cursor::new(good.clone())).unwrap();
            let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for i in 0..src.len() {
                let mut f = src.by_index(i).unwrap();
                let name = f.name().unwrap().into_owned();
                let mut bytes = Vec::new();
                f.read_to_end(&mut bytes).unwrap();
                if let Some(bytes) = edit(&name, bytes) {
                    out.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                    out.write_all(&bytes).unwrap();
                }
            }
            if let Some((name, bytes)) = extra {
                out.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                out.write_all(bytes).unwrap();
            }
            out.finish().unwrap().into_inner()
        };
        let keep = |_: &str, b: Vec<u8>| Some(b);
        assert!(check(Cursor::new(rewrite(&keep, None)), 1024).is_ok());
        let flip = |n: &str, mut b: Vec<u8>| {
            if n == ACCOUNTS {
                b[10] ^= 1;
            }
            Some(b)
        };
        assert_matches!(check(Cursor::new(rewrite(&flip, None)), 1024), Err(Error::Damaged), "changed data");
        let drop_attachment = |n: &str, b: Vec<u8>| (!n.starts_with("attachments/")).then_some(b);
        assert_matches!(check(Cursor::new(rewrite(&drop_attachment, None)), 1024), Err(Error::Damaged), "missing file");
        assert_matches!(check(Cursor::new(rewrite(&keep, Some(("evil.sh", b"x")))), 1024), Err(Error::Damaged), "unlisted file");
        assert!(check(Cursor::new(b"not a zip".to_vec()), 1024).is_err());
    }

    proptest::proptest! {
        /// An export is untrusted input: damaged bytes anywhere give an error, never a panic or
        /// a huge allocation.
        #[test]
        fn damaged_exports_never_panic(flips in proptest::collection::vec((0usize..1 << 20, 1u8..), 1..8), cut in 0usize..1 << 20) {
            let dir = tempfile::tempdir().unwrap();
            let (data, plain) = sample();
            let mut bytes = std::fs::read(export(dir.path(), &data, &plain)).unwrap();
            for (at, x) in flips {
                let n = bytes.len();
                bytes[at % n] ^= x;
            }
            if cut % 3 == 0 {
                bytes.truncate(cut % bytes.len());
            }
            if let Ok(mut c) = check(Cursor::new(bytes), 1024) {
                let _ = c.attachment(&data.attachments[0]);
            }
        }
    }
}
