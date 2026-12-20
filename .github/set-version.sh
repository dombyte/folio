#!/usr/bin/env bash
# Sets the workspace version from the release tag (vX.Y.Z) and updates Cargo.lock to match,
# so the build can run with --locked. -i.bak keeps it working with the BSD sed on macOS.
set -euo pipefail
sed -i.bak "s/^version = \".*\"/version = \"${GITHUB_REF_NAME#v}\"/" Cargo.toml
cargo update --workspace
