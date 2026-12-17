#!/bin/sh
# MOCK of llama-completion for tests. It is NOT a model and its output means nothing about any model.
# Behaviour is chosen by MOCK_MODE: ok (default) | crash | garbage | think | unterminated_think | slow | hang | rss | loadfail
# Other knobs: MOCK_OUTPUT (the action to print), MOCK_ARGS_OUT (file prefix: records argv, the prompt and the grammar file),
# MOCK_DELAY (seconds), MOCK_COMMIT (what --version claims), MOCK_NO_CNV=0 (help text without the -no-cnv flag).
COMMIT="${MOCK_COMMIT:-e07f2c6}"
for a in "$@"; do
  case "$a" in
    --version) echo "version: 1.1.1-dev (build 1, commit $COMMIT)"; echo "built with MOCK for Linux"; exit 0 ;;
    --help|-h)
      echo "mock llama-completion"
      [ "${MOCK_NO_CNV:-1}" = 1 ] && echo "-cnv,  --conversation, -no-cnv, --no-conversation"
      echo "--grammar-file FNAME   file to read grammar from"; echo "--no-display-prompt"; exit 0 ;;
  esac
done
if [ -n "${MOCK_ARGS_OUT:-}" ]; then
  : > "$MOCK_ARGS_OUT.args"; : > "$MOCK_ARGS_OUT.args0"
  prev=""
  for a in "$@"; do
    printf '%s\n' "$a" >> "$MOCK_ARGS_OUT.args"
    printf '%s\0' "$a" >> "$MOCK_ARGS_OUT.args0"   # exact (a prompt spans several lines)
    [ "$prev" = "-p" ] && printf '%s' "$a" > "$MOCK_ARGS_OUT.prompt"
    [ "$prev" = "--grammar-file" ] && cp "$a" "$MOCK_ARGS_OUT.grammar"
    prev="$a"
  done
fi
# (a default containing braces cannot live inside ${VAR:-...}: the first } would end it)
ACTION="${MOCK_OUTPUT:-}"
[ -z "$ACTION" ] && ACTION='{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}'
perf() {
  echo "llama_perf_context_print:        load time =     100.00 ms" >&2
  echo "llama_perf_context_print: prompt eval time =      50.00 ms /    40 tokens (    1.25 ms per token,   800.00 tokens per second)" >&2
  echo "llama_perf_context_print:        eval time =     123.45 ms /    10 runs   (   12.35 ms per token,    81.00 tokens per second)" >&2
}
[ -n "${MOCK_DELAY:-}" ] && sleep "$MOCK_DELAY"
case "${MOCK_MODE:-ok}" in
  ok)   printf '%s [end of text]\n\n\n' "$ACTION"; perf ;;
  crash) printf '{"tool":"file_re'; echo "mock: simulated crash" >&2; kill -SEGV $$ ;;
  garbage) printf '\377\376\000garbage \001\002 {{{ not json \200\201'; perf ;;
  think) printf '<think>\nthe user wants a file read\n</think>\n\n%s [end of text]\n' "$ACTION"; perf ;;
  unterminated_think) printf '<think>\nreasoning forever and never closing'; perf ;;
  slow) sleep 1.5; printf '%s [end of text]\n' "$ACTION"; perf ;;
  hang) exec sleep 60 ;;
  rss)  python3 -c "b = bytearray(80*1024*1024); b[::4096] = b'x' * len(b[::4096])"; printf '%s [end of text]\n' "$ACTION"; perf ;;
  loadfail) echo "error: failed to load model 'x.gguf'" >&2; exit 1 ;;
  *) echo "mock: unknown MOCK_MODE" >&2; exit 2 ;;
esac
