// Purpose: JVM 별표 import의 이름과 모듈을 같은 세대의 정수 ID로 연결한다.
// Pattern: Inverted Index.
// Usage: Java와 Kotlin의 단순 wildcard 경로를 처리하고 특수 경로는 SQL로 위임한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/jvm.rs, crates/kodstar-core/src/application/analysis/resolve/catalog.rs.

use super::{Budget, Catalog, Module};
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::Connection;

struct Star {
    file: i64,
    scope: u32,
    path: Module,
    local: Option<bool>,
}

pub(super) struct Imports {
    paths: Vec<(Module, bool)>,
    stars: Vec<Star>,
    names: Vec<(Module, u32, u32)>,
}

impl Imports {
    pub(super) fn load(c: &Connection, budget: &mut Budget<'_>) -> Result<Option<Self>> {
        if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE name='resolution_jvm_imports')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let Some(paths) = budget.read(
            c,
            "SELECT language,package,raw,local FROM resolution_jvm_imports
             ORDER BY language,package,raw",
            &[],
            |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)),
        )?
        else {
            return Ok(None);
        };
        let Some(stars) = budget.read(
            c,
            "SELECT b.file,b.scope,f.language,f.package,b.raw,b.local
             FROM resolution_jvm_stars b CROSS JOIN files_rows f ON f.id=b.file
             ORDER BY b.file,b.scope,b.binding",
            &[],
            |r| {
                Ok(Star {
                    file: r.get(0)?,
                    scope: r.get(1)?,
                    path: (r.get(2)?, r.get(3)?, r.get(4)?),
                    local: r.get(5)?,
                })
            },
        )?
        else {
            return Ok(None);
        };
        let Some(names) = budget.read(
            c,
            "SELECT language,package,module,name,id FROM resolution_jvm
             WHERE importable ORDER BY language,package,module,name,id",
            &[],
            |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?, r.get(4)?)),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            paths,
            stars,
            names,
        }))
    }

    fn candidates(&self, path: Module, name: Option<u32>) -> &[(Module, u32, u32)] {
        let Some(name) = name else { return &[] };
        let key = (path, name);
        let first = self.names.partition_point(|&(p, n, _)| (p, n) < key);
        let rest = &self.names[first..];
        &rest[..rest.partition_point(|&(p, n, _)| (p, n) == key)]
    }
}
impl Catalog {
    pub(in super::super) fn jvm_path(
        &self,
        context: &FileContext,
        module: &str,
    ) -> Result<Option<Option<bool>>> {
        let Some(jvm) = &self.jvm else {
            return Ok(None);
        };
        let (Some(language), Ok(package), Some(raw)) = (
            self.term(|s| s.cmp(context.language.as_str()))?,
            u32::try_from(context.package_id),
            self.term(|s| s.cmp(module))?,
        ) else {
            return Ok(Some(None));
        };
        Ok(Some(
            jvm.paths
                .binary_search_by_key(&(language, package, raw), |e| e.0)
                .ok()
                .map(|i| jvm.paths[i].1),
        ))
    }

    pub(in super::super) fn jvm_stars(
        &self,
        lookup: &mut Lookup<'_, '_>,
        context: &FileContext,
        scope: u32,
        name: &str,
        depth: usize,
    ) -> Result<Option<bool>> {
        let Some(jvm) = &self.jvm else {
            return Ok(None);
        };
        let key = (context.id, scope);
        let first = jvm.stars.partition_point(|s| (s.file, s.scope) < key);
        let rest = &jvm.stars[first..];
        let stars = &rest[..rest.partition_point(|s| (s.file, s.scope) == key)];
        if stars.is_empty() {
            return Ok(Some(false));
        }
        // Validate the whole range before registering any misses or candidates.
        for star in stars {
            if star.local.is_none()
                || star.local == Some(false)
                    && depth + self.atoms.get(star.path.2.into())?.split('.').count() >= 32
            {
                return Ok(None);
            }
        }
        let spelling = context.language.lookup_key(name);
        let term = self.term(|s| s.cmp(&spelling))?;
        for star in stars {
            let module = self.atoms.get(star.path.2.into())?;
            if star.local == Some(false) {
                lookup.jvm_external(context, module, name)?;
                continue;
            }
            lookup.dependency("module", &format!("{}:{module}", context.package), true)?;
            let ids = jvm.candidates(star.path, term);
            if ids.is_empty() {
                lookup.rule = "explicit_module_export";
            }
            for &(_, _, id) in ids {
                lookup.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [id],
                )?;
            }
        }
        Ok(Some(true))
    }
}
