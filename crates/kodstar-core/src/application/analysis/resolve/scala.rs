// Purpose: Scala class/object 이름 공간과 실제 object apply 호출의 대상 제한.
// Pattern: Simple Module.
// Usage: 연결별로 패키지 선언을 준비하고 이름 조회·import·호출에 Scala 규칙을 적용.
// Related: crates/kodstar-core/src/application/analysis/resolve/preparation.rs, crates/kodstar-core/src/application/analysis/resolve/namespaces.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::domain::resolve::namespaces::Namespace;
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

// Package lookup includes module-owned declarations and partial sources.
// Unlike import lookup it must not require an analyzed file or an export.
pub(super) fn prepare(c: &Sql<'_>) -> Result<()> {
    let needed: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='scala'))",
        [],
        |r| r.get(0),
    )?;
    if needed {
        c.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS scala_peers(
                package INTEGER,module INTEGER,declared INTEGER,name INTEGER,id INTEGER,
                PRIMARY KEY(package,module,declared,name,id)) WITHOUT ROWID;
             DELETE FROM scala_peers;
             INSERT INTO scala_peers
             SELECT f.package,f.module,f.declared_module,s.name_key,s.id
             FROM files_rows f CROSS JOIN symbols_rows s ON s.file_id=f.id
             CROSS JOIN symbols_rows o ON o.id=s.owner_id
             WHERE f.language=(SELECT id FROM atoms WHERE value='scala')
               AND o.kind_value IN (SELECT id FROM atoms WHERE value IN ('file','module'));",
        )?;
    }
    Ok(())
}

impl Lookup<'_, '_> {
    pub(super) fn scala_peers(&self, context: &FileContext, name: &str) -> Result<bool> {
        let added = self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
             SELECT id FROM scala_peers
             WHERE package=?1 AND module=(SELECT id FROM atoms WHERE value=?2)
               AND declared=(SELECT id FROM atoms WHERE value=?3)
               AND name=(SELECT id FROM atoms WHERE value=?4)",
            params![
                context.package_id,
                context.module,
                context.declared_namespace,
                name
            ],
        )?;
        if added == 0 && !self.has_candidates()? {
            return Ok(false);
        }
        // The caller may already have candidates. Filter those as well.
        self.scala_targets()?;
        self.has_candidates()
    }

    pub(super) fn scala_targets(&self) -> Result<()> {
        if self.language != Language::Scala || self.namespace == Namespace::Any {
            return Ok(());
        }
        // Restrict the test to the current targets. A class and its companion
        // can share an atom, but only the class belongs to the type namespace.
        self.connection.cached_execute(
            "DELETE FROM resolution_candidates WHERE EXISTS (
               SELECT 1 FROM symbols_rows s WHERE s.id=resolution_candidates.id
                 AND (s.kind_value IN (SELECT id FROM atoms
                         WHERE value IN ('class','trait','type','enum','struct','interface'))
                   AND NOT EXISTS (SELECT 1 FROM bindings_rows b
                      WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                        AND b.kind IN (SELECT id FROM atoms WHERE value IN ('scala_object','scala_given'))))
                 <> ?1)",
            [self.namespace == Namespace::Types],
        )?;
        Ok(())
    }

    pub(super) fn scala_call_targets(&mut self, expression: &str) -> Result<()> {
        if self.language != Language::Scala
            || self.receiver
            || self.relation != "calls"
            || self.namespace == Namespace::Types
            || expression.starts_with("@constructor:")
        {
            return Ok(());
        }
        let all_objects:bool=self.connection.cached_row("SELECT EXISTS(SELECT 1 FROM resolution_candidates)
            AND NOT EXISTS(SELECT 1 FROM resolution_candidates c CROSS JOIN symbols_rows s ON s.id=c.id
              WHERE NOT EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                AND b.kind IN (SELECT id FROM atoms WHERE value IN ('scala_object','scala_given'))))",[],|r|r.get(0))?;
        if all_objects {
            self.members("apply")?;
            self.rule = "scala_object_apply";
            if !self.has_candidates()? {
                self.reason
                    .get_or_insert("Scala object has no identified apply member");
            }
        }
        Ok(())
    }
}
