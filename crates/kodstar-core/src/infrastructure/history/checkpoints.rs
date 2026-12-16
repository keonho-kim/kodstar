// Purpose: 체크포인트 선택·과거 파일 구성과 이름의 저장 계약.
// Pattern: Storage Adapter.
// Usage: 이력 명령과 Snapshot이 저장된 상태를 선택.
// Related: crates/kodstar-core/src/infrastructure/history/schema.rs.

use super::schema::{branches, checkpoints, names, repository};
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::orm;
use diesel::prelude::*;
use rusqlite::{Connection, OptionalExtension};

mod materialize;
pub(crate) use materialize::run as materialize;

pub(crate) fn display(id: i64) -> String {
    format!("c{id}")
}

pub(crate) fn head(connection: &Connection) -> Result<Option<i64>> {
    Ok(orm::scalar(
        connection,
        branches::table
            .inner_join(repository::table.on(branches::name.eq(repository::current_branch)))
            .select(branches::checkpoint),
    )?)
}

pub(crate) fn resolve(connection: &Connection, revision: &str) -> Result<i64> {
    let numeric = revision
        .strip_prefix('c')
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let id = if let Some(id) = numeric {
        orm::scalar(
            connection,
            checkpoints::table.find(id).select(checkpoints::id),
        )
        .optional()?
    } else {
        orm::scalar(
            connection,
            names::table.find(revision).select(names::checkpoint),
        )
        .optional()?
    };
    id.ok_or_else(|| Error::not_found(format!("checkpoint not found: {revision}")))
}

pub(crate) fn label(connection: &Connection, id: i64, label: &str) -> Result<()> {
    crate::domain::history::validate_name(label)?;
    let previous: Option<i64> = orm::scalar(
        connection,
        names::table.find(label).select(names::checkpoint),
    )
    .optional()?;
    if previous == Some(id) {
        return Ok(());
    }
    if previous.is_some() {
        return Err(Error::argument(
            "checkpoint name already refers to another state",
        ));
    }
    let named: bool = orm::scalar(
        connection,
        diesel::select(diesel::dsl::exists(
            names::table.filter(names::checkpoint.eq(id)),
        )),
    )?;
    if named {
        return Err(Error::argument(
            "checkpoint already has a name; preserving the existing name",
        ));
    }
    orm::execute(
        connection,
        diesel::insert_into(names::table).values((names::name.eq(label), names::checkpoint.eq(id))),
    )?;
    Ok(())
}
