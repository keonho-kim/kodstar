// Purpose: Reconcile consumer changes once per file and dictionary page.
// Pattern: Bounded page merge.
// Usage: Publication supplies the selected lookup keys and staged replacements.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs, crates/kodstar-core/src/infrastructure/index/dependencies/pages/mutation.rs.

use super::super::{codec as posting, writer::Writer};
use super::{codec, mutation};
use crate::{Error, Result};
use rusqlite::{Connection, Statement, limits::Limit, params};
use smallvec::SmallVec;
use std::collections::BTreeMap;

struct Merge<'a> {
    pages: Statement<'a>,
    incoming: Statement<'a>,
    replaced: Option<Statement<'a>>,
    selected: Option<Statement<'a>>,
}

pub(in crate::infrastructure::index::dependencies) fn groups(
    c: &Connection,
    partial: bool,
) -> Result<()> {
    // The selection table is immutable during publication. Each dictionary
    // route contains at most 128 consecutive positive key IDs.
    let mut query =
        c.prepare("SELECT file_id,key_id FROM dependency_groups ORDER BY file_id,key_id")?;
    let mut list = query
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .peekable();
    let mut merge=Merge{
        pages:c.prepare("SELECT id FROM lookup_pages WHERE group_id=?1 AND file_id=?2 LIMIT 2")?,
        incoming:c.prepare("SELECT fact_id,found FROM dependency_rows WHERE key_id=? AND file_id=? ORDER BY fact_id")?,
        replaced:partial.then(||c.prepare("SELECT EXISTS(SELECT 1 FROM changed_files WHERE id=?1) AND NOT EXISTS(SELECT 1 FROM body_files WHERE id=?1)")).transpose()?,
        selected:partial.then(||c.prepare("SELECT EXISTS(SELECT 1 FROM affected_facts WHERE id=?1)")).transpose()?,
    };
    let mut writer = None;
    while let Some(head) = list.next() {
        let (file, first) = head?;
        if first <= 0 {
            return Err(Error::operation("invalid lookup dependency key"));
        }
        let group = (first - 1) / 128;
        let mut keys: SmallVec<[i64; 16]> = smallvec::smallvec![first];
        while let Some(Ok((_, k))) =
            list.next_if(|v| matches!(v,Ok((f,k)) if *f==file && *k>0 && (*k-1)/128==group))
        {
            keys.push(k);
        }
        if keys.len() > 1 {
            let handled = merge.page(c, group, file, &keys)?;
            keys.retain(|key| handled & (1u128 << ((*key - 1) % 128)) == 0);
        }
        for key in keys {
            if writer.is_none() {
                writer = Some(Writer::new(c, partial)?);
            }
            if let Some(w) = &mut writer {
                w.merge(key, file)?;
            }
        }
    }
    Ok(())
}

impl Merge<'_> {
    /// A key spanning parts must retain the existing split policy. A new or
    /// retired key must also go through the dictionary's normal lifecycle.
    fn page(&mut self, c: &Connection, group: i64, file: i64, keys: &[i64]) -> Result<u128> {
        let mut pages = self.pages.query([group, file])?;
        let Some(first) = pages.next()? else {
            return Ok(0);
        };
        let page: i64 = first.get(0)?;
        if pages.next()?.is_some() {
            return Ok(0);
        }
        drop(pages);
        let (_, _, mut rows) = mutation::load(c, page)?;
        let mut seen = 0u128;
        for row in &rows {
            let bit = 1u128 << ((row.key - 1) % 128);
            if row.part != 0 || seen & bit != 0 {
                return Ok(0);
            }
            seen |= bit;
        }
        let replaced = self
            .replaced
            .as_mut()
            .map(|q| q.query_row([file], |r| r.get::<_, bool>(0)))
            .transpose()?
            .unwrap_or(false);
        let mut handled = 0u128;
        let mut changed = false;
        for row in &mut rows {
            if keys.binary_search(&row.key).is_err() {
                continue;
            }
            let mut terms = BTreeMap::new();
            posting::visit(&row.payload, row.count, |id, found| {
                if !replaced
                    && !self
                        .selected
                        .as_mut()
                        .map(|q| q.query_row([id], |r| r.get::<_, bool>(0)))
                        .transpose()?
                        .unwrap_or(false)
                {
                    terms.insert(id, found);
                }
                Ok(())
            })?;
            let mut pending = self.incoming.query(params![row.key, file])?;
            while let Some(item) = pending.next()? {
                terms.insert(item.get::<_, i64>(0)?, item.get::<_, bool>(1)?);
                if terms.len() > posting::MAX_COUNT {
                    break;
                }
            }
            if terms.is_empty() || terms.len() > posting::MAX_COUNT {
                continue;
            }
            let mut data = Vec::with_capacity(row.payload.len());
            let mut previous = 0;
            for (&id, &found) in &terms {
                posting::push(&mut data, id, previous, found)?;
                previous = id;
            }
            if data != row.payload {
                changed = true;
                row.payload = data;
                row.count = terms.len();
            }
            handled |= 1u128 << ((row.key - 1) % 128);
        }
        if changed {
            let size = rows.iter().map(|r| 32 + r.payload.len()).sum::<usize>();
            if size > codec::MAX_BYTES || size + 64 > c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize
            {
                return Ok(0);
            }
            mutation::store(c, page, group, file, &rows)?;
        }
        Ok(handled)
    }
}
