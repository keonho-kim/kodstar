// Purpose: Ruby instance/singleton 조회와 정적 생성자·lookup barrier 적용.
// Pattern: Simple Module.
// Usage: lexical·멤버 해석과 fact 공개 전 검증이 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/ruby/mod.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use rusqlite::params;
use std::sync::LazyLock;

pub(super) mod barriers;
pub(super) mod side;
use side::Side;

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn ruby_members(
        &mut self,
        name: &str,
    ) -> Result<()> {
        static INDEXED: LazyLock<String> = LazyLock::new(|| super::members::indexed_bases(MEMBERS));
        let side = self.ruby_side()?;
        let barred = self.ruby_barred()?;
        if self.has_candidates()? {
            let query = if self.prepared.member_bases {
                INDEXED.as_str()
            } else {
                MEMBERS
            };
            self.connection
                .cached_execute("DELETE FROM resolution_members", [])?;
            self.connection
                .cached_execute(query, params![name, side.as_str()])?;
            self.use_members()?;
        }
        if barred || side == Side::Ambiguous {
            self.candidate_only = true;
            self.reason = Some(
                "Ruby lookup can change through factories, mixins, refinements or dynamic method mutation",
            );
        }
        self.rule = "ruby_explicit_owner_dispatch_side";
        self.ruby_side_checked = true;
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn ruby_implicit(
        &mut self,
        c: &FileContext,
        scope: u32,
        name: &str,
    ) -> Result<bool> {
        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates WITH RECURSIVE parents(id,depth) AS (
            VALUES(?2,0) UNION ALL SELECT s.parent,p.depth+1 FROM parents p CROSS JOIN scopes s ON s.file_id=?1 AND s.local_id=p.id
            WHERE s.parent IS NOT NULL AND p.depth<1024)
          SELECT s.id FROM parents p CROSS JOIN symbols_rows s ON s.file_id=?1 AND s.local_id=p.id
          WHERE s.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','module')) ORDER BY p.depth LIMIT 1",params![c.id,scope])?;
        self.ruby_members(name)?;
        let found = self.has_candidates()?;
        if !found {
            self.ruby_side_checked = false;
        }
        Ok(found)
    }

    pub(in crate::application::analysis::resolve) fn ruby_dispatch(&mut self) -> Result<()> {
        if self.language != Language::Ruby {
            return Ok(());
        }
        if matches!(self.relation, "inherits" | "mixes_in" | "uses_type") {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE NOT EXISTS (
                SELECT 1 FROM symbols_rows WHERE id=resolution_candidates.id
                  AND kind_value IN (SELECT id FROM atoms WHERE value IN ('class','module','type')))",[])?;
            return Ok(());
        }
        if !matches!(self.relation, "calls" | "references") {
            return Ok(());
        }
        let side = self.ruby_side()?;
        let barred = self.ruby_barred()?;
        if !self.ruby_side_checked && side != Side::Ambiguous {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE EXISTS (
            SELECT 1 FROM symbols_rows s CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
            WHERE s.id=resolution_candidates.id AND b.kind=(SELECT id FROM atoms WHERE value='ruby_dispatch')
              AND b.module_name IS NOT NULL AND b.module_name NOT IN (SELECT id FROM atoms WHERE value IN (?1,'ambiguous')))",[side.as_str()])?;
        }
        if barred
            || side == Side::Ambiguous
            || self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM resolution_candidates c
             CROSS JOIN symbols_rows s ON s.id=c.id
             CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
             WHERE b.kind=(SELECT id FROM atoms WHERE value='ruby_dispatch')
               AND b.module_name=(SELECT id FROM atoms WHERE value='ambiguous'))",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            self.candidate_only = true;
            self.reason = Some(
                "Ruby lookup can change through factories, mixins, refinements or dynamic method mutation",
            );
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn ruby_constructor(&mut self) -> Result<()> {
        if self.language != Language::Ruby {
            return Ok(());
        }
        static INDEXED: LazyLock<String> =
            LazyLock::new(|| super::members::indexed_bases(CONSTRUCTORS));
        let query = if self.prepared.member_bases {
            INDEXED.as_str()
        } else {
            CONSTRUCTORS
        };
        self.connection
            .cached_execute("DELETE FROM resolution_members", [])?;
        if self.connection.cached_execute(query, [])? > 0 {
            self.use_members()?;
        }
        Ok(())
    }
}

const CONSTRUCTORS: &str = r#"INSERT OR IGNORE INTO resolution_members
WITH RECURSIVE constructors(id,owner) AS NOT MATERIALIZED (
  SELECT m.id,m.owner_id FROM symbols_rows m
  CROSS JOIN bindings_rows b ON b.file_id=m.file_id AND b.target_local=m.local_id
  WHERE m.name=(SELECT id FROM atoms WHERE value='new')
    AND b.kind=(SELECT id FROM atoms WHERE value='ruby_dispatch')
    AND b.module_name IN (SELECT id FROM atoms WHERE value IN ('singleton','ambiguous'))
), owners(id) AS (
  SELECT id FROM resolution_candidates
  UNION
  SELECT r.target_id FROM owners o CROSS JOIN relationship_rows r ON r.source_id=o.id
  CROSS JOIN facts_rows f ON f.id=r.fact_id
  WHERE f.relation=(SELECT id FROM atoms WHERE value='inherits') AND r.resolution='resolved'
    AND NOT EXISTS(SELECT 1 FROM constructors m WHERE m.owner=o.id)
)
SELECT m.id FROM owners o CROSS JOIN constructors m ON m.owner=o.id"#;

const MEMBERS: &str = r#"INSERT OR IGNORE INTO resolution_members
WITH RECURSIVE matching(id,owner,side) AS NOT MATERIALIZED (
  SELECT s.id,s.owner_id,COALESCE(side.value,'any') FROM symbols_rows s
  LEFT JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
    AND b.kind=(SELECT id FROM atoms WHERE value='ruby_dispatch')
  LEFT JOIN atoms side ON side.id=b.module_name
  WHERE s.language=(SELECT id FROM atoms WHERE value='ruby')
    AND s.name_key=(SELECT id FROM atoms WHERE value=?1)
), owners(id,side) AS (
  SELECT id,?2 FROM resolution_candidates
  UNION
  SELECT r.target_id,CASE WHEN kind.value='mixes_in' THEN 'instance' ELSE o.side END
  FROM owners o CROSS JOIN relationship_rows r ON r.source_id=o.id
  CROSS JOIN facts_rows f ON f.id=r.fact_id
  CROSS JOIN atoms kind ON kind.id=f.relation
  CROSS JOIN atoms expr ON expr.id=f.expression
  WHERE r.resolution='resolved' AND kind.value IN ('inherits','mixes_in')
    AND (kind.value='inherits'
      OR o.side IN ('singleton','ambiguous') AND expr.value LIKE '@ruby-mixin:extend#%'
      OR o.side IN ('instance','ambiguous') AND (expr.value LIKE '@ruby-mixin:include#%' OR expr.value LIKE '@ruby-mixin:prepend#%'))
    AND (expr.value LIKE '@ruby-mixin:prepend#%' OR NOT EXISTS(SELECT 1 FROM matching m WHERE m.owner=o.id AND (o.side='ambiguous' OR m.side IN (o.side,'any','ambiguous'))))
)
SELECT m.id FROM owners o CROSS JOIN matching m ON m.owner=o.id
WHERE o.side='ambiguous' OR m.side IN (o.side,'any','ambiguous');"#;
