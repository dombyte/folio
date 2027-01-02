// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The printed report as a PDF, always light: the figures, the cash flow and total in accounts charts and a
//! short summary on the first page; categories, payees and the table by month or year after it.

use slint::Model;

use crate::pdf::{self, ACCENT, Align, Colour, INK, LINE, MUTED, NEGATIVE, POSITIVE, Pdf, SECOND, Style, TRACK, WHITE, WIDTH};
use crate::shell::{chart, figures};

/// A figure at the top: label, value, its colour (see [`super::tone`]) and what stands below it.
pub struct Figure {
    pub label: String,
    pub value: String,
    pub tone: i32,
    pub note: String,
}

/// A month or a year in the cash flow chart; `expense` is what went out, positive.
pub struct Column {
    pub label: String,
    pub income: i64,
    pub expense: i64,
}

/// A category: its colour, name, share and amount.
pub struct Part {
    pub colour: Colour,
    pub name: String,
    pub percent: String,
    pub amount: String,
}

#[derive(Default)]
pub struct Page {
    /// The family to write in; empty for the default font.
    pub font: String,
    pub german: bool,
    pub title: String,
    pub subtitle: String,
    pub footer: String,
    pub figures: Vec<Figure>,
    /// Section titles: cash flow, total in accounts, in short, categories, payees, month by month.
    pub sections: [String; 6],
    /// Income, expenses, net.
    pub legend: [String; 3],
    /// What an axis counts in from ten thousand on, and from ten million on.
    pub units: [String; 2],
    pub columns: Vec<Column>,
    /// The balance over the period, each with what stands under it (may be empty).
    pub worth: Vec<(String, i64)>,
    pub sentences: Vec<String>,
    pub spent: (String, String),
    /// The ring's slices: colour and cents.
    pub slices: Vec<(Colour, i64)>,
    pub categories: Vec<Part>,
    /// Name, cents spent (positive) and the written amount.
    pub payees: Vec<(String, i64, String)>,
    /// Head, one row per month or year, and the total.
    pub table: Vec<[String; 4]>,
}

const MARGIN: f32 = pdf::MARGIN;
/// Where a chart's plot starts, right of its axis names.
const LEFT: f32 = 40.;
const SMALL: Style = Style::new(7.5).colour(MUTED);

/// Writes the gridlines and their values for an axis over `values` in a plot of `height` from
/// `pdf.y` down; gives where a value lies.
fn axis(pdf: &mut Pdf, values: &[i64], zero: bool, height: f32, page: &Page) -> impl Fn(i64) -> f32 + use<> {
    let (low, high, step) = chart::scale(values.iter().copied(), 100, zero);
    let top = pdf.y + 6.;
    for tick in chart::ticks(low, high, step, 100, page.german).iter() {
        let at = top + (1. - tick.at) * height;
        let unit = match tick.scale {
            1 => page.units[0].as_str(),
            2 => page.units[1].as_str(),
            _ => "",
        };
        pdf.line(&[(MARGIN + LEFT, at), (MARGIN + WIDTH, at)], LINE, 0.6);
        pdf.text(MARGIN, at + 2.5, SMALL, Align::Left, &format!("{}{unit}", tick.text));
    }
    move |v| top + (1. - chart::height(v, low, high)) * height
}

/// Every how many columns one is named, so that names never touch.
fn every(count: usize) -> usize {
    count.div_ceil(12).max(1)
}

fn heading(pdf: &mut Pdf, title: &str, content: f32) {
    pdf.y += 14.;
    // Not left behind at the foot of a page.
    pdf.room(24. + content);
    pdf.text(MARGIN, pdf.y + 7.5, SMALL.bold(), Align::Left, &title.to_uppercase());
    pdf.line(&[(MARGIN, pdf.y + 13.), (MARGIN + WIDTH, pdf.y + 13.)], LINE, 0.8);
    pdf.y += 20.;
}

