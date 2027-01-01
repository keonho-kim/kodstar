// Purpose: Project dialect-specific DDL onto relation-bearing SQL without changing token spans.
// Pattern: Token stream normalization.
// Usage: SQL extraction retries dialect scripts after the generic parser rejects them.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts/sql.rs.

use sqlparser::tokenizer::{Token, TokenWithSpan};

pub(super) fn project(tokens: Vec<TokenWithSpan>) -> Option<Vec<TokenWithSpan>> {
    let tokens: Vec<_> = tokens
        .into_iter()
        .filter(|t| !matches!(t.token, Token::Whitespace(_)))
        .collect();
    let mut output = Vec::with_capacity(tokens.len());
    let mut create = false;
    let mut table = false;
    let mut i = 0;
    while i < tokens.len() {
        let word = |j: usize, expected: &str| tokens.get(j).is_some_and(|t| keyword(t, expected));
        let mut current = tokens[i].clone();
        if word(i, "CREATE") {
            create = true;
        }
        if word(i, "TABLE") {
            table = true;
        }
        if word(i, "DROP") {
            let mut k = i + 2;

            while tokens
                .get(k)
                .is_some_and(|t| matches!(t.token, Token::Word(_) | Token::Period))
                && !word(k, "IF")
                && !word(k, "IS")
            {
                k += 1
            }
            // A malformed existence qualifier does not change the named DROP target.
            if word(k, "IS")
                && word(k + 1, "EXISTS")
                && tokens
                    .get(k + 2)
                    .is_some_and(|t| t.token == Token::SemiColon)
            {
                output.extend_from_slice(&tokens[i..k]);
                i = k + 2;
                continue;
            }
            if word(k, "IF") && word(k + 1, "EXISTS") {
                output.extend_from_slice(&tokens[i..i + 2]);
                output.extend_from_slice(&tokens[k..k + 2]);
                output.extend_from_slice(&tokens[i + 2..k]);
                i = k + 2;
                continue;
            }
        }
        if word(i, "INSERT")
            && word(i + 1, "INTO")
            && i > 0
            && tokens[i - 1].token == Token::RParen
            && tokens[i - 1].span.end.line < tokens[i].span.start.line
            && create
        {
            let mut end = tokens[i - 1].clone();
            end.token = Token::SemiColon;
            output.push(end);
            create = false;
            table = false;
        } else if word(i, "GO")
            && i > 0
            && tokens[i - 1].span.end.line < tokens[i].span.start.line
            && tokens
                .get(i + 1)
                .is_none_or(|t| t.span.start.line > tokens[i].span.end.line)
        {
            current.token = Token::SemiColon;
        } else if tokens[i].token == Token::Comma
            && i > 0
            && tokens.get(i + 1).is_some_and(|t| t.token == Token::RParen)
            && table
        {
            i += 1;
            continue;
        } else if word(i, "KEY")
            && (word(i + 1, "INT")
                || word(i + 1, "INTEGER")
                || word(i + 1, "VARCHAR")
                || word(i + 1, "BOOLEAN"))
        {
            if let Token::Word(w) = &mut current.token {
                w.keyword = sqlparser::keywords::Keyword::NoKeyword
            }
        } else if word(i, "ALTER") && word(i + 1, "COLUMN") && word(i + 3, "VARCHAR") {
            let mut ty = tokens[i + 3].clone();
            ty.token = Token::make_keyword("TYPE");
            output.extend_from_slice(&tokens[i..i + 3]);
            output.push(ty);
            i += 3;
            continue;
        } else if word(i, "COST")
            && i > 0
            && word(i - 1, "VOLATILE")
            && tokens
                .get(i + 1)
                .is_some_and(|t| matches!(t.token, Token::Number(..)))
        {
            i += 2;
            continue;
        } else if tokens[i].token == Token::Pipe
            && i > 0
            && (word(i - 1, "VOLATILE") || i >= 3 && word(i - 2, "COST") && word(i - 3, "VOLATILE"))
        {
            current.token = Token::SemiColon;
        } else if word(i, "CREATE")
            && (word(i + 1, "MEMORY") || word(i + 1, "CACHED"))
            && word(i + 2, "TABLE")
        {
            i += 1;
        } else if word(i, "LONG") && (word(i + 1, "VARCHAR") || word(i + 1, "VARBINARY")) {
            i += 1;
            continue;
        } else if word(i, "SEQUENCE")
            && word(i + 1, "NAME")
            && i > 1
            && tokens[i - 1].token == Token::LParen
            && word(i - 2, "IDENTITY")
            && tokens
                .get(i + 2)
                .is_some_and(|t| matches!(t.token, Token::Word(_)))
        {
            i += 3;
            continue;
        } else if tokens[i].token == Token::Div
            && i > 0
            && tokens[i - 1].token == Token::RParen
            && tokens[i - 1].span.end.line < tokens[i].span.start.line
            && tokens
                .get(i + 1)
                .is_none_or(|t| t.span.start.line > tokens[i].span.end.line)
        {
            current.token = Token::SemiColon;
        }
        if current.token == Token::SemiColon {
            create = false;
            table = false;
        }
        output.push(current);
        i += 1;
    }
    routines(output)
}

