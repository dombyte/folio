// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! A4 pages laid out from the top and written as PDF: wrapped text in the font picked for PDFs, boxes, lines
//! and tables. Drawing is collected first, so that every page's foot knows how many there are.

use std::sync::Arc;

use harfrust::{FontRef, ShapeOptions, ShaperData, ShaperInstance, UnicodeBuffer};
use krilla::Document;
use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point};
use krilla::metadata::Metadata;
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, Stroke};
use krilla::text::{Font, GlyphId, KrillaGlyph};

use crate::fonts::{self, FaceData};

const PAGE_WIDTH: f32 = 595.28;
const PAGE_HEIGHT: f32 = 841.89;
pub const MARGIN: f32 = 40.;
/// The width between the margins.
pub const WIDTH: f32 = PAGE_WIDTH - 2. * MARGIN;
/// Where a page's content ends; the foot is below.
const BOTTOM: f32 = PAGE_HEIGHT - MARGIN - 16.;
/// The most lines of a table cell.
const CELL_LINES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour(pub u8, pub u8, pub u8);

pub const INK: Colour = Colour(0x11, 0x11, 0x13);
pub const MUTED: Colour = Colour(0x66, 0x66, 0x6F);
pub const LINE: Colour = Colour(0xE5, 0xE5, 0xE8);
pub const TRACK: Colour = Colour(0xEB, 0xEB, 0xEE);
pub const ACCENT: Colour = Colour(0x1D, 0x6F, 0xD6);
pub const SECOND: Colour = Colour(0xCF, 0xCF, 0xD5);
pub const POSITIVE: Colour = Colour(0x0E, 0x75, 0x50);
pub const NEGATIVE: Colour = Colour(0xB0, 0x3A, 0x0A);
pub const WHITE: Colour = Colour(0xFF, 0xFF, 0xFF);

#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub size: f32,
    pub bold: bool,
    pub colour: Colour,
}

impl Style {
    pub const fn new(size: f32) -> Self {
        Self { size, bold: false, colour: INK }
    }

    pub const fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    pub const fn colour(self, colour: Colour) -> Self {
        Self { colour, ..self }
    }

    /// From one line to the next.
    pub fn line(self) -> f32 {
        self.size * 1.4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Middle,
    Right,
}

/// A column of a table.
#[derive(Debug, Clone, Copy)]
pub struct Column {
    pub width: f32,
    pub align: Align,
}

enum Op {
    Text {
        x: f32,
        y: f32,
        style: Style,
        text: String,
    },
    /// A closed or open path of straight and rounded parts, filled or stroked with a width.
    Path {
        parts: Vec<Part>,
        colour: Colour,
        opacity: f32,
        stroke: Option<f32>,
    },
}

#[derive(Clone, Copy)]
enum Part {
    Move(f32, f32),
    Line(f32, f32),
    Curve([f32; 6]),
    Close,
}

/// One weight of the font, ready to shape with.
// shortcut: no fallback font, so characters the chosen one lacks print as empty boxes; add one if users need it.
struct Face {
    source: FaceData,
    data: ShaperData,
    instance: ShaperInstance,
    /// The same face for the writer of the PDF.
    font: Font,
}

impl Face {
    fn new(source: FaceData) -> std::io::Result<Self> {
        let font = FontRef::from_index(source.data.data(), source.index).map_err(|_| broken())?;
        let data = ShaperData::new(&font);
        let instance = ShaperInstance::from_variations(&font, source.variations.iter().copied());
        let bytes: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(source.data.data().to_vec());
        let at: Vec<_> = source.variations.iter().map(|v| (krilla::text::Tag::new(&v.tag.to_be_bytes()), v.value)).collect();
        let font = Font::new_variable(bytes.into(), source.index, &at).ok_or_else(broken)?;
        Ok(Self { source, data, instance, font })
    }

