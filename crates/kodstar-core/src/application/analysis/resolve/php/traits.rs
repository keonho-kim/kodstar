// Purpose: 정적 trait 별칭·제외 규칙을 실제 정의와 대응해 세대별 cache 구성.
// Pattern: Simple Module.
// Usage: facts에서 기반 관계 해석을 마친 뒤 작업자에 읽기 전용 규칙을 배포하기 전에 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/php/members.rs, crates/kodstar-core/src/application/analysis/resolve/facts.rs.

use crate::application::analysis::resolve::{Lookup, prepared::Prepared};
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

pub(in crate::application::analysis::resolve) fn prepare<'conn>(
    c: &Sql<'conn>,
    prepared: &Prepared<'conn>,
    cancel: &Cancellation,
) -> Result<()> {
    let needed: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='php')
             AND EXISTS(SELECT 1 FROM atoms WHERE value='mixes_in')",
        [],
        |r| r.get(0),
    )?;
    if !needed {
        return Ok(());
    }
    let bases = "INSERT
            OR IGNORE INTO php_traits WITH RECURSIVE bases(owner,trait) AS (SELECT r.source_id,r.target_id
            FROM relationship_rows r
            CROSS JOIN facts_rows f ON f.id=r.fact_id
            WHERE f.language=(SELECT id FROM atoms WHERE value='php')
            AND f.relation=(SELECT id FROM atoms WHERE value='mixes_in')
            AND r.resolution='resolved'
            UNION
            SELECT b.owner,r.target_id
            FROM bases b
            CROSS JOIN relationship_rows r ON r.source_id=b.trait
            CROSS JOIN facts_rows f ON f.id=r.fact_id
            WHERE f.relation=(SELECT id FROM atoms WHERE value='mixes_in')
            AND r.resolution='resolved')
            SELECT owner,trait
            FROM bases;";
    if prepared.member_bases {
        c.execute_batch(&super::super::members::indexed_bases(bases))?;
    } else {
        c.execute_batch(bases)?;
    }
    let mut statement = c.cached_prepare(
        "SELECT b.file_id,b.scope_id,b.start_byte,s.id,b.kind,b.name,
                b.module_name,b.imported_name,b.type_name
            FROM bindings b
            JOIN symbols s ON s.file_id=b.file_id
            AND s.local_id=b.target_local
            WHERE b.kind_id IN (SELECT id FROM atoms WHERE value IN ('php_trait_alias','php_trait_exclusion'))
            ORDER BY CASE b.kind WHEN 'php_trait_exclusion' THEN 0 ELSE 1 END,b.id",
    )?;
    let records = statement.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, usize>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, Option<String>>(8)?,
        ))
    })?;
    for record in records {
        cancel.check()?;
        let (file, scope, position, owner, kind, name, module, imported, visibility) = record?;
        let Some(context) =
            crate::application::analysis::resolve::context(c, file, Some(Language::Php))?
        else {
            continue;
        };
        // The original mixes_in facts already own the name dependencies.
        // Class-wide adaptations must never inherit an arbitrary caller's fact.
        prepared.clear()?;
        let mut lookup = Lookup::new(c, prepared, &context, Some(owner), None, "mixes_in", &name);
        if kind == "php_trait_exclusion" {
            lookup.type_expression(&context, scope, position, &imported, 0)?;
            let known: bool = c.cached_row(
                "SELECT EXISTS(SELECT 1 FROM resolution_candidates c
                 JOIN php_traits t ON t.trait=c.id AND t.owner=?1)",
                [owner],
                |r| r.get(0),
            )?;
            if !known {
                continue;
            }
            c.cached_execute("DELETE FROM resolution_candidates", [])?;
        }
        let explicit = module.is_some();
        if let Some(module) = module {
            lookup.type_expression(&context, scope, position, &module, 0)?;
            c.cached_execute(
                "DELETE FROM resolution_candidates WHERE id NOT IN
                 (SELECT trait FROM php_traits WHERE owner=?1)",
                [owner],
            )?;
        } else {
            c.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates
                 SELECT r.target_id FROM relationship_rows r CROSS JOIN facts_rows f ON f.id=r.fact_id
                 WHERE r.source_id=?1 AND f.relation=(SELECT id FROM atoms WHERE value='mixes_in')
                   AND r.resolution='resolved'",
                [owner],
            )?;
        }
        let method = if kind == "php_trait_exclusion" {
            &name
        } else {
            &imported
        };
        method_ids(c, method)?;
        if kind == "php_trait_exclusion" {
            c.cached_execute(
                "INSERT OR IGNORE INTO php_excluded SELECT ?1,id FROM php_trait_methods",
                [owner],
            )?;
        } else {
            c.cached_execute(
                "INSERT
                    OR IGNORE INTO php_aliases
                    SELECT ?1,?2,m.id,COALESCE(?3,v.module_name,'public')
                    FROM php_trait_methods m
                    JOIN symbols s ON s.id=m.id
                    LEFT JOIN bindings v ON v.file_id=s.file_id
                    AND v.target_local=s.local_id
                    AND v.kind='php_visibility'
                    WHERE ?4
                    OR NOT EXISTS(SELECT 1
                    FROM php_excluded x
                    WHERE x.owner=?1
                    AND x.id=m.id)",
                params![owner, name, visibility, explicit],
            )?;
        }
    }
    c.cached_execute("DELETE FROM php_trait_methods", [])?;
    prepared.clear()
}

fn method_ids(c: &Sql<'_>, name: &str) -> Result<()> {
    c.cached_execute("DELETE FROM php_trait_methods", [])?;
    c.cached_execute(
        "INSERT
            OR IGNORE INTO php_trait_methods WITH RECURSIVE owners(id) AS (SELECT id
            FROM resolution_candidates
            UNION
            SELECT r.target_id
            FROM owners o
            CROSS JOIN relationship_rows r ON r.source_id=o.id
            CROSS JOIN facts_rows f ON f.id=r.fact_id
            WHERE f.relation=(SELECT id FROM atoms WHERE value='mixes_in')
            AND r.resolution='resolved'
            AND NOT EXISTS(SELECT 1
            FROM symbols s
            WHERE s.owner_id=o.id
            AND s.kind='method'
            AND s.name=?1 COLLATE NOCASE))
            SELECT s.id
            FROM owners o
            JOIN symbols s ON s.owner_id=o.id
            WHERE s.kind='method'
            AND s.name=?1 COLLATE NOCASE",
        [name],
    )?;
    Ok(())
}
