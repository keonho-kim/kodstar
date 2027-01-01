// Purpose: 한 분석 세대의 전처리 지시문을 소스 순서대로 한 번 읽어 공유한다.
// Pattern: Bounded Snapshot.
// Usage: 매크로 가시성 계산이 메모리 색인 또는 동일한 SQL 뷰에서 사건을 읽는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs, crates/kodstar-core/src/application/analysis/resolve/budget.rs.

use super::visibility::{Event, Target};
use crate::application::analysis::resolve::budget::Budget;
use crate::application::analysis::resolve::sets::Keys;
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::cached::Sql;
use rusqlite::{Connection, OptionalExtension, params};

// Zero identifies an include in the name column and an undef in the
// target column. All stored symbol, file and atom IDs are positive.
pub(in crate::application::analysis::resolve) const VIEW: &str = r#"
CREATE TEMP VIEW IF NOT EXISTS native_contexts AS
 SELECT b.id,b.file_id,b.start_byte,b.end_byte,b.imported_name,b.type_name,
    CASE WHEN m.value GLOB '@site:*' THEN b.type_name
         ELSE coalesce(b.module_name,b.type_name) END AS spelling,
    CASE WHEN m.value GLOB '@site:*' THEN b.start_byte+CAST(substr(m.value,7) AS INTEGER)
         ELSE b.start_byte END AS site,
    CASE WHEN m.value GLOB '@native-macro:*' THEN b.module_name END AS block_key
 FROM bindings_rows b LEFT JOIN atoms m ON m.id=b.module_name
 WHERE b.kind=(SELECT id FROM atoms WHERE value='native_macro_context');
CREATE TEMP VIEW IF NOT EXISTS cxx_directives AS
 SELECT b.file_id file,b.start_byte site,b.name_key key,coalesce(s.id,0) target,
   b.type_name IS NOT NULL AND NOT EXISTS(
       SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=b.type_name
       WHERE g.file=b.file_id AND g.type_name=a.value) conditional,
   CASE WHEN s.id IS NULL THEN b.name_key IN (SELECT guard_key FROM cxx_guards WHERE guard_key>0)
        ELSE (b.imported_name IS NOT NULL AND b.imported_name NOT IN
          (SELECT id FROM atoms WHERE value IN ('function-header','unnamed-constraint',
             'literal-type','member-specifier','linkage-specifier','format-attribute',
             'scope-open','scope-close','block-control'))) OR
          (b.module_name IS NULL AND b.kind IS (SELECT id FROM atoms WHERE value='native_macro_object')) END flag,
   b.kind IS (SELECT id FROM atoms WHERE value='native_macro_object') object_like,
   coalesce(b.imported_name=(SELECT id FROM atoms WHERE value='adjacent-redefinition'),0) paired
 FROM bindings_rows b LEFT JOIN symbols_rows s ON s.file_id=b.file_id AND s.local_id=b.target_local
 WHERE b.scope_id=0 AND b.kind IN (SELECT id FROM atoms WHERE value IN
        ('native_macro_definition','native_macro_object','native_macro_undef'))
 UNION ALL
 SELECT i.file,i.site,0,i.target,i.conditional OR i.inferred,coalesce(g.guard_key,0),0,0
 FROM cxx_include_conditions i LEFT JOIN cxx_guards g ON g.file=i.target
 WHERE i.target IS NOT NULL;
 CREATE TEMP VIEW IF NOT EXISTS cxx_macro_keys AS
    SELECT DISTINCT s.name_key name,k.id key FROM symbols_rows s
    JOIN atoms a ON a.id=s.name_key JOIN atoms k ON k.value='@native-macro:'||a.value
    WHERE s.kind_value=(SELECT id FROM atoms WHERE value='macro');"#;

struct Directive {
    file: i64,
    site: i64,
    key: i64,
    target: i64,
    conditional: bool,
    flag: i64,
    object_like: bool,
    paired: bool,
}
impl Directive {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            file: row.get(0)?,
            site: row.get(1)?,
            key: row.get(2)?,
            target: row.get(3)?,
            conditional: row.get(4)?,
            flag: row.get(5)?,
            object_like: row.get(6)?,
            paired: row.get(7)?,
        })
    }
    fn event(&self, depth: u8, inherited: bool) -> Event {
        let conditional = inherited || self.conditional;
        if self.key == 0 {
            Event::Include {
                file: self.target,
                guard: (self.flag != 0).then_some(self.flag),
                conditional,
                depth: depth + 1,
            }
        } else if self.target == 0 {
            Event::Undef {
                key: self.key,
                paired: self.paired,
                conditional,
            }
        } else {
            Event::Define {
                target: Target {
                    id: self.target,
                    object_like: self.object_like,
                },
                conditional,
                opaque: self.flag != 0,
            }
        }
    }
}

pub(in crate::application::analysis::resolve) struct Index {
    rows: Vec<Directive>,
    guards: Vec<(i64, i64)>,
    names: Keys,
    keys: Vec<i64>,
    sorted: Vec<i64>,
    arguments: Option<Vec<(i64, usize, usize)>>,
    pub(super) external: Vec<(i64, usize)>,
    pub(in crate::application::analysis::resolve) bytes: usize,
}
impl Index {
    // For nested calls the closest start need not have the largest end.
    // Use the prefix maximum to reject only impossible argument sites.
    pub(super) fn possible_argument(&self, file: i64, site: usize) -> bool {
        let Some(spans) = &self.arguments else {
            return true;
        };
        let n = spans.partition_point(|&(f, start, _)| (f, start) < (file, site));
        n > 0 && spans[n - 1].0 == file && spans[n - 1].2 >= site
    }

