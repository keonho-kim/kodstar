// Purpose: 미완료 복원 작업과 파일별 적용 상태를 같은 이력 연결로 관리한다.
// Pattern: Diesel Data Mapper.
// Usage: checkout의 사전 검사와 재개가 저장된 전환 계획을 순서대로 읽는다.
// Related: crates/kodstar-core/src/infrastructure/history/checkout/mod.rs, crates/kodstar-core/src/infrastructure/history/schema.rs.

use super::super::schema::{blobs, checkout, checkout_files as files};
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::orm;
use diesel::prelude::*;
use rusqlite::{Connection, OptionalExtension};

#[derive(Insertable, Queryable)]
#[diesel(table_name=files,treat_none_as_default_value=false)]
pub(super) struct Change {
    pub path: Vec<u8>,
    pub before_blob: Option<i64>,
    pub before_mode: Option<i64>,
    pub before_kind: Option<String>,
    pub after_blob: Option<i64>,
    pub after_mode: Option<i64>,
    pub after_kind: Option<String>,
}

pub(super) fn mode(value: Option<i64>) -> Result<Option<u32>> {
    value
        .map(|m| u32::try_from(m).map_err(|_| Error::operation("invalid checkout mode")))
        .transpose()
}

pub(super) fn begin(
    c: &Connection,
    target: i64,
    branch: Option<&str>,
    path: Option<Vec<u8>>,
) -> Result<()> {
    orm::execute(c, diesel::delete(files::table))?;
    orm::execute(
        c,
        diesel::insert_into(checkout::table).values((
            checkout::singleton.eq(1),
            checkout::target.eq(target),
            checkout::branch.eq(branch),
            checkout::path.eq(path),
        )),
    )?;
    Ok(())
}

pub(super) fn add(c: &Connection, change: Change) -> Result<()> {
    orm::execute(c, diesel::insert_into(files::table).values(change))?;
    Ok(())
}

pub(super) fn count(c: &Connection) -> Result<u64> {
    let n: i64 = orm::scalar(c, files::table.count())?;
    u64::try_from(n).map_err(|_| Error::operation("invalid checkout file count"))
}

pub(in crate::infrastructure::history) fn active(c: &Connection) -> Result<bool> {
    Ok(orm::scalar(
        c,
        diesel::select(diesel::dsl::exists(
            checkout::table.select(checkout::singleton),
        )),
    )?)
}

pub(super) fn pending(c: &Connection) -> Result<Option<(i64, Option<String>)>> {
    Ok(orm::one(
        c,
        checkout::table.select((checkout::target, checkout::branch)),
    )
    .optional()?)
}

pub(super) fn will_remove(c: &Connection, path: &[u8]) -> Result<bool> {
    let removed = files::table
        .find(path)
        .filter(files::before_blob.is_not_null())
        .filter(files::after_blob.is_null());
    Ok(orm::scalar(
        c,
        diesel::select(diesel::dsl::exists(removed)),
    )?)
}

pub(super) fn hash(c: &Connection, id: i64) -> Result<Option<Vec<u8>>> {
    Ok(orm::scalar(c, blobs::table.find(id).select(blobs::hash)).optional()?)
}

diesel::define_sql_function! {
    fn length(value:diesel::sql_types::Binary)->diesel::sql_types::BigInt;
}

pub(super) enum Order {
    Preflight,
    Apply,
    Verify { completed_only: bool },
}

pub(super) fn visit(
    c: &Connection,
    order: Order,
    visit: impl FnMut(Change) -> Result<()>,
) -> Result<()> {
    let changes = files::table.select((
        files::path,
        files::before_blob,
        files::before_mode,
        files::before_kind,
        files::after_blob,
        files::after_mode,
        files::after_kind,
    ));
    match order {
        // Delete deepest paths before creating files, preserving resumable checkout order.
        Order::Apply => orm::each(
            c,
            changes.filter(files::done.eq(false)).order((
                files::after_blob.is_not_null(),
                length(files::path).desc(),
                files::path,
            )),
            visit,
        ),
        Order::Verify {
            completed_only: true,
        } => orm::each(
            c,
            changes.filter(files::done.eq(true)).order(files::path),
            visit,
        ),
        _ => orm::each(c, changes.order(files::path), visit),
    }
}

pub(super) fn done(c: &Connection, path: &[u8]) -> Result<()> {
    orm::execute(
        c,
        diesel::update(files::table.find(path)).set(files::done.eq(true)),
    )?;
    Ok(())
}

pub(super) fn finish(c: &Connection) -> Result<()> {
    orm::execute(c, diesel::delete(files::table))?;
    orm::execute(c, diesel::delete(checkout::table))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::infrastructure::history::schema::checkout;
    use crate::infrastructure::orm::{execute, one, scalar};
    use diesel::prelude::*;
    use rusqlite::Connection;

    #[test]
    fn checkout_values_share_the_existing_transaction_and_rollback() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TEMP TABLE checkout(singleton INTEGER PRIMARY KEY, target INTEGER, branch TEXT, path BLOB)")?;
        let tx = db.transaction()?;
        let label = "작업 'A' ?1";
        let path = b"raw\xff\0";
        execute(
            &tx,
            diesel::insert_into(checkout::table).values((
                checkout::singleton.eq(1),
                checkout::target.eq(i64::MAX),
                checkout::branch.eq(label),
                checkout::path.eq(path.as_slice()),
            )),
        )?;
        tx.execute("UPDATE checkout SET branch=NULL WHERE branch=?1", [label])?;
        let row: (i64, Option<String>, Vec<u8>) = one(
            &tx,
            checkout::table.find(1).select((
                checkout::target,
                checkout::branch,
                checkout::path.assume_not_null(),
            )),
        )?;
        assert_eq!(row, (i64::MAX, None, path.to_vec()));
        tx.rollback()?;
        assert_eq!(scalar::<i64, _>(&db, checkout::table.count())?, 0);
        Ok(())
    }
}
