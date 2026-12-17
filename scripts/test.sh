#!/bin/sh
# The phase gate. Directive §4: no phase is done on my say-so alone — it is done
# when this script exits 0.
set -eu
cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo not found — run scripts/bootstrap-toolchain.sh first, then set PATH/LD_LIBRARY_PATH as it prints."
    exit 127
fi

echo "==> build config guard"
./scripts/check-no-native-arch.sh --self-test
./scripts/check-no-native-arch.sh

echo
echo "==> cpu dispatch guard (P0-17)"
if command -v cmake >/dev/null 2>&1 && { [ -d "${LLAMA_CPP_SRC:-vendor/llama.cpp}/.git" ]; }; then
    ./scripts/check-cpu-dispatch.sh --self-test || { echo "FAIL: cpu dispatch guard"; exit 1; }
else
    echo "WARNING: P0-17 UNVERIFIED in this run (no cmake or no pinned llama.cpp checkout: set LLAMA_CPP_SRC)."
fi

echo
echo "==> tests"
cargo test --quiet

echo
echo "==> gbnf external oracle (P0-2)"
set +e
./scripts/gbnf-validate.sh --self-test && ./scripts/gbnf-validate.sh
gbnf=$?
set -e
if [ "$gbnf" -eq 2 ]; then
    echo
    echo "WARNING: P0-2 UNVERIFIED in this run — grammars were not checked against"
    echo "         llama.cpp's parser. The gate still passes so the suite is runnable"
    echo "         without a llama.cpp build, but do not report P0-2 as closed."
elif [ "$gbnf" -ne 0 ]; then
    echo "FAIL: emitted grammars rejected by llama.cpp's own parser"
    exit 1
fi

echo
echo "PASS"
