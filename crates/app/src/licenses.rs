// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Third-party notices (Drittanbieter-Lizenzen) shown in Settings > About. The text comes from
//! `assets/licenses.txt`, written by `packaging/licenses.sh` (cargo-about plus the vendored font
//! and notices the crate graph misses; not committed, and empty in a debug build without it), and is compiled in so a copied binary still carries every notice. The same file
//! becomes `THIRD-PARTY-LICENSES.txt` in every package (`packaging/notices.sh`).

use std::sync::LazyLock;

/// The generated file: `@@license <spdx id>\t<name>`, `@@crate <name> <version>\t<source>`
/// lines, then `@@text` and the notice up to the next `@@license`.
const SOURCE: &str = include_str!(concat!(env!("OUT_DIR"), "/licenses.txt"));

/// Folio's own license, shown above the third-party notices.
pub const FOLIO: &str = include_str!("../../../LICENSE");

/// A component as "name version" and where its source code is.
pub struct Component {
    pub name: &'static str,
    pub source: &'static str,
}

/// One license text and the components it covers (MIT texts differ by their copyright line).
pub struct Notice {
    pub components: Vec<Component>,
    pub text: &'static str,
}

/// Every notice under one SPDX license.
pub struct License {
    pub id: &'static str,
    pub name: &'static str,
    pub notices: Vec<Notice>,
}

impl License {
    /// Number of components under this license.
    pub fn components(&self) -> usize {
        self.notices.iter().map(|n| n.components.len()).sum()
    }
}

/// The licenses, most used first.
pub fn all() -> &'static [License] {
    static ALL: LazyLock<Vec<License>> = LazyLock::new(|| parse(SOURCE));
    &ALL
}

/// A component with every license it comes under.
pub struct Listed {
    pub name: &'static str,
    pub version: &'static str,
    pub under: Vec<(&'static License, &'static Notice, &'static str)>,
}

/// Every component once, by name; one under two licenses (MIT and Apache-2.0) names both.
pub fn components() -> &'static [Listed] {
    static LISTED: LazyLock<Vec<Listed>> = LazyLock::new(|| {
        let mut found: std::collections::BTreeMap<(String, &str), Listed> = std::collections::BTreeMap::new();
        for license in all() {
            for notice in &license.notices {
                for c in &notice.components {
                    let (name, version) = match c.name.rsplit_once(' ') {
                        Some((name, version)) if version.starts_with(|v: char| v.is_ascii_digit()) => (name, version),
                        _ => (c.name, ""),
                    };
                    let entry = found.entry((name.to_lowercase(), c.name)).or_insert(Listed { name, version, under: Vec::new() });
                    entry.under.push((license, notice, c.source));
                }
            }
        }
        found.into_values().collect()
    });
    &LISTED
}

fn parse(source: &'static str) -> Vec<License> {
    let mut licenses: Vec<License> = Vec::new();
    for block in source.split("@@license ").skip(1) {
        let (head, rest) = block.split_once('\n').unwrap_or((block, ""));
        let (id, name) = head.split_once('\t').unwrap_or((head, head));
        let (list, text) = rest.split_once("@@text\n").unwrap_or((rest, ""));
        let components = list
            .lines()
            .filter_map(|l| l.strip_prefix("@@crate "))
            .map(|l| {
                let (name, source) = l.split_once('\t').unwrap_or((l, ""));
                Component { name, source }
            })
            .collect();
        let notice = Notice { components, text: text.trim_end() };
        match licenses.iter_mut().find(|l| l.id == id) {
            Some(license) => license.notices.push(notice),
            None => licenses.push(License { id, name, notices: vec![notice] }),
        }
    }
    licenses.sort_by_key(|l| std::cmp::Reverse(l.components()));
    licenses
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_are_grouped_by_license() {
        let parsed = parse(concat!(
            "@@license MIT\tMIT License\n@@crate a 1.0\thttps://a\n@@crate b 2.0\thttps://b\n@@text\nA\n\n",
            "@@license Zlib\tzlib License\n@@crate z 1.0\thttps://z\n@@text\nZ\n",
            "@@license MIT\tMIT License\n@@crate c 3.0\thttps://c\n@@text\nC\n",
        ));
        assert_eq!(parsed.len(), 2);
        assert_eq!((parsed[0].id, parsed[0].components(), parsed[0].notices[0].text), ("MIT", 3, "A"));
        let c = &parsed[0].notices[1].components[0];
        assert_eq!((c.name, c.source), ("c 3.0", "https://c"));
    }

    #[test]
    fn every_component_is_listed_once_with_its_licenses() {
        assert!(!SOURCE.is_empty(), "no license notices: run `make licenses`");
        let listed = super::components();
        let slint = listed.iter().find(|c| c.name == "slint").unwrap();
        assert!(slint.version.starts_with(|v: char| v.is_ascii_digit()) && !slint.under.is_empty());
        assert!(listed.windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase()));
        let notices: usize = all().iter().flat_map(|l| &l.notices).map(|n| n.components.len()).sum();
        assert_eq!(listed.iter().map(|c| c.under.len()).sum::<usize>(), notices);
    }

    #[test]
    fn the_shipped_file_covers_the_vendored_sources() {
        assert!(!SOURCE.is_empty(), "no license notices: run `make licenses`");
        let components: Vec<&Component> = all().iter().flat_map(|l| &l.notices).flat_map(|n| &n.components).collect();
        for needle in ["Plus Jakarta Sans ", "slint ", "taffy repository", "rspolib repository", "objc2 repository ", "rusqlite "] {
            assert!(components.iter().any(|c| c.name.starts_with(needle)), "{needle}");
        }
        // The notices name where every component's source is (MPL-2.0 needs it).
        assert!(components.iter().all(|c| c.source.starts_with("http")));
        assert!(all().iter().all(|l| l.notices.iter().all(|n| !n.text.is_empty())));
        assert!(all().iter().flat_map(|l| &l.notices).any(|n| n.text.contains("Mads Marquart")));
        // A blank SPDX template means a copyright line got lost: add a clarification in
        // about.toml. These crates are published without one; `packaging/licenses.sh` adds their notices.
        let unnamed = ["block2 ", "dispatch ", "objc-sys ", "objc2", "rspolib ", "taffy "];
        for n in all().iter().flat_map(|l| &l.notices).filter(|n| n.text.contains("<year>")) {
            for c in &n.components {
                assert!(unnamed.iter().any(|u| c.name.starts_with(u)), "blank license template: {}", c.name);
            }
        }
    }
}
