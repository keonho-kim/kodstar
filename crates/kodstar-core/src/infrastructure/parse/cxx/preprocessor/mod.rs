// Purpose: 가시성이 확인된 매크로를 토큰 단위로 치환하고 분기별 문맥을 검증한다.
// Pattern: Bounded Expansion.
// Usage: 해석기가 해당 사용 위치의 정의를 제공하며 원문과 확장문은 영속화하지 않는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/tokens.rs.

pub(crate) mod contracts;
pub(crate) mod effects;
pub(super) mod fragments;
pub(crate) mod pairs;
mod structure;
mod substitution;
mod tokens;
mod validation;
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use smol_str::SmolStr;
use std::sync::Arc;
use tokens::{args, identifier, lex};

const MAX_TOKENS: usize = 1024;
// A long, deterministic X-list may use the space otherwise reserved for
// alternatives. Keep the lexical limit and aggregate expansion budget fixed.
const EXPANDED_TOKENS: usize = MAX_TOKENS * 2;
const MAX_BYTES: usize = 16384;
const MAX_ALTERNATIVES: usize = 16;
type Words = Vec<SmolStr>;

#[derive(Eq, PartialEq)]
pub(crate) struct Definition {
    parameters: Option<Words>,
    variadic: bool,
    body: Words,
}

impl Definition {
    pub(crate) fn read(source: &[u8], name: &str) -> Option<Self> {
        // Line splices and alignment padding are not preprocessing tokens.
        // Bound the raw input independently of its normalized replacement.
        if source.len() > MAX_BYTES * 4 {
            return None;
        }
        let joined = std::str::from_utf8(source)
            .ok()?
            .replace("\\\r\n", "")
            .replace("\\\n", "");
        let raw = joined
            .trim_ascii_start()
            .strip_prefix('#')?
            .trim_ascii_start()
            .strip_prefix("define")?;
        if !raw.starts_with(char::is_whitespace) {
            return None;
        }
        let raw = raw.trim_ascii_start().strip_prefix(name)?;
        let mut body = lex(raw.as_bytes(), false)?;
        let mut variadic = false;
        let mut parameters = None;
        if raw.starts_with('(') {
            let (fields, n) = args(&body)?;
            let mut names = Words::new();
            if fields.len() != 1 || !fields[0].is_empty() {
                for field in fields {
                    if variadic {
                        return None;
                    }
                    let name = match field.as_slice() {
                        [s] if s == "..." => {
                            variadic = true;
                            SmolStr::new_static("__VA_ARGS__")
                        }
                        [s] if identifier(s) => s.clone(),
                        [s, ellipsis] if identifier(s) && ellipsis == "..." => {
                            variadic = true;
                            s.clone()
                        }
                        _ => return None,
                    };
                    if names.contains(&name) {
                        return None;
                    }
                    names.push(name);
                }
            }
            parameters = Some(names);
            body.drain(..n);
        } else if raw.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        if !bounded(&body) {
            body = structure::interfaces(&body)?;
            if !bounded(&body) {
                return None;
            }
        }
        Some(Self {
            parameters,
            variadic,
            body,
        })
    }

    pub(crate) fn bytes(&self) -> usize {
        [self.parameters.as_ref(), Some(&self.body)]
            .into_iter()
            .flatten()
            .map(|v| {
                v.capacity() * size_of::<SmolStr>() + v.iter().map(SmolStr::len).sum::<usize>()
            })
            .sum::<usize>()
            + size_of::<Self>()
    }
}

// A missing name is an ordinary token. An unavailable definition, invalid
// paste, recursion or exhausted budget invalidates the whole structural proof.
pub(crate) trait Environment {
    fn lookup(&mut self, name: &str, invoked: bool) -> Result<Option<Vec<Arc<Definition>>>>;
}

struct Expansion<'a, E> {
    env: &'a mut E,
    cancel: &'a Cancellation,
    stack: Words,
    selectors: Words,
    remaining: usize,
}

// An invocation has one preprocessing environment. If several definitions
// are possible, two uses of the same macro must still choose the same one.
// Each slot tracks the definitions compatible with this branch. Identical
// token streams from distinct definitions can share a slot mask.
#[derive(Clone, Eq, PartialEq)]
struct Alternative {
    words: Words,
    choices: [u16; MAX_ALTERNATIVES],
}

impl Alternative {
    fn empty() -> Self {
        Self {
            words: Vec::new(),
            choices: [u16::MAX; MAX_ALTERNATIVES],
        }
    }

    fn intersect(&self, other: &Self) -> Option<[u16; MAX_ALTERNATIVES]> {
        let mut choices = self.choices;
        for (mask, possible) in choices.iter_mut().zip(other.choices) {
            *mask &= possible;
            if *mask == 0 {
                return None;
            }
        }
        Some(choices)
    }
}

fn bounded(words: &[SmolStr]) -> bool {
    words.len() <= EXPANDED_TOKENS && words.iter().map(|s| s.len() + 1).sum::<usize>() <= MAX_BYTES
}

