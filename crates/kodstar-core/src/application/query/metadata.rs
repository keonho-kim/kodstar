// Purpose: 분석 세대와 선택 소스 상태의 공통 metadata 구성.
// Pattern: Query.
// Usage: 조회·이력·캐시 명령이 같은 출력 계약을 사용.
// Related: crates/kodstar-core/src/application/query/mod.rs.

use crate::application::workspace::SelectedProject;
use crate::domain::{
    diagnostics::Result,
    query::Refresh,
    results::{MaintenanceReport, QueryMetadata},
};
use crate::infrastructure::{cache::paths::encoding, index};
use rusqlite::Connection;

pub(crate) fn read(
    connection: &Connection,
    selected: &SelectedProject,
    refresh: Refresh,
    maintenance: Option<MaintenanceReport>,
) -> Result<QueryMetadata> {
    let (generation, indexed_at, relation_registry_version) = index::require_committed(connection)?;
    let coverage = index::statistics::read(connection)?;
    Ok(QueryMetadata {
        history: selected.history.clone(),
        maintenance,
        schema_version: 2,
        relation_registry_version,
        engine_version: crate::VERSION,
        root: Some(selected.root.to_string_lossy().into_owned()),
        root_encoding: encoding(&selected.root),
        generation: Some(generation),
        indexed_at: Some(indexed_at),
        freshness: if selected.historical {
            "checkpoint"
        } else {
            refresh.as_str()
        },
        unresolved_count: coverage.unresolved,
        coverage,
    })
}

pub(crate) fn detached() -> QueryMetadata {
    QueryMetadata {
        history: None,
        maintenance: None,
        schema_version: 2,
        relation_registry_version: crate::domain::relations::RELATION_REGISTRY_VERSION,
        engine_version: crate::VERSION,
        root: None,
        root_encoding: None,
        generation: None,
        indexed_at: None,
        freshness: "not_checked",
        coverage: Default::default(),
        unresolved_count: 0,
    }
}
