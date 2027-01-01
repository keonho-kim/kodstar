// Purpose: 전처리기의 인자 사전 전개, 가변 인자, 문자열화와 토큰 결합을 처리한다.
// Pattern: Token Substitution.
// Usage: 정의 한 개와 사용 지점의 인자로 제한된 재검색 토큰 열을 만든다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs.

use super::{
    Alternative, Definition, Environment, Expansion, SmolStr, Words, args, bounded, combine,
    identifier, lex,
};
use crate::domain::diagnostics::Result;

impl<E: Environment> Expansion<'_, E> {
    pub(super) fn substitute(
        &mut self,
        def: &Definition,
        fields: &[Words],
    ) -> Result<Option<Vec<Alternative>>> {
        let mut actual = fields.to_vec();
        let parameters = def.parameters.as_deref().unwrap_or_default();
        if parameters.is_empty() && actual.len() == 1 && actual[0].is_empty() {
            actual.clear()
        }
        if def.variadic {
            let fixed = parameters.len() - 1;
            if actual.len() < fixed {
                return Ok(None);
            }
            let mut tail = Words::new();
            for (i, field) in actual.drain(fixed..).enumerate() {
                if i > 0 {
                    tail.push(",".into())
                }
                tail.extend(field);
            }
            actual.push(tail);
        }
        if parameters.len() != actual.len() {
            return Ok(None);
        }
        let mut body = def.body.clone();
        if def.variadic {
            while let Some(i) = body.iter().position(|s| s == "__VA_OPT__") {
                let Some((_, width)) = args(&body[i + 1..]) else {
                    return Ok(None);
                };
                if actual.last().is_none_or(Vec::is_empty) {
                    body.drain(i..=i + width);
                } else {
                    body.remove(i + width);
                    body.drain(i..i + 2);
                }
            }
        }
        let mut chunks = vec![Alternative::empty()];
        let mut expanded = vec![None; parameters.len()];
        let mut i = 0;
        let mut paste = false;
        while i < body.len() {
            let item = &body[i];
            i += 1;
            if item == "##" {
                if i == 1 || paste || i == body.len() {
                    return Ok(None);
                }
                paste = true;
                continue;
            }
            let stringify = item == "#";
            let item = if stringify {
                let Some(word) = body.get(i) else {
                    return Ok(None);
                };
                i += 1;
                word
            } else {
                item
            };
            let parameter = parameters.iter().position(|s| s == item);
            let join_next = body.get(i).is_some_and(|s| s == "##");
            let mut raw = Words::new();
            if let Some(p) = parameter {
                if stringify {
                    // Keep this a single literal, including quotes and commas.
                    let mut text = String::from("\"");
                    for (i, t) in actual[p].iter().enumerate() {
                        if i != 0 {
                            text.push(' ')
                        }
                        for c in t.chars() {
                            if matches!(c, '"' | '\\') {
                                text.push('\\')
                            }
                            text.push(c);
                        }
                    }
                    text.push('"');
                    raw.push(text.into());
                } else if paste || join_next {
                    raw.extend_from_slice(&actual[p]);
                } else {
                    if expanded[p].is_none() {
                        expanded[p] = self.expand(&actual[p])?;
                    }
                    let Some(alternatives) = expanded[p].as_ref() else {
                        return Ok(None);
                    };
                    let Some(next) = combine(&chunks, alternatives) else {
                        return Ok(None);
                    };
                    chunks = next;
                    continue;
                }
            } else if stringify {
                return Ok(None);
            } else {
                raw.push(item.clone())
            }
            for variant in &mut chunks {
                let chunk = &mut variant.words;
                if paste {
                    let Some(left) = chunk.pop() else {
                        return Ok(None);
                    };
                    let right = raw.first().map_or("", SmolStr::as_str);
                    let glued = smol_str::format_smolstr!("{left}{right}");
                    if !glued.is_empty()
                        && (!identifier(&glued)
                            && !glued.as_bytes()[0].is_ascii_digit()
                            && !glued.starts_with('"')
                            || lex(glued.as_bytes(), false)
                                .is_none_or(|s| s.as_slice() != std::slice::from_ref(&glued)))
                    {
                        return Ok(None);
                    }
                    if !glued.is_empty() || join_next {
                        chunk.push(glued)
                    }
                    chunk.extend(raw.iter().skip(1).cloned());
                } else if raw.is_empty() && join_next {
                    // A placemarker keeps an empty argument from gluing the
                    // preceding unrelated token to the next operand.
                    chunk.push(SmolStr::default())
                } else {
                    chunk.extend_from_slice(&raw);
                }
                if !bounded(chunk) {
                    return Ok(None);
                }
            }
            paste = false;
        }
        Ok(Some(chunks))
    }
}