fn figures(pdf: &mut Pdf, figures: &[Figure]) {
    pdf.y += 16.;
    let gap = 6.;
    let width = (WIDTH - gap * figures.len().saturating_sub(1) as f32) / figures.len().max(1) as f32;
    let inner = width - 14.;
    let notes: Vec<Vec<String>> = figures.iter().map(|f| pdf.wrap(&f.note, SMALL, inner)).collect();
    let height = 40. + notes.iter().map(Vec::len).max().unwrap_or(1) as f32 * SMALL.line();
    for (i, (f, note)) in figures.iter().zip(&notes).enumerate() {
        let x = MARGIN + i as f32 * (width + gap);
        pdf.frame(x, pdf.y, width, height, 7., LINE);
        pdf.text(x + 7., pdf.y + 13., SMALL, Align::Left, &f.label.to_uppercase());
        let colour = match f.tone {
            1 => POSITIVE,
            2 => NEGATIVE,
            _ => INK,
        };
        // A long amount gets smaller instead of leaving its box.
        let mut value = Style::new(12.5).bold().colour(colour);
        value.size *= (inner / pdf.width(&f.value, value).max(1.)).min(1.);
        pdf.text(x + 7., pdf.y + 29., value, Align::Left, &f.value);
        for (n, line) in note.iter().enumerate() {
            pdf.text(x + 7., pdf.y + 42. + n as f32 * SMALL.line(), SMALL, Align::Left, line);
        }
    }
    pdf.y += height;
}

fn cash_flow(pdf: &mut Pdf, page: &Page) {
    let nets: Vec<i64> = page.columns.iter().map(|c| c.income.saturating_sub(c.expense)).collect();
    let values: Vec<i64> = page.columns.iter().flat_map(|c| [c.income, c.expense]).chain(nets.iter().copied()).collect();
    let y = axis(pdf, &values, true, 140., page);
    let slot = (WIDTH - LEFT) / page.columns.len().max(1) as f32;
    let bar = (slot * 0.28).min(11.);
    let middle = |i: usize| MARGIN + LEFT + slot * (i as f32 + 0.5);
    for (i, c) in page.columns.iter().enumerate() {
        for (value, colour, x) in [(c.income, ACCENT, middle(i) - bar - 0.5), (c.expense, SECOND, middle(i) + 0.5)] {
            let (top, base) = (y(value), y(0));
            if base > top {
                pdf.rect(x, top, bar, base - top, 1.5, colour);
            }
        }
        if i % every(page.columns.len()) == 0 {
            pdf.text(middle(i), pdf.y + 159., SMALL, Align::Middle, &c.label);
        }
    }
    let line: Vec<(f32, f32)> = nets.iter().enumerate().map(|(i, v)| (middle(i), y(*v))).collect();
    pdf.line(&line, INK, 1.1);
    pdf.y += 170.;
    let mut x = MARGIN;
    for (text, (colour, height)) in page.legend.iter().zip([(ACCENT, 6.), (SECOND, 6.), (INK, 1.5)]) {
        pdf.rect(x, pdf.y + 5. - height / 2., 7., height, 3., colour);
        pdf.text(x + 11., pdf.y + 8., SMALL, Align::Left, text);
        x += 24. + pdf.width(text, SMALL);
    }
    pdf.y += 12.;
}

fn net_worth(pdf: &mut Pdf, page: &Page) {
    let values: Vec<i64> = page.worth.iter().map(|w| w.1).collect();
    let height = 96.;
    let y = axis(pdf, &values, false, height, page);
    // The first and last names stay inside the picture.
    let (from, to) = (MARGIN + LEFT + 18., MARGIN + WIDTH - 18.);
    let step = (to - from) / page.worth.len().saturating_sub(1).max(1) as f32;
    let named: Vec<usize> = (0..page.worth.len()).filter(|i| !page.worth[*i].0.is_empty()).collect();
    for (n, i) in named.iter().enumerate() {
        if n % every(named.len()) == 0 {
            pdf.text(from + step * *i as f32, pdf.y + height + 17., SMALL, Align::Middle, &page.worth[*i].0);
        }
    }
    let line: Vec<(f32, f32)> = values.iter().enumerate().map(|(i, v)| (from + step * i as f32, y(*v))).collect();
    let foot = pdf.y + 6. + height;
    let mut area = line.clone();
    area.extend([(from + step * values.len().saturating_sub(1) as f32, foot), (from, foot)]);
    pdf.area(&area, ACCENT, 0.12);
    pdf.line(&line, ACCENT, 1.5);
    pdf.y += height + 22.;
}