    /// The glyphs of one line, measured in ems.
    fn shape(&self, text: &str) -> Vec<KrillaGlyph> {
        // Read once already, when the face was made.
        let Ok(font) = FontRef::from_index(self.source.data.data(), self.source.index) else { return Vec::new() };
        let shaper = self.data.shaper(&font).instance(Some(&self.instance)).build();
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let shaped = shaper.shape(buffer, ShapeOptions::new());
        let em = shaper.units_per_em() as f32;
        // Where each cluster of the text ends: where the next one in the text starts.
        let mut starts: Vec<usize> = shaped.glyph_infos().iter().map(|i| i.cluster as usize).collect();
        starts.sort_unstable();
        starts.dedup();
        let end = |start: usize| starts.get(starts.partition_point(|s| *s <= start)).copied().unwrap_or(text.len());
        shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .map(|(info, at)| {
                let start = info.cluster as usize;
                KrillaGlyph::new(
                    GlyphId::new(info.glyph_id),
                    at.x_advance as f32 / em,
                    at.x_offset as f32 / em,
                    at.y_offset as f32 / em,
                    at.y_advance as f32 / em,
                    start..end(start),
                    None,
                )
            })
            .collect()
    }
}

pub struct Pdf {
    pages: Vec<Vec<Op>>,
    /// Where the next thing goes, from the top of the page.
    pub y: f32,
    faces: [Face; 2],
}

fn broken() -> std::io::Error {
    std::io::Error::other("the font cannot be read")
}

fn rounded(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Vec<Part> {
    let (right, bottom) = (x + width, y + height);
    let r = radius.min(width / 2.).min(height / 2.).max(0.);
    // How far a curve's handle reaches for a quarter of a circle.
    let k = r * 0.5523;
    vec![
        Part::Move(x + r, y),
        Part::Line(right - r, y),
        Part::Curve([right - r + k, y, right, y + r - k, right, y + r]),
        Part::Line(right, bottom - r),
        Part::Curve([right, bottom - r + k, right - r + k, bottom, right - r, bottom]),
        Part::Line(x + r, bottom),
        Part::Curve([x + r - k, bottom, x, bottom - r + k, x, bottom - r]),
        Part::Line(x, y + r),
        Part::Curve([x, y + r - k, x + r - k, y, x + r, y]),
        Part::Close,
    ]
}

fn through(points: &[(f32, f32)]) -> Vec<Part> {
    points.iter().enumerate().map(|(i, &(x, y))| if i == 0 { Part::Move(x, y) } else { Part::Line(x, y) }).collect()
}

impl Pdf {
    /// In `family`, or in the default font where that one cannot be used.
    pub fn new(family: &str) -> std::io::Result<Self> {
        let [regular, bold] = fonts::faces(family);
        // One that shapes but cannot be embedded gives the default font too.
        let faces = match (Face::new(regular), Face::new(bold)) {
            (Ok(r), Ok(b)) => [r, b],
            _ => {
                let [regular, bold] = fonts::faces("");
                [Face::new(regular)?, Face::new(bold)?]
            }
        };
        Ok(Self { pages: vec![Vec::new()], y: MARGIN, faces })
    }

    fn push(&mut self, op: Op) {
        if let Some(page) = self.pages.last_mut() {
            page.push(op);
        }
    }

    pub fn width(&self, text: &str, style: Style) -> f32 {
        self.faces[usize::from(style.bold)].shape(text).iter().map(|g| g.x_advance).sum::<f32>() * style.size
    }

    /// `text` in lines no wider than `width`: broken between words, and inside one that is too long.
    pub fn wrap(&self, text: &str, style: Style, width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
                if self.width(&longer, style) <= width {
                    line = longer;
                    continue;
                }
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                for c in word.chars() {
                    line.push(c);
                    if self.width(&line, style) > width && line.chars().count() > 1 {
                        line.pop();
                        lines.push(std::mem::replace(&mut line, c.to_string()));
                    }
                }
            }
            lines.push(line);
        }
        lines
    }

    /// One line with its baseline at `y`; `x` is its left end, middle or right end.
    pub fn text(&mut self, x: f32, y: f32, style: Style, align: Align, text: &str) {
        let x = match align {
            Align::Left => x,
            Align::Middle => x - self.width(text, style) / 2.,
            Align::Right => x - self.width(text, style),
        };
        self.push(Op::Text { x, y, style, text: text.to_owned() });
    }

    /// Wrapped lines from `self.y` down, between the margins.
    pub fn paragraph(&mut self, text: &str, style: Style) {
        for line in self.wrap(text, style, WIDTH) {
            self.room(style.line());
            self.text(MARGIN, self.y + style.size, style, Align::Left, &line);
            self.y += style.line();
        }
    }

    pub fn rect(&mut self, x: f32, y: f32, width: f32, height: f32, radius: f32, colour: Colour) {
        self.push(Op::Path { parts: rounded(x, y, width, height, radius), colour, opacity: 1., stroke: None });
    }

