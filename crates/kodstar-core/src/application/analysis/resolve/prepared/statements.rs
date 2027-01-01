// Purpose: 스코프·선언 후보와 Rust 이름공간의 공통 조회 조건을 정의한다.
// Pattern: Static Queries.
// Usage: Prepared가 해석 작업별 고정 문장을 준비한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/scopes/selection.rs.

pub(super) const BINDINGS: &str = r#"SELECT scope_id,target_local,module_name,imported_name,type_name,kind,start_byte
FROM bindings
WHERE file_id=?1
  AND scope_id=?2
  /* exact binding guard */
  AND (name_key_id=(SELECT id FROM atoms WHERE value=?3) OR (?5='php' AND ?6 IN ('type','function') AND name_key=?3 COLLATE NOCASE) OR (?6='macro'
  AND name_key_id=(SELECT id FROM atoms WHERE value=?7)
  AND kind_id IN (SELECT id FROM atoms WHERE value IN ('import','export'))))
  AND (?6='any' OR namespace_id IN (SELECT id FROM atoms WHERE value IN ('any',?6)))
  AND kind_id NOT IN (SELECT id FROM atoms WHERE value='owner_hint')
  AND (?5<>'elixir' OR kind_id NOT IN (SELECT id FROM atoms WHERE value='elixir_import_exclusion'))
  AND (?5<>'php' OR (kind_id NOT IN (SELECT id FROM atoms WHERE value='php_method') AND kind_id NOT IN (SELECT id FROM atoms WHERE value='php_trait_alias') AND kind_id NOT IN (SELECT id FROM atoms WHERE value='php_trait_exclusion')))
  AND (?5<>'commonlisp' OR kind_id IN (SELECT id FROM atoms WHERE value IN ('lisp_local_function','local','parameter','parameter_default','alias')))
  AND (?5<>'go' OR kind_id NOT IN (SELECT id FROM atoms WHERE value='field'))
  AND (?8=0 OR kind_id NOT IN (SELECT id FROM atoms WHERE value IN ('local','parameter','parameter_default','call_result','alias')) OR NOT EXISTS(SELECT 1 FROM symbols s WHERE s.file_id=?1 AND s.local_id=?2 AND s.kind_id IN (SELECT id FROM atoms WHERE value IN ('class','module','file'))))
  AND (?5 NOT IN ('javascript','typescript') OR kind_id NOT IN (SELECT id FROM atoms WHERE value IN ('export','export_type','commonjs_export_module','commonjs_export_exports')))
ORDER BY CASE WHEN start_byte<=?4 OR kind_id IN (SELECT id FROM atoms WHERE value IN ('function','lisp_local_function','type','import','export','rust_constructor','value_constructor','value','razor_injection')) THEN 0 ELSE 1 END,CASE WHEN name_key_id=(SELECT id FROM atoms WHERE value=?3) THEN 0 ELSE 1 END,start_byte DESC,id DESC LIMIT 1"#;

// The symbol join already excludes null targets. An explicit inequality
// encourages SQLite to enumerate every target in the file before filtering.
pub(super) const CANDIDATES: &str = r#"INSERT OR IGNORE INTO resolution_candidates SELECT s.id
FROM bindings_rows b CROSS JOIN symbols_rows s ON s.file_id=b.file_id
  AND s.local_id=b.target_local
WHERE b.file_id=?1
  AND b.scope_id=?2
  AND b.name_key IN (SELECT id FROM atoms WHERE value=?3 OR (?4='macro' AND value=?5))
  AND (b.name_key=(SELECT id FROM atoms WHERE value=?3) OR b.kind IN
       (SELECT id FROM atoms WHERE value IN ('import','export')))
  AND (?4='any' OR b.namespace IN (SELECT id FROM atoms WHERE value IN ('any',?4)))"#;

// Compare the single candidate's kind directly. Building sets of atom IDs for
// each individual lookup costs more than fetching the symbol's interned kind.
pub(super) const RUST: &str = r#"DELETE FROM resolution_candidates WHERE NOT EXISTS (
    SELECT 1 FROM symbols_rows s JOIN atoms k ON k.id=s.kind_value
    WHERE s.id=resolution_candidates.id AND CASE ?1
        WHEN 'macro' THEN k.value='macro'
        WHEN 'type' THEN k.value IN ('module','struct','enum','trait','type','class','interface')
            OR EXISTS (SELECT 1 FROM bindings_rows b
                WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                  AND b.kind=(SELECT id FROM atoms WHERE value='enum_case'))
        WHEN 'value' THEN k.value IN ('function','method','constructor')
            OR (k.value IN ('struct','field') AND (
                EXISTS (SELECT 1 FROM bindings_rows b
                    WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                      AND b.kind=(SELECT id FROM atoms WHERE value='rust_constructor'))
                OR (?2<>'calls' AND (k.value='field' OR EXISTS (
                    SELECT 1 FROM bindings_rows b
                    WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                      AND b.kind=(SELECT id FROM atoms WHERE value='value_constructor'))))
            ))
        ELSE 1 END
)"#;
