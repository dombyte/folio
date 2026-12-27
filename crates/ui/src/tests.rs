// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The design rules over `ui/` and the headless UI tests.

use std::path::{Path, PathBuf};

use i_slint_backend_testing::ElementHandle;
use slint::ComponentHandle;

fn ui_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui")
}

fn slint_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(slint_files(&path));
        } else if path.extension().is_some_and(|e| e == "slint") {
            out.push(path);
        }
    }
    out
}

/// Splits a source into its code (comments removed, strings emptied) and its strings.
fn lex(source: &str) -> (String, Vec<(usize, String)>) {
    let (mut code, mut strings) = (String::new(), Vec::new());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('/', Some('/')) => while chars.next_if(|&c| c != '\n').is_some() {},
            ('/', Some('*')) => {
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            ('"', _) => {
                let mut text = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => text.extend([c].into_iter().chain(chars.next())),
                        _ => text.push(c),
                    }
                }
                strings.push((code.len(), text));
                code.push_str("\"\"");
            }
            _ => code.push(c),
        }
    }
    (code, strings)
}

/// What a page must not do: raw colours and sizes, or imports past the design facade.
fn violations(source: &str) -> Vec<String> {
    const COLOURS: [&str; 24] = [
        "black", "white", "red", "green", "blue", "yellow", "orange", "purple", "pink", "gray", "grey", "silver", "cyan", "magenta",
        "lime", "navy", "teal", "maroon", "olive", "aqua", "fuchsia", "brown", "gold", "violet",
    ];
    let (code, strings) = lex(source);
    let mut out = Vec::new();
    for banned in ["#", "rgb(", "rgba(", "hsv(", "hsl(", "hsla(", "oklab(", "oklch(", "Colors."] {
        // `#` opens only colour literals in Slint.
        if code.contains(banned) {
            out.push(format!("raw colour: {banned}"));
        }
    }
    for word in code.split(|c: char| !(c.is_alphanumeric() || "-_.".contains(c))) {
        let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let unit = &word[digits.len()..];
        if ["px", "pt", "rem", "phx", "mm", "cm", "in"].contains(&unit) && digits.parse::<f64>().is_ok_and(|n| n != 0.0) {
            out.push(format!("length literal: {word}"));
        }
        if COLOURS.contains(&word) {
            out.push(format!("named colour: {word}"));
        }
    }
    for statement in code.split(';') {
        if let Some((_, value)) = statement.split_once("font-weight:")
            // Also as one side of a choice.
            && value.split(|c: char| !(c.is_alphanumeric() || "-_.".contains(c))).any(|word| word.parse::<u32>().is_ok())
        {
            out.push(format!("literal font weight: {}", value.trim()));
        }
    }
    for (at, path) in strings {
        let before = code[..at].trim_end();
        let import = before.ends_with("from") || before.ends_with("import");
        // Pages sit one folder deep and may use each other; from outside ui/pages only the facade.
        let page = path.ends_with(".slint")
            && !path.strip_prefix("../").unwrap_or(&path).contains("..")
            && !path.contains("design")
            && !path.contains("std-widgets");
        if import && path != "../../design/index.slint" && !page {
            out.push(format!("import past the facade: {path}"));
        }
    }
    out
}

#[test]
fn pages_use_only_the_design() {
    let pages = ui_dir().join("pages");
    for file in slint_files(&pages) {
        assert_eq!(file.strip_prefix(&pages).unwrap().components().count(), 2, "{}: pages live in a folder", file.display());
        let found = violations(&std::fs::read_to_string(&file).unwrap());
        assert!(found.is_empty(), "{}: {found:#?}", file.display());
    }
}

#[test]
fn design_rules_catch_violations() {
    for bad in [
        "x: 12px;",
        "color: #fff;",
        "color: red;",
        "color: Colors.red;",
        "background: rgb(1, 2, 3);",
        "font-weight: 700;",
        "font-weight: root.on ? 700 : Theme.bold;",
        "color: navy;",
        "color: oklch(0.5, 0.1, 30);",
        r#"import { Button } from "std-widgets.slint";"#,
        r#"import { X } from "../../design/button.slint";"#,
        r#"import { X } from "../../main.slint";"#,
    ] {
        assert!(!violations(bad).is_empty(), "{bad}");
    }
    let good = r##"import { Theme } from "../../design/index.slint"; // 12px red
        import { Main } from "../shell/state.slint";
        width: 0px; height: 50%; text: @tr("#1 in red 12px"); color: Theme.fg;"##;
    assert_eq!(violations(good), Vec::<String>::new());
}

/// The context and msgid of every `@tr` in a source. A context is written out where one English word
/// needs two translations.
fn msgids(source: &str) -> Vec<(String, String)> {
    let (code, strings) = lex(source);
    code.match_indices("@tr(")
        .filter_map(|(at, _)| {
            let mut after = strings.iter().filter(|(s, _)| *s > at);
            let first = after.next()?;
            let context = code[first.0 + 2..].trim_start().starts_with("=>");
            Some(if context { (first.1.clone(), after.next()?.1.clone()) } else { (String::new(), first.1.clone()) })
        })
        .collect()
}

#[test]
fn every_text_has_a_german_translation() {
    let po = std::fs::read_to_string(ui_dir().join("translations/de/LC_MESSAGES/folio-ui.po")).unwrap();
    // Joins wrapped strings; an entry is separated from the next by a blank line.
    let po = po.replace("\"\n\"", "");
    let quoted =
        |entry: &str, key: &str| entry.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(" \"")?.strip_suffix('"')).map(str::to_owned);
    let translated: Vec<(String, String)> = po
        .split("\n\n")
        .filter(|entry| entry.lines().any(|l| l.starts_with("msgstr") && !l.ends_with(" \"\"")))
        .filter_map(|entry| Some((quoted(entry, "msgctxt").unwrap_or_default(), quoted(entry, "msgid")?)))
        .collect();
    for file in slint_files(&ui_dir()) {
        for id in msgids(&std::fs::read_to_string(&file).unwrap()) {
            assert!(translated.contains(&id), "{}: no German text for {id:?}", file.display());
        }
    }
    let found = msgids(r#"@tr("Menu" => "Open") @tr("{n} file" | "{n} files" % 2)"#);
    assert_eq!(found, [("Menu".into(), "Open".into()), (String::new(), "{n} file".into())]);
}

#[test]
fn start_screen_switches_language() {
    i_slint_backend_testing::init_no_event_loop();
    let app = crate::App::new().unwrap();
    app.show().unwrap();
    let shows = |label| ElementHandle::find_by_accessible_label(&app, label).next().is_some();
    slint::select_bundled_translation("de").unwrap();
    assert!(shows("Willkommen bei Folio"));
    slint::select_bundled_translation("en").unwrap();
    assert!(shows("Welcome to Folio"));
}
