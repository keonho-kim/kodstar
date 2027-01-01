// Purpose: 직접 포함 경로와 검색 경로 추정을 분리하고 확정된 헤더 관계를 저장한다.
// Pattern: Conservative Lookup.
// Usage: C/C++ 선언 병합과 일반 이름 해석에 앞서 같은 세대에서 준비한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/imports.rs.

use super::Connection;
use crate::application::analysis::resolve::{FileContext, Lookup, indexed_paths::normalize};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::cache::paths::path_from_bytes;
use rusqlite::{OptionalExtension, params};
use std::path::Path;

pub(super) const UNVERIFIED: &str = "include search path inferred without compiler evidence";

pub(super) fn prepare(c: &Connection, cancel: &Cancellation) -> Result<()> {
    c.execute_batch(
        "DELETE FROM cxx_includes; DELETE FROM cxx_paths; DELETE FROM cxx_roots; DELETE FROM cxx_inline_owners;
        DELETE FROM cxx_include_facts; DELETE FROM cxx_include_conditions;
        INSERT OR IGNORE INTO cxx_include_facts
        SELECT f.file_id,f.start_byte,f.condition IS NOT NULL AND NOT EXISTS(
            SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=f.condition
            WHERE g.file=f.file_id AND g.type_name=a.value)
        FROM facts_rows f WHERE f.relation=(SELECT id FROM atoms WHERE value='includes');",
    )?;
    let cmake = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='cmake_include')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    let mut statement = c.cached_prepare(
        "SELECT b.file_id,f.path,m.value,b.scope_id,b.module_name,
            coalesce(max(u.conditional),1),
            b.start_byte,count(*),min(b.id)
        FROM bindings_rows b
        JOIN files_rows f ON f.id=b.file_id
        JOIN atoms m ON m.id=b.module_name
        LEFT JOIN cxx_include_facts u ON u.file=b.file_id AND u.start=b.start_byte
        WHERE b.kind=(SELECT id FROM atoms WHERE value='include')
          AND f.language IN (SELECT id FROM atoms WHERE value IN ('c','cpp'))
        GROUP BY b.file_id,b.scope_id,b.module_name,b.start_byte",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let file: i64 = row.get(0)?;
        let path = path_from_bytes(row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?)?;
        let module = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
        let Some(raw) = module.strip_prefix("@include:") else {
            continue;
        };
        let scope: u32 = row.get(3)?;
        let key: i64 = row.get(4)?;
        let conditional: bool = row.get(5)?;
        let found = find(c, &path, raw, cmake, cancel)?;
        let target = found.map(|(id, _)| id);
        let inferred = found.is_some_and(|(_, inferred)| inferred);
        let site: i64 = row.get(6)?;
        c.cached_execute(
            "INSERT INTO cxx_include_conditions VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                file,
                scope,
                key,
                site,
                conditional,
                target,
                inferred,
                row.get::<_, i64>(8)?
            ],
        )?;
        let Some(target) = target else { continue };
        let exact = !inferred && !conditional;
        if exact {
            c.cached_execute(
                "INSERT OR IGNORE INTO cxx_includes VALUES(?1,?2)",
                [file, target],
            )?;
        }
        if inline(Path::new(raw.trim_matches(['<', '>']))) {
            // Record a possible enclosing header only if it is the unique
            // same-directory counterpart. Its prefix ends at this include.
            let included =
                c.cached_row("SELECT path FROM files_rows WHERE id=?1", [target], |r| {
                    r.get::<_, Vec<u8>>(0)
                })?;
            let included = path_from_bytes(&included)?;
            let sibling = included
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|s| s.rsplit_once("-inl."))
                .map(|(stem, extension)| included.with_file_name(format!("{stem}.{extension}")));
            let unique =
                scope == 0 && row.get::<_, usize>(7)? == 1 && sibling.as_ref() == Some(&path);
            c.cached_execute(
                "INSERT INTO cxx_inline_owners VALUES(?1,?2,?3,?4)
                 ON CONFLICT(file) DO UPDATE SET owner=NULL",
                params![target, unique.then_some(file), site, !exact],
            )?;
        }
    }
    c.cached_execute("DELETE FROM cxx_include_facts", [])?;
    Ok(())
}

