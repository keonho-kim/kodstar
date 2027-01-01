// Purpose: 프로젝트 소스 경로의 유효 범위와 원본 바이트 위치를 정의한다.
// Pattern: Simple Module.
// Usage: 구문 사실·객체·결과가 사용.
// Related: crates/kodstar-core/src/domain/facts.rs, crates/kodstar-core/src/domain/symbols.rs.

//! Original source byte positions. Display columns are byte columns, not character counts.

pub(crate) mod lines;

pub(crate) const PROJECT_STORAGE: &str = ".kodstar";

// macOS volumes commonly accept multiple casings of the same directory.
// Use the same reserved components for discovery, file reads and MCP.
pub(crate) fn internal_name(name: &std::ffi::OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    if cfg!(target_os = "macos") {
        bytes.eq_ignore_ascii_case(b".git")
            || bytes.eq_ignore_ascii_case(PROJECT_STORAGE.as_bytes())
    } else {
        bytes == b".git" || bytes == PROJECT_STORAGE.as_bytes()
    }
}

/// Check a nonempty relative path for traversal and reserved directory names.
/// This lexical check does not replace verification when opening a file.
pub fn validate_project_path(path: &std::path::Path) -> crate::domain::diagnostics::Result<()> {
    use std::path::Component;
    if path.as_os_str().is_empty()
        || path.components().any(|part| match part {
            Component::Normal(name) => internal_name(name),
            _ => true,
        })
    {
        return Err(crate::domain::diagnostics::Error::argument(
            "expected a project-relative path outside internal storage",
        ));
    }
    Ok(())
}

#[derive(serde::Serialize, Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SourceSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct PathEncoding {
    pub platform: &'static str,
    pub bytes_base64: String,
}

impl SourceSpan {
    pub(crate) fn at(source: &[u8], start: usize, end: usize) -> Self {
        let start = start.min(source.len());
        let end = end.max(start).min(source.len());
        let line = memchr::memchr_iter(b'\n', &source[..start]).count() + 1;
        let line_start = memchr::memrchr(b'\n', &source[..start]).map_or(0, |offset| offset + 1);
        let end_line = line + memchr::memchr_iter(b'\n', &source[start..end]).count();
        let end_line_start = memchr::memrchr(b'\n', &source[..end]).map_or(0, |offset| offset + 1);
        Self {
            start_byte: start,
            end_byte: end,
            line,
            column: start - line_start + 1,
            end_line,
            end_column: end - end_line_start + 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_columns_and_crlf_preserve_original_bytes() {
        let source = "한글\r\n  target()".as_bytes();
        let span = SourceSpan::at(source, 10, 16);
        assert_eq!((span.line, span.column), (2, 3));
        assert_eq!(&source[span.start_byte..span.end_byte], b"target");
    }
}
