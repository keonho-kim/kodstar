// Purpose: 같은 패키지와 선언 모듈에 속한 최상위 이름을 정수 키로 탐색한다.
// Pattern: Sorted Inverted Index.
// Usage: package_peers가 동일 세대에서만 사용하며 import 공개 규칙은 별도로 적용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/catalog.rs, crates/kodstar-core/src/application/analysis/resolve/namespaces.rs.

use super::super::FileContext;
use super::{Budget, Catalog, Module};
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;

type Key = (Module, u32, u32);

pub(super) struct Packages(Vec<(Key, u32)>);

impl Packages {
    pub(super) fn load(c: &rusqlite::Connection, budget: &mut Budget<'_>) -> Result<Option<Self>> {
        let entries=budget.read(c,
            "SELECT f.language,f.package,f.module,f.declared_module,s.name_key,s.id
             FROM files_rows f CROSS JOIN symbols_rows s ON s.file_id=f.id
             CROSS JOIN symbols_rows o ON o.id=s.owner_id
             WHERE f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin','go','swift'))
             AND o.kind_value IN (SELECT id FROM atoms WHERE value IN ('file','module'))",
            &[], |r|Ok((((r.get(0)?,r.get(1)?,r.get(2)?),r.get(3)?,r.get(4)?),r.get(5)?)))?;
        Ok(entries.map(|mut rows| {
            rows.sort_unstable();
            Self(rows)
        }))
    }
}

impl Catalog {
    pub(in super::super) fn package_peers(
        &self,
        c: &Sql<'_>,
        context: &FileContext,
        name: &str,
    ) -> Result<bool> {
        let find = |value: &str| self.term(|s| s.cmp(value));
        let Some(term) = find(name)? else {
            return Ok(false);
        };
        let (Some(language), Ok(package), Some(module), Some(declared)) = (
            find(context.language.as_str())?,
            u32::try_from(context.package_id),
            find(&context.module)?,
            find(&context.declared_namespace)?,
        ) else {
            return Ok(false);
        };
        let key = ((language, package, module), declared, term);
        let rows = &self.packages.0;
        let start = rows.partition_point(|&(k, _)| k < key);
        let mut added = false;
        for &(k, id) in &rows[start..] {
            if k != key {
                break;
            }
            added |= c.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [id],
            )? > 0;
        }
        Ok(added)
    }

    pub(in super::super) fn module_path(&self, id: i64) -> rusqlite::Result<Option<&str>> {
        let Ok(slot) = usize::try_from(id) else {
            return Ok(None);
        };
        let Some(&key) = self.qualified.get(slot).filter(|key| **key != 0) else {
            return Ok(None);
        };
        self.atoms.get(i64::from(key)).map(Some)
    }
}
