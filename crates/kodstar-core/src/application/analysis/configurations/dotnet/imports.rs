// Purpose: 정적 MSBuild import가 Compile 소속을 바꿀 수 있는지 확인한다.
// Pattern: Bounded Graph Traversal.
// Usage: 각 프로젝트의 직접 import와 가장 가까운 Directory.Build 파일에만 적용한다.
// Related: crates/kodstar-core/src/infrastructure/formats/dotnet.rs, crates/kodstar-core/src/application/analysis/configurations/dotnet/mod.rs.

use crate::application::analysis::resolve::indexed_paths::normalize;
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::cache::paths::{path_bytes, path_from_bytes};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;

pub(super) fn customized(
    c: &Connection,
    project: i64,
    directory: &Path,
    cancel: &Cancellation,
) -> Result<bool> {
    let mut pending = vec![project];
    for name in ["Directory.Build.props", "Directory.Build.targets"] {
        for ancestor in directory.ancestors() {
            if let Some(id) = c
                .query_row(
                    "SELECT id FROM files WHERE path=?1",
                    [path_bytes(&ancestor.join(name))],
                    |r| r.get(0),
                )
                .optional()?
            {
                pending.push(id);
                break;
            }
        }
    }
    let raw: Vec<u8> = c.query_row("SELECT path FROM files WHERE id=?1", [project], |r| {
        r.get(0)
    })?;
    let path = path_from_bytes(&raw)?;
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return Ok(true);
    };
    // Imports are evaluated only from the indexed snapshot. Neither MSBuild
    // execution nor an unrelated host file can prove a compile set complete.
    let mut visits = 0;
    while let Some(file) = pending.pop() {
        cancel.check()?;
        visits += 1;
        if visits > 128 {
            return Ok(true);
        }
        let (path, status): (Vec<u8>, String) =
            c.query_row("SELECT path,status FROM files WHERE id=?1", [file], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        let path = path_from_bytes(&path)?;
        if !matches!(status.as_str(), "analyzed" | "auxiliary") {
            return Ok(true);
        }
        let here = path.parent().unwrap_or(Path::new(""));
        let mut q = c.prepare_cached(
            "SELECT kind,name,module_name FROM bindings WHERE file_id=?1 AND kind GLOB 'dotnet_*'",
        )?;
        let mut rows = q.query([file])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            if kind != "dotnet_import" {
                // Properties such as Version and Nullable have no bearing on Compile.
                if file != project && kind != "dotnet_reference" {
                    return Ok(true);
                }
                continue;
            }
            let optional: String = row.get(1)?;
            let Some(raw) = row.get::<_, Option<String>>(2)? else {
                return Ok(true);
            };
            let raw = raw
                .replace('\\', "/")
                .replace("$(MSBuildProjectName)", stem);
            let (parent, name) = if let Some(name) = raw.strip_prefix("$(MSBuildProjectDirectory)/")
            {
                (directory, name)
            } else {
                (
                    here,
                    raw.strip_prefix("$(MSBuildThisFileDirectory)")
                        .unwrap_or(&raw),
                )
            };
            if name.contains(['$', '@', '%', '*', '?', ';']) || name.is_empty() {
                return Ok(true);
            }
            let Some(target) = normalize(parent, name) else {
                return Ok(true);
            };
            if !matches!(
                target.extension().and_then(|s| s.to_str()),
                Some("props" | "targets")
            ) {
                return Ok(true);
            }
            match c
                .query_row(
                    "SELECT id FROM files WHERE path=?1",
                    [path_bytes(&target)],
                    |r| r.get(0),
                )
                .optional()?
            {
                Some(id) if pending.len() < 128 => pending.push(id),
                None if optional == "exists" => {}
                _ => return Ok(true),
            }
        }
    }
    Ok(false)
}
