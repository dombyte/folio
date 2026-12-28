#!/bin/sh
# Third-party notices (MIT/BSD/Apache/OFL attribution, MPL-2.0 source location) into
# crates/app/assets/licenses.txt: compiled into the app (Settings > About) and turned into
# THIRD-PARTY-LICENSES.txt for every package by packaging/notices.sh.
# Not committed: CI and the release builds generate it, locally `make licenses` (release builds need it).
# Needs cargo-about, in the version CI pins:
# `cargo install cargo-about --version 0.9.3 --locked --features cli`.
set -eu
cd "$(dirname "$0")/.."
out=crates/app/assets/licenses.txt
# Built beside it and moved at the end: a failed run must not leave a partial list for a build to embed.
tmp=$out.tmp
cargo about generate --locked --workspace --fail -c about.toml packaging/licenses/app.hbs -o "$tmp"
# Notices the crate graph does not show: the vendored font, Slint's license,
# and the objc2 repository's notice (its published crates carry none).
slint=$(cargo metadata --locked --format-version 1 | sed 's|\\\\|/|g' | sed -n 's/.*"manifest_path":"\([^"]*\/slint-[0-9][^"\/]*\)\/Cargo.toml".*/\1/p' | head -n 1)
{
  printf '@@license OFL-1.1\tSIL Open Font License 1.1\n@@crate Plus Jakarta Sans 2.071\thttps://github.com/tokotype/PlusJakartaSans\n@@text\n'
  cat ui/assets/fonts/PlusJakartaSans-LICENSE.txt
  # Slint's own license, which cargo-about cannot read from its crates.
  printf '\n@@license LicenseRef-Slint-Royalty-free-2.0\tSlint Royalty-free License 2.0\n@@crate slint %s\thttps://github.com/slint-ui/slint\n@@text\n' "${slint##*slint-}"
  cat "$slint/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md"
  # taffy and rspolib (Slint) publish no license file either.
  printf '\n@@license MIT\tMIT License\n@@crate taffy repository\thttps://github.com/DioxusLabs/taffy\n@@text\n'
  cat packaging/licenses/taffy-LICENSE.txt
  printf '\n@@license MIT\tMIT License\n@@crate rspolib repository\thttps://github.com/mondeja/rspolib\n@@text\n'
  cat packaging/licenses/rspolib-LICENSE.txt
  printf '\n@@license MIT\tMIT License\n@@crate objc2 repository (objc2, block2, objc-sys)\thttps://github.com/madsmtm/objc2\n@@text\n'
  cat packaging/licenses/objc2-LICENSE-MIT.txt
} >> "$tmp"
# Some license texts come with CRLF; git stores LF (.gitattributes), so the check compares that.
tr -d '\r' < "$tmp" > "$tmp.lf"
mv "$tmp.lf" "$out"
rm "$tmp"