    pub fn frame(&mut self, x: f32, y: f32, width: f32, height: f32, radius: f32, colour: Colour) {
        self.push(Op::Path { parts: rounded(x, y, width, height, radius), colour, opacity: 1., stroke: Some(0.8) });
    }

    pub fn line(&mut self, points: &[(f32, f32)], colour: Colour, width: f32) {
        self.push(Op::Path { parts: through(points), colour, opacity: 1., stroke: Some(width) });
    }

    pub fn area(&mut self, points: &[(f32, f32)], colour: Colour, opacity: f32) {
        let mut parts = through(points);
        parts.push(Part::Close);
        self.push(Op::Path { parts, colour, opacity, stroke: None });
    }

    /// The page being filled, counted from one.
    pub fn page(&self) -> usize {
        self.pages.len()
    }

    pub fn new_page(&mut self) {
        self.pages.push(Vec::new());
        self.y = MARGIN;
    }

    /// Starts a new page unless `height` still fits on this one; whether it did.
    pub fn room(&mut self, height: f32) -> bool {
        let new = self.y + height > BOTTOM && self.y > MARGIN;
        if new {
            self.new_page();
        }
        new
    }

    fn cells(&self, columns: &[Column], cells: &[String], style: Style) -> Vec<Vec<String>> {
        let cell = |(c, text): (&Column, &String)| {
            let width = c.width - 8.;
            let mut lines = self.wrap(text, style, width);
            // A row cannot break across pages, so it must fit on one.
            if lines.len() > CELL_LINES {
                lines.truncate(CELL_LINES);
                if let Some(last) = lines.last_mut() {
                    while !last.is_empty() && self.width(&format!("{last}…"), style) > width {
                        last.pop();
                    }
                    last.push('…');
                }
            }
            lines
        };
        columns.iter().zip(cells).map(cell).collect()
    }

    fn height_of(wrapped: &[Vec<String>], style: Style) -> f32 {
        wrapped.iter().map(Vec::len).max().unwrap_or(1) as f32 * style.line() + 5.
    }

    fn row(&mut self, columns: &[Column], wrapped: &[Vec<String>], style: Style, rule: Colour) {
        let mut x = MARGIN;
        for (column, lines) in columns.iter().zip(wrapped) {
            let at = match column.align {
                Align::Left => x,
                Align::Middle => x + column.width / 2.,
                Align::Right => x + column.width,
            };
            for (i, line) in lines.iter().enumerate() {
                self.text(at, self.y + 2. + style.size + i as f32 * style.line(), style, column.align, line);
            }
            x += column.width;
        }
        self.y += Self::height_of(wrapped, style);
        self.line(&[(MARGIN, self.y), (x, self.y)], rule, 0.6);
    }

    /// A table from `self.y` down: its head again on every page it runs over, `foot` in bold.
    pub fn table(&mut self, columns: &[Column], head: &[String], rows: &[Vec<String>], foot: &[Vec<String>], size: f32) {
        let plain = Style::new(size);
        let quiet = plain.colour(MUTED);
        let head = self.cells(columns, head, quiet);
        let body = rows.iter().map(|r| (r, plain)).chain(foot.iter().map(|r| (r, plain.bold())));
        for (i, (row, style)) in body.enumerate() {
            let wrapped = self.cells(columns, row, style);
            let height = Self::height_of(&wrapped, style);
            // The head goes with the first row.
            let together = if i == 0 { Self::height_of(&head, quiet) + height } else { height };
            if self.room(together) || i == 0 {
                self.row(columns, &head, quiet, SECOND);
            }
            self.row(columns, &wrapped, style, LINE);
        }
        if rows.is_empty() && foot.is_empty() {
            self.row(columns, &head, quiet, SECOND);
        }
    }

