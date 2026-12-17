// Minimal stubs so llama.cpp's GBNF parser can be linked standalone, without
// ggml, the model loader, or a vocabulary.
//
// The vocab methods below are only reachable from llama.cpp's *token*-level
// grammar acceptance path. test-gbnf-validator drives the *codepoint* path
// (llama_grammar_accept on UTF-8 code points) and passes a null vocab, so none
// of these are called. They exist to satisfy the linker.
//
// The parser itself — llama_grammar_parser, llama-grammar.cpp — is llama.cpp's
// own code, compiled verbatim and unmodified. That is the whole point: it is an
// oracle we did not write.
#include "llama-vocab.h"
#include "llama-impl.h"
#include <cstdio>
#include <cstdlib>
#include <cstdarg>
#include <string>

static const std::string g_empty_piece;

bool llama_vocab::is_eog(llama_token) const { return false; }
const std::string & llama_vocab::token_to_piece(llama_token) const { return g_empty_piece; }
int32_t llama_vocab::tokenize(const char *, int32_t, llama_token *, int32_t, bool, bool) const { return 0; }

void llama_log_internal(ggml_log_level level, const char * format, ...) {
    // Grammar parse errors arrive here. They must be visible, or a grammar the
    // real parser rejects would look like a silent pass.
    va_list ap;
    va_start(ap, format);
    vfprintf(stderr, format, ap);
    va_end(ap);
    (void) level;
}

extern "C" {
void ggml_abort(const char * file, int line, const char * fmt, ...) {
    fprintf(stderr, "ABORT %s:%d: ", file, line);
    va_list ap; va_start(ap, fmt); vfprintf(stderr, fmt, ap); va_end(ap);
    fprintf(stderr, "\n");
    abort();
}
}
