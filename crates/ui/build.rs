// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Compiles the UI in `ui/` with its translations bundled.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Texts are translated by message alone, without a per-component context.
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("../../ui/translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        // Element metadata for the headless tests and the MCP server; left out of release builds.
        .with_debug_info(std::env::var("PROFILE").is_ok_and(|p| p == "debug"));
    slint_build::compile_with_config("../../ui/main.slint", config)?;
    Ok(())
}
