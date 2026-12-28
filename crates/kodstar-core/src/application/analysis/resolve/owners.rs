// Purpose: 명시적 impl·receiver·상수 소유자의 파일 간 메서드 소유권 연결.
// Pattern: Simple Module.
// Usage: fact 해석 전에 저장된 owner_hint를 같은 lexical·import 규칙으로 처리.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/infrastructure/parse/ownership.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::params;

pub(super) fn reset(connection: &Connection<'_>, added: bool) -> Result<()> {
    let subset = if added {
        " AND symbols.id IN (SELECT id FROM append_symbols)"
    } else {
        ""
    };
    // Owners are derived state: remove stale cross-file owners before resolving changed imports.
    // Only change the physical owner FK. The text projection would re-intern
    // every unchanged name, signature and condition for each method.
    connection.cached_execute(
        &format!(
            "UPDATE symbols_rows AS symbols SET owner_id=(
            SELECT id FROM symbols_rows f WHERE f.file_id=symbols.file_id AND f.local_id=0)
            WHERE EXISTS(SELECT 1 FROM bindings_rows b
              WHERE b.file_id=symbols.file_id AND b.target_local=symbols.local_id
              AND b.kind=(SELECT id FROM atoms WHERE value='owner_hint')){subset}"
        ),
        [],
    )?;
    connection.cached_execute(&format!("UPDATE symbols SET resolved_kind=NULLIF('function',syntax_kind) WHERE language='cpp' AND EXISTS(SELECT 1 FROM bindings b WHERE b.kind='owner_hint' AND b.file_id=symbols.file_id AND b.target_local=symbols.local_id){subset}"),[])?;
    Ok(())
}

pub(super) fn run<'conn>(
    connection: &Connection<'conn>,
    cancel: &Cancellation,
    prepared: &mut crate::application::analysis::resolve::prepared::Prepared<'conn>,
    added: bool,
) -> Result<()> {
    if prepared.index.is_some() {
        match resolve_owners(connection, prepared, cancel) {
            Ok(()) => return Ok(()),
            Err(e) if super::rust::work::deferred(&e) => {
                // No owner was published. Restart from the reset state.
                prepared.index = None;
                prepared.buffer = None;
            }
            Err(e) => return Err(e),
        }
    }
    let hints_subset = if added {
        " AND m.id IN (SELECT id FROM append_symbols)"
    } else {
        ""
    };
    // Identity rebuilding is outside this loop. With no aliases, every ID is canonical.
    let merged: bool =
        connection.cached_row("SELECT EXISTS(SELECT 1 FROM symbol_aliases)", [], |r| {
            r.get(0)
        })?;
    let mut hints = connection.cached_prepare(&hints_sql(hints_subset))?;
    let mut hints = hints.query([])?;
    while let Some(hint) = hints.next()? {
        cancel.check()?;
        let file: i64 = hint.get(0)?;
        let scope: u32 = hint.get(1)?;
        let name: String = hint.get(2)?;
        let method: i64 = hint.get(3)?;
        let position: usize = hint.get(4)?;
        let Some(context) = crate::application::analysis::resolve::context(connection, file, None)?
        else {
            continue;
        };
        connection.cached_execute("DELETE FROM resolution_candidates", [])?;
        let mut lookup = Lookup::new(
            connection,
            prepared,
            &context,
            // No fact exists yet. The method's own start bounds the set of
            // headers visible to a C++ out-of-line definition.
            (context.language == Language::Cpp).then_some(method),
            None,
            "uses_type",
            &name,
        );
        lookup.rule = "explicit_impl_owner";
        let external = lookup.external_scope()?;
        lookup.expression(&context, scope, position, &name, 0)?;
        lookup.finish_external_scope(external, false)?;
        connection.cached_execute("DELETE FROM resolution_candidates WHERE NOT EXISTS (SELECT 1 FROM symbols WHERE id=resolution_candidates.id AND (kind IN ('class','struct','enum','type','trait','interface') OR (?1 AND kind='module')))", [matches!(context.language,Language::Cpp|Language::Ruby)])?;
        if merged {
            super::identities::candidates(connection)?;
        }
        let owner: Option<i64> = connection.cached_row(
            "SELECT CASE WHEN COUNT(*)=1 THEN MIN(id) END FROM resolution_candidates",
            [],
            |row| row.get(0),
        )?;
        if let Some(id) = owner {
            connection.cached_execute(
                "UPDATE symbols_rows SET owner_id=?1 WHERE id=?2 AND owner_id IS NOT ?1",
                params![id, method],
            )?;
        }
        if context.language == crate::domain::languages::Language::Cpp {
            connection.cached_execute("UPDATE symbols SET resolved_kind=NULLIF(CASE WHEN (SELECT kind FROM symbols WHERE id=?1) IN ('class','struct','enum','type') THEN 'method' ELSE 'function' END,syntax_kind) WHERE id=?2",params![owner,method])?;
            if let Some(owner) = owner {
                connection.cached_execute("UPDATE symbols SET resolved_qualified_name=NULLIF((SELECT qualified_name FROM symbols WHERE id=?1)||'::'||name,syntax_qualified_name) WHERE id=?2",params![owner,method])?;
            }
            // A retained method can lose its provider after an include edit.
            // Restore the parser's owner spelling when its type is no longer proven.
            connection.cached_execute(
                "UPDATE bindings_rows SET type_name=coalesce(
                     (SELECT qualified_id FROM symbols_rows WHERE id=?1),
                     (SELECT id FROM atoms WHERE value=?4))
                 WHERE file_id=?2 AND scope_id=(SELECT local_id FROM symbols_rows WHERE id=?3)
                   AND name_key=(SELECT id FROM atoms WHERE value='this')
                   AND kind=(SELECT id FROM atoms WHERE value='parameter')",
                params![owner, file, method, name],
            )?;
        }
        if context.language == Language::Ruby
            && let Some(owner) = owner
        {
            connection.cached_execute("UPDATE symbols SET resolved_kind=NULLIF(CASE WHEN syntax_kind='constructor' THEN 'constructor' ELSE 'method' END,syntax_kind),resolved_qualified_name=NULLIF((SELECT qualified_name FROM symbols WHERE id=?1)||'::'||name,syntax_qualified_name) WHERE id=?2",params![owner,method])?;
            connection.cached_execute("UPDATE bindings SET type_name=(SELECT qualified_name FROM symbols WHERE id=?1) WHERE file_id=?2 AND scope_id=(SELECT local_id FROM symbols WHERE id=?3) AND lower(name)='self' AND kind='parameter'",params![owner,file,method])?;
        }
    }
    Ok(())
}

