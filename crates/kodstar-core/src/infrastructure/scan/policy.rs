// Purpose: 수집과 감시가 공유하는 확실한 제외 경로 판정.
// Pattern: Specification.
// Usage: scan 순회와 watch 이벤트 필터가 root·cache·명시 패턴을 전달.
// Related: crates/kodstar-core/src/infrastructure/scan/mod.rs, crates/kodstar-core/src/infrastructure/watch.rs.

use crate::domain::diagnostics::{Error, Result};
use std::path::{Path, PathBuf};

// Change when a built-in exclusion changes the set of discoverable paths.
pub(crate) const REVISION: &[u8] = b"scan-policy/3";

// An external application home has no effect on source discovery. The
// standard .kodstar component is already excluded anywhere in the tree.
pub(crate) fn cache_exclusion<'a>(root: &Path, cache: &'a Path) -> Option<&'a Path> {
    let relative = cache.strip_prefix(root).ok()?;
    (!relative.iter().any(crate::domain::source::internal_name)).then_some(cache)
}

pub(crate) struct Policy {
    root: PathBuf,
    cache: PathBuf,
    nested_cache: bool,
    excluded: Vec<globset::GlobMatcher>,
}

impl Policy {
    pub fn new(root: &Path, cache: &Path, excludes: &[String]) -> Result<Self> {
        let excluded = excludes
            .iter()
            .map(|p| globset::Glob::new(p).map(|p| p.compile_matcher()))
            .collect::<std::result::Result<_, _>>()
            .map_err(|e| Error::caused_by("compile excluded paths", e))?;
        Ok(Self {
            root: root.into(),
            cache: cache.to_owned(),
            nested_cache: cache_exclusion(root, cache).is_some(),
            excluded,
        })
    }
    pub fn accepts(&self, path: &Path, directory: bool) -> bool {
        if !self.accepts_entry(path, directory) {
            return false;
        }
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return true;
        };
        relative
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .filter(|part| !part.as_os_str().is_empty())
            .all(|part| !self.excludes(part, true))
    }

    pub fn accepts_entry(&self, path: &Path, directory: bool) -> bool {
        if path == self.root {
            return true;
        }
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return !path.starts_with(&self.cache);
        };
        if self.nested_cache && path.starts_with(&self.cache) {
            return false;
        }
        !self.excludes(relative, directory)
    }

    fn excludes(&self, relative: &Path, directory: bool) -> bool {
        let filename = relative.file_name().unwrap_or_default();
        let name = filename.to_str().unwrap_or_default();
        crate::domain::source::internal_name(filename)
            || directory && name == "vendor" && !in_fixture(relative)
            || directory
                && matches!(
                    name,
                    "target" | "node_modules" | ".venv" | "venv" | "__pycache__" | "dist" | "build"
                )
            || self
                .excluded
                .iter()
                .any(|pattern| pattern.is_match(relative))
    }
}

// Fixture trees can model a package layout, including empty directory
// entries represented by named files. The project's own name is irrelevant.
fn in_fixture(relative: &Path) -> bool {
    relative.parent().is_some_and(|parent| {
        parent.iter().any(|part| {
            ["fixtures", "__fixtures__", "testdata"].iter().any(|name| {
                part.as_encoded_bytes()
                    .eq_ignore_ascii_case(name.as_bytes())
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_names_unknown_paths_and_excluded_ancestors_remain_distinct() -> Result<()> {
        let p = Policy::new(
            Path::new("/project"),
            Path::new("/cache"),
            &["generated".into()],
        )?;
        assert!(p.accepts(Path::new("/project/target"), false));
        assert!(!p.accepts(Path::new("/project/target"), true));
        for path in [
            "/project/target/a",
            "/project/generated/a",
            "/project/.git",
            "/project/lib/.kodstar/index.sqlite-wal",
            "/cache/a",
        ] {
            assert!(!p.accepts(Path::new(path), false), "{path}");
        }
        assert!(p.accepts(Path::new("/project/src/a.rs"), false));
        assert!(p.accepts(Path::new("/elsewhere"), false));
        Ok(())
    }
}
