#!/bin/sh
# Linux packages from target/release/folio into dist/: tar.gz, deb, rpm, AppImage.
# Used by `make release` and the release workflow. Needs nfpm (or NFPM=/path/to/nfpm).
# Usage: packaging/linux.sh <version>
set -eu
version=$1
# release.sh cross-builds and names the other architecture.
arch=${TARGET_ARCH:-$(uname -m)}
case $arch in
  x86_64) deb=amd64 ;;
  aarch64) deb=arm64 ;;
  *) echo "unsupported architecture: $arch" >&2; exit 1 ;;
esac
mkdir -p dist
# Every package carries LICENSE and the third-party notices beside the binary.
"$(dirname "$0")/notices.sh" target/THIRD-PARTY-LICENSES.txt
tar -czf "dist/folio-$version-linux-$arch.tar.gz" -C target/release folio -C ../.. LICENSE NOTICE -C target THIRD-PARTY-LICENSES.txt
for f in deb rpm; do VERSION=$version ARCH=$deb "${NFPM:-nfpm}" pkg -f packaging/nfpm.yaml -p $f -t dist/; done
"$(dirname "$0")/appimage.sh" "$version" "$arch"
