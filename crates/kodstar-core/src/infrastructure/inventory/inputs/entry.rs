// Purpose: 인벤토리에 등록된 파일만 허용하고 사용 직전 실제 원본 해시를 확인.
// Pattern: Input Adapter.
// Usage: 입력 탐색과 설정 해석이 고정된 읽기 시점에서 사용.
// Related: crates/kodstar-core/src/infrastructure/inventory/inputs/mod.rs, crates/kodstar-core/src/infrastructure/inventory/source.rs.

use super::super::{View, source};
use crate::domain::source::validate_project_path;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    languages::Language,
};
use std::{
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Clone)]
pub(crate) struct Entry {
    pub relative: PathBuf,
    pub language: Option<Language>,
    pub detect_prefix: bool,
    pub(super) connection: Rc<View>,
    pub(super) size: u64,
    pub(super) hash: [u8; 32],
}

impl Entry {
    pub fn size(&self) -> u64 {
        self.size
    }
    pub fn content_hash(&self) -> [u8; 32] {
        self.hash
    }
    pub fn has_file(&self, path: &Path) -> Result<bool> {
        validate_project_path(path)?;
        Ok(self
            .connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM snapshot_files WHERE path=?1)")?
            .query_row([path.as_os_str().as_bytes()], |r| r.get(0))?)
    }

    pub fn detect_from_prefix(&self, cancel: &Cancellation) -> Result<Option<Language>> {
        let prefix = self.verified(4096, cancel)?;
        Ok(crate::infrastructure::languages::detect(
            &self.relative,
            &prefix,
        ))
    }

    pub fn read(&self, max_bytes: usize, cancel: &Cancellation) -> Result<Vec<u8>> {
        if self.size > max_bytes as u64 {
            return Err(Error::operation("source exceeds requested input limit"));
        }
        self.verified(max_bytes, cancel)
    }
    fn verified(&self, keep: usize, cancel: &Cancellation) -> Result<Vec<u8>> {
        let (actual, bytes) = source::read(
            &self.connection.root,
            &self.relative,
            self.size,
            None,
            keep,
            cancel,
        )?;
        if actual != self.hash {
            return Err(source::changed(&self.relative));
        }
        Ok(bytes)
    }
}
