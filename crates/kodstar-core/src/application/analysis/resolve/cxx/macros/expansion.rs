// Purpose: 사용 지점의 헤더 가시성과 검증된 소스 스냅샷을 토큰 전개기에 연결한다.
// Pattern: Snapshot Adapter.
// Usage: 기존 구조 증거로 미확정인 호출만 쓰기 트랜잭션에서 보충한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs.

mod models;
use super::{directives::Index, memo::Memo};
use crate::{
    Cancellation, Language,
    application::workspace::SelectedProject,
    domain::diagnostics::{Error, Result},
    infrastructure::{
        cache::paths::path_from_bytes,
        index::cached::Sql,
        inventory::inputs::Reader,
        parse::cxx::preprocessor::{Definition, Environment, Shape, Verifier},
    },
};
use models::Context;
use rusqlite::{OptionalExtension, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

struct Sources<'a> {
    input: Reader<'a>,
    limit: usize,
    current: Option<(i64, Rc<Vec<u8>>)>,
    header: Option<(i64, Rc<Vec<u8>>)>,
    definitions: BTreeMap<i64, Option<Arc<Definition>>>,
    bytes: usize,
}

impl Sources<'_> {
    fn read(&mut self, c: &Sql<'_>, file: i64, cancel: &Cancellation) -> Result<Rc<Vec<u8>>> {
        let path: Vec<u8> =
            c.cached_row("SELECT path FROM files_rows WHERE id=?1", [file], |r| {
                r.get(0)
            })?;
        let entry = self.input.get(&path_from_bytes(&path)?)?;
        Ok(Rc::new(entry.read(self.limit, cancel)?))
    }
    fn source(&mut self, c: &Sql<'_>, file: i64, cancel: &Cancellation) -> Result<Rc<Vec<u8>>> {
        if let Some((id, source)) = &self.current
            && *id == file
        {
            return Ok(source.clone());
        }
        self.current = None;
        let source = self.read(c, file, cancel)?;
        self.current = Some((file, source.clone()));
        Ok(source)
    }

    fn definition(
        &mut self,
        c: &Sql<'_>,
        target: i64,
        name: &str,
        cancel: &Cancellation,
    ) -> Result<Option<Arc<Definition>>> {
        if let Some(def) = self.definitions.get(&target) {
            return Ok(def.clone());
        }
        let (file, start, end): (i64, usize, usize) = c.cached_row(
            "SELECT file_id,start_byte,end_byte FROM symbols_rows WHERE id=?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let source = if let Some((_, bytes)) = self
            .current
            .iter()
            .chain(self.header.iter())
            .find(|(id, _)| *id == file)
        {
            bytes.clone()
        } else {
            self.header = None;
            let bytes = self.read(c, file, cancel)?;
            self.header = Some((file, bytes.clone()));
            bytes
        };
        let def = source
            .get(start..end)
            .and_then(|raw| Definition::read(raw, name))
            .map(Arc::new);
        let bytes = def.as_ref().map_or(0, |d| d.bytes()) + 128;
        if self.bytes + bytes > self.limit.min(2 << 20) {
            self.definitions.clear();
            self.bytes = 0;
        }
        if bytes <= self.limit.min(2 << 20) {
            self.definitions.insert(target, def.clone());
            self.bytes += bytes;
        }
        Ok(def)
    }
}

struct Site<'a, 'conn, 'view> {
    c: &'a Sql<'conn>,
    index: Option<&'a Index>,
    sources: &'a mut Sources<'view>,
    cancel: &'a Cancellation,
    memo: &'a mut Memo,
    keys: &'a mut BTreeMap<String, Option<i64>>,
    file: i64,
    position: usize,
    root: i64,
    fact: i64,
    header: bool,
    nested: BTreeSet<i64>,
    conditional: bool,
}

