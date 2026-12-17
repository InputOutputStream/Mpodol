#!/bin/sh
# SUPERSEDED / WEAKER GUARD (attempt_0004, P0-17): this only greps config files for native-arch flags. It cannot see an
# implicit baseline-CPU assumption from default CMake variant selection (GGML_NATIVE=OFF alone still bakes an AVX2
# floor). The authoritative check is scripts/check-cpu-dispatch.sh; keep this one as a cheap first filter.
#
# Guard: no `-march=native` / `target-cpu=native` anywhere in the build config.
#
# Directive §5, innovation 3. This failure mode is worth a dedicated check
# because it has **no user-visible symptom on the build machine**. A binary
# compiled with `target-cpu=native` on a CI runner with AVX-512 either dies with
# SIGILL on a Pi or, worse, works on most hardware and dies on some of it. By the
# time anyone notices, the release is out.
#
# Runtime CPU dispatch (llama.cpp's own feature detection) is the correct
# mechanism: one binary, feature-probed at startup. This script exists to make
# sure nobody "optimizes" that away — including a future session of me.
#
# Exits 0 when clean, 1 when a native-arch flag is found.
# `--self-test` verifies the check can actually fail.

set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PATTERN='march=native|mtune=native|target-cpu=native|target_cpu=native'

scan() {
    target_dir="$1"
    # Config files that can inject codegen flags. `target/` is build output and
    # `.git/` is history, so both are excluded.
    find "$target_dir" \
        -path '*/target' -prune -o \
        -path '*/.git' -prune -o \
        \( -name 'Cargo.toml' \
        -o -name 'config.toml' \
        -o -name 'config' \
        -o -name 'build.rs' \
        -o -name '*.yml' \
        -o -name '*.yaml' \
        -o -name 'Dockerfile*' \
        -o -name 'Makefile' \
        -o -name '*.mk' \
        -o -name '*.sh' \) -print 2>/dev/null |
        grep -v 'scripts/check-no-native-arch.sh' |
        while read -r f; do
            # Ignore comment lines, so the explanatory notes in Cargo.toml and
            # elsewhere do not trip the check that they exist to explain.
            if sed -e 's/[[:space:]]*#.*$//' "$f" | grep -Eq "$PATTERN"; then
                echo "$f"
            fi
        done
}

if [ "${1:-}" = "--self-test" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/.cargo"
    printf '[build]\nrustflags = ["-C", "target-cpu=native"]\n' > "$tmp/.cargo/config.toml"
    if [ -n "$(scan "$tmp")" ]; then
        echo "self-test: PASS (the check detects a planted violation)"
        exit 0
    fi
    echo "self-test: FAIL — the check did not detect a planted violation, so a green run means nothing"
    exit 1
fi

hits="$(scan "$ROOT")"

# The environment matters as much as the files: RUSTFLAGS overrides config.
env_hit=""
for var in RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CFLAGS CXXFLAGS CARGO_BUILD_RUSTFLAGS; do
    eval "val=\${$var:-}"
    if printf '%s' "$val" | grep -Eq "$PATTERN"; then
        env_hit="$env_hit $var"
    fi
done

if [ -n "$hits" ] || [ -n "$env_hit" ]; then
    echo "FAIL: native-CPU codegen flags found — release binaries would be tied to the build machine."
    [ -n "$hits" ] && echo "  files:"  && echo "$hits" | sed 's/^/    /'
    [ -n "$env_hit" ] && echo "  environment:$env_hit"
    echo
    echo "Use runtime CPU dispatch instead. See the comment at the top of this script."
    exit 1
fi

echo "OK: no native-CPU codegen flags in build config or environment."
exit 0
