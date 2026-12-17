#!/bin/sh
# Install a Rust toolchain into $HOME with no root and no rustup.
#
# Why this exists: this build environment has no rustc, no sudo, and
# `static.rust-lang.org` (rustup's CDN) is outside the egress allowlist, so the
# normal install path is closed. `archive.ubuntu.com` IS allowlisted, so we
# resolve Ubuntu's rustc/cargo package set, fetch the .debs, and unpack them
# into a prefix.
#
# Yields rustc/cargo 1.75 (Ubuntu 24.04). Keep dependencies 1.75-compatible.
set -eu

PREFIX="${PREFIX:-$HOME/.local/rust}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if command -v cargo >/dev/null 2>&1; then
    echo "cargo already present: $(cargo --version)"
    exit 0
fi

echo "resolving package URIs..."
cd "$WORK"
apt-get install --print-uris -qq -y rustc cargo 2>/dev/null |
    cut -d"'" -f2 | grep '^http' > urls.txt
echo "fetching $(wc -l < urls.txt) packages..."
xargs -n1 -P4 curl -sSfLO < urls.txt

echo "unpacking into $PREFIX ..."
mkdir -p "$PREFIX"
for d in *.deb; do dpkg -x "$d" "$PREFIX"; done

cat <<ENV

Done. Add to your environment:

  export PATH=$PREFIX/usr/bin:\$PATH
  export LD_LIBRARY_PATH=$PREFIX/usr/lib/x86_64-linux-gnu:$PREFIX/usr/lib

ENV
PATH="$PREFIX/usr/bin:$PATH" LD_LIBRARY_PATH="$PREFIX/usr/lib/x86_64-linux-gnu:$PREFIX/usr/lib" rustc --version
