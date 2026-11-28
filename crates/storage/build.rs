// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Compiles SQLite's page checksum VFS against the bundled SQLite.

use std::env::{VarError, var};

fn main() -> Result<(), VarError> {
    println!("cargo:rerun-if-changed=c");
    let mut build = cc::Build::new();
    build.files(["c/cksumvfs.c", "c/init.c"]).include(var("DEP_SQLITE3_INCLUDE")?).define("SQLITE_CKSUMVFS_STATIC", None);
    // GNU ld needs the whole archive (SQLite refers back to it); zig cannot parse the macOS form.
    if var("CARGO_CFG_TARGET_OS")? != "macos" {
        build.link_lib_modifier("+whole-archive");
    }
    // Vendored code: its unused-parameter warnings would show in every build.
    build.extra_warnings(false).compile("folio_cksum");
    Ok(())
}