impl<E: Environment> Expansion<'_, E> {
    fn expand(&mut self, stream: &[SmolStr]) -> Result<Option<Vec<Alternative>>> {
        if self.stack.len() >= 24 || !bounded(stream) {
            return Ok(None);
        }
        let mut variants = vec![Alternative::empty()];
        let mut i = 0;
        while i < stream.len() {
            self.cancel.check()?;
            let Some(remaining) = self.remaining.checked_sub(variants.len()) else {
                return Ok(None);
            };
            self.remaining = remaining;
            let word = &stream[i];
            i += 1;
            let defs = if identifier(word) {
                if self.stack.contains(word) {
                    // An object alias may end in a member of its own name.
                    // That final member token is disabled during this rescan.
                    if self.stack.last() == Some(word)
                        && i >= 2
                        && matches!(stream[i - 2].as_str(), "." | "->")
                    {
                        for result in &mut variants {
                            result.words.push(word.clone())
                        }
                        continue;
                    }
                    return Ok(None);
                }
                let Some(defs) = self
                    .env
                    .lookup(word, stream.get(i).is_some_and(|s| s == "("))?
                else {
                    return Ok(None);
                };
                defs
            } else {
                Vec::new()
            };
            if defs.is_empty() {
                // These predefined values are numeric tokens. This probe
                // proves a grammar boundary and never publishes their spelling.
                let literal = match word.as_str() {
                    "__COUNTER__" | "__LINE__" => SmolStr::new_static("1"),
                    "__FILE__" => SmolStr::new_static("\"source\""),
                    _ => word.clone(),
                };
                for item in &mut variants {
                    item.words.push(literal.clone())
                }
                continue;
            }
            let callable = defs[0].parameters.is_some();
            if defs.iter().any(|def| def.parameters.is_some() != callable) {
                return Ok(None);
            }
            let mut actual = Vec::new();
            if callable {
                if stream.get(i).is_none_or(|s| s != "(") {
                    if self.stack.is_empty() && i == 1 {
                        return Ok(None);
                    }
                    for item in &mut variants {
                        item.words.push(word.clone())
                    }
                    continue;
                }
                let Some((fields, n)) = args(&stream[i..]) else {
                    return Ok(None);
                };
                i += n;
                actual = fields;
            }
            // An object alias can name a function-like macro. Rescan the
            // adjacent arguments with the replacement, preserving grouping.
            let rest = if !callable
                && stream.get(i).is_some_and(|s| s == "(")
                && defs
                    .iter()
                    .all(|d| d.body.len() == 1 && identifier(&d.body[0]))
            {
                let Some((_, n)) = args(&stream[i..]) else {
                    return Ok(None);
                };
                let original = &stream[i..i + n];
                i += n;
                original
            } else {
                &[]
            };
            self.stack.push(word.clone());
            let mut replacements: Vec<Alternative> = Vec::new();
            let mut providers = [0u16; MAX_ALTERNATIVES];
            let size = defs.len();
            if size > MAX_ALTERNATIVES {
                return Ok(None);
            }
            for (index, def) in defs.into_iter().enumerate() {
                let Some(inputs) = self.substitute(&def, &actual)? else {
                    return Ok(None);
                };
                for mut input in inputs {
                    input.words.extend_from_slice(rest);
                    let Some(outputs) = self.expand(&input.words)? else {
                        return Ok(None);
                    };
                    for mut output in outputs {
                        let Some(choices) = input.intersect(&output) else {
                            continue;
                        };
                        output.choices = choices;
                        validation::strip_diagnostics(&mut output.words);
                        let slot =
                            if let Some(slot) = replacements.iter().position(|r| *r == output) {
                                slot
                            } else {
                                if replacements.len() >= MAX_ALTERNATIVES {
                                    return Ok(None);
                                }
                                replacements.push(output);
                                replacements.len() - 1
                            };
                        providers[slot] |= 1u16 << index;
                    }
                }
            }
            self.stack.pop();
            if size > 1 && replacements.len() > 1 {
                let slot = if let Some(slot) = self.selectors.iter().position(|s| s == word) {
                    slot
                } else if self.selectors.len() < MAX_ALTERNATIVES {
                    self.selectors.push(word.clone());
                    self.selectors.len() - 1
                } else {
                    return Ok(None);
                };
                for (output, mask) in replacements.iter_mut().zip(providers) {
                    output.choices[slot] &= mask;
                }
            }
            let Some(next) = combine(&variants, &replacements) else {
                return Ok(None);
            };
            variants = next;
        }
        Ok((!variants.is_empty()
            && variants.iter().all(|v| bounded(&v.words))
            && variants.iter().map(|v| v.words.len()).sum::<usize>()
                <= MAX_ALTERNATIVES * MAX_TOKENS)
            .then_some(variants))
    }
}

fn combine(prefixes: &[Alternative], suffixes: &[Alternative]) -> Option<Vec<Alternative>> {
    let mut result = Vec::new();
    let mut count = 0;
    for prefix in prefixes {
        for suffix in suffixes {
            let Some(choices) = prefix.intersect(suffix) else {
                continue;
            };
            let len = prefix.words.len() + suffix.words.len();
            count += len;
            if result.len() >= MAX_ALTERNATIVES
                || len > EXPANDED_TOKENS
                || count > MAX_ALTERNATIVES * MAX_TOKENS
            {
                return None;
            }
            let mut words = Vec::with_capacity(len);
            words.extend_from_slice(&prefix.words);
            words.extend_from_slice(&suffix.words);
            if !bounded(&words) {
                return None;
            }
            result.push(Alternative { words, choices });
        }
    }
    Some(result)
}

pub(crate) use validation::{Shape, Verifier};
