#!/bin/sh
# Builds dist/Folio-<version>-<arch>.AppImage from target/release/folio.
# Usage: packaging/appimage.sh <version> <x86_64|aarch64>
set -eu
version=$1 arch=$2
icons=crates/app/assets/icons/linux
work=$(mktemp -d)
app=$work/Folio.AppDir
mkdir -p "$app/usr/bin" "$app/usr/share/icons" "$app/usr/share/doc/folio" dist
cp target/release/folio "$app/usr/bin/"
"$(dirname "$0")/notices.sh" "$app/usr/share/doc/folio/THIRD-PARTY-LICENSES.txt"
cp LICENSE NOTICE "$app/usr/share/doc/folio/"
cp "$icons/folio.desktop" "$app/"
cp "$icons/hicolor/256x256/apps/folio.png" "$app/"
cp -r "$icons/hicolor" "$app/usr/share/icons/"
ln -s usr/bin/folio "$app/AppRun"
# The tool runs here, the runtime goes into the package: they differ in a cross build.
host=$(uname -m)
# renovate: datasource=github-releases depName=AppImage/appimagetool
APPIMAGETOOL_VERSION=1.9.1
curl -fsSL -o "$work/appimagetool" "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-$host.AppImage"
# The runtime is what every AppImage starts with; without --runtime-file the tool fetches a moving one.
# renovate: datasource=github-releases depName=AppImage/type2-runtime
RUNTIME_VERSION=20251108
curl -fsSL -o "$work/runtime" "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_VERSION/runtime-$arch"
# A new version needs the new checksums here.
case $host in
  x86_64) tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 ;;
  aarch64) tool_sha=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 ;;
  *) echo "no checksum for $host" >&2; exit 1 ;;
esac
case $arch in
  x86_64) runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  aarch64) runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  *) echo "no checksum for $arch" >&2; exit 1 ;;
esac
printf '%s  %s\n%s  %s\n' "$tool_sha" "$work/appimagetool" "$runtime_sha" "$work/runtime" | sha256sum -c
chmod +x "$work/appimagetool"
# Extract-and-run: CI runners have no FUSE.
ARCH=$arch APPIMAGE_EXTRACT_AND_RUN=1 "$work/appimagetool" --runtime-file "$work/runtime" --no-appstream "$app" "dist/Folio-$version-$arch.AppImage"
rm -rf "$work"