fn hints_sql(hints_subset: &str) -> String {
    format!(
        "SELECT b.file_id,b.scope_id,b.imported_name,m.id,b.start_byte
         FROM bindings b JOIN symbols m ON m.file_id=b.file_id AND m.local_id=b.target_local
         WHERE b.kind_id=(SELECT id FROM atoms WHERE value='owner_hint'){hints_subset} ORDER BY b.id"
    )
}

fn resolve_owners<'conn>(
    c: &Connection<'conn>,
    prepared: &mut super::prepared::Prepared<'conn>,
    cancel: &Cancellation,
) -> Result<()> {
    let mut statement = c.cached_prepare(&hints_sql(""))?;
    let mut hints = statement.query([])?;
    while let Some(row) = hints.next()? {
        cancel.check()?;
        let file: i64 = row.get(0)?;
        let name: String = row.get(2)?;
        let method: i64 = row.get(3)?;
        let index = prepared
            .index
            .as_ref()
            .ok_or_else(super::rust::work::fallback)?;
        let context = index.context(file)?;
        let mut lookup = Lookup::new(c, prepared, context, None, None, "uses_type", &name);
        lookup.ram = Some(super::rust::work::Work::new(index));
        lookup.rule = "explicit_impl_owner";
        lookup.expression(context, row.get(1)?, row.get(4)?, &name, 0)?;
        let mut work = lookup.ram.take().ok_or_else(super::rust::work::fallback)?;
        work.restrict(|id| index.is_type(id, false))?;
        if let [owner] = work.ids.as_slice() {
            let owner = *owner;
            prepared
                .index
                .as_mut()
                .ok_or_else(super::rust::work::fallback)?
                .assign_owner(method, owner)?;
        }
    }
    drop(hints);
    drop(statement);
    if let Some(index) = &prepared.index {
        index.write_owners(c, cancel)?;
    }
    Ok(())
}
