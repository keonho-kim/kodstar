// Purpose: Expand selected sources through static module edges before one linking pass.
// Pattern: Demand-driven worklist over a pinned source inventory.
// Usage: A private first-generation query supplies only the seed files to the analysis pipeline.
// Related: crates/kodstar-core/src/application/execution/demand.rs, crates/kodstar-core/src/application/analysis/pipeline.rs.

use super::pipeline::{Input, Output};
use crate::{
    Cancellation, Error, Progress, Result,
    infrastructure::cache::paths::{path_bytes, path_from_bytes},
};
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub(super) fn expand(
    input: &Input<'_>,
    conn: &Connection,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
    out: &mut Output,
) -> Result<()> {
    let Some(seed) = input
        .selected
        .snapshot
        .as_ref()
        .filter(|s| s.subset.is_some())
    else {
        return Ok(());
    };
    let mut whole = seed.clone();
    let mut seen = whole
        .subset
        .take()
        .ok_or_else(|| Error::operation("missing demand roots"))?;
    let inventory = whole.open(cancel)?;
    let mut lookup = inventory.prepare("SELECT size FROM snapshot_files WHERE path=?1")?;
    let mut settings = input.selected.clone();
    let mut budget = settings.settings.memory_budget;
    let mut cursor = 0i64;
    loop {
        let mut frontier = BTreeSet::new();
        let mut imports = conn.prepare(
            "SELECT b.id,f.path,m.value FROM bindings_rows b
             CROSS JOIN files_rows f ON b.file_id=f.id CROSS JOIN atoms m ON m.id=b.module_name
             WHERE b.id>?1 AND b.kind IN (SELECT id FROM atoms WHERE value IN
             ('import','export','import_type','reexport','module','include','go_import'))
             ORDER BY b.id",
        )?;
        let mut rows = imports.query([cursor])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            cursor = row.get(0)?;
            let file = path_from_bytes(&row.get::<_, Vec<u8>>(1)?)?;
            let module: String = row.get(2)?;
            let Some(base) = module_base(&file, &module) else {
                continue;
            };
            let extensions: &[&str] = match file.extension().and_then(|s| s.to_str()) {
                Some("py") => &["py", "pyi"],
                Some("rs") => &["rs"],
                Some("ts" | "js" | "tsx" | "jsx" | "mts" | "mjs" | "vue" | "astro" | "svelte") => {
                    &["ts", "tsx", "js", "jsx", "mts", "mjs", "vue", "svelte"]
                }
                _ => &[],
            };
            let choices = std::iter::once(base.clone())
                .chain(extensions.iter().map(|ext| {
                    let mut name = base.clone();
                    name.add_extension(ext);
                    name
                }))
                .chain(
                    ["index.ts", "index.js", "__init__.py", "mod.rs"]
                        .into_iter()
                        .map(|f| base.join(f)),
                );
            for choice in choices {
                if seen.contains(&choice) {
                    continue;
                }
                let Some(size) = lookup
                    .query_row([path_bytes(&choice)], |r| r.get::<_, usize>(0))
                    .optional()?
                else {
                    continue;
                };
                let cost = size.saturating_add(choice.as_os_str().len() * 2 + 256);
                if budget < cost || seen.len() >= settings.settings.max_nodes {
                    continue;
                }
                budget -= cost;
                seen.insert(choice.clone());
                frontier.insert(choice);
            }
        }
        drop(rows);
        drop(imports);
        if frontier.is_empty() {
            return Ok(());
        }
        let mut subset = whole.clone();
        subset.subset = Some(frontier);
        settings.snapshot = Some(subset);
        // Only new files are parsed. The same transaction keeps all previous
        // scopes and use sites for the final, single resolution and SCC pass.
        let wave = super::pipeline::run(
            Input {
                selected: &settings,
                database: input.database,
                full: true,
                initial: false,
            },
            conn,
            cancel,
            progress,
        )?;
        out.changed |= wave.changed;
        out.parsed += wave.parsed;
        out.reused += wave.reused;
        out.resolution = out.resolution.max(wave.resolution);
    }
}

fn module_base(file: &Path, module: &str) -> Option<PathBuf> {
    let mut base = file.parent()?.to_path_buf();
    if file.extension()?.to_str()? == "py" {
        let dots = module.bytes().take_while(|&c| c == b'.').count();
        if dots == 0 {
            base.clear()
        }
        for _ in 1..dots {
            if !base.pop() {
                return None;
            }
        }
        for name in module[dots..].split('.') {
            if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            base.push(name);
        }
        return Some(base);
    }
    if file.extension()?.to_str()? == "rs" {
        let mut words = module.split("::").peekable();
        if words.peek() == Some(&"crate") {
            base.clear();
            words.next();
        }
        for word in words {
            match word {
                "self" => {}
                "super" => {
                    if !base.pop() {
                        return None;
                    }
                }
                part if !part.is_empty()
                    && part.chars().all(|v| v.is_alphanumeric() || v == '_') =>
                {
                    base.push(part)
                }
                _ => return None,
            }
        }
        return Some(base);
    }
    let suffix = module.strip_prefix("self::").unwrap_or(module);
    if !module.starts_with('.') && module == suffix {
        return None;
    }
    for part in Path::new(suffix).components() {
        match part {
            std::path::Component::ParentDir if base.pop() => {}
            std::path::Component::CurDir => {}
            std::path::Component::Normal(p) => base.push(p),
            _ => return None,
        }
    }
    Some(base)
}
