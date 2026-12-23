#!/bin/sh
# Fetches crates/storage/c/cksumvfs.c for the SQLite that libsqlite3-sys bundles (`make cksumvfs`),
# after an update of rusqlite and libsqlite3-sys. Read the diff: the code handles every page.
set -eu
cd "$(dirname "$0")/.."
sys=$(cargo metadata --locked --format-version 1 | sed -n 's/.*"manifest_path":"\([^"]*libsqlite3-sys-[^"]*\)\/Cargo.toml".*/\1/p' | head -n 1)
version=$(sed -n 's/^#define SQLITE_VERSION  *"\([0-9.]*\)".*/\1/p' "$sys/sqlite3/sqlite3.h")
# SQLite's official GitHub mirror: sqlite.org answers scripts with a bot check.
url="https://raw.githubusercontent.com/sqlite/sqlite/version-$version/ext/misc/cksumvfs.c"
new=$(mktemp)
trap 'rm -f "$new"' EXIT
printf '/* Vendored from SQLite version-%s, %s, unchanged below this line. Public domain. */\n' "$version" "$url" > "$new"
curl -fsSL "$url" >> "$new"
# An error page must not replace the source.
grep -q '^int sqlite3_register_cksumvfs' "$new"
cp "$new" crates/storage/c/cksumvfs.c
echo "cksumvfs.c is from SQLite $version"