    pub(super) fn cutoff(&self, file: i64, position: i64) -> usize {
        self.rows
            .partition_point(|d| d.file < file || d.file == file && d.site >= position)
    }
    pub(super) fn key(&self, atom: i64) -> Option<i64> {
        self.names.index(atom).map(|i| self.keys[i])
    }

    pub(in crate::application::analysis::resolve) fn load(
        c: &Connection,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<Option<Self>> {
        let mut budget = Budget {
            remaining: limit,
            cancel,
        };
        let (first, last, count): (i64, i64, usize) = c.query_row(
            "SELECT coalesce(min(name),0),coalesce(max(name),0),count(*) FROM cxx_macro_keys",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let Some(mut names) = Keys::new(&mut budget, first, last, count, true) else {
            return Ok(None);
        };
        let Some(mut keys) = budget.vector(count) else {
            return Ok(None);
        };
        let mut q = c.prepare("SELECT name,key FROM cxx_macro_keys ORDER BY name")?;
        let mut entries = q.query([])?;
        while let Some(row) = entries.next()? {
            cancel.check()?;
            names.push(row.get(0)?, keys.len());
            keys.push(row.get(1)?);
        }
        let Some(guards) = budget.read(
            c,
            "SELECT file,guard_key FROM cxx_guards WHERE guard_key IS NOT NULL ORDER BY file",
            &[],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        else {
            return Ok(None);
        };
        let Some(rows) = budget.read(
            c,
            "SELECT * FROM cxx_directives ORDER BY file,site DESC",
            &[],
            Directive::read,
        )?
        else {
            return Ok(None);
        };
        // An external header may be the only source of a spelling. Keep
        // names that occur solely in an #undef so they still mask its contract.
        let count = rows.iter().filter(|d| d.key != 0).count();
        let Some(mut sorted) = budget.vector(count) else {
            return Ok(None);
        };
        sorted.extend(rows.iter().filter_map(|d| (d.key != 0).then_some(d.key)));
        sorted.sort_unstable();
        sorted.dedup();
        let Some(external) = budget.read(
            c,
            "SELECT file,site FROM macro_sites WHERE external=1 ORDER BY file,site",
            &[],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        else {
            return Ok(None);
        };
        let mut optional = Budget {
            remaining: budget.remaining.min(1 << 20),
            cancel,
        };
        let arguments = optional.read(
            c,
            "SELECT file,site,max(last) OVER (PARTITION BY file ORDER BY site)
             FROM macro_sites ORDER BY file,site",
            &[],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if arguments.is_some() {
            budget.remaining -= budget.remaining.min(1 << 20) - optional.remaining;
        }
        Ok(Some(Self {
            arguments,
            external,
            rows,
            guards,
            names,
            keys,
            sorted,
            bytes: limit - budget.remaining,
        }))
    }
}

pub(super) struct Stream<'a, 'db> {
    index: Option<&'a Index>,
    db: &'a Sql<'db>,
    key: i64,
}
impl<'a, 'db> Stream<'a, 'db> {
    pub(super) fn new(
        db: &'a Sql<'db>,
        index: Option<&'a Index>,
        key: i64,
    ) -> Result<Option<Self>> {
        let present = if let Some(data) = index {
            data.sorted.binary_search(&key).is_ok()
        } else {
            db.cached_row("SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE name_key=?1
             AND kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_definition','native_macro_object','native_macro_undef')))",[key],|r|r.get(0))?
        };
        Ok(present.then_some(Self { index, db, key }))
    }
    pub(super) fn guard(&self, file: i64) -> Result<Option<i64>> {
        if let Some(data) = self.index {
            return Ok(data
                .guards
                .binary_search_by_key(&file, |x| x.0)
                .ok()
                .map(|i| data.guards[i].1));
        }
        Ok(self
            .db
            .cached_row(
                "SELECT guard_key FROM cxx_guards WHERE file=?1",
                [file],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }
    pub(super) fn visit(
        &self,
        file: i64,
        before: i64,
        depth: u8,
        conditional: bool,
        mut push: impl FnMut(Event) -> bool,
        cancel: Option<&Cancellation>,
    ) -> Result<bool> {
        if let Some(data) = self.index {
            let begin = data.cutoff(file, before);
            for (i, d) in data.rows[begin..]
                .iter()
                .take_while(|d| d.file == file)
                .enumerate()
            {
                if i.is_multiple_of(256)
                    && let Some(token) = cancel
                {
                    token.check()?
                }
                // A reset of another guard can reopen a previously visited header.
                if (d.key == 0 || d.key == self.key || d.target == 0 && d.flag != 0)
                    && !push(d.event(depth, conditional))
                {
                    return Ok(false);
                }
            }
        } else {
            let mut query = self.db.cached_prepare(
                "SELECT * FROM cxx_directives WHERE file=?1 AND site<?2
                AND (key=0 OR key=?3 OR (target=0 AND flag<>0)) ORDER BY site DESC LIMIT 2049",
            )?;
            let mut rows = query.query(params![file, before, self.key])?;
            while let Some(row) = rows.next()? {
                if let Some(token) = cancel {
                    token.check()?
                }
                if !push(Directive::read(row)?.event(depth, conditional)) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