fn indexed(c: &Connection, path: &Path) -> Result<Option<i64>> {
    Ok(c.cached_row(
        "SELECT id FROM files_rows WHERE path=?1
         AND language IN (SELECT id FROM atoms WHERE value IN ('c','cpp'))
         AND status=(SELECT id FROM atoms WHERE value='analyzed')",
        [path.as_os_str().as_encoded_bytes()],
        |r| r.get(0),
    )
    .optional()?)
}

fn find(
    c: &Connection,
    file: &Path,
    spelling: &str,
    cmake: bool,
    cancel: &Cancellation,
) -> Result<Option<(i64, bool)>> {
    let root = Path::new("");
    let angle = spelling.strip_prefix('<').and_then(|s| s.strip_suffix('>'));
    let parent = file.parent().unwrap_or(root);
    if angle.is_none()
        && let Some(path) = normalize(parent, spelling)
        && let Some(id) = indexed(c, &path)?
    {
        return Ok(Some((id, false)));
    }
    let Some(raw) = normalize(root, angle.unwrap_or(spelling)) else {
        return Ok(None);
    };
    // Search conventional roots up to the project boundary, not arbitrary
    // suffix matches in unrelated packages. Never choose between collisions.
    let mut found = indexed(c, &raw)?;
    // A vendored package can own <pkg/header.h> at pkg/include/pkg/header.h.
    // Require the exact leading component and retain collision detection.
    let package = angle.and_then(|_| {
        let mut parts = raw.iter();
        let first = parts.next()?;
        parts.next().map(|_| first)
    });
    for base in parent.ancestors() {
        cancel.check()?;
        if cmake {
            // The directory can declare multiple targets. A literal search
            // root supplies a candidate only, and every collision invalidates it.
            let mut hints=c.cached_prepare(
                "SELECT b.name,b.module_name FROM files_rows f CROSS JOIN bindings b ON b.file_id=f.id
                 WHERE f.path=?1 AND b.kind_id=(SELECT id FROM atoms WHERE value='cmake_include')
                 ORDER BY b.start_byte LIMIT 257")?;
            let mut rows =
                hints.query([base.join("CMakeLists.txt").as_os_str().as_encoded_bytes()])?;
            let mut project = None;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                count += 1;
                if count > 256 {
                    return Ok(None);
                }
                let anchor = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
                let dir = match anchor {
                    "root" => root,
                    "project" => {
                        if project.is_none() {
                            for ancestor in base.ancestors() {
                                if c.cached_row(
                                    "SELECT EXISTS(SELECT 1 FROM files_rows f JOIN bindings_rows b ON b.file_id=f.id
                                     WHERE f.path=?1 AND b.kind=(SELECT id FROM atoms WHERE value='cmake_project'))",
                                    [ancestor.join("CMakeLists.txt").as_os_str().as_encoded_bytes()],|r|r.get::<_,bool>(0))?{
                                    project=Some(ancestor);
                                    break;
                                }
                            }
                        }
                        let Some(directory) = project else { continue };
                        directory
                    }
                    _ => base,
                };
                let relative = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                if let Some(directory) = normalize(dir, relative)
                    && let Some(id) = indexed(c, &directory.join(&raw))?
                    && found.replace(id).is_some_and(|other| other != id)
                {
                    return Ok(None);
                }
            }
        }
        let roots = ["include", "src", "lib"]
            .into_iter()
            .map(|dir| base.join(dir));
        let package_root = package.map(|name| base.join(name).join("include"));
        for directory in roots.chain(package_root) {
            if let Some(id) = indexed(c, &directory.join(&raw))?
                && found.replace(id).is_some_and(|other| other != id)
            {
                return Ok(None);
            }
        }
    }
    if found.is_none() && crate::infrastructure::languages::is_header(&raw) {
        // A checked-in header template is a possible provider only when
        // no real header matched. Its edges must remain inferred.
        for base in [parent, root] {
            let Some(mut path) = normalize(base, angle.unwrap_or(spelling)) else {
                continue;
            };
            path.add_extension("in");
            if let Some(id) = indexed(c, &path)?
                && found.replace(id).is_some_and(|old| old != id)
            {
                return Ok(None);
            }
        }
    }
    Ok(found.map(|id| (id, true)))
}

