// Purpose: Classify macro identifiers at grammar-approved positions in C and C++.
// Pattern: Stateless external scanner.
// Usage: Both scanners call scan_macro with the first shared external token index.
// Related: vendor/tree-sitter-c/src/macro_lookahead.h, vendor/tree-sitter-c/grammar.js, vendor/tree-sitter-cpp/grammar.js.
#ifndef KODSTAR_MACRO_SCANNER_H
#define KODSTAR_MACRO_SCANNER_H

#include "macro_lookahead.h"

// In grammar order. Recovery enables every token, including the unused sentinel.
enum MacroToken {
    STRUCTURAL, MODIFIER, SUFFIX, ENUM_GAP, ATTRIBUTE_CALL, FIELD_TYPE,
    BLOCK_NAME, SIGNATURE, PROTOTYPE, STRING_HEAD, INIT_ATTR, ARRAY_VALUE,
    CONTROL, LINE_CALL, OPEN_GROUP, LITERAL_TYPE, RECOVERY, CPP_CONSTRUCTED_TYPE
};

static int macro_role(Lookahead *in, const bool *valid, const char *name) {
    TSLexer *lexer = in->lexer;
    bool newline = macro_spaces(in);
    bool decorator = strstr(name, "_INLINE") || strstr(name, "_CALL") ||
                     strstr(name, "_API") || strstr(name, "_CONSTEXPR") || strstr(name, "_PUBLIC") ||
                     strstr(name, "_EXTERN") ||
                     macro_matches(name, "API WINAPI CALLBACK");
    if (newline && valid[OPEN_GROUP] && (strstr(name, "_BEGIN_") || !strncmp(name, "BEGIN_", 6)) &&
        lexer->lookahead != '(') return OPEN_GROUP;
    if (newline && valid[STRUCTURAL] &&
        (strstr(name, "NAMESPACE") || strstr(name, "_FIELDS") ||
         strstr(name, "_BEGIN_") || strstr(name, "_END_") ||
         !strncmp(name, "BEGIN_", 6) || !strncmp(name, "END_", 4))) return STRUCTURAL;
    if (lexer->lookahead == '(') {
        if (valid[MODIFIER] && !valid[STRUCTURAL] && macro_matches(name, "WINAPI CALLBACK"))
            return MODIFIER;
        if (valid[MODIFIER] && !valid[ATTRIBUTE_CALL] &&
            (strstr(name, "_CONSTEXPR") || strstr(name, "_VISIBILITY"))) return MODIFIER;
        bool signature, prototype;
        if (!macro_arguments(in, &signature, &prototype)) return -1;
        newline = macro_spaces(in);
        while (lexer->lookahead == '/') {
            if (!macro_next(in) || !macro_comment(in, &newline)) return -1;
            newline |= macro_spaces(in);
        }
        if (valid[BLOCK_NAME] && lexer->lookahead == '(') {
            if (!macro_arguments(in, &signature, &prototype)) return -1;
            macro_spaces(in);
            return lexer->lookahead == '{' ? BLOCK_NAME : -1;
        }
        if (valid[SUFFIX] && macro_upper(lexer->lookahead) && !newline) return SUFFIX;
        if (valid[STRING_HEAD] && lexer->lookahead == '"') return STRING_HEAD;
        if (valid[FIELD_TYPE] && lexer->lookahead == '*' &&
            !valid[STRUCTURAL] && strstr(name, "_OF")) return FIELD_TYPE;
        if (valid[PROTOTYPE] && prototype && !valid[SUFFIX] &&
            (lexer->lookahead == ';' || lexer->lookahead == '{')) return PROTOTYPE;
        if (valid[SIGNATURE] && signature &&
            (lexer->lookahead == '{' || lexer->lookahead == ';')) return SIGNATURE;
        if (valid[SUFFIX] && (lexer->lookahead == ';' || lexer->lookahead == '{')) return SUFFIX;
        if (valid[ATTRIBUTE_CALL] && lexer->lookahead == '>' && strstr(name, "IF"))
            return ATTRIBUTE_CALL;
        if (valid[BLOCK_NAME] && lexer->lookahead == '{') return BLOCK_NAME;
        // A macro-produced type before a braced initializer must not make
        // ordinary calls compete with type expressions throughout the file.
        if (valid[LITERAL_TYPE] && lexer->lookahead == '{') return LITERAL_TYPE;
        if (valid[STRUCTURAL] && newline &&
            (lexer->lookahead == '}' || lexer->lookahead == '#' ||
             lexer->lookahead == '@' || lexer->lookahead == 0x1f ||
             !lexer->lookahead || macro_upper(lexer->lookahead))) return STRUCTURAL;
        if (valid[STRUCTURAL] && newline &&
            (strstr(name, "PRAGMA") || strstr(name, "_BEGIN") || strstr(name, "_END") ||
             strstr(name, "_PUSH") || strstr(name, "_POP")))
            return STRUCTURAL;
        if (valid[FIELD_TYPE] && !valid[BLOCK_NAME] && strstr(name, "_HEAD") &&
            lexer->lookahead == '(') {
            if (!macro_arguments(in, &signature, &prototype)) return -1;
            macro_spaces(in);
            return lexer->lookahead == ';' ? FIELD_TYPE : -1;
        }
        if (valid[MODIFIER] && !valid[FIELD_TYPE] && !valid[ATTRIBUTE_CALL] &&
            macro_identifier_byte(lexer->lookahead)) return MODIFIER;
        if (valid[ATTRIBUTE_CALL] || valid[FIELD_TYPE] || valid[CONTROL]) {
            char word[129];
            if (!macro_word(in, word, sizeof(word)) ||
                macro_matches(word, "const volatile final override noexcept requires throw try")) return -1;
            macro_spaces(in);
            if (valid[CONTROL] && (macro_matches(word, "return break continue throw goto") ||
                (!newline && lexer->lookahead == '(' && macro_upper(word[0])))) return CONTROL;
            if (newline && valid[STRUCTURAL] &&
                (lexer->lookahead == '(' ||
                 macro_matches(word, "struct class enum namespace virtual default case break return")))
                return STRUCTURAL;
            if (valid[FIELD_TYPE] && (lexer->lookahead == ';' || lexer->lookahead == '='))
                return FIELD_TYPE;
            if (valid[ATTRIBUTE_CALL] && (lexer->lookahead == '(' || lexer->lookahead == '*' ||
                (lexer->lookahead == '{' && strstr(name, "_VISIBILITY")) ||
                macro_identifier_byte(lexer->lookahead))) return ATTRIBUTE_CALL;
        }
        return -1;
    }
    if (valid[INIT_ATTR] && lexer->lookahead == '=') return INIT_ATTR;
    if (valid[ARRAY_VALUE] && lexer->lookahead == ';') return ARRAY_VALUE;
    if (valid[MODIFIER] && decorator && lexer->lookahead == '~') return MODIFIER;
    if (valid[BLOCK_NAME] && lexer->lookahead == '{' &&
        (strstr(name, "_TRY") || strstr(name, "_CATCH") || strstr(name, "_ELSE"))) return BLOCK_NAME;
    if (valid[SUFFIX] && (lexer->lookahead == ';' || lexer->lookahead == '{')) return SUFFIX;
    if (valid[MODIFIER] && (lexer->lookahead == ',' || lexer->lookahead == ')') &&
        (strstr(name, "_ATTR_") || strstr(name, "_BUILTIN"))) return MODIFIER;
    if (valid[STRUCTURAL] && newline &&
        (lexer->lookahead == '}' || lexer->lookahead == '#' || !lexer->lookahead))
        return STRUCTURAL;

    char next[129];
    if (!macro_word(in, next, sizeof(next))) return -1;
    if (valid[SUFFIX] && (macro_matches(next, "const override final noexcept") ||
        (!newline && macro_upper(next[0])))) return SUFFIX;
    if (valid[ENUM_GAP] && newline && macro_upper(next[0])) {
        macro_spaces(in);
        if (lexer->lookahead != '(') return ENUM_GAP;
    }
    if (valid[STRUCTURAL] && newline &&
        macro_matches(next, "namespace template using typedef")) return STRUCTURAL;
    if (valid[STRUCTURAL] && macro_matches(next, "template struct class union enum") &&
        !strstr(name, "_EXTERN")) return STRUCTURAL;
    if (!valid[MODIFIER]) return -1;
    if (newline && valid[STRUCTURAL] && !strchr(name, '_') &&
        macro_matches(next, "void int double float char bool signed unsigned short long extern static inline"))
        return STRUCTURAL;
    if (macro_matches(next, "void int double float char bool signed unsigned short long "
                            "extern static inline virtual constexpr explicit friend struct union enum class"))
        return MODIFIER;
    if (macro_matches(next, "final override noexcept operator WINAPI CALLBACK") ||
        (!decorator && strstr(next, "_CALL"))) return -1;
    macro_spaces(in);
    int32_t after = lexer->lookahead;
    // Do not take a return type in TYPE name(...), TYPE const *x or TYPE::member.
    if (after == '(' || after == ':') {
        if (decorator || (strchr(name, '_') && macro_upper(next[0]) && strchr(next, '_')))
            return MODIFIER;
        return -1;
    }
    if (macro_matches(next, "const volatile restrict")) {
        if (!macro_identifier_byte(after)) return -1;
        if (!macro_word(in, next, sizeof(next))) return -1;
        macro_spaces(in);
        after = lexer->lookahead;
    }
    if (after == '*' || after == '&' || after == '<' || (after == '{' && decorator) ||
        (after == '[' && strstr(name, "_USED")) ||
        macro_identifier_byte(after)) return MODIFIER;
    return -1;
}

