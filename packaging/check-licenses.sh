#!/bin/sh
# License check cargo-deny cannot express (run by CI and `make licenses`): every Rust source file
# carries the SPDX header of Folio's license (Apache-2.0).
set -eu
cd "$(dirname "$0")/.."
missing=$(git ls-files '*.rs' | xargs grep -L 'SPDX-License-Identifier: Apache-2.0' || true)
if [ -n "$missing" ]; then
  echo "missing SPDX header (// SPDX-License-Identifier: Apache-2.0):" >&2
  echo "$missing" >&2
  exit 1
fi
