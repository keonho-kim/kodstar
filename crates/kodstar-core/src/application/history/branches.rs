// Purpose: 브랜치 참조 생성·삭제와 보호된 전환.
// Pattern: Use Case.
// Usage: history handler가 사전 보존 후 호출.
// Related: crates/kodstar-core/src/infrastructure/history/checkout/mod.rs.

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    history::HistoryRequest,
};
use crate::infrastructure::history::{Repository, catalog, checkout};

pub(super) fn run(
    repository: &Repository,
    request: &HistoryRequest,
    head: i64,
    cancel: &Cancellation,
) -> Result<()> {
    let connection = &repository.connection;
    match request {
        HistoryRequest::CreateBranch { name } => catalog::create(connection, name, head)?,
        HistoryRequest::SwitchBranch { name } => {
            let target = catalog::branch(connection, name)?
                .ok_or_else(|| Error::not_found("branch not found"))?;
            checkout::start(repository, target, Some(name), None, cancel)?;
        }
        HistoryRequest::DeleteBranch { name } => catalog::delete(connection, name)?,
        _ => return Err(Error::argument("expected a branch mutation")),
    }
    Ok(())
}
