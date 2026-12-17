#!/bin/sh
# Single source of truth for the llama.cpp pin (P0-15). Source it:  . scripts/llama-pin.sh
# Every script that uses llama.cpp must call llama_pin_verify on the checkout it is about to use.
# Run directly with a directory to verify it:  scripts/llama-pin.sh DIR   |   scripts/llama-pin.sh --self-test
LLAMA_PIN_TAG="b13039"
LLAMA_PIN_COMMIT="e07f2c6cb5a89f7a6439f39656fc24d2ad80455e"
LLAMA_PIN_REMOTE="${LLAMA_REMOTE:-https://github.com/ggml-org/llama.cpp}"

# llama_pin_verify DIR -> 0 if DIR is exactly the pinned tag AND commit, else prints why and returns 1.
llama_pin_verify() {
    _d="$1"
    [ -d "$_d/.git" ] || { echo "llama-pin: $_d is not a git checkout" >&2; return 1; }
    _tag="$(git -C "$_d" describe --tags --exact-match 2>/dev/null || true)"
    _com="$(git -C "$_d" rev-parse HEAD 2>/dev/null || true)"
    if [ "$_tag" != "$LLAMA_PIN_TAG" ]; then
        echo "llama-pin: REFUSED $_d: tag '${_tag:-none}' != pinned $LLAMA_PIN_TAG" >&2; return 1
    fi
    if [ "$_com" != "$LLAMA_PIN_COMMIT" ]; then
        echo "llama-pin: REFUSED $_d: commit $_com != pinned $LLAMA_PIN_COMMIT" >&2; return 1
    fi
    return 0
}

# llama_pin_clone DIR: shallow clone of the pinned tag, then verify. Never clones any other ref.
llama_pin_clone() {
    git clone --depth 1 --branch "$LLAMA_PIN_TAG" "$LLAMA_PIN_REMOTE" "$1" || return 1
    llama_pin_verify "$1"
}

if [ "${0##*/}" = "llama-pin.sh" ]; then
    case "${1:-}" in
      --self-test)
        T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
        git init -q "$T/r" && git -C "$T/r" -c user.email=a@b -c user.name=x commit -q --allow-empty -m x
        git -C "$T/r" tag "$LLAMA_PIN_TAG"                       # right tag, wrong commit
        if llama_pin_verify "$T/r" 2>/dev/null; then echo "self-test: FAIL (wrong commit accepted)"; exit 1; fi
        git -C "$T/r" tag -d "$LLAMA_PIN_TAG" >/dev/null; git -C "$T/r" tag b99999   # wrong tag
        if llama_pin_verify "$T/r" 2>/dev/null; then echo "self-test: FAIL (wrong tag accepted)"; exit 1; fi
        echo "self-test: PASS (wrong commit and wrong tag were both refused)" ;;
      "") echo "usage: llama-pin.sh DIR | --self-test"; exit 2 ;;
      *) llama_pin_verify "$1" && echo "llama-pin: OK $1 is $LLAMA_PIN_TAG $LLAMA_PIN_COMMIT" ;;
    esac
fi
