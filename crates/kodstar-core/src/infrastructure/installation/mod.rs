// Purpose: 프로그램 실행과 제거가 공용 설치 파일을 동시에 바꾸지 않게 보호한다.
// Pattern: Resource Adapter.
// Usage: 명령 실행기와 서버가 사용 중인 설치에 공유 잠금을 보유한다.
// Related: crates/kodstar-core/src/application/installation.rs, crates/kodstar-core/src/infrastructure/installation/removal.rs.

pub(crate) mod removal;

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::cache::CacheStore;
use crate::infrastructure::filesystem::locks::FileLock;

pub(crate) fn lease(
    store: &CacheStore,
    create: bool,
    cancel: &Cancellation,
) -> Result<Option<FileLock>> {
    if !store.open_home(create)? {
        return Ok(None);
    }
    Ok(Some(FileLock::acquire(
        &store.home.join("installation.lock"),
        true,
        cancel,
    )?))
}
