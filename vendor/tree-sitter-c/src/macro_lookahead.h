// Purpose: Bound lookahead over macro names, comments, literals and nested arguments.
// Pattern: Lexical scanner.
// Usage: Called by the shared external scanner before it commits a token.
// Related: vendor/tree-sitter-c/src/macro_scanner.h.
#ifndef KODSTAR_MACRO_LOOKAHEAD_H
#define KODSTAR_MACRO_LOOKAHEAD_H

#include "tree_sitter/parser.h"
#include <string.h>

static inline bool macro_upper(int32_t c) {
    return (c >= 'A' && c <= 'Z') || c == '_';
}

static inline bool macro_identifier_byte(int32_t c) {
    return macro_upper(c) || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
}

static inline bool macro_space(int32_t c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r';
}

// All speculative lookahead is bounded. Tree-sitter rewinds to mark_end,
// so literals, comments and arguments are still parsed by the grammar.
typedef struct {
    TSLexer *lexer;
    unsigned remaining;
} Lookahead;

static bool macro_next(Lookahead *in) {
    if (!in->remaining || !in->lexer->lookahead) return false;
    --in->remaining;
    in->lexer->advance(in->lexer, false);
    return true;
}

// The first slash has been read. Never scan through an incomplete comment.
static bool macro_comment(Lookahead *in, bool *newline) {
    if (in->lexer->lookahead == '/') {
        while (in->lexer->lookahead && in->lexer->lookahead != '\n') {
            if (!macro_next(in)) return false;
        }
        return true;
    }
    if (in->lexer->lookahead != '*' || !macro_next(in)) return false;
    while (in->remaining) {
        int32_t c = in->lexer->lookahead;
        if (!macro_next(in)) return false;
        if (c == '\n') *newline = true;
        if (c == '*' && in->lexer->lookahead == '/') return macro_next(in);
    }
    return false;
}

static bool macro_spaces(Lookahead *in) {
    bool newline = false;
    while (macro_space(in->lexer->lookahead)) {
        newline |= in->lexer->lookahead == '\n';
        if (!macro_next(in)) break;
    }
    return newline;
}

static bool macro_matches(const char *name, const char *list);

// Look through R"tag(... )tag" without modifying the C++ parser's delimiter
// state. A quote or close parenthesis in the body does not end the macro.
static bool macro_raw_literal(Lookahead *in) {
    TSLexer *lexer = in->lexer;
    char delimiter[16];
    unsigned length = 0;
    if (!macro_next(in)) return false;
    while (lexer->lookahead != '(') {
        int32_t c = lexer->lookahead;
        if (length == sizeof(delimiter) || c <= ' ' || c > 126 || c == ')' || c == '\\')
            return false;
        delimiter[length++] = (char)c;
        if (!macro_next(in)) return false;
    }
    while (in->remaining) {
        int32_t c = lexer->lookahead;
        if (!macro_next(in)) return false;
        if (c != ')') continue;
        unsigned i = 0;
        while (i < length && lexer->lookahead == delimiter[i]) {
            ++i;
            if (!macro_next(in)) return false;
        }
        if (i == length && lexer->lookahead == '"') return macro_next(in);
    }
    return false;
}

static bool macro_arguments(Lookahead *in, bool *signature, bool *prototype) {
    char first[16];
    unsigned n = 0;
    bool head = true, named = false;
    *signature = false;
    *prototype = false;
    bool first_arg = true;
    unsigned depth = 0;
    int32_t quote = 0;
    do {
        int32_t c = in->lexer->lookahead;
        if (!macro_next(in)) return false;
        if (depth == 1 && first_arg && !macro_space(c)) {
            first_arg = false;
            *prototype = c == '(';
        }
        if (depth == 1 && head && !quote && !macro_space(c)) {
            if (macro_identifier_byte(c) && n + 1 < sizeof(first)) {
                first[n++] = (char)c;
            } else {
                head = false;
            }
        } else if (depth == 1 && n) {
            head = false;
        }
        if (depth == 1 && !quote && !head && n) {
            if (c == '(') {
                first[n] = 0;
                *signature = named && macro_matches(first,
                    "void char int double float long unsigned signed short struct union enum bool");
                n = 0;
            } else if (macro_identifier_byte(c)) {
                named = true;
            } else if (c != '*' && !macro_space(c)) {
                n = 0;
            }
        }
        if (depth == 1 && c == ',') *signature = false;
        // An apostrophe inside a numeric token is a digit separator.
        if (!quote && c >= '0' && c <= '9') {
            while (macro_identifier_byte(in->lexer->lookahead) || in->lexer->lookahead == '\'') {
                if (!macro_next(in)) return false;
            }
            continue;
        }
        if (quote) {
            if (c == quote) quote = 0;
            else if (c == '\\' && !macro_next(in)) return false;
        } else if (c == 'R' && in->lexer->lookahead == '"') {
            if (!macro_raw_literal(in)) return false;
        } else if (c == '\'' || c == '"') {
            quote = c;
        } else if (c == '(') {
            ++depth;
        } else if (c == ')') {
            --depth;
        } else if (c == '/' && (in->lexer->lookahead == '*' || in->lexer->lookahead == '/')) {
            bool unused = false;
            if (!macro_comment(in, &unused)) return false;
        }
    } while (depth);
    return true;
}

static bool macro_word(Lookahead *in, char *out, unsigned capacity) {
    unsigned n = 0;
    while (macro_identifier_byte(in->lexer->lookahead)) {
        if (n + 1 >= capacity) return false;
        out[n++] = (char)in->lexer->lookahead;
        if (!macro_next(in)) return false;
    }
    out[n] = '\0';
    return n != 0 && in->lexer->lookahead < 128 && in->lexer->lookahead != '$';
}

static bool macro_matches(const char *name, const char *list) {
    size_t length = strlen(name);
    while (*list) {
        size_t width = strcspn(list, " ");
        if (length == width && !memcmp(name, list, width)) return true;
        list += width;
        if (*list) ++list;
    }
    return false;
}

#endif
