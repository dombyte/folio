#!/usr/bin/env bash
# Writes <dir>/latest.json, the list Folio looks for new versions in, and signs it. The files may be served from
# anywhere: <url> is where they are. Needs jq and minisign, the key in MINISIGN_KEY (the whole key file) and its
# password in MINISIGN_PASSWORD. The notes come from the commit subjects since the last release;
# packaging/notes/<version>.<en|de>.txt replaces them for that language.
# Usage: packaging/update-list.sh <version> <dir> <url>
set -euo pipefail
version=${1:?} dir=${2:?} url=${3:?}
root=$(cd "$(dirname "$0")/.." && pwd)
keys=$root/crates/online/update-keys.txt

# What a user can notice: features, fixes and speed, without the work on releases, dependencies and docs.
from_commits() {
  local tag=v$version previous
  git -C "$root" rev-parse -q --verify "$tag^{commit}" >/dev/null || tag=HEAD
  previous=$(git -C "$root" describe --tags --abbrev=0 --exclude '*-*' "$tag^" 2>/dev/null || true)
  git -C "$root" log --reverse --no-merges --format=%s ${previous:+"$previous.."}"$tag" |
    sed -nE '/^[a-z]+\((ci|release|deps|docs)\)/d; s/^(feat|fix|perf)(\([a-z]+\))?!?: (.*)/• \u\3/p'
}
written() { [[ -s $root/packaging/notes/$version.$1.txt ]] && cat "$root/packaging/notes/$version.$1.txt"; }
en=$(written en || from_commits)
en=${en:-Small fixes and improvements.}
# Commit subjects are English; without a German file Folio shows the English notes.
de=$(written de || true)

files='{}'
add() { # <kind> <file name>
  [[ -f $dir/$2 ]] || { echo "missing $dir/$2" >&2; exit 1; }
  local sum
  sum=$(sha256sum "$dir/$2")
  files=$(jq --arg kind "$1" --arg url "$url/$2" --arg sha "${sum%% *}" --argjson size "$(wc -c <"$dir/$2")" \
    '.[$kind] = {url: $url, size: $size, sha256: $sha}' <<<"$files")
}
add linux-x86_64 "Folio-$version-x86_64.AppImage"
add linux-aarch64 "Folio-$version-aarch64.AppImage"
add windows-x86_64 "folio_${version}_x64-setup.exe"
add windows-aarch64 "folio_${version}_arm64-setup.exe"
add macos "Folio-$version-macos-universal.app.tar.gz"
# For a copy that cannot replace itself: opened for the user to drag across.
add macos-dmg "Folio-$version-macos-universal.dmg"

jq -n --arg version "$version" --argjson files "$files" \
  --arg en "$en" --arg de "$de" \
  '{format: 1, version: $version, notes: ({en: $en, de: $de} | with_entries(select(.value != ""))), files: $files}' \
  >"$dir/latest.json"

key=$(mktemp)
trap 'rm -f "$key"' EXIT
printf '%s\n' "${MINISIGN_KEY:?}" >"$key"
printf '%s\n' "${MINISIGN_PASSWORD:?}" | minisign -S -s "$key" -m "$dir/latest.json" -x "$dir/latest.json.minisig" -t "Folio $version"
# A list the app cannot verify would cut every installed copy off: check it with the keys built into the app.
verified=
while read -r public || [[ -n $public ]]; do
  [[ -z $public || $public == \#* ]] && continue
  if minisign -V -P "$public" -m "$dir/latest.json" -x "$dir/latest.json.minisig" >/dev/null 2>&1; then verified=1; fi
done <"$keys"
[[ -n $verified ]] || { echo "latest.json is not signed by a key in $keys" >&2; exit 1; }
