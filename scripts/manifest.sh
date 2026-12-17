#!/bin/sh
# Directive §7.5: regenerate the file tree with byte size and sha256, and write MANIFEST.sha256.
#   manifest.sh              print the tree (size, sha256, path) and rewrite MANIFEST.sha256
#   manifest.sh --check      verify the tree against MANIFEST.sha256 (exit 1 on any difference)
#   manifest.sh --self-test  prove --check catches a planted edit and a planted extra file
# Excluded: target/, .git/, MANIFEST.sha256 itself. Files over 50 KB are tagged LARGE (not reprinted in a delivery
# unless modified; modified ones need a generator, see scripts/rescore-fixtures.py).
set -eu
cd "$(dirname "$0")/.."
list() { find . -path ./target -prune -o -path ./.git -prune -o -type f ! -name MANIFEST.sha256 -print | LC_ALL=C sort; }
build() { list | while IFS= read -r f; do printf '%s  %s\n' "$(sha256sum "$f" | cut -d' ' -f1)" "$f"; done; }
case "${1:-}" in
  --check)
    build > /tmp/manifest.now.$$
    if diff -u MANIFEST.sha256 /tmp/manifest.now.$$ > /tmp/manifest.diff.$$; then
      echo "manifest: OK ($(wc -l < MANIFEST.sha256) files)"; rm -f /tmp/manifest.*.$$
    else
      echo "manifest: MISMATCH"; cat /tmp/manifest.diff.$$; rm -f /tmp/manifest.*.$$; exit 1
    fi ;;
  --self-test)
    T=$(mktemp -d); cp -r . "$T/r"; rm -rf "$T/r/target"; cd "$T/r"
    ./scripts/manifest.sh >/dev/null
    ./scripts/manifest.sh --check >/dev/null || { echo "self-test: clean tree failed"; exit 1; }
    echo tampered >> README.md
    if ./scripts/manifest.sh --check >/dev/null; then echo "self-test: FAIL (edit not detected)"; exit 1; fi
    ./scripts/manifest.sh >/dev/null; : > planted-extra.txt
    if ./scripts/manifest.sh --check >/dev/null; then echo "self-test: FAIL (extra file not detected)"; exit 1; fi
    echo "self-test: PASS (planted edit and planted extra file were both reported)"; rm -rf "$T" ;;
  "")
    build > MANIFEST.sha256
    printf '%-9s %-64s %s\n' bytes sha256 path
    while read -r h f; do
      sz=$(wc -c < "$f"); tag=""; [ "$sz" -gt 51200 ] && tag="  [LARGE >50KB]"
      printf '%-9s %-64s %s%s\n' "$sz" "$h" "$f" "$tag"
    done < MANIFEST.sha256
    echo "TOTAL FILES: $(wc -l < MANIFEST.sha256)" ;;
  *) echo "usage: manifest.sh [--check|--self-test]"; exit 2 ;;
esac