fn keyword(t: &TokenWithSpan, name: &str) -> bool {
    matches!(&t.token,Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(name))
}

// Keep cursor SELECTs at the original positions. Procedure attributes and
// control statements are outside the SQL relation namespace.
fn routines(input: Vec<TokenWithSpan>) -> Option<Vec<TokenWithSpan>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < input.len() {
        let s = &input[at..];
        let is = |i: usize, k: &str| s.get(i).is_some_and(|t| keyword(t, k));
        let routine = is(0, "CREATE") && is(1, "PROCEDURE");
        if (routine || (is(0, "BEGIN") && is(1, "EXECUTE") && is(2, "IMMEDIATE")))
            && let Some(first) = s.iter().position(|t| t.token == Token::SemiColon)
        {
            if routine
                && s[..first]
                    .windows(2)
                    .any(|w| keyword(&w[0], "EXTERNAL") && keyword(&w[1], "NAME"))
            {
                at += first + 1;
                continue;
            }
            if let Some(end) = s
                .windows(2)
                .position(|w| keyword(&w[0], "END") && w[1].token == Token::SemiColon)
            {
                let mut i = 0;
                while i < end {
                    if is(i, "SELECT") || is(i, "INSERT") || is(i, "DELETE") || is(i, "UPDATE") {
                        let start = i;
                        while i < end && s[i].token != Token::SemiColon {
                            i += 1
                        }
                        let last =
                            if i >= 3 && is(i - 3, "FOR") && is(i - 2, "READ") && is(i - 1, "ONLY")
                            {
                                i - 3
                            } else {
                                i
                            };
                        out.extend_from_slice(&s[start..last]);
                        out.push(s[end + 1].clone());
                    }
                    i += 1;
                }
                at += end + 2;
                if input.get(at).is_some_and(|t| t.token == Token::Pipe) {
                    at += 1
                }
                continue;
            }
        }
        let anonymous = is(0, "DO")
            && s.get(1)
                .is_some_and(|t| matches!(t.token, Token::DollarQuotedString(_)));
        if (anonymous || is(0, "CREATE") && is(1, "OR") && is(2, "REPLACE") && is(3, "FUNCTION"))
            && let Some(end) = s.iter().position(|t| t.token == Token::SemiColon)
            && s[..end]
                .iter()
                .any(|t| matches!(t.token, Token::DollarQuotedString(_)))
        {
            // Parse the SQL inside a dollar-quoted routine at its own source offset.
            for tok in &s[..end] {
                if let Token::DollarQuotedString(body) = &tok.token {
                    let dialect = sqlparser::dialect::GenericDialect {};
                    let inner = sqlparser::tokenizer::Tokenizer::new(&dialect, &body.value)
                        .tokenize_with_location()
                        .ok()?;
                    let mut active = false;
                    let mut found = false;
                    for mut t in inner {
                        if [
                            "SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "CREATE", "DROP",
                        ]
                        .iter()
                        .any(|k| keyword(&t, k))
                        {
                            active = true;
                            found = true;
                        }
                        if !active {
                            continue;
                        }
                        if t.token == Token::SemiColon {
                            active = false;
                        }
                        for point in [&mut t.span.start, &mut t.span.end] {
                            if point.line == 1 {
                                point.column += tok.span.start.column
                                    + 1
                                    + body.tag.as_ref().map_or(0, |v| v.chars().count() as u64);
                            }
                            point.line += tok.span.start.line - 1;
                        }
                        out.push(t);
                    }
                    if active || (anonymous && !found) {
                        return None;
                    }
                }
            }
            at += end + 1;
            continue;
        }
        if is(0, "ALTER")
            && is(1, "FUNCTION")
            && let Some(end) = s.iter().position(|t| t.token == Token::SemiColon)
            && s[..end]
                .windows(2)
                .any(|w| keyword(&w[0], "OWNER") && keyword(&w[1], "TO"))
        {
            at += end + 1;
            continue;
        }
        out.push(s[0].clone());
        at += 1;
    }
    Some(out)
}
