// Purpose: 인벤토리와 문서 참조의 프로젝트 상대 경로 검사.
// Pattern: Boundary Parser.
// Usage: 인벤토리 입력·Clang·문서 조회가 경로를 확인.
// Related: crates/kodstar-core/src/infrastructure/inventory/source.rs.

use crate::domain::diagnostics::{Error, Result};
use std::path::{Component, Path, PathBuf};

pub(crate) fn relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || path
            .components()
            .next()
            .is_some_and(|c| c.as_os_str() == ".kodstar" || c.as_os_str() == ".git")
    {
        return Err(Error::argument(
            "expected a project-relative path outside internal storage",
        ));
    }
    Ok(())
}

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
    relative(&path)?;
    Ok(path)
}
