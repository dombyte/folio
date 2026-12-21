#!/usr/bin/env bash
# Release notes for a tag, grouped by Conventional Commit type like the goreleaser changelog. A commit lands in the first group (list order) whose pattern matches.
# Usage: packaging/release-notes.sh <tag>   (writes Markdown to stdout)
set -euo pipefail

tag=${1:?usage: release-notes.sh <tag>}
prev=$(git describe --tags --abbrev=0 "$tag^" 2>/dev/null || true)

# title|pattern, in match order; the print order follows below.
groups=(
  'Breaking changes|^\w+(\(.+\))?!:'
  'Dependencies|^\w+\(deps\):'
  'Features|^feat(\(.+\))?:'
  'Bug fixes|^fix(\(.+\))?:'
  'Performance|^perf(\(.+\))?:'
  'Refactoring|^refactor(\(.+\))?:'
  'Documentation|^docs(\(.+\))?:'
  'Maintenance|^(chore|build|ci|test|style)(\(.+\))?:'
  'Other changes|'
)
order=('Breaking changes' Features 'Bug fixes' Performance Refactoring Documentation Dependencies Maintenance 'Other changes')

declare -A lines
while IFS= read -r line; do
  subject=${line#* }
  [[ $subject =~ ^(Revert\ \"|WIP) ]] && continue
  for g in "${groups[@]}"; do
    if grep -qP -- "${g#*|}" <<<"$subject"; then
      lines[${g%%|*}]+="* $line"$'\n'
      break
    fi
  done
done < <(git log --reverse --no-merges --abbrev=7 --format='%h %s' ${prev:+$prev..}"$tag")

if [[ $tag == *-* ]]; then
  printf '> [!WARNING]\n> **This is a pre-release version. Use with caution and report any issues you encounter.**\n\n'
fi
echo '## Changelog'
for title in "${order[@]}"; do
  [[ -n ${lines[$title]:-} ]] && printf '\n### %s\n\n%s' "$title" "${lines[$title]}"
done
if [[ -n $prev ]]; then
  printf '\n**Full changelog**: https://github.com/%s/compare/%s...%s\n' "${GITHUB_REPOSITORY:-dombyte/folio}" "$prev" "$tag"
fi
# License and where the source is, next to the binaries.
printf '\n## License and source code\n\nFolio is licensed under the Apache License, Version 2.0, without any warranty. The source code of this release is attached as `folio-%s-source.tar.gz`; the exact sources of its dependencies are on crates.io as pinned in `Cargo.lock`. `THIRD-PARTY-LICENSES.txt` in every package lists their licenses.\n' "${tag#v}"
