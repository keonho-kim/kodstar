// Purpose: 저장소·브랜치·체크포인트의 타입과 원자적 참조 갱신.
// Pattern: Diesel Data Mapper.
// Usage: 이력 캡처와 조회, 전환 복구가 기존 트랜잭션에서 호출한다.
// Related: crates/kodstar-core/src/infrastructure/history/checkpoints.rs, crates/kodstar-core/src/infrastructure/orm.rs.

use crate::domain::diagnostics::{Error, Result};
use crate::domain::history::HistoryState;
use crate::infrastructure::{cache::now_seconds, orm};
use diesel::prelude::*;
use rusqlite::{Connection, OptionalExtension};

use super::schema::{branches, checkpoints, repository, working};

#[derive(Queryable)]
pub(crate) struct Head {
    pub identity: String,
    pub branch: String,
    pub checkpoint: Option<i64>,
}

impl Head {
    pub(crate) fn into_state(self, tracked_files: u64) -> HistoryState {
        HistoryState {
            comparison: None,
            repository: self.identity,
            branch: self.branch,
            checkpoint: self
                .checkpoint
                .map(super::checkpoints::display)
                .unwrap_or_default(),
            created: false,
            changed_files: 0,
            tracked_files,
            analysis_checkpoint: None,
            analysis_error: None,
        }
    }
}

pub(crate) fn head(c: &Connection) -> Result<Head> {
    Ok(orm::one(
        c,
        repository::table
            .inner_join(branches::table.on(branches::name.eq(repository::current_branch)))
            .select((
                repository::identity,
                repository::current_branch,
                branches::checkpoint,
            )),
    )?)
}

pub(super) fn identity(c: &Connection) -> Result<String> {
    Ok(orm::scalar(
        c,
        repository::table.select(repository::identity),
    )?)
}

pub(super) fn pin(c: &Connection) -> Result<()> {
    let _: i32 = orm::scalar(c, repository::table.select(repository::singleton))?;
    Ok(())
}

pub(super) fn initialize(c: &Connection, identity: &str) -> Result<()> {
    orm::execute(
        c,
        diesel::update(repository::table).set(repository::identity.eq(identity)),
    )?;
    Ok(())
}

pub(crate) fn tracked(c: &Connection) -> Result<u64> {
    let count: i64 = orm::scalar(c, working::table.count())?;
    u64::try_from(count).map_err(|_| Error::operation("invalid tracked file count"))
}

#[derive(Insertable)]
#[diesel(table_name = checkpoints, treat_none_as_default_value = false)]
struct NewCheckpoint {
    parent: Option<i64>,
    created_at: i64,
    changed_files: i64,
    tracked_files: i64,
}

pub(crate) fn save(c: &Connection, parent: Option<i64>, changed: u64, tracked: u64) -> Result<i64> {
    let number = |n: u64| {
        i64::try_from(n)
            .map_err(|_| Error::operation("checkpoint value exceeds SQLite integer range"))
    };
    let record = NewCheckpoint {
        parent,
        created_at: number(now_seconds()?)?,
        changed_files: number(changed)?,
        tracked_files: number(tracked)?,
    };
    orm::execute(c, diesel::insert_into(checkpoints::table).values(record))?;
    Ok(c.last_insert_rowid())
}

pub(crate) fn advance(c: &Connection, id: i64) -> Result<()> {
    let current = repository::table.select(repository::current_branch);
    orm::execute(
        c,
        diesel::update(branches::table.filter(branches::name.eq_any(current)))
            .set(branches::checkpoint.eq(id)),
    )?;
    Ok(())
}

pub(crate) fn branch(c: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(
        orm::scalar::<Option<i64>, _>(c, branches::table.find(name).select(branches::checkpoint))
            .optional()?
            .flatten(),
    )
}

pub(crate) fn create(c: &Connection, name: &str, head: i64) -> Result<()> {
    let existing = branches::table.find(name);
    if orm::scalar(c, diesel::select(diesel::dsl::exists(existing)))? {
        return Err(Error::argument("branch already exists"));
    }
    orm::execute(
        c,
        diesel::insert_into(branches::table)
            .values((branches::name.eq(name), branches::checkpoint.eq(head))),
    )?;
    Ok(())
}

pub(super) fn switch(c: &Connection, name: &str) -> Result<()> {
    orm::execute(
        c,
        diesel::update(repository::table).set(repository::current_branch.eq(name)),
    )?;
    Ok(())
}

pub(crate) fn delete(c: &Connection, name: &str) -> Result<()> {
    let current: String = orm::scalar(c, repository::table.select(repository::current_branch))?;
    if current == name {
        return Err(Error::argument("cannot delete the current branch"));
    }
    if orm::execute(c, diesel::delete(branches::table.find(name)))? == 0 {
        return Err(Error::not_found("branch not found"));
    }
    Ok(())
}

pub(crate) fn visit_branches(
    c: &Connection,
    mut visit: impl FnMut(String, i64, bool) -> Result<()>,
) -> Result<()> {
    // A single joined statement keeps branch names and the current flag in the same snapshot.
    let query = branches::table
        .inner_join(repository::table.on(repository::singleton.eq(1)))
        .select((
            branches::name,
            branches::checkpoint,
            branches::name.eq(repository::current_branch),
        ))
        .order(branches::name);
    orm::each(
        c,
        query,
        |(name, checkpoint, current): (String, Option<i64>, bool)| {
            visit(
                name,
                checkpoint.ok_or_else(|| Error::operation("branch has no checkpoint"))?,
                current,
            )
        },
    )
}