impl Environment for Site<'_, '_, '_> {
    fn lookup(&mut self, name: &str, invoked: bool) -> Result<Option<Vec<Arc<Definition>>>> {
        self.conditional |= matches!(name, "__LINE__" | "__COUNTER__" | "__FILE__");
        if name.len() > 256 {
            return Ok(None);
        }
        let key = if let Some(key) = self.keys.get(name) {
            *key
        } else {
            let key = self
                .c
                .cached_row(
                    "SELECT id FROM atoms WHERE value='@native-macro:'||?1",
                    [name],
                    |r| r.get(0),
                )
                .optional()?;
            if self.keys.len() >= 1024 {
                self.keys.clear();
            }
            self.keys.insert(name.to_owned(), key);
            key
        };
        let Some(key) = key else {
            return Ok(Some(Vec::new()));
        };
        let mut active = self.memo.visible(
            self.c,
            self.index,
            self.file,
            key,
            self.position,
            Some(self.cancel),
        )?;
        if active.may_be_undefined
            && !active.incomplete
            && active.targets.len() <= 16
            && key != self.root
            && matches!(
                name,
                "double" | "float" | "int" | "long" | "short" | "char" | "inline"
            )
        {
            for target in &active.targets {
                let Some(def) = self
                    .sources
                    .definition(self.c, target.id, name, self.cancel)?
                else {
                    return Ok(None);
                };
                if !def.type_alias() {
                    return Ok(None);
                }
            }
            self.conditional = true;
            return Ok(Some(Vec::new()));
        }
        if active.incomplete || active.may_be_undefined || active.targets.len() > 16 {
            return Ok(None);
        }
        let mut inherited = false;
        if self.header
            && active.targets.is_empty()
            && !active.shadows_includer
            && let Some(prefix) =
                super::visibility::inherited(self.c, self.index, self.file, key, self.cancel, true)?
        {
            active = prefix;
            inherited = true;
        }
        self.conditional |= active.conditional || active.targets.len() > 1;
        let mut alternatives = Vec::new();
        if let Some(last) = active.replacement_after_reset {
            active.targets.retain(|target| *target == last);
        }
        for target in active.targets {
            if !target.object_like && !invoked {
                continue;
            }
            let Some(def) = self
                .sources
                .definition(self.c, target.id, name, self.cancel)?
            else {
                return Ok(None);
            };
            if key != self.root || inherited {
                if self.nested.len() >= 128 {
                    return Ok(None);
                }
                self.nested.insert(target.id);
            }
            if !alternatives.contains(&def) {
                alternatives.push(def)
            }
        }
        if key == self.root && alternatives.is_empty() {
            return Ok(None);
        }
        Ok(Some(alternatives))
    }
}