// A lowercase call is normally an expression. Accept only a terminated line
// followed by a new statement, and require macro visibility in the resolver.
static int lower_role(Lookahead *in, const bool *valid, const char *name) {
    TSLexer *lexer = in->lexer;
    const char *suffix = strrchr(name, '_');
    size_t n = strlen(name);
    if (valid[MODIFIER] && macro_space(lexer->lookahead) &&
        ((suffix && macro_matches(suffix, "_const _volatile _restrict")) ||
         (n >= 9 && !strcmp(name + n - 9, "qualifier")))) {
        macro_spaces(in);
        if (macro_identifier_byte(lexer->lookahead)) return MODIFIER;
    }
    if (!valid[LINE_CALL] || !suffix || lexer->lookahead != '(') return -1;
    bool signature, prototype;
    if (!macro_arguments(in, &signature, &prototype) || !macro_spaces(in)) return -1;
    char word[129];
    if (!macro_word(in, word, sizeof(word))) return -1;
    macro_spaces(in);
    if (macro_matches(word, "return continue break") || lexer->lookahead == '=') return LINE_CALL;
    return -1;
}

static bool scan_macro(TSLexer *lexer, const bool *symbols, unsigned offset) {
    const bool *valid = symbols + offset;
    if (valid[RECOVERY]) return false;
    unsigned spaces = 0;
    while (macro_space(lexer->lookahead) && ++spaces <= 256) lexer->advance(lexer, true);
    const bool lower = lexer->lookahead >= 'a' && lexer->lookahead <= 'z';
    if (!macro_upper(lexer->lookahead) && !(lower && (valid[LINE_CALL] || valid[MODIFIER])))
        return false;
    Lookahead in = {lexer, 4096};
    char name[129];
    // Only the derived C++ grammar appends this token. A literal-led
    // initializer cannot be an ordinary function parameter declaration.
    const bool constructor = offset != 0 && valid[CPP_CONSTRUCTED_TYPE];
    bool uppercase = true;
    unsigned length = 0;
    while (macro_identifier_byte(lexer->lookahead)) {
        if (lexer->lookahead >= 'a' && lexer->lookahead <= 'z') {
            if (!constructor && !lower) return false;
            uppercase = false;
        }
        if (length + 1 >= sizeof(name)) return false;
        name[length++] = (char)lexer->lookahead;
        if (!macro_next(&in)) return false;
    }
    if ((length < 2 && lexer->lookahead != '(') || lexer->lookahead >= 128 || lexer->lookahead == '$') return false;
    name[length] = 0;
    lexer->mark_end(lexer);
    if (constructor && macro_space(lexer->lookahead)) {
        macro_spaces(&in);
        if (macro_identifier_byte(lexer->lookahead)) {
            char variable[129];
            if (!macro_word(&in, variable, sizeof(variable))) return false;
            macro_spaces(&in);
            if (lexer->lookahead != '(' || !macro_next(&in)) return false;
            macro_spaces(&in);
            if (lexer->lookahead != '"' && lexer->lookahead != '\'') return false;
            lexer->result_symbol = (TSSymbol)(offset + CPP_CONSTRUCTED_TYPE);
            return true;
        }
    }
    if (lower) {
        int role = lower_role(&in, valid, name);
        if (role < 0 || !in.remaining) return false;
        lexer->result_symbol = (TSSymbol)(offset + role);
        return true;
    }
    if (!uppercase) return false;
    int token = macro_role(&in, valid, name);
    if (token < 0 || !in.remaining) return false;
    lexer->result_symbol = (TSSymbol)(offset + token);
    return true;
}
#endif
