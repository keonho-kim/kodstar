// Purpose: 정적 SwiftPM target의 명시 dependency로 로컬 module import 제한.
// Pattern: Simple Module.
// Usage: 명시된 이름 조회와 전체 모듈 조회가 동일한 조건부 접근 판정을 사용.
// Related: crates/kodstar-core/src/application/analysis/configurations/swift.rs, crates/kodstar-core/src/application/analysis/resolve/modules/named.rs.

pub(super) mod properties;

use crate::application::analysis::resolve::modules::Location;
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::{OptionalExtension, params};

pub(super) enum Target {
    Unmapped,
    Blocked,
    Visible(i64),
}

pub(super) fn reset(c: &crate::infrastructure::index::cached::Sql<'_>) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_swift_access(
            file INTEGER,module INTEGER,manifest INTEGER,direct INTEGER,conditional INTEGER,
            PRIMARY KEY(file,module)) WITHOUT ROWID;
         DELETE FROM resolution_swift_access;",
    )?;
    Ok(())
}

struct Access {
    manifest: Option<i64>,
    direct: bool,
    conditional: bool,
}

impl Lookup<'_, '_> {
    // Cache the manifest decision, never the state of a caller's candidate set.
    pub(super) fn swift_target(&mut self, context: &FileContext, module: &str) -> Result<Target> {
        let cached = self
            .connection
            .cached_row(
                "SELECT manifest,direct,conditional FROM resolution_swift_access
             WHERE file=?1 AND module=(SELECT id FROM atoms WHERE value=?2)",
                params![context.id, module],
                |r| {
                    Ok(Access {
                        manifest: r.get(0)?,
                        direct: r.get(1)?,
                        conditional: r.get(2)?,
                    })
                },
            )
            .optional()?;
        let access = match cached {
            Some(access) => access,
            None => {
                let access = self.swift_access(context, module)?;
                self.connection.cached_execute(
                    "INSERT INTO resolution_swift_access
                     SELECT ?1,id,?3,?4,?5 FROM atoms WHERE value=?2",
                    params![
                        context.id,
                        module,
                        access.manifest,
                        access.direct,
                        access.conditional
                    ],
                )?;
                access
            }
        };
        let Some(manifest) = access.manifest else {
            return Ok(Target::Unmapped);
        };
        if !access.direct && !access.conditional {
            self.reason = Some("Swift module is not a declared target dependency");
            return Ok(Target::Blocked);
        }
        if !access.direct {
            self.candidate_only = true;
            self.reason = Some("Swift target dependency has an unevaluated platform condition");
        }
        Ok(Target::Visible(manifest))
    }

    fn swift_access(&self, context: &FileContext, module: &str) -> Result<Access> {
        let (manifest, target): (Option<i64>, Option<String>) = self.connection.cached_row(
            "SELECT manifest,target FROM swift_membership WHERE file_id=?1",
            [context.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let Some(manifest) = manifest else {
            return Ok(Access {
                manifest: None,
                direct: false,
                conditional: false,
            });
        };
        // An invalid/dynamic declaration still names a local target. Do not
        // infer visibility from only the subset accepted into swift_targets.
        let known: bool = self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE file_id=?1
                AND kind=(SELECT id FROM atoms WHERE value='swift_target')
                AND name=(SELECT id FROM atoms WHERE value=?2))",
            params![manifest, module],
            |r| r.get(0),
        )?;
        if !known {
            return Ok(Access {
                manifest: None,
                direct: false,
                conditional: false,
            });
        }
        if target.as_deref() == Some(module) {
            return Ok(Access {
                manifest: Some(manifest),
                direct: true,
                conditional: false,
            });
        }
        let (direct, conditional): (bool, bool) = self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE file_id=?1
                AND name=(SELECT id FROM atoms WHERE value=?2)
                AND module_name=(SELECT id FROM atoms WHERE value=?3)
                AND kind=(SELECT id FROM atoms WHERE value='swift_target_dependency')),
             EXISTS(SELECT 1 FROM bindings_rows WHERE file_id=?1
                AND name=(SELECT id FROM atoms WHERE value=?2)
                AND module_name=(SELECT id FROM atoms WHERE value=?3)
                AND kind=(SELECT id FROM atoms WHERE value='swift_target_dependency_conditional'))",
            params![manifest, target, module],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Access {
            manifest: Some(manifest),
            direct,
            conditional,
        })
    }

    pub(super) fn swift_modules(
        &mut self,
        context: &FileContext,
        module: &str,
        depth: usize,
    ) -> Result<Location> {
        match self.swift_target(context, module)? {
            Target::Unmapped => return Ok(Location::Unmapped),
            Target::Blocked => {}
            Target::Visible(manifest) => {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_modules
                     SELECT ?3,m.file_id FROM swift_membership m CROSS JOIN files_rows f ON f.id=m.file_id
                     WHERE m.manifest=?1 AND m.target=?2
                       AND f.status=(SELECT id FROM atoms WHERE value='analyzed')",
                    params![manifest,module,depth],
                )?;
            }
        }
        Ok(Location::Project)
    }
}