pub(super) fn resolve(
    c: &Sql<'_>,
    index: Option<&Index>,
    selected: &SelectedProject,
    cancel: &Cancellation,
) -> Result<()> {
    c.cached_execute("DELETE FROM macro_expansions", [])?;
    if !c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM bindings_rows b
       WHERE kind=(SELECT id FROM atoms WHERE value='native_macro_context')
       AND NOT EXISTS(SELECT 1 FROM macro_headers h WHERE h.binding=b.id))",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let snapshot = selected
        .snapshot
        .as_ref()
        .ok_or_else(|| Error::operation("macro resolution requires the captured inventory"))?;
    let view = Rc::new(snapshot.open(cancel)?);
    let mut sources = Sources {
        input: Reader::new(&view)?,
        limit: selected.settings.max_file_bytes,
        current: None,
        header: None,
        definitions: BTreeMap::new(),
        bytes: 0,
    };
    let mut context = Context::default();
    let mut verifier = Verifier::new(selected.settings.fact_batch_bytes);
    let mut memo = Memo::default();
    let mut keys = BTreeMap::new();
    // The affected declaration may start before the macro. Match the actual
    // reference position to avoid applying a later #define to an earlier use.
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS macro_inputs(
        file INTEGER,key INTEGER,site INTEGER,fact INTEGER,PRIMARY KEY(file,key,site,fact)) WITHOUT ROWID;
        DELETE FROM macro_inputs;
        INSERT INTO macro_inputs SELECT file_id,expression,start_byte,id FROM facts_rows
          WHERE relation=(SELECT id FROM atoms WHERE value='references') AND
             expression IN (SELECT id FROM atoms WHERE value GLOB '@native-macro:*');")?;
    let mut query = c.cached_prepare(
        "SELECT b.id,b.file_id,a.id,substr(a.value,15),r.value,i.site,i.fact,l.value,f.path
         FROM native_contexts b CROSS JOIN atoms a ON a.id=b.spelling
         CROSS JOIN files_rows f ON f.id=b.file_id CROSS JOIN atoms l ON l.id=f.language
         LEFT JOIN atoms r ON b.imported_name=r.id
         CROSS JOIN macro_inputs i ON i.file=b.file_id AND i.key=a.id AND i.site=b.site
         WHERE NOT EXISTS(SELECT 1 FROM macro_headers h WHERE h.binding=b.id)
         ORDER BY b.file_id,b.site,b.id,i.fact",
    )?;
    let mut open = None;
    let mut array = None::<(i64, i64, Vec<i64>)>;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let (binding, file, key, position, fact): (i64, i64, i64, usize, i64) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(5)?,
            row.get(6)?,
        );
        let name = row.get_ref(3)?.as_str().map_err(rusqlite::Error::from)?;
        let role = row
            .get_ref(4)?
            .as_str_or_null()
            .map_err(rusqlite::Error::from)?
            .unwrap_or("decorator");
        let language = match row.get_ref(7)?.as_str().map_err(rusqlite::Error::from)? {
            "c" => Language::C,
            "cpp" => Language::Cpp,
            _ => continue,
        };
        let source = sources.source(c, file, cancel)?;
        let Some(input) = source
            .get(position..)
            .filter(|s| s.starts_with(name.as_bytes()))
        else {
            continue;
        };
        let mut site = Site {
            c,
            index,
            sources: &mut sources,
            cancel,
            memo: &mut memo,
            keys: &mut keys,
            file,
            position,
            root: key,
            fact,
            header: crate::infrastructure::languages::is_header(&path_from_bytes(
                row.get_ref(8)?.as_blob().map_err(rusqlite::Error::from)?,
            )?),
            nested: BTreeSet::new(),
            conditional: false,
        };
        let verified = verifier.verify(language, role, input, name, &mut site, cancel)?;
        if verified.is_none() && role == "member-specifier" && site.declaration_role(name)? {
            c.cached_execute(
                "INSERT OR IGNORE INTO macro_headers VALUES(?1,1)",
                [binding],
            )?;
            continue;
        }
        let closing = context.closing.remove(&(file, position));
        if verified.is_none() && (closing || site.modeled(&mut context, name, role, input)?) {
            let Some(effect) = crate::infrastructure::parse::cxx::preprocessor::effects::interpret(
                name, role, input, closing,
            ) else {
                continue;
            };
            site.effect(effect)?;
            c.cached_execute(
                "INSERT OR IGNORE INTO macro_headers VALUES(?1,1)",
                [binding],
            )?;
            continue;
        }
        if let Some(shape) = verified {
            // A replacement can depend on another definition even when
            // its closing boundary is missing. Keep such edges as candidates.
            let conditional = site.conditional || shape != Shape::Complete;
            for target in site.nested {
                c.cached_execute(
                    "INSERT INTO macro_expansions VALUES(?1,?2,?3,0)
                     ON CONFLICT(fact,target) DO UPDATE SET conditional=max(conditional,excluded.conditional)",
                    params![fact, target,conditional],
                )?;
            }
            match shape {
                Shape::ArrayStart => {
                    array = Some((file, fact, vec![binding]));
                    continue;
                }
                Shape::ArrayItem => {
                    if let Some((owner, _, entries)) = &mut array
                        && *owner == file
                        && entries.len() < 4096
                    {
                        entries.push(binding)
                    } else {
                        array = None;
                    }
                    continue;
                }
                Shape::ArrayEnd => {
                    let Some((owner, first, entries)) = array.take() else {
                        continue;
                    };
                    if owner != file || !same_condition(c, first, fact)? {
                        continue;
                    }
                    for entry in entries {
                        cancel.check()?;
                        c.cached_execute(
                            "INSERT OR IGNORE INTO macro_headers VALUES(?1,1)",
                            [entry],
                        )?;
                    }
                }
                Shape::Open { names, depth } => {
                    // Only pair boundaries in the same file and reachability
                    // condition. Unmatched openings retain their diagnostic.
                    open = Some((file, binding, fact, position, depth, names));
                    continue;
                }
                Shape::Close(depth) => {
                    let Some((owner, begin, first_fact, first, n, names)) = open.take() else {
                        continue;
                    };
                    if owner != file
                        || first >= position
                        || n != depth
                        || !same_condition(c, first_fact, fact)?
                    {
                        continue;
                    }
                    for digest in names {
                        c.cached_execute(
                            "INSERT OR IGNORE INTO cpp_namespace_spans VALUES(?1,?2,?3,?4)",
                            params![file, first, position, digest],
                        )?;
                    }
                    c.cached_execute("INSERT OR IGNORE INTO macro_headers VALUES(?1,1)", [begin])?;
                }
                Shape::Complete => {}
            }
            // Structural evidence never promotes a conditional call, changes
            // lexical ownership, or publishes a guessed generated symbol.
            c.cached_execute(
                "INSERT OR IGNORE INTO macro_headers VALUES(?1,1)",
                [binding],
            )?;
        }
    }
    drop(rows);
    drop(query);
    c.cached_execute("DELETE FROM macro_inputs", [])?;
    Ok(())
}

fn same_condition(c: &Sql<'_>, start: i64, end: i64) -> Result<bool> {
    Ok(c.cached_row(
        "SELECT a.condition IS b.condition FROM facts_rows a CROSS JOIN facts_rows b
        WHERE a.id=?1 AND b.id=?2",
        params![start, end],
        |r| r.get(0),
    )?)
}
