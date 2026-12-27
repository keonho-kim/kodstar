// Purpose: Rust의 필드 및 반환 타입 주석을 메모리에서 선언 후보로 확장.
// Pattern: Typed Lookup.
// Usage: field_types와 return_types가 동일한 재귀 표현 해석기를 사용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/field_types.rs, crates/kodstar-core/src/application/analysis/resolve/returns/mod.rs.

use crate::application::analysis::resolve::{Lookup, lexical::receiver_type, rust::work::fallback};
use crate::domain::diagnostics::Result;

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn reset_targets(&mut self) -> Result<()> {
        if let Some(work) = &mut self.ram {
            work.ids.clear();
        } else {
            self.connection
                .cached_execute("DELETE FROM resolution_candidates", [])?;
        }
        Ok(())
    }

    // A return projection retains concrete producers and constructor owners;
    // a field projection preserves non-fields. Nested expressions have their
    // own candidate vector, but share the same dependency journal and limits.
    pub(in crate::application::analysis::resolve) fn expand_types(
        &mut self,
        call: Option<usize>,
    ) -> Result<bool> {
        let mut unknown = call.is_some() && self.has_externals();
        let work = self.ram.as_mut().ok_or_else(fallback)?;
        let index = work.catalog;
        if call.is_none()
            && !work
                .ids
                .iter()
                .any(|&id| index.symbol(id).is_ok_and(|s| s.kind.as_ref() == "field"))
        {
            return Ok(false);
        }
        let prior = std::mem::take(&mut work.ids);
        let depth = call.unwrap_or(self.member_depth);
        let mut result = Vec::new();
        for id in prior {
            let symbol = index.symbol(id)?;
            let kind = symbol.kind.as_ref();
            let work = self.ram.as_mut().ok_or_else(fallback)?;
            if call.is_none() && kind != "field" || call.is_some() && symbol.is_type() {
                work.charge(size_of::<i64>())?;
                result.push(id);
                continue;
            }
            if call.is_some() {
                if kind == "constructor"
                    && let Some(owner) = symbol.owner
                    && matches!(index.symbol(owner)?.kind.as_ref(), "class" | "struct")
                {
                    work.charge(size_of::<i64>())?;
                    result.push(owner);
                }
                if !matches!(kind, "method" | "function") {
                    continue;
                }
            }
            let mut annotated = false;
            for note in index.annotations(id) {
                let key = note.kind.as_ref();
                if call.is_some() && key != "return_type"
                    || call.is_none() && !matches!(key, "field" | "field_factory")
                {
                    continue;
                }
                let Some(value) = note.value.as_deref() else {
                    continue;
                };
                annotated = true;
                self.reset_targets()?;
                let context = index.context(symbol.file_id)?;
                if key == "field_factory" {
                    self.call_result(context, note.scope, note.position, value, depth + 1)?;
                } else {
                    let scope = if call.is_some() {
                        symbol.scope
                    } else {
                        note.scope
                    };
                    self.type_expression(
                        context,
                        scope,
                        note.position,
                        receiver_type(context.language, value),
                        depth + 1,
                    )?;
                }
                let work = self.ram.as_ref().ok_or_else(fallback)?;
                let start = result.len();
                for &hit in &work.ids {
                    if index.symbol(hit)?.is_type() {
                        work.charge(size_of::<i64>())?;
                        result.push(hit);
                    }
                }
                unknown |= call.is_some() && start == result.len();
            }
            unknown |= call.is_some() && !annotated;
        }
        result.sort_unstable();
        result.dedup();
        self.ram.as_mut().ok_or_else(fallback)?.ids = result;
        Ok(unknown)
    }
}
