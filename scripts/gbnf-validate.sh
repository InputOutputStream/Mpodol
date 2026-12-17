#!/bin/sh
# P0-2: validate every grammar this crate can emit against llama.cpp's OWN
# grammar parser, not against our unit tests.
#
# Why this exists: three separate times now, a green test suite coexisted with a
# defect in the shipped artifact (unanchored argv0, IPv6 host splitting, leading
# zeros). The common factor is that tests written by the same author at the same
# time from the same mental model inherit that model's blind spots. This check is
# an oracle we did not write and cannot accidentally agree with.
#
# IMPORTANT: llama.cpp's test-gbnf-validator returns exit code 0 whether or not
# the input matches the grammar -- the verdict is on stdout. Reading only the
# exit status would make this script pass unconditionally, which is worse than
# not having it. The verdict is parsed from stdout; a missing verdict is a fail.
#
# `--self-test` proves the comparison logic can report a mismatch. Without it,
# "21 matched, 0 mismatched" is an unfalsifiable claim -- and an earlier
# hand-rolled attempt at this control silently passed because the corpus was
# regenerated underneath it, which is exactly the trap being guarded here.
#
# Exit codes:
#   0  every accept validated and every reject was refused
#   1  a mismatch, or a grammar the real parser could not load
#   2  validator binary not available -- P0-2 UNVERIFIED, not "fine"

set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CORPUS="${MPODOL_CORPUS_DIR:-/tmp/mpodol-corpus}"
VALIDATOR="${MPODOL_GBNF_VALIDATOR:-$ROOT/vendor/bin/test-gbnf-validator}"

if [ ! -x "$VALIDATOR" ]; then
    echo "SKIP: gbnf validator not found at $VALIDATOR"
    echo "      P0-2 is UNVERIFIED for this run -- the emitted grammars have not"
    echo "      been seen by llama.cpp's parser. Build it with:"
    echo "        ./scripts/vendor-gbnf-validator.sh"
    echo "      or point MPODOL_GBNF_VALIDATOR at an existing binary."
    exit 2
fi

# Compare every manifest row against the validator's verdict.
# Sets $pass / $fail. Does not regenerate the corpus.
run_manifest() {
    dir="$1"
    pass=0
    fail=0
    while IFS="$(printf '\t')" read -r expect name grammar input; do
        [ -z "${expect:-}" ] && continue
        out="$("$VALIDATOR" "$grammar" "$input" 2>&1)" || true

        if echo "$out" | grep -qE "Failed to initialize llama_grammar|error parsing grammar"; then
            echo "FAIL [$name] llama.cpp could not parse the grammar itself: $grammar"
            echo "$out" | sed 's/^/    /' | head -5
            fail=$((fail + 1))
            continue
        fi

        if echo "$out" | grep -q "Input string is valid according to the grammar."; then
            verdict=accept
        elif echo "$out" | grep -q "Input string is invalid according to the grammar."; then
            verdict=reject
        else
            echo "FAIL [$name] no verdict on stdout for $input:"
            echo "$out" | sed 's/^/    /'
            fail=$((fail + 1))
            continue
        fi

        if [ "$verdict" = "$expect" ]; then
            pass=$((pass + 1))
        else
            fail=$((fail + 1))
            echo "FAIL [$name] expected $expect, llama.cpp said $verdict"
            echo "    grammar: $grammar"
            echo "    input:   $(cat "$input")"
        fi
    done < "$dir/manifest.tsv"
}

if [ "${1:-}" = "--self-test" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    printf 'root ::= "hello"\n' > "$tmp/t.gbnf"
    printf 'hello' > "$tmp/t.txt"
    # Deliberately wrong expectation: the grammar plainly accepts "hello".
    printf 'reject\tplanted\t%s\t%s\n' "$tmp/t.gbnf" "$tmp/t.txt" > "$tmp/manifest.tsv"
    run_manifest "$tmp" > /dev/null 2>&1 || true
    if [ "${fail:-0}" -eq 1 ]; then
        echo "self-test: PASS (the harness detects a planted mismatch)"
        exit 0
    fi
    echo "self-test: FAIL -- planted mismatch not detected, so a green run means nothing"
    exit 1
fi

echo "emitting corpus to $CORPUS"
cargo run -q --example emit_corpus "$CORPUS"

run_manifest "$CORPUS"

echo
echo "gbnf-validator: $pass matched, $fail mismatched"
[ "$fail" -eq 0 ] || exit 1
exit 0
