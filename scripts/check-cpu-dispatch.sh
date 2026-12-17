#!/bin/sh
# P0-17 guard: runtime CPU dispatch must really be built, not assumed.
# check-no-native-arch.sh only greps for `-march=native`; it cannot see that default CMake variant selection
# (GGML_NATIVE=OFF alone) still bakes an AVX2 floor (-msse4.2 -mf16c -mfma -mbmi2 -mavx -mavx2). This guard inspects
# what CMake actually generated and what the build actually produced.
#
#   check-cpu-dispatch.sh [--src DIR] [--build DIR]   configure with the pinned flags, then check
#   check-cpu-dispatch.sh --built --build DIR         also inspect built libs and a run (needs a finished build)
#   check-cpu-dispatch.sh --built-only DIR            only the [built] level on DIR/bin (no configure)
#   check-cpu-dispatch.sh --self-test                 configure WITHOUT ALL_VARIANTS -> must FAIL, then with -> PASS
# Levels (printed, never conflated):
#   [configure] variant targets CMake generated      (fast, no compile)
#   [built]     libggml-cpu-*.so present + a run reports the loaded CPU backend (needs the build)
# x86_64: need >= x64, haswell, skylakex; 14 expected at the pin. aarch64 (secondary): only checks no -mcpu=native; says
# "unverified on ARM" for everything else. Exit 0 pass, 1 fail, 2 could not check.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
. "$ROOT/scripts/llama-pin.sh"
SRC="${LLAMA_CPP_SRC:-$ROOT/vendor/llama.cpp}"; BUILD="${LLAMA_BUILD_DIR:-$ROOT/vendor/llama-build}"; BUILT=0; SELF=0; BUILT_ONLY=""
EXPECT_MIN="x64 haswell skylakex"; EXPECT_COUNT=14
while [ $# -gt 0 ]; do case "$1" in
  --built-only) BUILT_ONLY="$2"; shift;; --src) SRC="$2"; shift;; --build) BUILD="$2"; shift;; --built) BUILT=1;; --self-test) SELF=1;;
  *) echo "unknown arg $1"; exit 2;; esac; shift; done

FLAGS_OK="-DGGML_NATIVE=OFF -DGGML_CPU_ALL_VARIANTS=ON -DGGML_BACKEND_DL=ON -DBUILD_SHARED_LIBS=ON -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_SERVER=OFF"
FLAGS_BAD="-DGGML_NATIVE=OFF -DBUILD_SHARED_LIBS=ON -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_SERVER=OFF"

configure() { # $1=build dir, $2=flags
    llama_pin_verify "$SRC" || return 2
    # shellcheck disable=SC2086
    cmake -S "$SRC" -B "$1" -DCMAKE_BUILD_TYPE=Release $2 > "$1.configure.log" 2>&1 || { echo "configure failed, see $1.configure.log"; return 2; }
}
variants_of() { cmake --build "$1" --target help 2>/dev/null | sed -n 's/^\.\.\. ggml-cpu-\([A-Za-z0-9_]*\)$/\1/p' | sort -u; }

check_configure() { # $1=build dir -> 0/1
    arch="$(uname -m)"
    if [ "$arch" != "x86_64" ]; then
        if grep -rqs -e '-mcpu=native' "$1/CMakeCache.txt" "$1/compile_commands.json" 2>/dev/null; then
            echo "[configure] FAIL: -mcpu=native baked in on $arch"; return 1; fi
        echo "[configure] $arch: no -mcpu=native found in CMakeCache; everything else UNVERIFIED ON ARM"; return 0
    fi
    v="$(variants_of "$1")"; n=$(printf '%s\n' "$v" | grep -c . || true)
    echo "[configure] CPU variant targets generated: $n  ($(echo $v))"
    miss=""; for e in $EXPECT_MIN; do printf '%s\n' "$v" | grep -qx "$e" || miss="$miss $e"; done
    if [ -n "$miss" ]; then echo "[configure] FAIL: missing variants:$miss"; return 1; fi
    if [ "$n" -ne "$EXPECT_COUNT" ]; then echo "[configure] FAIL: $n variants, $EXPECT_COUNT expected at $LLAMA_PIN_TAG"; return 1; fi
    echo "[configure] PASS"; return 0
}

check_built() { # $1=build dir
    bin="$1/bin"; libs="$(ls "$bin"/libggml-cpu-*.so 2>/dev/null | wc -l)"
    if [ "$libs" -eq 0 ]; then echo "[built] NOT RUN: no libggml-cpu-*.so in $bin (build not finished?)"; return 2; fi
    for e in $EXPECT_MIN; do [ -f "$bin/libggml-cpu-$e.so" ] || { echo "[built] FAIL: $bin/libggml-cpu-$e.so missing"; return 1; }; done
    echo "[built] $libs libggml-cpu-*.so present"
    exe="$bin/llama-bench"; [ -x "$exe" ] || { echo "[built] NOT RUN: $exe missing"; return 2; }
    out="$("$exe" --list-devices 2>&1 || true)"
    echo "$out" | sed -n '1,6p' | sed 's/^/[built] run: /'
    echo "$out" | grep -q 'loaded CPU backend from .*libggml-cpu-' \
        || { echo "[built] FAIL: run did not report a loaded CPU backend variant"; return 1; }
    echo "[built] PASS: run reports $(echo "$out" | sed -n 's/.*loaded CPU backend from .*libggml-cpu-\([A-Za-z0-9_]*\)\.so.*/\1/p' | head -1)"
    echo "[built] NOTE: full system_info line needs a model: run llama-completion -m MODEL ... and read 'system_info' on stderr"
    return 0
}

if [ "$SELF" = 1 ]; then
    T="$(mktemp -d)"; trap 'rm -rf "$T" "$T.bad.configure.log" "$T.ok.configure.log"' EXIT
    configure "$T/bad" "$FLAGS_BAD" || { echo "self-test: could not configure"; exit 2; }
    if check_configure "$T/bad"; then echo "self-test: FAIL (build WITHOUT ALL_VARIANTS passed the guard)"; exit 1; fi
    echo "self-test: the guard FAILED the bad configuration, as it must"
    configure "$T/ok" "$FLAGS_OK" || { echo "self-test: could not configure corrected build"; exit 2; }
    check_configure "$T/ok" || { echo "self-test: FAIL (corrected build rejected)"; exit 1; }
    echo "self-test: PASS"; exit 0
fi

[ -n "$BUILT_ONLY" ] && { check_built "$BUILT_ONLY"; exit $?; }
mkdir -p "$BUILD"; configure "$BUILD" "$FLAGS_OK" || exit 2
check_configure "$BUILD" || exit 1
[ "$BUILT" = 1 ] && { check_built "$BUILD"; exit $?; }
exit 0
