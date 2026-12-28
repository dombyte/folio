// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Hands the license notices to `licenses.rs`, and embeds the app icon in the Windows exe, so Explorer,
//! the Start menu and shortcuts show it. The window icon itself is set at runtime in `main.rs`.
use std::{env, fs, io, path::PathBuf};

/// Copies the generated notices into `OUT_DIR`. A release build must have them; a debug build may go without.
fn notices() -> io::Result<()> {
    // The folder, not the file: cargo takes a missing file as changed and would rebuild the app every time.
    println!("cargo:rerun-if-changed=assets");
    let notices = match fs::read_to_string("assets/licenses.txt") {
        Err(e) if e.kind() == io::ErrorKind::NotFound && env::var("PROFILE").is_ok_and(|p| p != "release") => String::new(),
        read => read.map_err(|e| io::Error::new(e.kind(), format!("assets/licenses.txt: {e}; run `make licenses`")))?,
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?).join("licenses.txt");
    // Written only when it changed, or cargo would rebuild the app every time.
    if fs::read_to_string(&out).ok().as_deref() != Some(notices.as_str()) {
        fs::write(out, notices)?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    notices()?;
    println!("cargo:rerun-if-changed=assets/icons/windows/folio.ico");
    // By target, not host: `make release` builds the Windows exe on Linux.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        winresource::WindowsResource::new().set_icon("assets/icons/windows/folio.ico").compile()?;
    }
    Ok(())
}
