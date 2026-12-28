// Purpose: Expose the shared macro tokenizer through the Tree-sitter C ABI.
// Pattern: Stateless adapter.
// Usage: The generated C parser requests a token in a valid grammar position.
// Related: vendor/tree-sitter-c/src/macro_scanner.h, vendor/tree-sitter-c/grammar.js.
#include "macro_scanner.h"

void *tree_sitter_c_external_scanner_create(void) { return NULL; }
void tree_sitter_c_external_scanner_destroy(void *payload) { (void)payload; }

unsigned tree_sitter_c_external_scanner_serialize(void *payload, char *buffer) {
    (void)payload;
    (void)buffer;
    return 0;
}

void tree_sitter_c_external_scanner_deserialize(void *payload, const char *buffer, unsigned size) {
    (void)payload;
    (void)buffer;
    (void)size;
}

bool tree_sitter_c_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
    (void)payload;
    return scan_macro(lexer, valid_symbols, 0);
}
