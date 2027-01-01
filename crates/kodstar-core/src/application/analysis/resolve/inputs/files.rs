// Purpose: 제한된 프로젝트 경로에서 파일·설정·패키지 참조를 해석하고 조회 의존성을 기록한다.
// Pattern: Reference Resolver.
// Usage: 입력 라우터가 선언적 경로와 패키지 참조를 전달한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/inputs.rs, crates/kodstar-core/src/application/analysis/resolve/indexed_paths.rs.

use crate::application::analysis::resolve::{FileContext, Lookup, indexed_paths};
use crate::domain::diagnostics::Result;
use crate::infrastructure::cache::paths::path_bytes;
use std::path::{Component, Path, PathBuf};

impl Lookup<'_, '_> {
    pub(super) fn file_input(
        &mut self,
        context: &FileContext,
        kind: &str,
        value: &str,
    ) -> Result<bool> {
        let parent = context.path.parent().unwrap_or_else(|| Path::new(""));
        match kind {
            "@configuration" => {
                if let Some((kind, raw)) = value.split_once(':') {
                    if let Some(file) =
                        indexed_paths::configuration_file(self.connection, parent, raw, kind)?
                    {
                        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates SELECT id FROM symbols WHERE file_id=?1 AND kind='file'",[file])?;
                        self.rule = "explicit_configuration_reference";
                    } else if kind == "extends" {
                        self.missing_base(context, raw)?;
                    } else {
                        self.reason = Some("configuration is external, excluded or missing");
                    }
                }
            }
            "@package" => {
                self.rule = "manifest_dependency";
                self.external_target(&format!("package:{value}"))?;
                self.reason =
                    Some("declared dependency; external package contents are not indexed");
                self.dependency("package", value, true)?;
            }
            "@packagefile" => {
                let file = value;
                if file.starts_with("./")
                    && indexed_paths::normalize(parent, file).is_some_and(|p| p.starts_with(parent))
                {
                    self.file(parent, file)?;
                } else {
                    self.reason =
                        Some("package export target escapes its package or is not relative");
                }
            }
            "@file" => self.file(parent, value)?,
            "@rootfile" => self.file(Path::new(""), value)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn file(&mut self, parent: &Path, raw: &str) -> Result<()> {
        self.rule = "explicit_file_reference";
        if raw.is_empty() || raw.contains(['*', '?', '$', '{', '}', '\0']) {
            self.reason =
                Some("file reference contains an unsupported variable, glob, or empty path");
            self.dependency("file_expression", raw, false)?;
            return Ok(());
        }
        let mut path = PathBuf::new();
        for component in parent.join(raw).components() {
            match component {
                Component::Normal(name) => path.push(name),
                Component::CurDir => {}
                Component::ParentDir if path.pop() => {}
                _ => {
                    self.reason = Some("file reference escapes the scanned project root");
                    self.dependency("file_expression", raw, false)?;
                    return Ok(());
                }
            }
        }
        // Lookup only the enumerated index. Resolving a reference never opens an arbitrary path,
        // follows a symlink, runs a build, or fetches a missing dependency.
        let raw_path = path_bytes(&path);
        if let Some(work) = &mut self.ram {
            if let Some(file) = work.catalog.scopes.file_at(&path)
                && let Some(root) = work.catalog.local(file, 0)
            {
                work.add(root)?;
            }
        } else {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates SELECT s.id FROM symbols s JOIN files f ON f.id=s.file_id WHERE f.path=?1 AND s.kind='file'",
                [&raw_path],
            )?;
        }
        let found = self.has_candidates()?;
        self.dependency("file", &blake3::hash(&raw_path).to_hex(), found)?;
        if !found {
            self.reason =
                Some("explicit file target is missing, excluded, skipped, or unsupported");
        }
        Ok(())
    }
}
