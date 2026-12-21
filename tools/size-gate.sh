#!/usr/bin/env bash
# size-gate.sh — one file, one concept: a file past 2000 lines is more than one.
#
# The count is production code: the lines before the first `#[cfg(test)]` that owns
# a `mod` (`mod tests {` inline or `mod tests;` external). A test module at the end
# of the file therefore does not pay for the file's size, and nobody has to move
# tests out of a file to fit a number. `wc -l` of the whole file would measure the
# opposite of what the rule wants.
#
#   lines >= 2000    breaks the gate
#   1750..1999       warns: the next change may cross the line
#   exception        a file over 2000 that the owner accepted, listed in the table
#                    below with a ceiling equal to the count of the file today, so
#                    one added line breaks the gate, and every run prints the file
#                    with its ceiling so the debt stays in sight. A ceiling is
#                    lowered when the file shrinks (the gate says when one is
#                    stale); **raising a ceiling needs the owner's authorization**.
#
# It is a step of `tools/quality-check.sh`, so the pre-commit hook and CI apply
# exactly the same one.
#
# Exit 0 = nothing broke (warnings may have been printed); 1 = a file broke.
set -eu

HERE=$(cd "$(dirname "$0")/.." && pwd)
cd "$HERE"

MAX=2000
WARN=1750

# path:ceiling — ceiling = the production lines of the file today; +1 breaks
EXCEPTIONS='
crates/app/src/app.rs:4215
crates/core/src/term.rs:3974
crates/app/src/render.rs:2649
'

# production lines of one file: everything before the first `#[cfg(test)]` that is
# followed by a `mod` at column 0. A lone `#[cfg(test)]` on an item inside the file
# is not a test-module boundary and does not end the count.
count() {
    mark=$(awk '
        prev ~ /^#\[cfg\(test\)\]$/ && $0 ~ /^mod [A-Za-z_][A-Za-z0-9_]*[ ;{]/ {print NR; exit}
        {prev=$0}
    ' "$1")
    if [ -n "$mark" ]; then
        echo $((mark - 2))
    else
        wc -l < "$1" | tr -d ' '
    fi
}

ceiling_of() {
    printf '%s\n' "$EXCEPTIONS" | awk -F: -v f="$1" '$1 == f {print $2; exit}'
}

status=0

for file in $(find crates tools -name '*.rs' | LC_ALL=C sort); do
    n=$(count "$file")
    ceiling=$(ceiling_of "$file")
    if [ -n "$ceiling" ]; then
        if [ "$n" -gt "$ceiling" ]; then
            echo "$file: $n lines, over the ceiling $ceiling" >&2
            status=1
        elif [ "$n" -lt "$ceiling" ]; then
            echo "warning: $file: $n lines, below the ceiling $ceiling — lower the ceiling to $n"
        else
            echo "warning: $file: $n lines (ceiling $ceiling) — over $MAX, needs a seam"
        fi
    elif [ "$n" -ge "$MAX" ]; then
        echo "$file: $n lines, at or over $MAX" >&2
        status=1
    elif [ "$n" -ge "$WARN" ]; then
        echo "warning: $file: $n lines — $((MAX - n)) left before $MAX breaks the gate"
    fi
done

if [ "$status" -ne 0 ]; then
    echo "split the file at a seam (one concept per file); raising an exception's" >&2
    echo "ceiling needs the owner's authorization" >&2
fi
exit "$status"
