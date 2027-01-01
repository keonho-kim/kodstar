// Purpose: 입력 경로를 프로젝트 안의 상대 경로로 정규화한다.
// Pattern: Boundary Parser.
// Usage: 인벤토리 입력·문서 조회가 경로를 확인.
// Related: crates/kodstar-core/src/domain/source.rs.

use crate::domain::diagnostics::{Error, Result};
use std::path::{Component, Path, PathBuf};

pub(crate) fn from_input(root: &Path, cwd: &Path, input: &Path) -> Result<PathBuf> {
    let absolute = if input.is_absolute() {
        input.to_path_buf()
    } else {
        cwd.join(input)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(Error::argument("path escapes project root"));
                }
            }
            _ => normalized.push(component),
        }
    }
    let path = normalized
        .strip_prefix(root)
        .map_err(|_| Error::argument("path is outside project root"))?
        .to_path_buf();
    crate::domain::source::validate_project_path(&path)?;
    Ok(path)
}
