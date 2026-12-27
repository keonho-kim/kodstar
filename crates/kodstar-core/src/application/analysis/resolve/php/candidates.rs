// Purpose: PHP 전역 선언과 멤버를 소속·이름 공간·대소문자 규칙별로 한 번씩 색인.
// Pattern: Transaction-Local Index.
// Usage: php::members::reset이 해석마다 다시 만들며 PHP 절대 경로와 멤버 조회가 사용.
// Related: crates/kodstar-core/src/application/analysis/resolve/php/mod.rs, crates/kodstar-core/src/application/analysis/resolve/php/members.rs.

use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;

// These tables live in the writer's file-backed temp database. Rebuild from
// declarations on each pass, including incremental updates on a watch handle.
// Global names follow the file language; members can also belong to embedded PHP.
pub(super) fn prepare(c: &Sql<'_>) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS php_global_names(
           package INTEGER, path TEXT COLLATE NOCASE, id INTEGER,
           PRIMARY KEY(package,path,id)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS php_member_names(
           callable INTEGER, name TEXT COLLATE NOCASE, owner INTEGER, id INTEGER, visibility TEXT,
           PRIMARY KEY(callable,name,owner,id,visibility)) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS temp.php_alias_name ON php_aliases(name COLLATE NOCASE,owner);
         DELETE FROM php_global_names;
         DELETE FROM php_member_names;
         INSERT INTO php_global_names
         SELECT f.package,q.value,s.id
         FROM files_rows f
         CROSS JOIN symbols_rows s ON s.file_id=f.id
         CROSS JOIN symbols_rows o ON o.id=s.owner_id
         CROSS JOIN atoms q ON q.id=s.qualified_id
         WHERE f.language=(SELECT id FROM atoms WHERE value='php')
           AND o.kind_value IN (SELECT id FROM atoms WHERE value IN ('file','module'));
         INSERT OR IGNORE INTO php_member_names
         SELECT k.value IN ('method','function'),n.value,s.owner_id,s.id,coalesce(v.value,'public')
         FROM symbols_rows s
         JOIN atoms k ON k.id=s.kind_value
         JOIN atoms n ON n.id=s.name
         LEFT JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
             AND b.kind=(SELECT id FROM atoms WHERE value='php_visibility')
         LEFT JOIN atoms v ON v.id=b.module_name
         WHERE s.language=(SELECT id FROM atoms WHERE value='php')
           AND s.owner_id IS NOT NULL AND k.value IN ('method','function','field');",
    )?;
    Ok(())
}