/// The ring with the sum in it, from `pdf.y` down; `size` across.
fn ring(pdf: &mut Pdf, page: &Page, size: f32) {
    let all = page.slices.iter().fold(0i64, |s, r| s.saturating_add(r.1));
    let (cx, cy, radius) = (MARGIN + size / 2., pdf.y + size / 2., size / 2. - 7.);
    let at = |turn: f32| {
        let angle = (turn - 0.25) * std::f32::consts::TAU;
        (cx + radius * angle.cos(), cy + radius * angle.sin())
    };
    let mut before = 0i64;
    for (colour, cents) in &page.slices {
        let start = figures::fraction(before, all);
        before = before.saturating_add(*cents);
        // A narrow gap between slices.
        let end = (figures::fraction(before, all) - 0.004).max(start + 0.001);
        let steps = ((end - start) * 120.).ceil().max(1.);
        let arc: Vec<(f32, f32)> = (0..=steps as usize).map(|i| at(start + (end - start) * i as f32 / steps)).collect();
        pdf.line(&arc, *colour, 11.);
    }
    let mut total = Style::new(11.).bold();
    total.size *= ((2. * radius - 16.) / pdf.width(&page.spent.0, total).max(1.)).min(1.);
    pdf.text(cx, cy + 1., total, Align::Middle, &page.spent.0);
    pdf.text(cx, cy + 12., SMALL, Align::Middle, &page.spent.1);
}

fn categories(pdf: &mut Pdf, page: &Page) {
    const RING: f32 = 112.;
    let style = Style::new(9.);
    let x = MARGIN + RING + 18.;
    let (right, share) = (MARGIN + WIDTH, MARGIN + WIDTH - 100.);
    // The ring stays beside the first rows; a long list goes on below it.
    pdf.room(RING);
    let (top, first_page) = (pdf.y, pdf.page());
    ring(pdf, page, RING);
    for c in &page.categories {
        let names = pdf.wrap(&c.name, style, share - x - 50.);
        let height = names.len() as f32 * style.line() + 4.;
        pdf.room(height);
        pdf.rect(x, pdf.y + 4., 6., 6., 3., c.colour);
        for (n, name) in names.iter().enumerate() {
            pdf.text(x + 11., pdf.y + 10. + n as f32 * style.line(), style, Align::Left, name);
        }
        pdf.text(share, pdf.y + 10., style.colour(MUTED), Align::Right, &c.percent);
        pdf.text(right, pdf.y + 10., style.bold(), Align::Right, &c.amount);
        pdf.y += height;
        pdf.line(&[(x, pdf.y), (right, pdf.y)], TRACK, 0.6);
    }
    if pdf.page() == first_page {
        pdf.y = pdf.y.max(top + RING);
    }
}

fn payees(pdf: &mut Pdf, page: &Page) {
    let style = Style::new(9.);
    let most = page.payees.iter().map(|p| p.1).max().unwrap_or(0);
    let (name_width, track) = (WIDTH * 0.32, WIDTH * 0.45);
    for (name, cents, amount) in &page.payees {
        let names = pdf.wrap(name, style, name_width - 8.);
        let height = names.len() as f32 * style.line() + 3.;
        pdf.room(height);
        for (n, line) in names.iter().enumerate() {
            pdf.text(MARGIN, pdf.y + 10. + n as f32 * style.line(), style, Align::Left, line);
        }
        pdf.rect(MARGIN + name_width, pdf.y + 4., track, 5., 2.5, TRACK);
        let filled = track * figures::fraction(*cents, most);
        if filled > 0. {
            pdf.rect(MARGIN + name_width, pdf.y + 4., filled, 5., 2.5, ACCENT);
        }
        pdf.text(MARGIN + WIDTH, pdf.y + 10., style, Align::Right, amount);
        pdf.y += height;
    }
}

