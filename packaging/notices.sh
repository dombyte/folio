#!/bin/sh
# Writes the plain-text notices that ship beside the binary in every package, from the
# generated crates/app/assets/licenses.txt (packaging/licenses.sh). POSIX sh and awk (macOS too).
# Usage: packaging/notices.sh <output file>
set -eu
out=$1
src=$(dirname "$0")/../crates/app/assets/licenses.txt
mkdir -p "$(dirname "$out")"
awk -F '\t' '
  BEGIN {
    rule = "================================================================================"
    print "Folio is licensed under the Apache License, Version 2.0 (LICENSE, NOTICE). It contains the"
    print "following third-party components, each under its own license below. The source code of"
    print "every component is available at the address given after its name; the exact source of"
    print "every Rust crate in the version listed is on https://crates.io/crates/<name>/<version>,"
    print "as pinned in Cargo.lock. Folio'\''s own source code is published with every release"
    print "(folio-<version>-source.tar.gz)."
  }
  /^@@license / { sub(/^@@license [^\t]*\t/, ""); print ""; print rule; print $0; print rule; next }
  /^@@crate / { sub(/^@@crate /, "", $1); print "  * " $1 "  " $2; next }
  /^@@text$/ { print ""; next }
  { print }
' "$src" > "$out"
