// Purpose: CMake를 실행하지 않고 명시적인 소스 include 디렉터리만 추출한다.
// Pattern: Lexical Scanner.
// Usage: 보조 입력 추출기가 CMakeLists.txt의 바이트를 전달한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs.

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    facts::{Binding, Fact},
    source::lines::Lines,
};

pub(super) fn extract(
    source: &[u8],
    cancel: &Cancellation,
    emit: &mut dyn FnMut(Fact) -> Result<()>,
) -> Result<()> {
    // Paths are hints. Never evaluate variables or execute a build.
    let Some(lines) = Lines::new(source, 1 << 20) else {
        return Ok(());
    };
    let mut command = None;
    let mut depth = 0usize;
    let mut at = 0;
    let mut block = 0usize;
    let mut target = false;
    while at < source.len() {
        cancel.check()?;
        let start = at;
        let token = match source[at] {
            b'#' if source.get(at + 1) != Some(&b'[') => {
                at += memchr::memchr(b'\n', &source[at..]).unwrap_or(source.len() - at);
                continue;
            }
            b'#' | b'[' => {
                // A bracket argument / comment can contain apparent commands.
                let open = at + usize::from(source[at] == b'#');
                at = open + 1;
                while source.get(at) == Some(&b'=') {
                    at += 1
                }
                if source.get(at) != Some(&b'[') || at - open > 64 {
                    break;
                }
                let mut terminator = source[open..=at].to_vec();
                terminator[0] = b']';
                terminator[at - open] = b']';
                at += 1;
                let Some(n) = memchr::memmem::find(&source[at..], &terminator) else {
                    break;
                };
                at += n + terminator.len();
                continue;
            }
            b'(' => {
                depth += 1;
                at += 1;
                continue;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    command = None;
                }
                at += 1;
                continue;
            }
            b'"' => {
                at += 1;
                while at < source.len() && source[at] != b'"' {
                    if source[at] == b'\\' {
                        at += 1
                    }
                    at += 1;
                }
                if at >= source.len() {
                    break;
                }
                at += 1;
                &source[start + 1..at - 1]
            }
            b if b.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            _ => {
                while at < source.len()
                    && !source[at].is_ascii_whitespace()
                    && !b"()#\"[".contains(&source[at])
                {
                    at += 1
                }
                &source[start..at]
            }
        };
        let Ok(word) = std::str::from_utf8(token) else {
            continue;
        };
        if depth == 0 {
            if word.eq_ignore_ascii_case("function") || word.eq_ignore_ascii_case("macro") {
                block += 1
            }
            if word.eq_ignore_ascii_case("endfunction") || word.eq_ignore_ascii_case("endmacro") {
                block = block.saturating_sub(1)
            }
            target = word.eq_ignore_ascii_case("target_include_directories");
            command = if block != 0 {
                None
            } else if target || word.eq_ignore_ascii_case("include_directories") {
                Some("cmake_include")
            } else if word.eq_ignore_ascii_case("project") {
                Some("cmake_project")
            } else {
                None
            };
            continue;
        }
        let Some(kind) = command else { continue };
        if depth != 1 || std::mem::take(&mut target) {
            continue;
        }
        let (name, value) = if kind == "cmake_project" {
            command = None;
            ("project", "")
        } else {
            if matches!(
                word,
                "AFTER" | "BEFORE" | "SYSTEM" | "PUBLIC" | "PRIVATE" | "INTERFACE"
            ) {
                continue;
            }
            let (base, raw) = if let Some(s) = word.strip_prefix("${PROJECT_SOURCE_DIR}/") {
                ("project", s)
            } else if let Some(s) = word.strip_prefix("${CMAKE_SOURCE_DIR}/") {
                ("root", s)
            } else {
                (
                    "local",
                    word.strip_prefix("${CMAKE_CURRENT_SOURCE_DIR}/")
                        .unwrap_or(word),
                )
            };
            if raw.is_empty()
                || raw.len() > 4096
                || raw.starts_with('/')
                || raw.contains(['$', ':', ';', '\\', '<', '>', '@', '*', '\0'])
            {
                continue;
            }
            (base, raw)
        };
        emit(Fact::Binding(Binding {
            scope: 0,
            name: name.into(),
            target: None,
            module: Some(value.into()),
            imported_name: None,
            type_name: None,
            kind,
            span: lines.span(start, at),
        }))?;
    }
    Ok(())
}
