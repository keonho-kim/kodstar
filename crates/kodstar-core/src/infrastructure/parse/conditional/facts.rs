// Purpose: 분기별 지역 ID를 정규화하고 동일한 구문 사실을 제한된 메모리에서 병합.
// Pattern: Fact Reducer.
// Usage: conditional 추출이 각 투영의 사실을 전달하고 파일 종료 시 해제.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs, crates/kodstar-core/src/domain/facts.rs.

use super::spill::registry::Registry;
#[cfg(test)]
mod tests;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::domain::facts::{Fact, Scope};
use std::collections::HashMap;

pub(in crate::infrastructure::parse) struct Merger<'a> {
    registry: Registry,
    mapping: HashMap<u32, u32>,
    pending: Option<Scope>,
    next: u32,
    limit: usize,
    cancel: &'a Cancellation,
    emit: &'a mut dyn FnMut(Fact) -> Result<()>,
}

impl<'a> Merger<'a> {
    pub(in crate::infrastructure::parse) fn new(
        limit: usize,
        source_bytes: usize,
        cancel: &'a Cancellation,
        emit: &'a mut dyn FnMut(Fact) -> Result<()>,
    ) -> Self {
        Self {
            registry: Registry::new(limit, source_bytes),
            mapping: HashMap::new(),
            pending: None,
            next: 0,
            limit,
            cancel,
            emit,
        }
    }

    pub(in crate::infrastructure::parse) fn begin(&mut self) -> Result<()> {
        self.flush_scope()?;
        self.mapping.clear();
        Ok(())
    }

    pub(in crate::infrastructure::parse) fn finish(&mut self) -> Result<()> {
        self.flush_scope()
    }

    fn id(&self, local: u32) -> Result<u32> {
        if local == 0 {
            return Ok(0);
        }
        self.mapping
            .get(&local)
            .copied()
            .ok_or_else(|| Error::operation("conditional fact references an unknown local object"))
    }

    fn next_id(&self) -> Result<u32> {
        self.next
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "too many conditional syntax objects"))
    }

    fn flush_scope(&mut self) -> Result<()> {
        let Some(mut scope) = self.pending.take() else {
            return Ok(());
        };
        let local = scope.local_id;
        scope.local_id = 0;
        scope.parent = scope.parent.map(|id| self.id(id)).transpose()?;
        let id = self.next_id()?;
        let canonical = if let Some(previous) = self.registry.record(&scope, id, self.cancel)? {
            previous
        } else {
            self.next = id;
            scope.local_id = id;
            (self.emit)(Fact::Scope(scope))?;
            id
        };
        self.map(local, canonical)?;
        Ok(())
    }

    pub(in crate::infrastructure::parse) fn push(&mut self, mut fact: Fact) -> Result<()> {
        self.cancel.check()?;
        let paired = matches!(&fact, Fact::Definition(d) if self.pending.as_ref().is_some_and(|s| s.local_id == d.local_id));
        if !paired {
            self.flush_scope()?;
        }
        match fact {
            Fact::Scope(scope) => {
                self.pending = Some(scope);
                return Ok(());
            }
            Fact::Definition(mut definition) => {
                let local = definition.local_id;
                definition.local_id = 0;
                definition.owner = definition.owner.map(|id| self.id(id)).transpose()?;
                definition.scope = self.id(definition.scope)?;
                let mut scope = self.pending.take();
                if let Some(scope) = &mut scope {
                    scope.local_id = 0;
                    scope.parent = scope.parent.map(|id| self.id(id)).transpose()?;
                }
                let key = (definition, scope);
                let id = self.next_id()?;
                let canonical =
                    if let Some(previous) = self.registry.record(&key, id, self.cancel)? {
                        previous
                    } else {
                        self.next = id;
                        let (mut definition, mut scope) = key;
                        if let Some(scope) = &mut scope {
                            scope.local_id = id;
                        }
                        if let Some(scope) = scope {
                            (self.emit)(Fact::Scope(scope))?;
                        }
                        definition.local_id = id;
                        (self.emit)(Fact::Definition(definition))?;
                        id
                    };
                self.map(local, canonical)?;
                return Ok(());
            }
            Fact::Use(ref mut usage) => {
                usage.source = self.id(usage.source)?;
                usage.scope = self.id(usage.scope)?;
                usage.remap_local_target(|local| self.id(local))?;
            }
            Fact::Binding(ref mut binding) => {
                binding.scope = self.id(binding.scope)?;
                binding.target = binding.target.map(|id| self.id(id)).transpose()?;
            }
            Fact::Program { ref mut owner, .. } => *owner = self.id(*owner)?,
            Fact::Module { .. } => {}
        }
        if self.registry.record(&fact, 0, self.cancel)?.is_none() {
            (self.emit)(fact)?;
        }
        Ok(())
    }

    fn map(&mut self, local: u32, canonical: u32) -> Result<()> {
        if self.mapping.len().saturating_add(1).saturating_mul(64) > self.limit {
            return Err(Error::new(
                ErrorKind::Limit,
                "conditional local ID map exceeds its byte budget",
            ));
        }
        self.mapping.insert(local, canonical);
        Ok(())
    }
}