    /// The document, every page with `footer` and its number at the foot.
    pub fn finish(mut self, title: &str, footer: &str) -> std::io::Result<Vec<u8>> {
        let small = Style::new(7.5).colour(MUTED);
        let count = self.pages.len();
        let mut pages = std::mem::take(&mut self.pages);
        for (i, page) in pages.iter_mut().enumerate() {
            let number = format!("{} / {count}", i + 1);
            let y = PAGE_HEIGHT - MARGIN + 6.;
            let right = PAGE_WIDTH - MARGIN - self.width(&number, small);
            for (x, text) in [(MARGIN, footer), (right, number.as_str())] {
                page.push(Op::Text { x, y, style: small, text: text.to_owned() });
            }
        }
        let fonts = [self.faces[0].font.clone(), self.faces[1].font.clone()];
        let mut document = Document::new();
        document.set_metadata(Metadata::new().title(title.to_owned()).creator("Folio".to_owned()));
        for ops in pages {
            let settings = PageSettings::from_wh(PAGE_WIDTH, PAGE_HEIGHT).ok_or_else(|| std::io::Error::other("page size"))?;
            let mut page = document.start_page_with(settings);
            let mut surface = page.surface();
            for op in ops {
                match op {
                    Op::Text { x, y, style, text } => {
                        let Colour(r, g, b) = style.colour;
                        surface.set_stroke(None);
                        surface.set_fill(Some(Fill { paint: rgb::Color::new(r, g, b).into(), ..Fill::default() }));
                        let font = fonts[usize::from(style.bold)].clone();
                        let glyphs = self.faces[usize::from(style.bold)].shape(&text);
                        surface.draw_glyphs(Point::from_xy(x, y), &glyphs, font, &text, style.size, false);
                    }
                    Op::Path { parts, colour: Colour(r, g, b), opacity, stroke } => {
                        let mut path = PathBuilder::new();
                        for part in parts {
                            match part {
                                Part::Move(x, y) => path.move_to(x, y),
                                Part::Line(x, y) => path.line_to(x, y),
                                Part::Curve([a, b, c, d, e, f]) => path.cubic_to(a, b, c, d, e, f),
                                Part::Close => path.close(),
                            }
                        }
                        let Some(path) = path.finish() else { continue };
                        let paint = rgb::Color::new(r, g, b);
                        let opacity = NormalizedF32::new(opacity).unwrap_or(NormalizedF32::ONE);
                        match stroke {
                            Some(width) => {
                                surface.set_fill(None);
                                surface.set_stroke(Some(Stroke { paint: paint.into(), width, opacity, ..Stroke::default() }));
                            }
                            None => {
                                surface.set_stroke(None);
                                surface.set_fill(Some(Fill { paint: paint.into(), opacity, ..Fill::default() }));
                            }
                        }
                        surface.draw_path(&path);
                    }
                }
            }
            surface.finish();
            page.finish();
        }
        document.finish().map_err(|e| std::io::Error::other(format!("PDF: {e:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_too_long_for_a_page_ends_in_an_ellipsis() {
        let pdf = Pdf::new("").unwrap();
        let columns = [Column { width: 60., align: Align::Left }];
        let cells = pdf.cells(&columns, &["word ".repeat(2_000)], Style::new(9.));
        assert_eq!(cells[0].len(), CELL_LINES);
        assert!(cells[0][CELL_LINES - 1].ends_with('…') && pdf.width(&cells[0][CELL_LINES - 1], Style::new(9.)) <= 52.);
    }

    #[test]
    fn long_texts_wrap_and_tables_run_over_pages() {
        let mut pdf = Pdf::new("").unwrap();
        let style = Style::new(10.);
        let lines = pdf.wrap("one two three\nDE89370400440532013000DE89370400440532013000", style, 60.);
        assert!(lines.len() > 3 && lines.iter().all(|l| pdf.width(l, style) <= 60.), "{lines:?}");
        assert_eq!(pdf.wrap("", style, 60.), [""]);
        let columns = [Column { width: 200., align: Align::Left }, Column { width: 100., align: Align::Right }];
        let row = vec!["Bäckerei".to_owned(), "−12,50 €".to_owned()];
        pdf.table(&columns, &row, &vec![row.clone(); 100], std::slice::from_ref(&row), 9.);
        assert!(pdf.page() > 2);
        assert!(pdf.finish("t", "f").unwrap().starts_with(b"%PDF-"));
    }

    #[test]
    fn the_font_has_what_amounts_and_names_are_written_with() {
        let pdf = Pdf::new("").unwrap();
        for c in "AÄÖÜäöüßéèçłø0123456789€$£−–-+.,:%›·()&<>„“…".chars() {
            assert!(pdf.faces.iter().all(|f| f.shape(&c.to_string()).iter().all(|g| g.glyph_id != GlyphId::new(0))), "{c:?}");
        }
    }
}
