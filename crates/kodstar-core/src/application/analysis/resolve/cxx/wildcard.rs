// Purpose: C/C++ 이름과 실제 호출 지점에서 함께 보이는 헤더만 일괄 선택한다.
// Pattern: Indexed Join.
// Usage: 전역 include 범위의 일반 함수 호출을 scope_imports에서 전달한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/scope_imports.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs.

use super::visibility::VISIBLE_FILES;
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::params;
use std::sync::LazyLock;

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn header_calls(
        &mut self,
        context: &FileContext,
        name: &str,
    ) -> Result<bool> {
        let c = self.connection;
        let fast = match (&self.prepared.headers, self.position) {
            (Some(index), Some(position)) => index.calls(self, name, position)?,
            _ => None,
        };
        let (mut found, mut uncertain) = if let Some((present, found, uncertain)) = fast {
            if !present {
                return Ok(false);
            }
            (found, uncertain)
        } else {
            if !c.cached_row(
                "SELECT EXISTS(SELECT 1 FROM cxx_include_conditions WHERE file=?1 AND scope=0)",
                [context.id],
                |r| r.get::<_, bool>(0),
            )? {
                return Ok(false);
            }
            let mut q = c.cached_prepare(CALLS)?;
            let mut rows = q.query(params![context.id, name, self.fact])?;
            let mut found = false;
            let mut uncertain = false;
            while let Some(row) = rows.next()? {
                found = true;
                uncertain |= row.get::<_, bool>(1)?;
                c.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [row.get::<_, i64>(0)?],
                )?;
            }
            (found, uncertain)
        };
        // Only a matching top-level name warrants walking conditional or
        // inferred links beyond the first include. Keep these provisional.
        if !found
            && let Some(index) = &self.prepared.headers
            && index.excludes_function(self, name)?
        {
            return self.finish_header_call(name, false, false);
        }
        if !found
            && c.cached_row(
                "SELECT EXISTS(SELECT 1 FROM symbols_rows s
             WHERE s.name_key=(SELECT id FROM atoms WHERE value=?1) AND s.file_id<>?2
             AND s.kind_value=(SELECT id FROM atoms WHERE value='function') AND s.scope_id=0)",
                params![name, context.id],
                |r| r.get::<_, bool>(0),
            )?
        {
            let position = self
                .position
                .ok_or_else(|| crate::Error::operation("missing header call location"))?;
            self.prepare_visibility(context.id, position)?;
            found = c.cached_execute(&POSSIBLE, params![context.id, position, name])? > 0;
            uncertain = found;
        }
        self.finish_header_call(name, found, uncertain)
    }

    fn finish_header_call(&mut self, name: &str, found: bool, uncertain: bool) -> Result<bool> {
        // Include facts own path dependencies. Changes to C/C++ declarations
        // invalidate the full lookup environment, including prior misses.
        self.dependency("header_name", name, found)?;
        if !found {
            self.rule = "explicit_module_export";
            self.reason.get_or_insert("no visible header declaration");
            return Ok(true);
        }
        if uncertain {
            self.candidate_only = true;
            self.reason = Some("matching header is conditional or its search path was inferred");
        }
        self.rule = "lexical_binding";
        self.cxx_targets()?;
        self.cpp_member_condition()?;
        Ok(true)
    }
}

// Start with the name index. A missing symbol should not walk the include
// graph. If several paths expose the same declaration, prefer a proven path.
const CALLS: &str = r#"SELECT s.id,min(i.conditional OR i.inferred)
  FROM symbols_rows s
  CROSS JOIN symbols_rows o ON o.id=s.owner_id
  CROSS JOIN cxx_include_conditions i ON i.file=?1 AND i.scope=0
  CROSS JOIN cxx_reach r ON r.source=i.target AND r.target=s.file_id
  WHERE s.name_key=(SELECT id FROM atoms WHERE value=?2) AND s.name=s.name_key
    AND s.kind_value IS NOT (SELECT id FROM atoms WHERE value='macro')
    AND o.kind_value=(SELECT id FROM atoms WHERE value='file')
    AND i.site<(SELECT start_byte FROM facts_rows WHERE id=?3)
  GROUP BY s.id"#;

static POSSIBLE: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"{VISIBLE_FILES}
    INSERT OR IGNORE INTO resolution_candidates
    SELECT s.id FROM symbols_rows s
    CROSS JOIN visible v ON v.file=s.file_id AND v.uncertain AND s.end_byte<=v.stop
    WHERE s.name_key=(SELECT id FROM atoms WHERE value=?3) AND s.name=s.name_key
      AND s.scope_id=0 AND s.file_id<>?1
      AND s.kind_value=(SELECT id FROM atoms WHERE value='function')
      AND (SELECT count(*) FROM visible)<=2048"#
    )
});