pub(super) fn inline(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.ends_with("-inl"))
        && matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("h" | "hh" | "hxx" | "hpp")
        )
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn inline_call(
        &mut self,
        context: &FileContext,
        name: &str,
    ) -> Result<bool> {
        if self.relation != "calls"
            || self.fact.is_none()
            || self.receiver
            || self.origin_file != context.id
            || !crate::infrastructure::languages::is_header(&context.path)
        {
            return Ok(false);
        }
        if let Some(index) = &self.prepared.headers
            && index.excludes_function(self, name)?
        {
            return Ok(false);
        }
        if !inline(&context.path) {
            return self.consumer_call(context, name);
        }
        // This is lookup in the prefix of an enclosing header, not a reverse
        // include edge. Declarations after the include are invisible here.
        let selected: Option<i64> = self.connection.cached_row(
            "SELECT CASE WHEN count(*)=1 AND max(cond.effective)=''
                AND max(s.kind_value)=(SELECT id FROM atoms WHERE value='function')
                THEN min(s.id) END
             FROM cxx_inline_owners i CROSS JOIN symbols_rows s ON s.file_id=i.owner AND s.scope_id=0
             CROSS JOIN cxx_conditions cond ON cond.id=s.id
             WHERE i.file=?1 AND NOT i.uncertain AND s.end_byte<=i.position
               AND s.name_key=(SELECT id FROM atoms WHERE value=?2)
               AND NOT EXISTS(SELECT 1 FROM facts_rows u WHERE u.id=?3 AND u.condition IS NOT NULL
                    AND NOT EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=u.condition
                                   WHERE g.file=u.file_id AND g.type_name=a.value))",
            params![context.id, name, self.fact],
            |row| row.get(0),
        )?;
        let Some(target) = selected else {
            return Ok(false);
        };
        self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
            [target],
        )?;
        self.cxx_targets()?;
        self.rule = "inline_header_owner";
        Ok(true)
    }

    // Only declarations preceding the inclusion are in scope. If another
    // consumer binds a pointer, macro or a different target, do not present
    // any one implementation as a confirmed caller dependency.
    fn consumer_call(&mut self, context: &FileContext, name: &str) -> Result<bool> {
        let c = self.connection;
        if !c.cached_row(
            "SELECT EXISTS(SELECT 1 FROM symbols_rows s CROSS JOIN cxx_include_conditions i ON i.file=s.file_id
             WHERE s.name_key=(SELECT id FROM atoms WHERE value=?1) AND s.scope_id=0
             AND s.kind_value=(SELECT id FROM atoms WHERE value='function') AND i.target=?2 AND s.end_byte<=i.site)",
             params![name,context.id],|r|r.get::<_,bool>(0))?{return Ok(false)}
        let mut q = c.cached_prepare(
            "SELECT i.file, i.site, i.conditional OR i.inferred OR i.scope<>0
             FROM cxx_include_conditions i WHERE i.target=?1 LIMIT 65",
        )?;
        let mut rows = q.query([context.id])?;
        let mut count = 0;
        let mut uncertain = false;
        let mut chosen = None;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > 64 {
                uncertain = true;
                break;
            }
            let file = row.get::<_, i64>(0)?;
            let site = row.get::<_, i64>(1)?;
            uncertain |= row.get::<_, bool>(2)?;
            let mut items = c.cached_prepare(
                "SELECT s.id,s.condition IS NOT NULL OR EXISTS(
                  SELECT 1 FROM bindings_rows b WHERE b.file_id=?1 AND b.scope_id=0
                    AND b.name_key=(SELECT id FROM atoms WHERE value='@native-macro:'||?3)
                    AND b.start_byte<?2)
                FROM symbols_rows s
                WHERE s.file_id=?1 AND s.scope_id=0 AND s.end_byte<=?2
                  AND s.name_key=(SELECT id FROM atoms WHERE value=?3)
                  AND s.kind_value=(SELECT id FROM atoms WHERE value='function') LIMIT 17",
            )?;
            let mut matches = items.query(params![file, site, name])?;
            let mut found = false;
            while let Some(item) = matches.next()? {
                let id = item.get::<_, i64>(0)?;
                uncertain |=
                    item.get::<_, bool>(1)? || found || chosen.is_some_and(|other| other != id);
                chosen = Some(id);
                found = true;
                c.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [id],
                )?;
            }
            uncertain |= !found;
        }
        if chosen.is_none() {
            return Ok(false);
        }
        self.rule = "header_consumer_prefix";
        if uncertain {
            self.candidate_only = true;
            self.reason = Some("header consumers do not establish one preceding declaration");
        }
        Ok(true)
    }
}
