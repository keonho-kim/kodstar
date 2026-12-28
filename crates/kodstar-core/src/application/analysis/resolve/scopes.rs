// Purpose: 파일별 바인딩·상위 범위·와일드카드 선언을 예산 안에서 준비.
// Pattern: Bounded File Snapshot.
// Usage: 식별자 해석에서 한 파일씩 읽고 Rust 전체 해석은 같은 레코드를 일괄 로드.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes/bulk.rs, crates/kodstar-core/src/application/analysis/resolve/scopes/selection.rs.

mod bulk;
mod imports;
pub(super) mod recent;
mod records;
mod selection;
#[cfg(test)]
mod tests;

use super::atoms::Atoms;
use super::{Binding, FileContext};
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;
use records::{Entry, Record};

struct Scope {
    id: u32,
    parent: Option<u32>,
    start: u32,
    end: u32,
}

impl Scope {
    fn new(id: u32, parent: Option<u32>) -> Self {
        Self {
            id,
            parent,
            start: 0,
            end: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Method,
    Module,
    Barrier,
    Other,
}

struct Symbol {
    local: u32,
    id: i64,
    role: Role,
    php_owner: bool,
}

#[derive(Default)]
pub(super) struct Lexical {
    file: Option<i64>,
    complete: bool,
    has_python_directives: bool,
    entries: Vec<Entry>,
    records: Vec<Record>,
    text: String,
    parents: Vec<Scope>,
    symbols: Vec<Symbol>,
    ordered_symbols: bool,
    imports: Vec<u32>,
}

pub(super) struct Scopes {
    files: Vec<(FileContext, Lexical)>,
    paths: Vec<usize>,
    pub(super) bytes: usize,
}

const ATOM_BINDINGS: &str = "SELECT b.scope_id,b.name_key,b.namespace,b.target_local,b.module_name,b.imported_name,
        b.type_name,b.kind,b.start_byte,b.name IS (SELECT id FROM atoms WHERE value='*'),b.file_id,b.id
    FROM bindings_rows b";

const BINDINGS: &str = "SELECT b.scope_id,n.value,ns.value,b.target_local,m.value,i.value,
        t.value,k.value,b.start_byte,b.name IS (SELECT id FROM atoms WHERE value='*'),b.file_id,b.id
    FROM bindings_rows b
    LEFT JOIN atoms n ON n.id=b.name_key
    LEFT JOIN atoms ns ON ns.id=b.namespace
    LEFT JOIN atoms m ON m.id=b.module_name
    LEFT JOIN atoms i ON i.id=b.imported_name
    LEFT JOIN atoms t ON t.id=b.type_name
    LEFT JOIN atoms k ON k.id=b.kind";

struct Budget(usize);

impl Budget {
    fn reserve<T>(&mut self, items: &mut Vec<T>, count: usize) -> bool {
        let prior = items.capacity();
        if count > self.0 / size_of::<T>() || items.try_reserve_exact(count).is_err() {
            return false;
        }
        self.take((items.capacity() - prior) * size_of::<T>())
    }

    fn take(&mut self, bytes: usize) -> bool {
        let Some(rest) = self.0.checked_sub(bytes) else {
            return false;
        };
        self.0 = rest;
        true
    }
}

impl Lexical {
    fn new(file: i64, names: usize, scopes: usize, budget: &mut Budget) -> Option<Self> {
        let mut data = Self {
            file: Some(file),
            ..Self::default()
        };
        if !budget.reserve(&mut data.parents, scopes) || !data.reserve_names(names, budget) {
            return None;
        }
        Some(data)
    }

    pub(super) fn load(
        &mut self,
        c: &Sql<'_>,
        file: i64,
        limit: usize,
        atoms: Option<&Atoms>,
        native: bool,
    ) -> Result<()> {
        *self = Self::default();
        if limit == 0 {
            return Ok(());
        }
        // These keys encode resolver metadata (@native-call, @cxx-signature,
        // etc.). They are consumed by dedicated indexes, never by a C identifier.
        let filter = if native {
            " AND b.kind NOT IN (SELECT id FROM atoms WHERE value IN (
                'native_call','native_macro_definition','native_macro_object','native_macro_undef',
                'native_type_requirement','native_pointer_requirement','native_macro_requirement','native_macro_context','native_header_choice',
                'cxx_type','cxx_callable','cxx_header_guard','owner_hint'))"
        } else {
            ""
        };
        let (names, scopes, symbols) = c.cached_row(
            &format!(
                "SELECT (SELECT count(*) FROM bindings_rows b WHERE b.file_id=?1{filter}),
                    (SELECT count(*) FROM scopes WHERE file_id=?1),
                    (SELECT count(*) FROM symbols_rows WHERE file_id=?1)"
            ),
            [file],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut budget = Budget(limit);
        // A complete parent table is useful even when one huge declaration
        // would force all names back to SQL. Never expose a partial name set.
        if !budget.reserve(&mut self.parents, scopes) {
            return Ok(());
        }
        let mut parents = c.cached_prepare(
            "SELECT local_id,parent FROM scopes WHERE file_id=?1 ORDER BY local_id",
        )?;
        for row in parents.query_map([file], |r| Ok(Scope::new(r.get(0)?, r.get(1)?)))? {
            self.parents.push(row?);
        }
        self.file = Some(file);
        let Some(mut data) = Self::new(file, names, 0, &mut budget) else {
            return Ok(());
        };
        if !budget.reserve(&mut data.symbols, symbols) {
            return Ok(());
        }
        let bindings = if atoms.is_some() {
            ATOM_BINDINGS
        } else {
            BINDINGS
        };
        let mut select = c.cached_prepare(&format!("{bindings} WHERE b.file_id=?1{filter}"))?;
        let mut rows = select.query([file])?;
        while let Some(row) = rows.next()? {
            if !data.push(row, &mut budget, atoms)? {
                return Ok(());
            }
        }
        let mut select = c.cached_prepare(if atoms.is_some() {
            "SELECT local_id,id,kind_value FROM symbols_rows WHERE file_id=?1 ORDER BY local_id"
        } else {
            "SELECT s.local_id,s.id,k.value FROM symbols_rows s
             LEFT JOIN atoms k ON k.id=s.kind_value
             WHERE s.file_id=?1 ORDER BY s.local_id"
        })?;
        for row in select.query_map([file], |r| {
            let kind = match atoms {
                Some(table) => table.get(r.get(2)?)?,
                None => r.get_ref(2)?.as_str()?,
            };
            let role = match kind {
                "function" | "method" => Role::Method,
                "module" => Role::Module,
                "class" | "file" => Role::Barrier,
                _ => Role::Other,
            };
            Ok(Symbol {
                local: r.get(0)?,
                id: r.get(1)?,
                role,
                php_owner: matches!(kind, "class" | "trait" | "enum"),
            })
        })? {
            data.symbols.push(row?);
        }
        data.ordered_symbols = data.symbols.is_sorted_by_key(|s| s.id);
        data.parents = std::mem::take(&mut self.parents);
        if data.finish(&mut budget) {
            *self = data;
        } else {
            self.parents = data.parents;
        }
        Ok(())
    }

    pub(super) fn for_file(&self, file: i64) -> Option<&Self> {
        (self.complete && self.file == Some(file)).then_some(self)
    }

    fn local(&self, local: u32) -> Option<&Symbol> {
        if let Some(s) = self.symbols.get(local as usize)
            && s.local == local
        {
            return Some(s);
        }
        self.symbols
            .binary_search_by_key(&local, |s| s.local)
            .ok()
            .map(|at| &self.symbols[at])
    }

    pub(super) fn symbol(&self, local: u32) -> Option<i64> {
        self.local(local).map(|s| s.id)
    }

    pub(super) fn method(&self, source: i64) -> Option<bool> {
        if !self.ordered_symbols {
            return None;
        }
        let slot = self.symbols.binary_search_by_key(&source, |s| s.id).ok()?;
        Some(self.symbols[slot].role == Role::Method)
    }

    pub(super) fn php_owner(&self, mut scope: u32) -> Option<i64> {
        for _ in 0..1025 {
            if let Some(symbol) = self.local(scope)
                && symbol.php_owner
            {
                return Some(symbol.id);
            }
            scope = self.scope(scope)?.parent?;
        }
        None
    }

    pub(super) fn nearest_module(&self, mut scope: u32) -> Option<u32> {
        for _ in 0..1025 {
            let current = self.scope(scope)?;
            if self.local(scope).is_some_and(|s| s.role == Role::Module) {
                return Some(scope);
            }
            scope = current.parent?;
        }
        None
    }

    fn scope(&self, id: u32) -> Option<&Scope> {
        if let Some(scope) = self.parents.get(id as usize)
            && scope.id == id
        {
            return Some(scope);
        }
        let at = self
            .parents
            .binary_search_by_key(&id, |scope| scope.id)
            .ok()?;
        Some(&self.parents[at])
    }

    pub(super) fn parent(&self, file: i64, scope: u32) -> Option<Option<u32>> {
        if self.file != Some(file) {
            return None;
        }
        Some(self.scope(scope)?.parent)
    }
}
