#!/bin/sh
# Build llama.cpp's grammar validator -- P0-2's external oracle -- into vendor/bin/.
#
# Needs a llama.cpp checkout and a C++17 compiler. NOT model weights, and NOT
# cmake. That is why P0-2 is unblocked while Phase 0 (P0-1) is not.
#
# We compile only the grammar parser and its direct dependencies, linking small
# stubs (vendor/gbnf-standalone-stub.cpp) for the vocab/ggml symbols the
# codepoint-level validation path never calls. The full cmake build pulls in all
# of ggml and takes ~30 minutes on a single core; this takes ~90 seconds, which
# is the difference between a check that runs in CI on every commit and one that
# gets switched off.
#
# The parser itself is llama.cpp's own source, compiled verbatim. Only the
# linker stubs are ours -- if that ever stops being true, this stops being an
# independent oracle.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="${LLAMA_CPP_SRC:-$ROOT/vendor/llama.cpp}"
# P0-15: the ref is pinned (scripts/llama-pin.sh). LLAMA_CPP_REF no longer exists; master is never built.
. "$ROOT/scripts/llama-pin.sh"
if [ -n "${LLAMA_CPP_REF:-}" ]; then
    echo "LLAMA_CPP_REF is no longer honoured: llama.cpp is pinned to $LLAMA_PIN_TAG ($LLAMA_PIN_COMMIT)." >&2
    exit 1
fi

if [ ! -d "$SRC" ]; then
    mkdir -p "$(dirname "$SRC")"
    llama_pin_clone "$SRC" || { echo "refusing: could not obtain the pinned llama.cpp" >&2; exit 1; }
fi
llama_pin_verify "$SRC" || exit 1
echo "llama.cpp: $LLAMA_PIN_TAG $LLAMA_PIN_COMMIT"

mkdir -p "$ROOT/vendor/bin"
cd "$SRC"
g++ -std=c++17 -O1 \
    -I. -Isrc -Iinclude -Iggml/include -Iggml/src \
    src/llama-grammar.cpp \
    src/unicode.cpp \
    src/unicode-data.cpp \
    tests/test-gbnf-validator.cpp \
    "$ROOT/vendor/gbnf-standalone-stub.cpp" \
    -o "$ROOT/vendor/bin/test-gbnf-validator"

echo "installed -> $ROOT/vendor/bin/test-gbnf-validator"
echo "sanity check:"
printf '{"a": 1}' > /tmp/gbnf-sanity.json
"$ROOT/vendor/bin/test-gbnf-validator" "$SRC/grammars/json.gbnf" /tmp/gbnf-sanity.json
