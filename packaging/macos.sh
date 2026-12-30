#!/bin/sh
# Builds dist/Folio-<version>-macos-universal.dmg (and the .app.tar.gz for updates) from the two release binaries.
# Ad-hoc signed (no Apple developer account), not notarized: users allow it once under
# System Settings > Privacy & Security.
# Usage: packaging/macos.sh <version>
set -eu
version=$1
work=$(mktemp -d)
app=$work/Folio.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist
lipo -create -output "$app/Contents/MacOS/folio" \
  target/aarch64-apple-darwin/release/folio target/x86_64-apple-darwin/release/folio
cp crates/app/assets/icons/macos/folio.icns "$app/Contents/Resources/"
cp LICENSE NOTICE "$app/Contents/Resources/"
packaging/notices.sh "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Folio</string>
  <key>CFBundleDisplayName</key><string>Folio</string>
  <key>CFBundleIdentifier</key><string>io.github.dombyte.folio</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleExecutable</key><string>folio</string>
  <key>CFBundleIconFile</key><string>folio.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>© 2026 dombyte. Apache License 2.0.</string>
</dict>
</plist>
PLIST
codesign --force --deep -s - "$app"
# What the updater in the app unpacks; without ._ files of macOS metadata.
COPYFILE_DISABLE=1 tar -czf "dist/Folio-$version-macos-universal.app.tar.gz" -C "$work" Folio.app
ln -s /Applications "$work/Applications"
cp LICENSE NOTICE "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt" "$work/"
# hdiutil's own size estimate can be too small ("No space left on device"); UDZO drops the spare.
size=$(($(du -sm "$work" | cut -f1) + 50))
hdiutil create -volname Folio -srcfolder "$work" -size "${size}m" -format UDZO "dist/Folio-$version-macos-universal.dmg"
rm -rf "$work"
