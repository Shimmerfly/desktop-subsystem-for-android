#!/usr/bin/env bash
# Fails if a message in the host's source carries a run of spaces between two words.
#
# A long message split over two source lines and joined again keeps the second line's
# indentation inside the string, and the user sees a wide gap in the middle of a sentence
# ("could not talk                  to it"). Log lines and fixtures that align columns on
# purpose are in tests, which this check leaves out.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

# Six or more spaces between a word and the next one, inside a double-quoted string, in
# the host's and the guest's source (not their tests).
hits="$(git grep -n -I -E '"[^"]*[A-Za-z0-9,.;:)`'"'"']      +[A-Za-z`(]' -- \
    'dsa/*.rs' 'dsa/*.kt' 'dsa/*.java' 'dsa/*.cs' 'dsa/*.swift' 'dsa/*.cpp' 'dsa/*.h' \
    ':!dsa/**/tests/**' ':!dsa/**/test/**' ':!dsa/**/Tests/**' ':!dsa/**/*.Tests/**' \
    ':!dsa/**/tests.rs' || true)"

if [[ -n "$hits" ]]; then
    echo "error: a message has a run of spaces between two words (a joined line kept its indentation)" >&2
    echo "$hits" >&2
    exit 1
fi
echo "ok    no gaps in messages"
