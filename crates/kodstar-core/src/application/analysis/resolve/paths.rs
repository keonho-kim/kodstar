// Purpose: Track a pending symbol at each scope jump and reject duplicate proof states.
// Pattern: Bounded pushdown frontier.
// Usage: Local aliases and re-export edges replace the symbol at their declaration boundary.
// Related: crates/kodstar-core/src/application/analysis/resolve/lexical.rs, crates/kodstar-core/src/application/analysis/resolve/javascript/exports.rs.

use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::HashSet;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) struct Frame {
    pub file: i64,
    pub scope: u32,
    pub at: usize,
    pub symbol: SmolStr,
}

#[derive(Default)]
pub(super) struct Paths {
    seen: HashSet<Frame>,
    stack: Vec<Frame>,
    bytes: usize,
}

impl Paths {
    /// Returns false on exhaustion. Already scheduled states are shared, not
    /// a limit failure. The caller records every incoming edge separately.
    pub fn push(&mut self, file: i64, scope: u32, at: usize, name: &str) -> bool {
        let state = Frame {
            file,
            scope,
            at,
            symbol: SmolStr::new(name),
        };
        if self.seen.contains(&state) {
            return true;
        }
        self.bytes = self.bytes.saturating_add(name.len() + 192);
        if self.bytes > 512 * 1024 {
            return false;
        }
        self.seen.insert(state.clone());
        self.stack.push(state);
        true
    }
}
impl Iterator for Paths {
    type Item = Frame;
    fn next(&mut self) -> Option<Frame> {
        self.stack.pop()
    }
}

// Scope edges carry the pending symbol unchanged. A declaration consumes
// exactly one symbol, then control resumes at the next saved member.
// The inline stack handles the usual bare and single-member references.
pub(super) struct SymbolPath<'a> {
    names: SmallVec<[&'a str; 4]>,
    scopes: SmallVec<[u32; 8]>,
    visited: Option<HashSet<u32>>,
}
impl<'a> SymbolPath<'a> {
    pub fn new(name: &'a str, scope: u32) -> Self {
        Self {
            names: smallvec::smallvec![name],
            scopes: smallvec::smallvec![scope],
            visited: None,
        }
    }
    pub fn push(&mut self, symbol: &'a str) {
        self.names.push(symbol)
    }
    pub fn observations(&self) -> impl Iterator<Item = (u32, bool)> {
        self.scopes
            .iter()
            .enumerate()
            .map(|(i, &scope)| (scope, i + 1 == self.scopes.len()))
    }
    pub fn pop(&mut self) -> Option<&'a str> {
        self.names.pop()
    }
    pub fn at(&self) -> Option<(u32, &'a str)> {
        Some((*self.scopes.last()?, *self.names.last()?))
    }
    pub fn jump(&mut self, parent: u32) -> crate::Result<()> {
        // Every parent is a declaration that precedes its child. Rebased
        // embedded scopes can have non-monotone IDs, so use the path itself.
        let repeated = if self.scopes.len() <= 16 {
            self.scopes.contains(&parent)
        } else {
            let visited = self
                .visited
                .get_or_insert_with(|| self.scopes.iter().copied().collect());
            !visited.insert(parent)
        };
        if repeated {
            return Err(crate::Error::operation("cyclic parent in scope graph"));
        }
        if self.scopes.len() >= 131072 {
            return Err(crate::Error::new(
                crate::ErrorKind::Limit,
                "scope path exceeds analysis budget",
            ));
        }
        self.scopes.push(parent);
        Ok(())
    }
}

/// A unique import replaces the current module frame. The remaining
/// qualified suffix travels with the selected symbol to the next scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Jump {
    pub file: i64,
    pub scope: u32,
    pub module: String,
    pub imported: String,
}

impl Jump {
    pub fn exported(
        record: &super::modules::export_records::Export,
        head: &str,
        tail: Option<&str>,
    ) -> Option<Self> {
        if record.kind != "export" || record.condition.is_some() {
            return None;
        }
        let module = record.module.as_deref().filter(|s| !s.is_empty())?;
        let name = if record.name == "*" {
            head
        } else {
            record.imported.as_deref()?
        };
        Some(Self {
            file: record.file,
            scope: record.scope,
            module: module.to_owned(),
            imported: tail.map_or_else(|| name.to_owned(), |part| format!("{name}::{part}")),
        })
    }
}

impl super::Lookup<'_, '_> {
    /// Each invocation saves its member and overload constraint. A return
    /// consumes exactly that continuation in the selected receiver scope.
    pub(super) fn continuations(
        &mut self,
        context: &super::FileContext,
        scope: u32,
        position: usize,
        mut path: &str,
        depth: usize,
    ) -> crate::Result<()> {
        let mut stack = SmallVec::<[(&str, Option<usize>); 4]>::new();
        let mut arity = None;
        loop {
            let Some((producer, member)) = path.rsplit_once('#') else {
                self.reason = Some("missing result scope");
                return Ok(());
            };
            stack.push((member, arity));
            let java = (context.language == crate::Language::Java)
                .then(|| crate::domain::resolve::java::call(producer))
                .flatten();
            let head = java.map_or(producer, |(_, name)| name);
            if let Some(inner) = head.strip_prefix("@result:") {
                arity = java.map(|(count, _)| count);
                path = inner;
            } else {
                self.call_result(context, scope, position, producer, depth + 1)?;
                break;
            }
        }
        while let Some((member, arity)) = stack.pop() {
            self.members(member)?;
            if let Some(count) = arity {
                self.java_call_targets(count)?;
            }
            if stack.is_empty() || !self.has_candidates()? {
                break;
            }
            self.return_types(depth + 1, super::returns::ValueSource::Call)?;
        }
        Ok(())
    }
}

pub(super) struct BindingPath<'a> {
    pub scope: u32,
    pub symbol: std::borrow::Cow<'a, str>,
    pub binding: Option<super::Binding>,
}
impl super::Lookup<'_, '_> {
    /// Alias targets resume in the scope of the declaration, including the
    /// original visibility point. Calls and typed receivers take identical jumps.
    pub(super) fn follow_name<'a>(
        &mut self,
        context: &super::FileContext,
        scope: u32,
        position: usize,
        name: &'a str,
    ) -> crate::Result<Option<BindingPath<'a>>> {
        let mut scope = scope;
        let mut position = position;
        let mut symbol = std::borrow::Cow::Borrowed(name);
        let mut paths = Paths::default();
        let binding = loop {
            let found = self.binding(context, scope, position, &symbol)?;
            let Some(ref b) = found else { break None };
            if b.target.is_none()
                && b.module.is_none()
                && b.kind == "alias"
                && let Some(target) = b.imported.as_deref()
                && target
                    .chars()
                    .all(|v| v.is_alphanumeric() || matches!(v, '_' | '$'))
                && let crate::domain::resolve::Reference::Bare(next) =
                    crate::domain::resolve::reference(context.language, target)
            {
                if !paths.push(context.id, b.scope, b.position, &next) {
                    self.reason = Some("alias path exceeds the analysis budget");
                    return Ok(None);
                }
                let Some(frame) = paths.next() else {
                    self.reason = Some("cyclic alias");
                    return Ok(None);
                };
                scope = frame.scope;
                position = frame.at;
                symbol = std::borrow::Cow::Owned(frame.symbol.to_string());
            } else {
                break found;
            }
        };
        Ok(Some(BindingPath {
            scope,
            symbol,
            binding,
        }))
    }
}