fn layout(page: &Page) -> std::io::Result<Pdf> {
    let mut pdf = Pdf::new(&page.font)?;
    pdf.rect(MARGIN, pdf.y, 28., 28., 8., ACCENT);
    pdf.text(MARGIN + 14., pdf.y + 19.5, Style::new(15.).bold().colour(WHITE), Align::Middle, "F");
    pdf.text(MARGIN + 38., pdf.y + 14., Style::new(17.).bold(), Align::Left, &page.title);
    pdf.text(MARGIN + 38., pdf.y + 27., Style::new(9.).colour(MUTED), Align::Left, &page.subtitle);
    pdf.y += 28.;
    figures(&mut pdf, &page.figures);
    let [cash, worth, short, by_category, by_payee, months] = &page.sections;
    // A section without anything to show is left out.
    if !page.columns.is_empty() {
        heading(&mut pdf, cash, 182.);
        cash_flow(&mut pdf, page);
    }
    if page.worth.len() > 1 {
        heading(&mut pdf, worth, 118.);
        net_worth(&mut pdf, page);
    }
    if page.sentences.iter().any(|s| !s.is_empty()) {
        heading(&mut pdf, short, 30.);
        for sentence in page.sentences.iter().filter(|s| !s.is_empty()) {
            pdf.paragraph(sentence, Style::new(10.));
            pdf.y += 3.;
        }
    }
    pdf.new_page();
    if !page.categories.is_empty() {
        heading(&mut pdf, by_category, 112.);
        categories(&mut pdf, page);
    }
    if !page.payees.is_empty() {
        heading(&mut pdf, by_payee, 40.);
        payees(&mut pdf, page);
    }
    if let [head, rows @ .., total] = page.table.as_slice() {
        heading(&mut pdf, months, 40.);
        let column = |share: f32, align| pdf::Column { width: WIDTH * share, align };
        let columns = [column(0.34, Align::Left), column(0.22, Align::Right), column(0.22, Align::Right), column(0.22, Align::Right)];
        let rows: Vec<Vec<String>> = rows.iter().map(|r| r.to_vec()).collect();
        pdf.table(&columns, head, &rows, &[total.to_vec()], 9.);
    }
    Ok(pdf)
}

pub fn pdf(page: &Page) -> std::io::Result<Vec<u8>> {
    layout(page)?.finish(&page.title, &page.footer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_printed_report_fills_its_pages() {
        let name = || "A very long name of a payee or category that has to be broken into lines".to_owned();
        let page = Page {
            german: true,
            title: name(),
            figures: vec![Figure { label: name(), value: "−1.234.567.890.123,45 €".into(), tone: 2, note: name() }],
            columns: vec![Column { label: "Jan".into(), income: 2_000_000, expense: 500 }],
            worth: vec![(name(), -100), (String::new(), 100)],
            sentences: vec![name(), String::new()],
            spent: ("1 €".into(), "spent".into()),
            slices: vec![(ACCENT, 100)],
            categories: vec![Part { colour: ACCENT, name: name(), percent: "1 %".into(), amount: "1 €".into() }],
            payees: vec![(name(), 100, "1 €".into())],
            table: vec![[name(), name(), name(), name()]; 3],
            units: ["k".into(), "M".into()],
            ..Page::default()
        };
        assert_eq!(layout(&page).unwrap().page(), 2);
        assert!(pdf(&page).unwrap().starts_with(b"%PDF-"));
        // Nothing to show: no ring, no charts, still a document.
        assert!(pdf(&Page::default()).unwrap().starts_with(b"%PDF-"));
    }
}
