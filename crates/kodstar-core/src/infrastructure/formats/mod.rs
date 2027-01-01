// Purpose: 입력 형식별 파서 모듈 구성.
// Pattern: Simple Module.
// Usage: scan·분석 worker가 실제 입력별 adapter 선택.
// Related: crates/kodstar-core/src/infrastructure/formats/auxiliary/mod.rs, crates/kodstar-core/src/infrastructure/formats/components.rs.

//! Source-related auxiliary formats and original-position embedded code.

pub(crate) mod auxiliary;
pub(crate) mod components;
pub(crate) mod contracts;
mod dotnet;
pub(crate) mod htmx;
pub(crate) mod markup;
mod xml;
