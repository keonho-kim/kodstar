// Purpose: 같은 Rust 세대의 지역 ID, 타입 주석과 재수출 선언을 제한된 메모리로 조회.
// Pattern: Bounded Snapshot.
// Usage: Rust index가 전체 스코프와 함께 한 번 읽고 해석이 끝나면 폐기한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/index.rs, crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs.

use super::{Budget, Index, Symbol};
use crate::application::analysis::resolve::{FileContext, modules::export_records::Export};
use crate::domain::{
    diagnostics::{Error, Result},
    resolve::namespaces::Namespace,
};
use rusqlite::Connection;

pub(super) struct Note {
    pub symbol: i64,
    pub scope: u32,
    pub position: usize,
    pub kind: Box<str>,
    pub value: Option<Box<str>>,
}

pub(super) struct Details {
    locals: Vec<usize>,
    pub(super) notes: Vec<Note>,
    pub exports: Vec<(i64, i64, Export)>,
}

impl Details {
    pub(super) fn load(
        c: &Connection,
        budget: &mut Budget<'_>,
        symbols: &[Symbol],
    ) -> Result<Option<Self>> {
        let Some(mut locals) = budget.vector::<usize>(symbols.len()) else {
            return Ok(None);
        };
        locals.extend(0..symbols.len());
        locals.sort_unstable_by_key(|&i| (symbols[i].file_id, symbols[i].local));
        let Some(notes)=budget.read(c,
            "SELECT s.id,b.scope_id,b.start_byte,b.kind,
               CASE WHEN b.kind='field_factory' THEN b.imported_name ELSE b.type_name END
             FROM bindings b JOIN symbols_rows s ON s.file_id=b.file_id AND s.local_id=b.target_local
             WHERE b.kind_id IN (SELECT id FROM atoms WHERE value IN
               ('enum_case','rust_constructor','value_constructor','field','field_factory','return_type','rust_macro_export'))
             ORDER BY s.id,b.id", &[3,4],|r|Ok(Note{
               symbol:r.get(0)?,scope:r.get(1)?,position:r.get(2)?,
               kind:r.get::<_,String>(3)?.into_boxed_str(),
               value:r.get::<_,Option<String>>(4)?.map(String::into_boxed_str),
            }))? else{return Ok(None)};
        let Some(exports)=budget.read(c,
            "SELECT b.file_id,b.scope_id,b.module_name,b.imported_name,b.start_byte,b.kind,b.name,b.type_name,
                    b.name_key_id,b.id
             FROM resolution_exports e CROSS JOIN bindings b ON b.id=e.binding_id
             ORDER BY e.file_id,b.id", &[2,3,5,6,7],|r|Ok((r.get(8)?,r.get(9)?,Export::read(r)?)))?
        else{return Ok(None)};
        Ok(Some(Self {
            locals,
            notes,
            exports,
        }))
    }
}

impl Index {
    pub(in crate::application::analysis::resolve) fn context(
        &self,
        file: i64,
    ) -> Result<&FileContext> {
        self.scopes
            .context(file)
            .ok_or_else(|| Error::operation("missing Rust file context"))
    }

    pub(in crate::application::analysis::resolve) fn local(
        &self,
        file: i64,
        local: u32,
    ) -> Option<i64> {
        let entries = &self.details.locals;
        let at = entries
            .binary_search_by_key(&(file, local), |&i| {
                (self.symbols[i].file_id, self.symbols[i].local)
            })
            .ok()?;
        Some(self.symbols[entries[at]].id)
    }

    pub(super) fn symbol(&self, id: i64) -> Result<&Symbol> {
        if id > 0
            && let Some(s) = self.symbols.get(id as usize - 1)
            && s.id == id
        {
            return Ok(s);
        }
        self.symbols
            .binary_search_by_key(&id, |s| s.id)
            .map(|at| &self.symbols[at])
            .map_err(|_| Error::operation("missing Rust symbol in resolution snapshot"))
    }

    pub(super) fn annotations(&self, id: i64) -> &[Note] {
        let notes = &self.details.notes;
        let start = notes.partition_point(|n| n.symbol < id);
        let tail = &notes[start..];
        &tail[..tail.partition_point(|n| n.symbol == id)]
    }

    // Re-exports belong to the nearest declaration; relative paths use the
    // nearest module, which may be outside that declaration.
    pub(super) fn enclosing(
        &self,
        file: i64,
        mut scope: u32,
        module_only: bool,
    ) -> Result<Option<&Symbol>> {
        let lex = self
            .scopes
            .file(file)
            .ok_or_else(|| Error::operation("missing lexical scope"))?;
        for _ in 0..1025 {
            if let Some(id) = self.local(file, scope) {
                let s = self.symbol(id)?;
                if !module_only || s.kind.as_ref() == "module" {
                    return Ok(Some(s));
                }
            }
            let Some(parent) = lex.parent(file, scope).flatten() else {
                break;
            };
            scope = parent;
        }
        Ok(None)
    }

    pub(in crate::application::analysis::resolve) fn nearest_module(
        &self,
        file: i64,
        scope: u32,
    ) -> Result<Option<(u32, String)>> {
        Ok(self
            .enclosing(file, scope, true)?
            .map(|s| (s.local, s.qualified.to_string())))
    }

    pub(in crate::application::analysis::resolve) fn allows(
        &self,
        id: i64,
        namespace: Namespace,
        calls: bool,
    ) -> Result<bool> {
        let s = self.symbol(id)?;
        let kind = s.kind.as_ref();
        let has = |k: &str| self.annotations(id).iter().any(|a| a.kind.as_ref() == k);
        Ok(match namespace {
            Namespace::Macros => kind == "macro",
            Namespace::Types => s.is_type() || kind == "module" || has("enum_case"),
            Namespace::Values => {
                matches!(kind, "function" | "method" | "constructor")
                    || matches!(kind, "struct" | "field")
                        && (has("rust_constructor")
                            || !calls && (kind == "field" || has("value_constructor")))
            }
            _ => true,
        })
    }

    pub(in crate::application::analysis::resolve) fn is_function(&self, id: i64) -> Result<bool> {
        Ok(self.symbol(id)?.kind.as_ref() == "function")
    }
    pub(in crate::application::analysis::resolve) fn is_type(
        &self,
        id: i64,
        concrete: bool,
    ) -> Result<bool> {
        let symbol = self.symbol(id)?;
        Ok(if concrete {
            symbol.concrete()
        } else {
            symbol.is_type()
        })
    }
}

impl Symbol {
    pub(super) fn concrete(&self) -> bool {
        matches!(self.kind.as_ref(), "class" | "struct" | "enum" | "type")
    }
    pub(super) fn is_type(&self) -> bool {
        self.concrete() || matches!(self.kind.as_ref(), "interface" | "trait")
    }
}
