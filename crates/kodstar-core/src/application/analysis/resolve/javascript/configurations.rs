// Purpose: 인덱스에 있는 JS/TS 설정을 선택하고 누락된 상속의 근거를 구분한다.
// Pattern: Simple Module.
// Usage: 경로 해석이 현재 파일에 적용할 설정과 우선순위를 요청.
// Related: crates/kodstar-core/src/application/analysis/resolve/javascript/mod.rs, crates/kodstar-core/src/infrastructure/formats/auxiliary/configuration.rs.

use crate::application::analysis::resolve::{FileContext, Lookup, indexed_paths};
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::infrastructure::cache::paths::{path_bytes, path_from_bytes};
use rusqlite::{OptionalExtension, params};
use std::path::Path;

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn javascript_configuration(
        &self,
        context: &FileContext,
    ) -> Result<Option<i64>> {
        let cached: Option<Option<i64>> = self
            .connection
            .cached_row(
                "SELECT configuration FROM resolution_configuration_selection WHERE file_id=?1",
                [context.id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let selected = indexed_paths::nearest_configuration(
            self.connection,
            context.path.parent().unwrap_or_else(|| Path::new("")),
        )?;
        self.connection.cached_execute(
            "INSERT INTO resolution_configuration_selection VALUES(?1,?2)",
            params![context.id, selected],
        )?;
        Ok(selected)
    }

    pub(in crate::application::analysis::resolve) fn load_javascript_configuration(
        &self,
        root: i64,
        id: i64,
        depth: usize,
    ) -> Result<()> {
        if self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_configuration_seen VALUES(?1,?2)",
            params![root, id],
        )? == 0
        {
            return Ok(());
        }
        let skipped: bool = self.connection.cached_row(
            "SELECT status='skipped' FROM files WHERE id=?1",
            [id],
            |r| r.get(0),
        )?;
        if skipped {
            return Ok(());
        }
        if depth >= 32 {
            return Err(Error::new(
                ErrorKind::Limit,
                "configuration inheritance exceeds 32 levels",
            ));
        }
        // Child patterns win. Only the last declaration of a duplicate JSON key participates.
        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_path_patterns(root,pattern,configuration)
            SELECT ?1,b.name,?2 FROM bindings b WHERE b.file_id=?2 AND b.kind='path_alias'
            AND b.start_byte>(SELECT COALESCE(MAX(d.start_byte),-1) FROM bindings d WHERE d.file_id=b.file_id AND d.kind='path_alias_start' AND d.name=b.name)
            GROUP BY b.name ORDER BY MIN(b.start_byte)",params![root,id])?;
        let bytes: Vec<u8> =
            self.connection
                .cached_row("SELECT path FROM files WHERE id=?1", [id], |r| r.get(0))?;
        let path = path_from_bytes(&bytes)?;
        let mut links=self.connection.cached_prepare("SELECT name,module_name FROM bindings WHERE file_id=?1 AND kind='configuration_link' ORDER BY CASE name WHEN 'reference' THEN 0 ELSE 1 END,start_byte DESC,id DESC")?;
        let links = links.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for link in links {
            let (kind, raw) = link?;
            if let Some(target) = indexed_paths::configuration_file(
                self.connection,
                path.parent().unwrap_or_else(|| Path::new("")),
                &raw,
                &kind,
            )? {
                self.load_javascript_configuration(root, target, depth + 1)?;
            }
        }
        Ok(())
    }
}

