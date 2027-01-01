// Purpose: 엔진 공개 API와 빌드 버전의 선택적 노출.
// Pattern: Simple Module.
// Usage: CLI와 저장소의 통합 검사·벤치마크가 import.
// Related: crates/kodstar-core/src/application/engine.rs, crates/kodstar-core/src/domain/results.rs.

//! KodStar analysis engine. Internal layers remain private behind the public engine API.

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("KodStar supports macOS and Linux only");

mod application;
mod domain;
mod infrastructure;

/// Engine build version, available without opening a project or initializing resources.
// Public alpha tags join the date suffix directly to the patch number.
pub const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR"),
    ".",
    env!("CARGO_PKG_VERSION_PATCH"),
    env!("CARGO_PKG_VERSION_PRE")
);

pub use application::analysis::InitOptions;
pub use application::cache::CacheRequest;
pub use application::engine::Engine;
pub use application::execution::commands::{Command, QueryRequest};
pub use application::installation::LocalDataLease;
pub use application::workspace::{
    ProjectOptions,
    settings::{Settings, SettingsOverrides},
};
pub use domain::cancellation::Cancellation;
pub use domain::diagnostics::{Error, ErrorKind, Result};
pub use domain::languages::Language;
pub use domain::query::{Depth, Evidence, Limit, Query, QueryOptions, Refresh, Selector};
pub use domain::relations::{Direction, RELATION_REGISTRY_VERSION, RelationKind};
pub use domain::results::{
    InitReport, MacroEffect, OverviewRow, Progress, QueryMetadata, QueryRow, QuerySink,
    QuerySummary, Relationship,
};
pub use domain::source::validate_project_path;
pub use domain::symbols::Symbol;
