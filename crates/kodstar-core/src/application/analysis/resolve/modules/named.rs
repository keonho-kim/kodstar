// Purpose: 이름을 지정한 Java·Kotlin·Swift 모듈 조회에서 전체 파일 후보의 반복 생성을 피한다.
// Pattern: Indexed Lookup.
// Usage: module_targets가 해당 이름을 직접 조회하고 재수출과 특수 모듈은 기존 경로로 보낸다.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs, crates/kodstar-core/src/application/analysis/resolve/swift/mod.rs.

use super::Location;
use crate::application::analysis::resolve::{FileContext, Lookup, swift::Target};
use crate::domain::{diagnostics::Result, languages::Language};
use rusqlite::params;

pub(super) enum Named {
    Complete,
    Missing(Location),
    Generic,
}

impl Lookup<'_, '_> {
    pub(super) fn named_package(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
        depth: usize,
    ) -> Result<Named> {
        if !matches!(
            context.language,
            Language::Kotlin | Language::Java | Language::Swift
        ) || self.language != context.language
            || module.starts_with('@')
        {
            return Ok(Named::Generic);
        }
        let Some(name) = imported.filter(|n| *n != "*") else {
            if !self.jvm_lookup(context) {
                return Ok(Named::Generic);
            }
            let path = self.module_path(context, scope, module)?;
            let count = self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates
                 SELECT id FROM resolution_jvm_files
                 WHERE language=(SELECT id FROM atoms WHERE value=?1)
                   AND package=?2 AND module=(SELECT id FROM atoms WHERE value=?3)",
                params![context.language.as_str(), context.package_id, path],
            )?;
            if count == 0 && !self.package_exists(context, &path)? {
                return Ok(Named::Missing(Location::Unmapped));
            }
            self.dependency("module", &format!("{}:{module}", context.package), true)?;
            return Ok(Named::Complete);
        };
        let (head, tail) = name
            .split_once("::")
            .map_or((name, None), |(head, tail)| (head, Some(tail)));
        let key = context.language.lookup_key(head);
        let target = if context.language == Language::Swift {
            self.swift_target(context, module)?
        } else {
            Target::Unmapped
        };

        // These languages have file-owned module exports. A package can
        // exist even when the requested name is absent or private.
        let inserted = match target {
            Target::Blocked => return Ok(Named::Missing(Location::Project)),
            Target::Visible(manifest) => {
                let present: bool = self.connection.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM swift_membership m
                     CROSS JOIN files_rows f ON f.id=m.file_id
                     WHERE m.manifest=?1 AND m.target=?2
                       AND f.status=(SELECT id FROM atoms WHERE value='analyzed'))",
                    params![manifest, module],
                    |r| r.get(0),
                )?;
                if !present {
                    return Ok(Named::Missing(Location::Project));
                }
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates
                     SELECT s.id FROM symbols_rows s
                     CROSS JOIN symbols_rows o ON o.id=s.owner_id
                     CROSS JOIN swift_membership m ON m.file_id=s.file_id
                     CROSS JOIN files_rows f ON f.id=s.file_id
                     WHERE s.name_key=(SELECT id FROM atoms WHERE value=?1)
                       AND o.kind_value=(SELECT id FROM atoms WHERE value='file')
                       AND m.manifest=?2 AND m.target=?3
                       AND f.status=(SELECT id FROM atoms WHERE value='analyzed')
                       AND (s.exported=1 OR (f.package=?4 AND f.module=(SELECT id FROM atoms WHERE value=?5)))",
                    params![key,manifest,module,context.package_id,context.module],
                )?
            }
            Target::Unmapped => {
                let jvm = self.jvm_lookup(context);
                let known = if jvm {
                    self.jvm_import(context, module)?
                } else {
                    None
                };
                if known == Some(false) && depth + module.split('.').count() <= 32 {
                    self.jvm_external(context, module, name)?;
                    return Ok(Named::Complete);
                }
                let path = self.module_path(context, scope, module)?;
                if known != Some(true) && !self.package_exists(context, &path)? {
                    return Ok(Named::Missing(Location::Unmapped));
                }
                if jvm {
                    self.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_candidates
                         SELECT id FROM resolution_jvm WHERE language=(SELECT id FROM atoms WHERE value=?1)
                          AND package=?2 AND module=(SELECT id FROM atoms WHERE value=?3)
                          AND name=(SELECT id FROM atoms WHERE value=?4) AND importable",
                        params![context.language.as_str(), context.package_id, path, key],
                    )?
                } else {
                    self.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_candidates
                     SELECT s.id FROM symbols_rows s
                     CROSS JOIN symbols_rows o ON o.id=s.owner_id
                     CROSS JOIN files_rows f ON f.id=s.file_id
                     WHERE s.name_key=(SELECT id FROM atoms WHERE value=?1)
                       AND o.kind_value=(SELECT id FROM atoms WHERE value='file')
                       AND f.language=(SELECT id FROM atoms WHERE value=?2)
                       AND f.package=?3 AND f.module=(SELECT id FROM atoms WHERE value=?4)
                       AND f.status=(SELECT id FROM atoms WHERE value='analyzed')
                       AND (?2<>'swift' OR s.exported=1 OR ?4=?5)",
                        params![
                            key,
                            context.language.as_str(),
                            context.package_id,
                            path,
                            context.module
                        ],
                    )?
                }
            }
        };
        if inserted == 0 && self.prepared.module_exports {
            return Ok(Named::Generic);
        }
        self.dependency("module", &format!("{}:{module}", context.package), true)?;
        if inserted == 0 {
            self.rule = "explicit_module_export";
        } else if let Some(member) = tail {
            self.members(member)?;
        }
        Ok(Named::Complete)
    }
}
