// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The transaction list leaving the workspace: as a CSV file or as a page to print.

use super::german;
use folio_ui::{App, ToastKind, Transactions};
use folio_workflow as wf;
use slint::{ComponentHandle, Model, SharedString};
use uuid::Uuid;

use super::dates;
use super::detail::{failed, run, toast};
use super::{Shared, lock, open_private, transactions, with_picked};
use crate::{files, format};

/// What a CSV is written with, in the language shown.
pub(super) struct Wanted {
    pub german: bool,
    pub headers: Vec<SharedString>,
    pub kinds: Vec<SharedString>,
}

fn word(all: &[SharedString], i: usize) -> &str {
    all.get(i).map_or("", SharedString::as_str)
}

impl Wanted {
    pub(super) fn with_style<R>(&self, write: impl FnOnce(&wf::CsvStyle) -> R) -> R {
        // Spreadsheets set to German expect `;` and a decimal comma.
        let (delimiter, decimal) = if self.german { (b';', ',') } else { (b',', '.') };
        write(&wf::CsvStyle {
            delimiter,
            decimal,
            headers: std::array::from_fn(|i| word(&self.headers, i)),
            kinds: std::array::from_fn(|i| word(&self.kinds, i)),
        })
    }
}

/// Opens the listed transactions as a PDF to print.
fn print(shared: &Shared, app: &App, texts: Vec<SharedString>) {
    let german = german(app);
    let filter = transactions::filter(shared);
    let font = lock(shared).prefs.pdf_family().to_owned();
    run(
        shared,
        app,
        move |workspace| {
            let text = |i| word(&texts, i).to_owned();
            let rows = wf::transaction_lines(workspace, &filter)?;
            let [income, expense] = transactions::sums(&wf::transaction_days(workspace, &filter)?, german);
            let words = files::ListWords {
                title: text(0),
                summary: format!("{} {}", text(1), format::date(dates::today())),
                heads: std::array::from_fn(|i| text(2 + i)),
                transfer: text(7),
                totals: [(text(8), income), (text(9), expense)],
            };
            files::list_pdf(&words, &rows, german, &font).map_err(wf::Error::Io)
        },
        |shared, app, outcome| {
            let page = match outcome {
                Ok(page) => page,
                Err(e) => return failed(app, &e),
            };
            if let Err(e) = open_private(app, &mut lock(shared), &format!("{}.pdf", Uuid::now_v7()), &page) {
                failed(app, &wf::Error::Io(e));
            }
        },
    );
}

pub fn wire(shared: &Shared, app: &App) {
    let ui = app.global::<Transactions>();
    let (s, w) = (shared.clone(), app.as_weak());
    ui.on_print(move |texts| {
        if let Some(app) = w.upgrade() {
            print(&s, &app, texts.iter().collect());
        }
    });
    let (shared, weak) = (shared.clone(), app.as_weak());
    ui.on_export(move |name, headers, kinds| {
        let Some(app) = weak.upgrade() else { return };
        let wanted = Wanted { german: german(&app), headers: headers.iter().collect(), kinds: kinds.iter().collect() };
        save(&shared, &app, name.into(), wanted);
    });
}

fn save(shared: &Shared, app: &App, name: String, wanted: Wanted) {
    let filter = transactions::filter(shared);
    let dialog = async move { rfd::AsyncFileDialog::new().add_filter("CSV", &["csv"]).set_file_name(name).save_file().await };
    with_picked(shared, app, dialog, move |shared, app, picked| {
        let path = picked.path().to_owned();
        run(
            shared,
            app,
            move |workspace| wanted.with_style(|style| wf::export_transactions_csv(workspace, &filter, &path, style)),
            |_, app, outcome| match outcome {
                Ok(_) => toast(app, ToastKind::Exported, 0, false, ""),
                Err(e) => failed(app, &e),
            },
        );
    });
}
