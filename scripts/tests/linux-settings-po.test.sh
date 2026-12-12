#!/usr/bin/env bash
# Fails if a Linux settings translation file has a string that runs over a line break.
#
# A message whose source text holds a newline must be written in a .po file as escaped
# pieces ("first line\n" then "second line"). Pasted as two raw lines, msgfmt rejects the
# whole file ("end-of-line within string") and the Linux packages fail to build, which is
# only found when the packages are built.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

po_dir=dsa/host/platform/linux/settings/po
status=0
for po in "$po_dir"/*.po "$po_dir"/*.pot; do
    [[ -e "$po" ]] || continue
    # Every line of a .po file is blank, a comment, a keyword line or a quoted piece; a
    # keyword line or a piece always ends with its closing quote.
    bad="$(grep -n -v -E '^$|^#|^(msgctxt|msgid|msgid_plural|msgstr(\[[0-9]+\])?) ".*"\r?$|^".*"\r?$' "$po" || true)"
    if [[ -n "$bad" ]]; then
        echo "error: $po has a string broken over a line; write the newline as \\n in quoted pieces" >&2
        echo "$bad" >&2
        status=1
    fi
done
[[ $status -eq 0 ]] && echo "ok    every Linux settings translation string stays on its own lines"
exit $status
