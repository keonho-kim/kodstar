// Purpose: 관측된 include 범위에 없는 문장 매크로의 불완전한 구문 문맥 진단.
// Pattern: Evidence Guard.
// Usage: resolver 준비 후 미확인 매크로를 파일별 부분 분석으로 기록.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/mod.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

pub(super) fn validate(
    c: &Sql<'_>,
    index: Option<&super::directives::Index>,
    selected: &crate::application::workspace::SelectedProject,
    cancel: &Cancellation,
) -> Result<()> {
    c.cached_execute(
        "DELETE FROM diagnostics WHERE code IN ('source_macro_incomplete','source_external_macro')",
        [],
    )?;
    if c.cached_row("SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='native_excluded_guard'))",[],|r|r.get::<_,bool>(0))?{
        numeric_guards(c,index,selected,cancel)?;
    }
    let present: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms a CROSS JOIN bindings_rows b ON b.kind=a.id
                 WHERE a.value IN ('native_macro_requirement','native_type_requirement','native_pointer_requirement'))",
        [],
        |row| row.get(0),
    )?;
    if !present {
        return Ok(());
    }
    let mut requirements = c.cached_prepare(
        "SELECT file_id,name_key_id,name,start_byte,kind FROM bindings
         WHERE kind IN ('native_macro_requirement','native_type_requirement','native_pointer_requirement') ORDER BY file_id,name_key_id,start_byte",
    )?;
    let mut rows = requirements.query([])?;
    let mut reported = None;
    let mut confirmed = None;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let file: i64 = row.get(0)?;
        let name: i64 = row.get(1)?;
        // External operands have a diagnostic per site, including after
        // an earlier unresolved occurrence of the same name.
        let site: usize = row.get(3)?;
        if super::sites::external(c, index, file, site)? {
            let spelling: String = row.get(2)?;
            let name = spelling.trim_start_matches("@native-macro:");
            let message = format!(
                "{name} takes a pointer type argument. A matching system header is not indexed, so expansion remains unverified"
            );
            c.cached_execute(
                "INSERT INTO diagnostics(file_id,code,message,line)
                 VALUES(?1,'source_external_macro',?2,
                   (SELECT min(line) FROM facts_rows WHERE file_id=?1 AND start_byte=?3))",
                params![file, message, site],
            )?;
            continue;
        }
        // Suppress only repeated failures for this spelling and file.
        if reported == Some((file, name)) {
            continue;
        }
        let typed =
            row.get_ref(4)?.as_str().map_err(rusqlite::Error::from)? != "native_macro_requirement";
        // Repeated calls can share a proof only inside the same directive interval.
        let window = index.map(|i| (file, name, typed, i.cutoff(file, site as i64)));
        if window.is_some() && window == confirmed {
            continue;
        }
        let visible = super::visibility::visible(c, index, file, name, site, Some(cancel))?;
        // Conditional branches may supply different function macros. Their
        // syntax is valid only if every possible target accepts arguments.
        let verified = !typed || visible.targets.iter().all(|t| !t.object_like);
        if !visible.targets.is_empty() && !visible.incomplete && verified {
            confirmed = window;
        } else {
            reported = Some((file, name));
            let spelling: String = row.get(2)?;
            let problem = if visible.incomplete {
                "macro include traversal limit reached"
            } else if typed {
                "preprocessor argument requires a visible function-like macro"
            } else {
                "missing semicolon or undeclared statement macro"
            };
            c.cached_execute(
                "INSERT INTO diagnostics(file_id,code,message,line)
                 VALUES(?1,'source_macro_incomplete',?2,
                   (SELECT min(line) FROM facts_rows WHERE file_id=?1 AND start_byte=?3))",
                params![
                    file,
                    format!("{problem}: {spelling}; source graph is partial"),
                    site
                ],
            )?;
        }
    }
    Ok(())
}

fn numeric_guards(
    c: &Sql<'_>,
    index: Option<&super::directives::Index>,
    selected: &crate::application::workspace::SelectedProject,
    cancel: &Cancellation,
) -> Result<()> {
    let mut guards=c.cached_prepare("SELECT file_id,name_key_id,start_byte,module_name,name FROM bindings WHERE kind='native_excluded_guard'")?;
    let mut rows = guards.query([])?;
    let view = selected
        .snapshot
        .as_ref()
        .ok_or_else(|| crate::Error::operation("missing inventory for numeric guard"))?
        .open(cancel)?;
    let view = std::rc::Rc::new(view);
    let mut reader = crate::infrastructure::inventory::inputs::Reader::new(&view)?;
    let mut cached = None;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let (file, key, site, expected, spelling): (i64, i64, usize, String, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        let active = super::visibility::visible(c, index, file, key, site, Some(cancel))?;
        if let [target] = active.targets.as_slice()
            && target.object_like
            && !active.incomplete
            && !active.conditional
            && !active.may_be_undefined
        {
            let (id,path,start,end):(i64,Vec<u8>,usize,usize)=c.cached_row("SELECT f.id,f.path,s.start_byte,s.end_byte FROM symbols_rows s JOIN files_rows f ON f.id=s.file_id WHERE s.id=?1",[target.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            if cached.as_ref().is_none_or(|(f, _)| *f != id) {
                let path = crate::infrastructure::cache::paths::path_from_bytes(&path)?;
                let entry = reader.get(&path)?;
                cached = Some((id, entry.read(selected.settings.max_file_bytes, cancel)?));
            }
            if let Some(text) = cached
                .as_ref()
                .and_then(|(_, bytes): &(i64, Vec<u8>)| bytes.get(start..end))
                .and_then(|b| std::str::from_utf8(b).ok())
                && let Some(def) = text.trim_ascii().strip_prefix('#')
                && def.split_ascii_whitespace().eq([
                    "define",
                    spelling.trim_start_matches("@native-macro:"),
                    expected.as_str(),
                ])
            {
                continue;
            }
        }
        c.cached_execute("INSERT INTO diagnostics(file_id,code,message) VALUES(?1,'source_macro_incomplete',?2)",params![file,format!("Invalid conditional source requires a visible definition of {spelling} equal to {expected}")])?;
    }
    Ok(())
}
