// Purpose: 분석 세대의 타입 매핑, 최신성 확인과 원자적 상태 기록.
// Pattern: Diesel Data Mapper.
// Usage: 분석 트랜잭션과 조회 스냅샷이 같은 세대의 메타데이터를 읽고 쓴다.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/src/infrastructure/orm.rs, crates/kodstar-core/src/application/analysis/mod.rs.

use super::schema::metadata as m;
use crate::domain::{
    diagnostics::{Error, ErrorKind, Result},
    relations::RELATION_REGISTRY_VERSION,
};
use crate::infrastructure::orm;
use diesel::prelude::*;
use rusqlite::Connection;

fn version(value: i64) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::operation("invalid index version"))
}
fn timestamp(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::operation("invalid index timestamp"))
}

pub(super) fn initialize(c: &Connection, root: &[u8]) -> Result<()> {
    orm::execute(
        c,
        diesel::insert_into(m::table).values((
            m::singleton.eq(1),
            m::root.eq(root),
            m::engine_version.eq(crate::VERSION),
            m::extraction_version.eq(i64::from(super::EXTRACTION_VERSION)),
            m::relation_registry_version.eq(i64::from(RELATION_REGISTRY_VERSION)),
        )),
    )?;
    Ok(())
}

pub(crate) fn root(c: &Connection) -> Result<Vec<u8>> {
    Ok(orm::scalar(c, m::table.find(1).select(m::root))?)
}
pub(crate) fn source_token(c: &Connection) -> Result<Option<String>> {
    Ok(orm::scalar(c, m::table.find(1).select(m::source_token))?)
}
pub(crate) fn revision(c: &Connection) -> Result<(i64, u64, u32)> {
    let (generation, at, registry): (i64, i64, i64) = orm::one(
        c,
        m::table
            .find(1)
            .select((m::generation, m::indexed_at, m::relation_registry_version)),
    )?;
    Ok((generation, timestamp(at)?, version(registry)?))
}

#[derive(Queryable)]
pub(crate) struct Binding {
    pub root: Vec<u8>,
    pub root_identity: Option<String>,
    pub source_token: Option<String>,
    pub generation: i64,
    pub config: String,
    pub error: Option<String>,
}

pub(crate) fn binding(c: &Connection) -> Result<Binding> {
    Ok(orm::one(
        c,
        m::table.find(1).select((
            m::root,
            m::root_identity,
            m::source_token,
            m::generation,
            m::config_hash,
            m::last_error,
        )),
    )?)
}

#[derive(Queryable)]
pub(crate) struct Status {
    pub generation: i64,
    indexed_at: i64,
    pub last_update: String,
    pub last_error: Option<String>,
    registry: i64,
}
impl Status {
    pub fn indexed_at(&self) -> Result<u64> {
        timestamp(self.indexed_at)
    }
    pub fn registry(&self) -> Result<u32> {
        version(self.registry)
    }
}
pub(crate) fn status(c: &Connection) -> Result<Status> {
    Ok(orm::one(
        c,
        m::table.find(1).select((
            m::generation,
            m::indexed_at,
            m::last_update,
            m::last_error,
            m::relation_registry_version,
        )),
    )?)
}

#[derive(Queryable)]
pub(crate) struct Previous {
    pub root: Vec<u8>,
    pub root_identity: Option<String>,
    pub source_token: Option<String>,
    pub generation: i64,
    pub config: String,
    extraction: i64,
    indexed_at: i64,
    registry: i64,
    pub current: bool,
}
impl Previous {
    pub fn indexed_at(&self) -> Result<u64> {
        timestamp(self.indexed_at)
    }
    pub fn compatible(&self) -> Result<bool> {
        let extraction = version(self.extraction)?;
        let registry = version(self.registry)?;
        Ok(extraction == super::EXTRACTION_VERSION && registry == RELATION_REGISTRY_VERSION)
    }
}

/// Saved generations can still answer older queries. Absence of use is
/// meaningful only when this generation recorded visibility and escapes.
pub(crate) fn require_current_evidence(c: &Connection) -> Result<()> {
    let current: bool = orm::scalar(
        c,
        m::table.find(1).select(
            m::extraction_version
                .eq(i64::from(super::EXTRACTION_VERSION))
                .and(m::relation_registry_version.eq(i64::from(RELATION_REGISTRY_VERSION))),
        ),
    )?;
    if !current {
        return Err(Error::operation(super::EVIDENCE_UPDATE));
    }
    Ok(())
}

pub(crate) fn previous(c: &Connection, source_token: &str) -> Result<Previous> {
    let current = m::source_token
        .is(source_token)
        .and(m::last_update.eq("complete"))
        .and(m::last_error.is_null());
    Ok(orm::one(
        c,
        m::table.find(1).select((
            m::root,
            m::root_identity,
            m::source_token,
            m::generation,
            m::config_hash,
            m::extraction_version,
            m::indexed_at,
            m::relation_registry_version,
            current,
        )),
    )?)
}

/// The full rebuild and the root change must commit or roll back together.
pub(crate) fn relocate(c: &Connection, root: &std::path::Path) -> Result<()> {
    orm::execute(
        c,
        diesel::update(m::table.find(1)).set(m::root.eq(root.as_os_str().as_encoded_bytes())),
    )?;
    Ok(())
}

pub(crate) fn complete(
    c: &Connection,
    generation: i64,
    config: &str,
    at: u64,
    token: &str,
    root_identity: &str,
) -> Result<()> {
    let time = i64::try_from(at).map_err(|_| Error::operation("index timestamp overflow"))?;
    orm::execute(
        c,
        diesel::update(m::table.find(1)).set((
            m::generation.eq(generation),
            m::source_token.eq(token),
            m::root_identity.eq(root_identity),
            m::config_hash.eq(config),
            m::indexed_at.eq(time),
            m::last_update.eq("complete"),
            m::last_error.eq(None::<&str>),
            m::engine_version.eq(crate::VERSION),
            m::extraction_version.eq(i64::from(super::EXTRACTION_VERSION)),
            m::relation_registry_version.eq(i64::from(RELATION_REGISTRY_VERSION)),
        )),
    )?;
    Ok(())
}

pub(crate) fn clear_error(c: &Connection) -> Result<()> {
    let target = m::table.find(1).filter(
        m::last_update
            .ne("complete")
            .or(m::last_error.is_not_null()),
    );
    orm::execute(
        c,
        diesel::update(target).set((
            m::last_update.eq("complete"),
            m::last_error.eq(None::<&str>),
        )),
    )?;
    Ok(())
}
pub(crate) fn failed(c: &Connection, error: &Error) -> Result<()> {
    let state = if error.kind == ErrorKind::Cancelled {
        "cancelled"
    } else {
        "failed"
    };
    orm::execute(
        c,
        diesel::update(m::table.find(1)).set((
            m::last_update.eq(state),
            m::last_error.eq(error.to_string()),
        )),
    )?;
    Ok(())
}
