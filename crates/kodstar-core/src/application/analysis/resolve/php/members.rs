// Purpose: PHP 메서드 대소문자와 class·trait·parent 우선순위 적용.
// Pattern: Simple Module.
// Usage: 일반 멤버 해석기가 PHP receiver 후보를 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/members.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::params;
use std::sync::LazyLock;

pub(in crate::application::analysis::resolve) fn reset(c: &Connection) -> Result<()> {
    let present: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='php')",
        [],
        |r| r.get(0),
    )?;
    if !present {
        return Ok(());
    }
    c.execute_batch(TRAITS)?;
    super::candidates::prepare(c)
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn php_members(
        &mut self,
        name: &str,
    ) -> Result<()> {
        static INDEXED: LazyLock<String> =
            LazyLock::new(|| super::super::members::indexed_bases(MEMBERS));
        self.rule = "php_class_trait_parent_member";
        // One public declaration on the receiver already shadows all parents.
        // Keep aliases, mixed visibility and multiple receivers on the full path.
        if let Some(index) = &self.prepared.catalog
            && index.php_member(self, name, self.namespace.as_str() == "function")?
        {
            return Ok(());
        }
        let direct: Option<i64> = self.connection.cached_row(
            DIRECT,
            params![name, self.namespace.as_str() == "function"],
            |row| row.get(0),
        )?;
        if let Some(id) = direct {
            self.connection
                .cached_execute("DELETE FROM resolution_candidates", [])?;
            self.connection
                .cached_execute("INSERT INTO resolution_candidates VALUES(?1)", [id])?;
            return Ok(());
        }
        let query = if self.prepared.member_bases {
            INDEXED.as_str()
        } else {
            MEMBERS
        };
        self.connection
            .cached_execute("DELETE FROM resolution_members", [])?;
        self.connection
            .cached_execute(query, params![name, self.namespace.as_str(), self.fact])?;
        self.use_members()
    }
}

const DIRECT: &str = r#"SELECT CASE WHEN count(*)=1 AND min(visibility)='public' THEN min(id) END
FROM php_member_names
WHERE callable=?2 AND name=?1 AND (?2 OR name=?1 COLLATE BINARY)
  AND owner=(SELECT CASE WHEN count(*)=1 THEN min(id) END FROM
      (SELECT id FROM resolution_candidates LIMIT 2))
  AND NOT EXISTS(SELECT 1 FROM php_aliases a WHERE ?2 AND a.owner=php_member_names.owner
      AND a.name=?1 COLLATE NOCASE)
  AND NOT EXISTS(SELECT 1 FROM php_excluded x WHERE x.owner=php_member_names.owner
      AND x.id=php_member_names.id)"#;

const MEMBERS: &str = r#"INSERT OR IGNORE INTO resolution_members
WITH RECURSIVE
matching(id,owner,visibility,adapted) AS NOT MATERIALIZED (
  SELECT id,owner,visibility,0 FROM php_member_names
  WHERE callable=(?2='function') AND name=?1
    AND (?2='function' OR name=?1 COLLATE BINARY)
  UNION ALL
  SELECT id,owner,visibility,1 FROM php_aliases WHERE ?2='function' AND name=?1 COLLATE NOCASE
),
owners(id,composition) AS (
  SELECT id,id FROM resolution_candidates
  UNION
  SELECT r.target_id,CASE WHEN f.relation=(SELECT id FROM atoms WHERE value='inherits') THEN r.target_id ELSE o.composition END
    FROM owners o CROSS JOIN relationship_rows r ON r.source_id=o.id CROSS JOIN facts_rows f ON f.id=r.fact_id
  WHERE r.resolution='resolved' AND f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','mixes_in'))
    AND NOT EXISTS(SELECT 1 FROM matching m WHERE m.owner=o.id AND (m.adapted OR NOT EXISTS(SELECT 1 FROM php_excluded x WHERE x.owner=o.composition AND x.id=m.id)))
    AND (f.relation=(SELECT id FROM atoms WHERE value='mixes_in') OR NOT EXISTS(SELECT 1 FROM php_traits t CROSS JOIN matching m ON m.owner=t.trait WHERE t.owner=o.id AND (m.adapted OR NOT EXISTS(SELECT 1 FROM php_excluded x WHERE x.owner=o.composition AND x.id=m.id))))
),
scope_parents(file,id,depth) AS (
  SELECT file_id,scope_id,0 FROM facts_rows WHERE id=?3
  UNION ALL
  SELECT s.file_id,s.parent,p.depth+1 FROM scope_parents p CROSS JOIN scopes s ON s.file_id=p.file AND s.local_id=p.id
    WHERE s.parent IS NOT NULL AND p.depth<1024
),
caller(id) AS (
  SELECT s.id FROM scope_parents p CROSS JOIN symbols_rows s ON s.file_id=p.file AND s.local_id=p.id
    WHERE s.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','trait','enum')) ORDER BY p.depth LIMIT 1
),
ancestors(root,id) AS (
  SELECT id,id FROM caller UNION SELECT composition,composition FROM owners
  UNION
  SELECT a.root,r.target_id FROM ancestors a CROSS JOIN relationship_rows r ON r.source_id=a.id CROSS JOIN facts_rows f ON f.id=r.fact_id
    WHERE f.relation=(SELECT id FROM atoms WHERE value='inherits') AND r.resolution='resolved'
)
SELECT m.id FROM owners o CROSS JOIN matching m ON m.owner=o.id
WHERE (m.adapted OR NOT EXISTS(SELECT 1 FROM php_excluded x WHERE x.owner=o.composition AND x.id=m.id))
  AND (m.visibility='public'
    OR m.visibility='private' AND o.composition IN (SELECT id FROM caller)
    OR m.visibility='protected' AND EXISTS(SELECT 1 FROM caller c WHERE c.id=o.composition
      OR EXISTS(SELECT 1 FROM ancestors a WHERE a.root=c.id AND a.id=o.composition OR a.root=o.composition AND a.id=c.id)));"#;

const TRAITS: &str = r#"CREATE TEMP TABLE IF NOT EXISTS php_traits(owner INTEGER,trait INTEGER,PRIMARY KEY(owner,trait));
CREATE TEMP TABLE IF NOT EXISTS php_aliases(owner INTEGER,name TEXT,id INTEGER,visibility TEXT,PRIMARY KEY(owner,name,id));
CREATE TEMP TABLE IF NOT EXISTS php_excluded(owner INTEGER,id INTEGER,PRIMARY KEY(owner,id));
CREATE TEMP TABLE IF NOT EXISTS php_trait_methods(id INTEGER PRIMARY KEY);
DELETE FROM php_traits;
DELETE FROM php_aliases;
DELETE FROM php_excluded;
DELETE FROM php_trait_methods;"#;
