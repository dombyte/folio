#!/bin/sh
# `make release`: every package that one x86_64 Linux machine can make, in a container, into dist/:
# Linux tar.gz, deb, rpm and AppImage and the Windows installer, each for x86_64 and aarch64, the
# source archive and SHA256SUMS. Published releases come from release.yml: it also builds the macOS
# dmg (needs Apple's SDK), and Windows with MSVC instead of the GNU toolchains used here.
# The app shows dev-<commit>; packages need a number in front, so they are 0.0.0-dev-<commit>.
# Usage: packaging/release.sh <commit>
set -eu
cd "$(dirname "$0")/.."
commit=$1
version=0.0.0-dev-$commit

if [ "${2:-}" != inside ]; then
  engine=${CONTAINER:-podman}
  "$engine" build -t folio-release packaging/cross
  rm -rf dist
  mkdir dist
  # label=disable: the checkout is mounted as it is, without relabelling it for SELinux. target/ is a
  # volume of its own, so the host's builds stay. A test build may set the two profile variables.
  "$engine" run --rm --security-opt label=disable -v "$PWD":/w -w /w \
    -v folio-release-registry:/usr/local/cargo/registry -v folio-release-target:/w/target \
    -e CARGO_PROFILE_RELEASE_LTO -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS -e "FOLIO_VERSION=dev-$commit" \
    folio-release packaging/release.sh "$commit" inside
  [ -z "$(git status --porcelain)" ] || echo "note: the source archive holds the last commit, not your changes" >&2
  git archive --format=tar.gz --prefix="folio-$version/" -o "dist/folio-$version-source.tar.gz" HEAD
  (cd dist && sha256sum -- * > SHA256SUMS)
  ls -l dist
  exit
fi

packaging/licenses.sh
for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
  cargo build --release --locked -p folio --target "$target"
  # linux.sh and nfpm.yaml package target/release/folio.
  mkdir -p target/release
  cp "target/$target/release/folio" target/release/
  TARGET_ARCH=${target%%-*} packaging/linux.sh "$version"
done

windows() { # cargo command, target, installer architecture
  cargo "$1" --release --locked -p folio --target "$2"
  cargo packager --release --target "$2" -f nsis --binaries-dir "/w/target/$2/release" -o /w/dist
  # The installer takes its version from Cargo.toml; only the file name can name the commit.
  mv /w/dist/folio_*_"$3"-setup.exe "/w/dist/folio_${version}_$3-setup.exe"
}
windows build x86_64-pc-windows-gnu x64
export WINDRES=aarch64-w64-mingw32-windres
windows zigbuild aarch64-pc-windows-gnullvm arm64
