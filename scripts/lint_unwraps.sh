#!/usr/bin/env bash
# Unwrap-count ratchet.
#
# The panic-containment design (`catch_unwind` per request/job worker) only
# works if panics actually unwind — but every `.unwrap()` reachable from user
# Soli code, templates, or network input is a potential process-killer found
# by fuzzing or production traffic. This gate does NOT demand a big-bang fix:
# it freezes today's counts per exposed module and fails when any grows.
# Fixing existing ones lowers the bar permanently.
#
# Usage: scripts/lint_unwraps.sh [--update-baseline]
set -euo pipefail
cd "$(dirname "$0")/.."

BASELINE="scripts/unwrap_baseline.txt"

# Modules whose inputs are untrusted (user code, templates, network).
# Format: path|why it matters
WATCHED="
src/template|template engine renders app-controlled data
crates/soli-template-parser/src|template parser sees every view's source
crates/soli-syntax/src/lexer|lexer sees raw source from users
crates/soli-syntax/src/parser|parser sees raw source from users
crates/soli-core/src/interpreter/value_json.rs|JSON parsing of network bodies
crates/soli-core/src/interpreter/value_stringify.rs|serialization of runtime values
yaml/src|YAML parser behind Yaml.parse and locale files
crates/soli-xml/src|XML core behind Xml.parse, SOAP.parse and the c14n trio (network bodies)
src/interpreter/builtins/xml/mod.rs|XML binding: registration of Xml, XmlNode, XmlDocument
src/interpreter/builtins/xml/value.rs|XML binding: node handles and the engine hooks
src/interpreter/builtins/xml/node.rs|XML binding: Xml.parse and the node methods (network bodies)
src/interpreter/builtins/xml/block.rs|XML binding: the block builder the engines run
src/interpreter/builtins/xml/reader.rs|XML binding: Xml.each / Xml.reader streaming from files
src/interpreter/builtins/xml/query.rs|XML binding: find / find_all / xpath / at_xpath (untrusted expressions)
"

# `self.expect(&TokenKind::X)` is the parser's own token check: it returns a
# `ParseResult`, never panics, and is not counted.
NOT_A_PANIC='self\.expect\(&TokenKind'

# A watched path that moved (the 2026-11 workspace split moved most of them
# under crates/) would count 0 and pass forever: refuse to run instead.
missing=0
while IFS='|' read -r path _why; do
    [ -n "$path" ] || continue
    if [ ! -e "$path" ]; then
        echo "lint_unwraps: watched path '$path' does not exist — update WATCHED" >&2
        missing=1
    fi
done <<EOF
$WATCHED
EOF
[ "$missing" -eq 0 ] || exit 2

count() {
    local path="$1"
    if [ -d "$path" ]; then
        # No match is exit 1, which `pipefail` would turn into an abort.
        { grep -rE '\.(unwrap|expect)\(' "$path" --include='*.rs' || true; } \
            | { grep -vE "$NOT_A_PANIC" || true; } | wc -l | tr -d ' '
    else
        { grep -E '\.(unwrap|expect)\(' "$path" || true; } \
            | { grep -vE "$NOT_A_PANIC" || true; } | wc -l | tr -d ' '
    fi
}

if [ "${1:-}" = "--update-baseline" ]; then
    printf '%s\n' "$WATCHED" | while IFS='|' read -r path _why; do
        [ -n "$path" ] || continue
        echo "$path $(count "$path")"
    done | sort > "$BASELINE"
    echo "baseline updated:"
    cat "$BASELINE"
    exit 0
fi

if [ ! -f "$BASELINE" ]; then
    echo "missing $BASELINE — run scripts/lint_unwraps.sh --update-baseline" >&2
    exit 2
fi

status=0
while IFS='|' read -r path _why; do
    [ -n "$path" ] || continue
    baseline=$(awk -v p="$path" '$1 == p { print $2 }' "$BASELINE")
    if [ -z "$baseline" ]; then
        baseline=0
    fi
    current=$(count "$path")
    if [ "$current" -gt "$baseline" ]; then
        echo "FAIL $path: $current unwrap/expect calls (baseline $baseline)" >&2
        echo "     $_why" >&2
        echo "     Fix the new call(s), or lower the baseline via --update-baseline if a fix landed." >&2
        status=1
    elif [ "$current" -lt "$baseline" ]; then
        echo "OK   $path: $current < baseline $baseline — run with --update-baseline to lock in the win"
    else
        echo "OK   $path: $current == baseline $baseline"
    fi
done <<EOF
$WATCHED
EOF

exit $status
