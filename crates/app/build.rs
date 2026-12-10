// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Embeds the app icon in the Windows exe, so Explorer, the Start menu and shortcuts show it.
//! The window icon itself is set at runtime in `main.rs`.
fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/icons/windows/folio.ico");
    // The dependency is only there on a Windows host; release builds run on Windows runners.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        winresource::WindowsResource::new().set_icon("assets/icons/windows/folio.ico").compile()?;
    }
    Ok(())
}
