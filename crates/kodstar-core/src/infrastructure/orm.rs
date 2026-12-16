// Purpose: Diesel의 SQLite 쿼리와 모델을 기존 트랜잭션의 연결에서 실행한다.
// Pattern: SQLite Adapter.
// Usage: 이력과 인덱스 저장소가 같은 연결의 잠금·임시 테이블·취소 훅을 유지한다.
// Related: crates/kodstar-core/src/infrastructure/history/catalog.rs, crates/kodstar-core/src/infrastructure/index/metadata.rs.

use diesel::deserialize::{FromSql, Queryable};
use diesel::query_builder::{Query, QueryBuilder, QueryFragment};
use diesel::sqlite::{Sqlite, SqliteBindCollector, SqliteBindValueRef, SqliteQueryBuilder};
use rusqlite::{Connection, Result, Row, Statement, types::Type};

fn build_error(error: diesel::result::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

// The third-party backend API is tied to the pinned Diesel version. Never
// interpolate debug SQL or pass connection handles between the two drivers.
fn prepare<'a>(
    connection: &'a Connection,
    query: &impl QueryFragment<Sqlite>,
) -> Result<Statement<'a>> {
    let mut builder = SqliteQueryBuilder::new();
    query.to_sql(&mut builder, &Sqlite).map_err(build_error)?;
    let mut binds = SqliteBindCollector::new();
    query
        .collect_binds(&mut binds, &mut (), &Sqlite)
        .map_err(build_error)?;
    let mut statement = connection.prepare(&builder.finish())?;
    if statement.parameter_count() != binds.binds().len() {
        return Err(rusqlite::Error::InvalidParameterCount(
            binds.binds().len(),
            statement.parameter_count(),
        ));
    }
    use SqliteBindValueRef as Bind;
    for (i, (value, _)) in binds.binds().enumerate() {
        let index = i + 1;
        match value {
            Bind::BorrowedString(v) => statement.raw_bind_parameter(index, *v)?,
            Bind::String(v) => statement.raw_bind_parameter(index, v.as_ref())?,
            Bind::BorrowedBinary(v) => statement.raw_bind_parameter(index, *v)?,
            Bind::Binary(v) => statement.raw_bind_parameter(index, v.as_ref())?,
            Bind::I32(v) => statement.raw_bind_parameter(index, *v)?,
            Bind::I64(v) => statement.raw_bind_parameter(index, *v)?,
            Bind::F64(v) => statement.raw_bind_parameter(index, *v)?,
            Bind::Null => statement.raw_bind_parameter(index, rusqlite::types::Null)?,
        }
    }
    Ok(statement)
}

pub(super) fn execute(connection: &Connection, query: impl QueryFragment<Sqlite>) -> Result<usize> {
    prepare(connection, &query)?.raw_execute()
}

pub(super) fn scalar<T, Q>(connection: &Connection, query: Q) -> Result<T>
where
    Q: Query + QueryFragment<Sqlite>,
    T: FromSql<Q::SqlType, Sqlite> + rusqlite::types::FromSql,
{
    let mut stmt = prepare(connection, &query)?;
    let mut rows = stmt.raw_query();
    rows.next()?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?
        .get(0)
}

fn decode<T, ST>(row: &Row<'_>) -> Result<T>
where
    T: Queryable<ST, Sqlite>,
    for<'a> T::Row: TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    T::build(T::Row::try_from(row)?)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Null, e))
}

pub(super) fn one<T, Q>(connection: &Connection, query: Q) -> Result<T>
where
    Q: Query + QueryFragment<Sqlite>,
    T: Queryable<Q::SqlType, Sqlite>,
    for<'a> T::Row: TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    let mut stmt = prepare(connection, &query)?;
    let mut rows = stmt.raw_query();
    decode::<T, Q::SqlType>(rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?)
}

pub(super) fn each<T, Q>(
    connection: &Connection,
    query: Q,
    mut visit: impl FnMut(T) -> crate::domain::diagnostics::Result<()>,
) -> crate::domain::diagnostics::Result<()>
where
    Q: Query + QueryFragment<Sqlite>,
    T: Queryable<Q::SqlType, Sqlite>,
    for<'a> T::Row: TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    let mut statement = prepare(connection, &query)?;
    let mut rows = statement.raw_query();
    while let Some(row) = rows.next()? {
        visit(decode::<T, Q::SqlType>(row)?)?;
    }
    Ok(())
}
