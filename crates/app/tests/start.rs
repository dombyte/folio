// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! The built program where no window can open.

#![cfg(target_os = "linux")]

#[test]
fn without_a_display_it_tries_the_software_renderer_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let coverage = std::env::var_os("LLVM_PROFILE_FILE").map(|v| ("LLVM_PROFILE_FILE", v));
    // No display and none of the user's folders.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_folio"))
        .env_clear()
        .envs(["FOLIO_CONFIG", "XDG_RUNTIME_DIR", "TMPDIR", "HOME"].map(|key| (key, dir.path())))
        .envs(coverage)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(said.lines().filter(|l| l.starts_with("folio: ")).count(), 2, "{said}");
}
