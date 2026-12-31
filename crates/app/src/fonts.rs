// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The fonts to choose from: the one that comes with Folio and those of the system.

use fontique::{Attributes, Blob, Collection, FontStyle, FontWeight, FontWidth, QueryFamily, QueryStatus, SourceCache};
use harfrust::{FontRef, Variation};

/// The font that comes with Folio, used wherever no other one is chosen or the chosen one cannot be used.
pub const DEFAULT: &str = "Plus Jakarta Sans";
const REGULAR: &[u8] = include_bytes!("../../../ui/assets/fonts/PlusJakartaSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../../ui/assets/fonts/PlusJakartaSans-Bold.ttf");
/// What a font must have to be offered: without these neither a label nor an amount can be read.
const NEEDED: &str = "Aaz09€−";

/// One weight of a font: its file, the face in it and, of a variable font, the weight set.
pub struct FaceData {
    pub data: Blob<u8>,
    pub index: u32,
    pub variations: Vec<Variation>,
}

impl FaceData {
    fn built_in(bytes: &'static [u8]) -> Self {
        Self { data: Blob::new(std::sync::Arc::new(bytes)), index: 0, variations: Vec::new() }
    }

    fn readable(&self) -> bool {
        let Ok(font) = FontRef::from_index(self.data.data(), self.index) else { return false };
        let shaper = harfrust::ShaperData::new(&font);
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.push_str(NEEDED);
        buffer.guess_segment_properties();
        let shaped = shaper.shaper(&font).build().shape(buffer, harfrust::ShapeOptions::new());
        // Glyph 0 is the empty box of a missing character.
        shaped.glyph_infos().iter().all(|g| g.glyph_id != 0)
    }
}

fn face(collection: &mut Collection, cache: &mut SourceCache, family: &str, weight: f32) -> Option<FaceData> {
    let mut query = collection.query(cache);
    query.set_families([QueryFamily::Named(family)]);
    query.set_attributes(Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(weight)));
    let mut found = None;
    query.matches_with(|f| {
        let variations = f.synthesis.variation_settings().iter();
        let variations = variations.map(|(tag, value)| Variation { tag: harfrust::Tag::new(&tag.to_be_bytes()), value: *value });
        found = Some(FaceData { data: f.blob.clone(), index: f.index, variations: variations.collect() });
        QueryStatus::Stop
    });
    found
}

/// Regular and bold of `family`; of the default font for an empty name or a family that cannot be used.
pub fn faces(family: &str) -> [FaceData; 2] {
    let default = || [FaceData::built_in(REGULAR), FaceData::built_in(BOLD)];
    if family.is_empty() || family == DEFAULT {
        return default();
    }
    let mut collection = Collection::new(Default::default());
    let mut cache = SourceCache::default();
    let mut of = |weight| face(&mut collection, &mut cache, family, weight).filter(FaceData::readable);
    match (of(400.), of(700.)) {
        (Some(regular), Some(bold)) => [regular, bold],
        _ => default(),
    }
}

/// `family` if the app can be drawn in it, else the default font.
pub fn usable(family: &str) -> &str {
    let [regular, _] = faces(family);
    if family.is_empty() || regular.data.data() == REGULAR { DEFAULT } else { family }
}

/// The system's families that can be read, by name. The default font is not among them.
pub fn installed() -> Vec<String> {
    let mut collection = Collection::new(Default::default());
    let mut cache = SourceCache::default();
    // macOS hides its own under names starting with a dot.
    let names = collection.family_names().filter(|n| !n.starts_with('.') && *n != DEFAULT).map(str::to_owned);
    let mut names: Vec<String> = names.collect();
    names.retain(|n| face(&mut collection, &mut cache, n, 400.).is_some_and(|f| f.readable()));
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_that_is_not_there_gives_the_default() {
        for family in ["", DEFAULT, "No Such Family 4711"] {
            let [regular, bold] = faces(family);
            assert_eq!((regular.data.data(), bold.data.data()), (REGULAR, BOLD), "{family}");
            assert!(regular.readable() && bold.readable());
            assert_eq!(usable(family), DEFAULT);
        }
    }

    #[test]
    fn what_is_offered_can_be_read() {
        for family in installed() {
            let mut pdf = crate::pdf::Pdf::new(&family).unwrap();
            pdf.paragraph("Ärger −1,00 €", crate::pdf::Style::new(9.).bold());
            assert!(pdf.finish("title", "foot").unwrap().starts_with(b"%PDF-"), "{family}");
        }
    }
}
