// Purpose: 명시적 구현 관계에서 override·dispatch 후보 생성.
// Pattern: Simple Module.
// Usage: 기본 사실 해석이 끝난 같은 갱신 transaction에서 실행.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/application/analysis/resolve/members.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::params;

pub(super) fn run(connection: &Connection, cancel: &Cancellation, selected: bool) -> Result<()> {
    if selected {
        connection.cached_execute(
            "UPDATE facts SET
            (start_byte,end_byte,line,column_byte,end_line,end_column_byte) = (
                SELECT start_byte,end_byte,line,column_byte,end_line,end_column_byte
                FROM symbols WHERE id=facts.source_id
            )
            WHERE relation='overrides' AND file_id IN (SELECT id FROM body_files)",
            [],
        )?;
    }
    if selected
        && !connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM affected_facts a
        CROSS JOIN facts f ON f.id=a.id WHERE f.relation='calls')",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let links = if selected {
        "relationships"
    } else {
        "resolved_links"
    };
    // The partial cursor seeks by fact, whereas the complete graph already
    // contains only resolved internal edges and can drive the join.
    let available: bool = connection.cached_row(
        if selected {
            "SELECT EXISTS(SELECT 1 FROM facts_rows f CROSS JOIN relationships r ON r.fact_id=f.id
             WHERE f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements'))
             AND r.resolution='resolved')"
        } else {
            "SELECT EXISTS(SELECT 1 FROM graph_edges e JOIN facts_rows f ON f.id=e.fact_id
             WHERE e.inferred=0 AND f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements')))"
        },
        [],
        |r| r.get(0),
    )?;
    if !available {
        return Ok(());
    }
    if !selected {
        overrides(connection, cancel)?;
    }
    // Drive partial dispatch from selected IDs so the virtual table can seek by fact.
    let calls = if selected {
        "affected_facts a CROSS JOIN facts_rows f ON f.id=a.id CROSS JOIN relationships c ON c.fact_id=f.id"
    } else {
        "resolved_links c JOIN facts_rows f ON f.id=c.fact_id"
    };
    let mut statement = connection.cached_prepare(&format!(
        "SELECT DISTINCT f.id,c.source_id,implementation.id
         FROM {calls}
         JOIN symbols_rows declaration ON declaration.id=c.target_id
         JOIN symbols_rows contract ON contract.id=declaration.owner_id
         JOIN {links} inheritance ON inheritance.target_id=contract.id
         JOIN facts_rows base ON base.id=inheritance.fact_id
         JOIN symbols_rows implementation ON implementation.owner_id=inheritance.source_id
         WHERE f.relation=(SELECT id FROM atoms WHERE value='calls') AND c.resolution='resolved'
           AND contract.kind_value IN (SELECT id FROM atoms WHERE value IN ('interface','trait'))
           AND base.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements')) AND inheritance.resolution='resolved'
           AND implementation.name_key=declaration.name_key
           AND implementation.kind_value IN (SELECT id FROM atoms WHERE value IN ('method','function')) ORDER BY f.id,implementation.id",
    ))?;
    let records = statement.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for record in records {
        cancel.check()?;
        let (origin, source, target) = record?;
        let fact:i64=connection.cached_row(
            "INSERT INTO facts(id,file_id,source_id,scope_id,expression,relation,language,condition,type_only,start_byte,end_byte,line,column_byte,end_line,end_column_byte)
             SELECT (SELECT COALESCE(MAX(id),0)+1 FROM facts_rows),file_id,?2,scope_id,expression,'dispatch_candidate',language,condition,type_only,start_byte,end_byte,line,column_byte,end_line,end_column_byte FROM facts WHERE id=?1 RETURNING id",params![origin,source],|r|r.get(0))?;
        connection.cached_execute("INSERT INTO resolution_relationships(fact_id,source_id,target_id,resolution,rule,reason) VALUES(?1,?2,?3,'candidate','explicit_interface_dispatch','matching member of an explicit implementor; signature and runtime dispatch are not proven')",params![fact,source,target])?;
        if selected {
            connection.cached_execute("INSERT OR IGNORE INTO affected_facts VALUES(?1)", [fact])?;
        }
    }
    // These candidates cannot satisfy this phase's resolved-call/base predicates.
    // Publish after the read cursor has finished instead of rewriting a block per edge.
    super::publication::flush_relationships(connection, None)
}

fn overrides(connection: &Connection, cancel: &Cancellation) -> Result<()> {
    let mut statement = connection.cached_prepare(
        "SELECT DISTINCT child.id,base.id FROM symbols_rows child
         JOIN graph_edges inheritance ON inheritance.source_id=child.owner_id AND inheritance.inferred=0
         JOIN facts_rows f ON f.id=inheritance.fact_id
         JOIN symbols_rows base ON base.owner_id=inheritance.target_id
         WHERE f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements'))
           AND child.kind_value IN (SELECT id FROM atoms WHERE value IN ('method','function'))
           AND base.kind_value IN (SELECT id FROM atoms WHERE value IN ('method','function'))
           AND child.name_key=base.name_key ORDER BY child.id,base.id",
    )?;
    let records = statement.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    for record in records {
        cancel.check()?;
        let (source, target) = record?;
        let fact:i64=connection.cached_row(
            "INSERT INTO facts(id,file_id,source_id,scope_id,expression,relation,language,condition,type_only,start_byte,end_byte,line,column_byte,end_line,end_column_byte)
             SELECT (SELECT COALESCE(MAX(id),0)+1 FROM facts_rows),file_id,id,scope_id,name,'overrides',language,condition,0,start_byte,end_byte,line,column_byte,end_line,end_column_byte FROM symbols WHERE id=?1 RETURNING id",[source],|r|r.get(0))?;
        connection.cached_execute("INSERT INTO resolution_relationships(fact_id,source_id,target_id,resolution,rule,reason) VALUES(?1,?2,?3,'candidate','explicit_base_member','matching member of an explicit base; signature, visibility and override rules are not proven')",params![fact,source,target])?;
    }
    Ok(())
}