impl Lookup<'_, '_> {
    // Manifest evidence establishes which dependency was requested, never the
    // compiler options inside a missing package. Match only the nearest owner.
    pub(super) fn declares_npm(&self, manifest: i64, name: &str) -> Result<bool> {
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM facts_rows WHERE file_id=?1
              AND expression=(SELECT id FROM atoms WHERE value='@package:npm:'||?2))",
            params![manifest, name],
            |r| r.get(0),
        )?)
    }

    fn nuxt_generator(
        &self,
        manifest: i64,
        dir: &Path,
        config: &Path,
        raw: &str,
    ) -> Result<Option<i64>> {
        let Some(target) = indexed_paths::normalize(config, raw) else {
            return Ok(None);
        };
        let Some(leaf) = target.file_name().and_then(|s| s.to_str()) else {
            return Ok(None);
        };
        if !matches!(
            leaf,
            "tsconfig.json" | "tsconfig.server.json" | "tsconfig.app.json" | "tsconfig.shared.json"
        ) || target.parent() != Some(dir.join(".nuxt").as_path())
            || !self.declares_npm(manifest, "nuxt")?
        {
            return Ok(None);
        }
        for ext in ["ts", "js", "mjs", "mts"] {
            let path = dir.join(format!("nuxt.config.{ext}"));
            let file = self
                .connection
                .cached_row(
                    "SELECT id FROM files WHERE path=?1 AND status='analyzed'",
                    [path_bytes(&path)],
                    |r| r.get(0),
                )
                .optional()?;
            if file.is_some() {
                return Ok(file);
            }
        }
        Ok(None)
    }

    pub(in crate::application::analysis::resolve) fn missing_base(
        &mut self,
        context: &FileContext,
        raw: &str,
    ) -> Result<()> {
        self.reason = Some("configuration is external, excluded or missing");
        let Some((manifest, dir)) = self.nearest_package(context)? else {
            return Ok(());
        };
        if raw.starts_with('.') {
            let parent = context.path.parent().unwrap_or(Path::new(""));
            if let Some(file) = self.nuxt_generator(manifest, &dir, parent, raw)? {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates SELECT id FROM symbols WHERE file_id=?1 AND kind='file'",[file])?;
                self.rule = "generated_configuration";
                self.candidate_only = true;
                self.reason = Some(
                    "Nuxt project configuration is indexed, generated compiler options are unavailable",
                );
            }
        } else if let Some((package, _)) = super::packages::package_name(raw)
            && raw.len() <= 192
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@/._-".contains(&b))
            && self.declares_npm(manifest, package)?
        {
            self.dependency("package", package, true)?;
            self.external_target(&format!("package:npm:{raw}"))?;
            self.rule = "configuration_package";
            self.candidate_only = true;
            self.reason = Some(
                "package declared by the nearest manifest, inherited compiler options unavailable",
            );
        }
        Ok(())
    }

    pub(super) fn partial_package_path(
        &mut self,
        context: &FileContext,
        root: i64,
        raw: &str,
        depth: usize,
    ) -> Result<bool> {
        let Some((manifest, dir)) = self.nearest_package(context)? else {
            return Ok(true);
        };
        if let Some((prefix, subpath)) = raw.split_once('/')
            && matches!(prefix, "~" | "~~" | "@" | "@@")
        {
            let mut bases=self.connection.cached_prepare(
               "SELECT f.path,b.module_name FROM bindings b JOIN files f ON f.id=b.file_id
                WHERE b.file_id=?1 AND b.kind='configuration_link' AND b.name='extends' AND b.module_name LIKE '%.nuxt/%'")?;
            let mut rows = bases.query([root])?;
            while let Some(row) = rows.next()? {
                let file = path_from_bytes(&row.get::<_, Vec<u8>>(0)?)?;
                let parent = file.parent().unwrap_or(Path::new(""));
                let base: String = row.get(1)?;
                if indexed_paths::configuration_file(self.connection, parent, &base, "extends")?
                    .is_some()
                    || self
                        .nuxt_generator(manifest, &dir, parent, &base)?
                        .is_none()
                {
                    continue;
                }
                let Some(path) = indexed_paths::normalize(&dir, subpath) else {
                    continue;
                };
                if !path.starts_with(&dir)
                    || subpath.split('/').any(|s| matches!(s, "" | "." | ".."))
                {
                    continue;
                }
                // A module also present in a generated or customized srcDir
                // can shadow this path. It must remain an explicit candidate.
                if self.indexed_path(&path, indexed_paths::PathKind::JavaScript, depth)? {
                    self.candidate_only = true;
                    self.reason =
                        Some("Nuxt root-relative match, generated path aliases unavailable");
                }
                break;
            }
        } else if let Some((name, _)) = super::packages::package_name(raw)
            && self.declares_npm(manifest, name)?
        {
            self.candidate_only = true;
            self.reason = Some("declared package can be shadowed by unindexed compiler options");
            return Ok(false);
        }
        Ok(true)
    }
}
