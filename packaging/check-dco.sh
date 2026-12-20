#!/bin/sh
# Developer Certificate of Origin (https://developercertificate.org, CONTRIBUTING.md): every
# commit in <base>..<head> carries "Signed-off-by: <author name> <author email>" (`git commit -s`).
# Who is exempt is decided in .github/workflows/dco.yml from the GitHub login: an author name
# in a commit can be set to anything.
# Usage: packaging/check-dco.sh <base> <head>
set -eu
status=0
# Assigned first: `set -e` ignores a failure inside the `for` list, which would pass the check.
commits=$(git rev-list --no-merges "$1..$2")
for c in $commits; do
  name=$(git show -s --format=%an "$c")
  if ! git show -s --format=%B "$c" | grep -Fqx "Signed-off-by: $name <$(git show -s --format=%ae "$c")>"; then
    echo "$(git show -s --format='%h %s' "$c"): missing \"Signed-off-by: $name <$(git show -s --format=%ae "$c")>\"" >&2
    status=1
  fi
done
if [ $status -ne 0 ]; then
  echo "Sign off every commit with \`git commit -s\` (fix existing ones: git rebase --signoff $1)." >&2
fi
exit $status
