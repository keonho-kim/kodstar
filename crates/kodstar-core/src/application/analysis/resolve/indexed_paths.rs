// Purpose: 인덱스 내부 경로와 입력 종류별 파일 후보 선택.
// Pattern: Simple Module.
// Usage: module·설정 경로 해석과 명시적 설정 확장에서 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs, crates/kodstar-core/src/application/analysis/configurations/mod.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;
use crate::infrastructure::cache::paths::{path_bytes, path_from_bytes};
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::{OptionalExtension, params};
use std::path::{Component, Path, PathBuf};

pub(crate) enum PathKind {
    JavaScript,
    Ruby,
    Zig,
    ErlangInclude,
}

pub(crate) fn normalize(parent: &Path, raw: &str) -> Option<PathBuf> {
    if raw.contains(['\0', ':']) {
        return None;
    }
    let mut path = PathBuf::new();
    for component in parent.join(raw).components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

/// First indexed JS/TS configuration, including a skipped one that blocks
/// inheritance from an ancestor. Resolution and coverage use the same order.
pub(in crate::application) fn nearest_configuration(
    c: &Connection,
    parent: &Path,
) -> Result<Option<i64>> {
    for directory in parent.ancestors() {
        for name in [
            "tsconfig.json",
            "tsconfig.jsonc",
            "jsconfig.json",
            "jsconfig.jsonc",
        ] {
            let selected=c.cached_row("SELECT f.id FROM files f WHERE f.path=?1 AND (f.status='skipped' OR (f.status='auxiliary' AND EXISTS(SELECT 1 FROM bindings b WHERE b.file_id=f.id AND b.kind='configuration')))",[path_bytes(&directory.join(name))],|r|r.get(0)).optional()?;
            if selected.is_some() {
                return Ok(selected);
            }
        }
    }
    Ok(None)
}

pub(crate) fn configuration_file(
    connection: &Connection,
    parent: &Path,
    raw: &str,
    kind: &str,
) -> Result<Option<i64>> {
    let path = if kind == "extends" && !raw.starts_with(['.', '/']) {
        if let Some(path) = configuration_package(connection, parent, raw)? {
            path
        } else if raw.starts_with('@') {
            return Ok(None);
        } else if let Some(path) = normalize(parent, raw) {
            path
        } else {
            return Ok(None);
        }
    } else if let Some(path) = normalize(parent, raw) {
        path
    } else {
        return Ok(None);
    };
    let extension = if path.extension().is_none() {
        path.with_extension("json")
    } else {
        path.clone()
    };
    let candidates = if kind == "reference" {
        [path.clone(), path.join("tsconfig.json"), extension]
    } else {
        [path.clone(), extension, path.join("tsconfig.json")]
    };
    for candidate in candidates {
        if let Some(id) = connection
            .cached_row(
                "SELECT id FROM files WHERE path=?1",
                [path_bytes(&candidate)],
                |r| r.get(0),
            )
            .optional()?
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

impl Lookup<'_, '_> {
    pub(super) fn indexed_path(&self, path: &Path, kind: PathKind, depth: usize) -> Result<bool> {
        let provider = match kind {
            PathKind::JavaScript => Some(crate::domain::resolve::lookup_keys::path_provider(
                "javascript",
                &path_bytes(&crate::domain::resolve::lookup_keys::javascript_path(path)),
            )),
            PathKind::Zig => Some(crate::domain::resolve::lookup_keys::path_provider(
                "zig",
                &path_bytes(path),
            )),
            _ => None,
        };
        // The evidence key deliberately merges JS and TS source twins.
        // The cache key must retain the exact spelling for extension priority.
        let selected = if matches!(kind, PathKind::JavaScript) {
            let raw = path.as_os_str().as_encoded_bytes();
            let cached: Option<Option<i64>> = self
                .connection
                .cached_row(
                    "SELECT target FROM resolution_js_paths WHERE path=?1",
                    [raw],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(found) = cached {
                found
            } else {
                let found = self.find_path(path, kind)?;
                self.connection.cached_execute(
                    "INSERT INTO resolution_js_paths VALUES(?1,?2)",
                    params![raw, found],
                )?;
                found
            }
        } else {
            self.find_path(path, kind)?
        };
        if let Some(id) = selected {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_modules VALUES(?1,?2)",
                params![depth, id],
            )?;
        }
        if let Some(key) = provider {
            self.dependency("path_provider", &key, selected.is_some())?;
        }
        Ok(selected.is_some())
    }

    pub(super) fn find_path(&self, path: &Path, kind: PathKind) -> Result<Option<i64>> {
        let (extensions, allowed): (&[&str], &str) = match kind {
            PathKind::JavaScript => (
                &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"],
                "'javascript','typescript','vue','svelte','astro'",
            ),
            PathKind::Ruby => (&["rb"], "'ruby'"),
            PathKind::Zig => (&[], "'zig'"),
            PathKind::ErlangInclude => (&[], "'erlang'"),
        };
        let extensions = if path.extension().is_none()
            || matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("js" | "jsx" | "mjs" | "cjs")
            ) {
            extensions
        } else {
            &[]
        };
        let candidates = std::iter::once(path.to_path_buf())
            .chain(
                extensions
                    .iter()
                    .map(|extension| path.with_extension(extension)),
            )
            .chain(
                extensions
                    .iter()
                    .filter(|_| matches!(kind, PathKind::JavaScript))
                    .map(|extension| path.join(format!("index.{extension}"))),
            );
        let sql = format!(
            "SELECT id FROM files_rows WHERE path=?1
             AND status=(SELECT id FROM atoms WHERE value='analyzed')
             AND language IN (SELECT id FROM atoms WHERE value IN ({allowed}))"
        );
        let mut statement = self.connection.cached_prepare(&sql)?;
        for candidate in candidates {
            if let Some(id) = statement
                .query_row([candidate.as_os_str().as_encoded_bytes()], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()?
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
}

// Configuration discovery runs before the resolver's temporary tables exist.
// Use the same package spelling and glob rules against the captured inventory.
fn configuration_package(c: &Connection, parent: &Path, raw: &str) -> Result<Option<PathBuf>> {
    let Some((name, subpath)) = super::javascript::packages::package_name(raw) else {
        return Ok(None);
    };
    let mut consumer = false;
    for directory in parent.ancestors() {
        if !consumer
            && let Some(id) = c
                .cached_row(
                    "SELECT id FROM files WHERE path=?1 AND status='auxiliary'",
                    [path_bytes(&directory.join("package.json"))],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
        {
            let mut declarations = c.cached_prepare(
                "SELECT DISTINCT kind,module_name FROM bindings WHERE file_id=?1 AND name=?2
                 AND kind IN ('package_workspace','package_link') LIMIT 2",
            )?;
            let mut rows = declarations.query(params![id, name])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let link: Option<String> = row.get(1)?;
            if rows.next()?.is_some() {
                return Ok(None);
            }
            if let Some(link) = link {
                let Some(base) = normalize(directory, &link) else {
                    return Ok(None);
                };
                let Some(package)=c.cached_row(
                    "SELECT id FROM files WHERE path=?1 AND status='auxiliary'
                      AND EXISTS(SELECT 1 FROM bindings WHERE file_id=files.id AND kind='package_manifest')",
                    [path_bytes(&base.join("package.json"))],|r|r.get::<_,i64>(0)
                ).optional()? else{return Ok(None)};
                return config_entry(c, package, &base, &subpath);
            }
            consumer = true;
        }
        for manifest in ["pnpm-workspace.yaml", "pnpm-workspace.yml", "package.json"] {
            let Some(id)=c.cached_row(
                "SELECT id FROM files f WHERE path=?1 AND EXISTS(SELECT 1 FROM bindings WHERE file_id=f.id AND kind='workspace_root')",
                [path_bytes(&directory.join(manifest))],|r|r.get::<_,i64>(0)).optional()? else{continue};
            if !consumer {
                return Ok(None);
            }
            let mut packages=c.cached_prepare("SELECT id,path FROM files f WHERE declared_module=?1 AND status='auxiliary' AND EXISTS(SELECT 1 FROM bindings b WHERE b.file_id=f.id AND kind='package_manifest') LIMIT 65")?;
            let mut rows = packages.query([name])?;
            let mut found = None;
            for _ in 0..64 {
                let Some(row) = rows.next()? else {
                    return Ok(found);
                };
                let package: i64 = row.get(0)?;
                let path = path_from_bytes(&row.get::<_, Vec<u8>>(1)?)?;
                let Some(base) = path.parent() else { continue };
                let Ok(relative) = base.strip_prefix(directory) else {
                    continue;
                };
                let mut globs = c.cached_prepare(
                    "SELECT name FROM bindings WHERE file_id=?1 AND kind='workspace_glob'",
                )?;
                let mut matched = false;
                for pattern in globs.query_map([id], |r| r.get::<_, String>(0))? {
                    let pattern = pattern?;
                    let (exclude, matcher) =
                        super::javascript::workspaces::workspace_pattern(&pattern)?;
                    if matcher.is_match(relative) {
                        matched = !exclude;
                        if exclude {
                            break;
                        }
                    }
                }
                if !matched {
                    continue;
                }
                if found.is_some() {
                    return Ok(None);
                }
                let Some(file) = config_entry(c, package, base, &subpath)? else {
                    return Ok(None);
                };
                found = Some(file);
            }
            return Ok(None);
        }
    }
    Ok(None)
}

fn config_entry(
    c: &Connection,
    package: i64,
    base: &Path,
    subpath: &str,
) -> Result<Option<PathBuf>> {
    if c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM bindings WHERE file_id=?1 AND kind='package_exports_marker')",
        [package],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    let entry = if subpath == "." {
        c.cached_row(
           "SELECT module_name FROM bindings WHERE file_id=?1 AND kind='package_entry' AND name='tsconfig' LIMIT 1",
           [package],|row|row.get::<_,String>(0)
        ).optional()?.unwrap_or_else(||"tsconfig.json".into())
    } else {
        subpath.to_owned()
    };
    Ok(normalize(base, &entry).filter(|p| p.starts_with(base)))
}
