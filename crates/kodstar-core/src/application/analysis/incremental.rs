// Purpose: 사실 재사용·부분 해석의 안전 조건과 전체 해석 전이 관리.
// Pattern: Specification.
// Usage: writer가 환경이 같은 본문 후보에만 검사하고 설정·삭제는 분석이 반영.
// Related: crates/kodstar-core/src/application/analysis/mod.rs, crates/kodstar-core/src/domain/facts/fingerprint.rs.

use crate::domain::diagnostics::Result;
use crate::infrastructure::index::invalidation;
use crate::infrastructure::index::write::FileRecord;
use rusqlite::Connection;

pub(super) mod inputs;

#[derive(Clone, Copy, Default, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Resolution {
    #[default]
    None,
    Selected,
    All,
}

impl Resolution {
    pub fn reset_all(&mut self, connection: &Connection) -> Result<()> {
        if *self != Self::All {
            crate::infrastructure::index::statistics::inputs::finish(connection)?;
            crate::infrastructure::index::relations::clear_all(connection)?;
            crate::infrastructure::index::dependencies::pages::clear_all(connection)?;
            *self = Self::All;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct ReusePolicy {
    go_only: Option<bool>,
    rust_functions: bool,
    simple_modules: Option<(&'static str, bool)>,
}

impl ReusePolicy {
    pub fn declarations(&mut self, connection: &Connection, language: &str) -> Result<bool> {
        if language != "go" {
            let Some(group) = invalidation::static_modules::group(language) else {
                return Ok(false);
            };
            let (selected, eligible) = match self.simple_modules {
                Some(value) => value,
                None => {
                    let value = (
                        group,
                        invalidation::static_modules::project(connection, language)?,
                    );
                    if !value.1 && language == "rust" {
                        self.rust_functions =
                            invalidation::static_modules::rust_project(connection)?;
                    }
                    self.simple_modules = Some(value);
                    value
                }
            };
            return Ok(selected == group && (eligible || self.rust_functions));
        }
        let eligible = match self.go_only {
            Some(eligible) => eligible,
            None => {
                let eligible = invalidation::only_go(connection)?;
                self.go_only = Some(eligible);
                eligible
            }
        };
        Ok(eligible)
    }

    pub fn completed_file(&self, connection: &Connection, id: i64) -> Result<bool> {
        if self.rust_functions {
            return invalidation::static_modules::rust_file(connection, id, false);
        }
        invalidation::safe_file(connection, id)
    }

    pub fn scoped_declarations(
        &self,
        connection: &Connection,
        record: &FileRecord,
    ) -> Result<bool> {
        let prior = invalidation::prior_file(connection, record)?;
        if self.rust_functions {
            let Some(id) = prior else { return Ok(false) };
            if !invalidation::static_modules::rust_file(connection, id, true)? {
                return Ok(false);
            }
        } else if let Some(id) = prior
            && !invalidation::safe_file(connection, id)?
        {
            return Ok(false);
        }
        invalidation::capture(connection, record)?;
        Ok(true)
    }
}

// Changes to a provider can turn an earlier miss into a unique match or
// ambiguity, including across languages. Compare both sides of the delta.
const PROVIDERS: &str = "SELECT b.name,s.id FROM contract_targets b CROSS JOIN symbols_rows s
    ON s.file_id=b.file_id AND s.local_id=b.local_id";

pub(super) fn capture_contracts(c: &Connection) -> Result<()> {
    c.execute_batch(&format!(
        "CREATE TEMP TABLE IF NOT EXISTS old_providers(name TEXT,id INTEGER);
        DELETE FROM old_providers; INSERT INTO old_providers {PROVIDERS};"
    ))?;
    Ok(())
}

pub(super) fn contracts_changed(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        &format!(
            "WITH providers AS MATERIALIZED ({PROVIDERS})
        SELECT EXISTS(SELECT * FROM providers EXCEPT SELECT * FROM old_providers)
            OR EXISTS(SELECT * FROM old_providers EXCEPT SELECT * FROM providers)"
        ),
        [],
        |r| r.get(0),
    )?)
}
