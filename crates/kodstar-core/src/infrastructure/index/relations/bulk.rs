// Purpose: 전체 해석에서 확정한 관계를 예산 안에서 정렬하고 초과하면 SQL에 순서대로 이관.
// Pattern: Bounded Write Batch.
// Usage: resolver가 기반 관계와 나머지 관계를 순차 전달하고 두 처리 단계의 경계를 표시.
// Related: crates/kodstar-core/src/application/analysis/resolve/publication.rs, crates/kodstar-core/src/infrastructure/index/relations/publication.rs, crates/kodstar-core/src/infrastructure/index/relations/merge.rs.

mod destination;
use super::{Relation, merge::Blocks, prior::Prior, routing::initial::Pages};
use crate::domain::{cancellation::Cancellation, diagnostics::Result, relations::Resolution};
use destination::{Destination, Pool};
use rusqlite::{Connection, Statement, params};

const INSERT: &str = "INSERT INTO resolution_relationships(
    fact_id,source_id,target_id,external_key,resolution,rule,reason)
    VALUES(?1,?2,?3,?4,?5,?6,?7)";
const WORDS: usize = u8::MAX as usize + 1;

/// `file` must identify the original fact's file, even if resolution replaced its source.
pub(crate) struct Edge {
    pub file: i64,
    pub fact: i64,
    pub source: i64,
    pub target: Option<i64>,
    pub external: Option<String>,
    pub state: &'static str,
    pub rule: &'static str,
    pub reason: Option<&'static str>,
}

impl Edge {
    fn stage(&self, insert: &mut Statement<'_>) -> Result<()> {
        insert.execute(params![
            self.fact,
            self.source,
            self.target,
            self.external,
            self.state,
            self.rule,
            self.reason
        ])?;
        Ok(())
    }
}

struct Text {
    value: &'static str,
    id: i64,
}

// Numbering preserves the SQL staging order even when a fact has many targets.
struct Pending {
    file: u16,
    fact: u32,
    source: u32,
    dest: Destination,
    ordinal: u16,
    state: Resolution,
    rule: u8,
    reason: Option<u8>,
}

/// Owns one ordered, non-differential pass inside the caller's analysis transaction.
/// Every operation uses the same connection. An error requires transaction rollback.
pub(crate) struct Buffer {
    rows: Vec<Pending>,
    pool: Pool,
    limit: usize,
    texts: Vec<Text>,
    remaining: usize,
    seen: usize,
    bases: Option<usize>,
    base_words: usize,
    spilled: bool,
    cancel: Cancellation,
}

impl Buffer {
    /// `limit` is the retained byte budget, including external string capacities.
    pub(crate) fn new(limit: usize, cancel: &Cancellation) -> Self {
        let mut texts = Vec::new();
        let limit = limit.saturating_sub(size_of::<Self>() + WORDS);
        let spilled = limit < WORDS * size_of::<Text>() || texts.try_reserve_exact(WORDS).is_err();
        Self {
            remaining: limit.saturating_sub(texts.capacity() * size_of::<Text>()),
            rows: Vec::new(),
            pool: Pool::default(),
            limit,
            texts,
            seen: 0,
            bases: None,
            base_words: 0,
            spilled,
            cancel: cancel.clone(),
        }
    }

    /// The original resolver allocates base IDs in traversal order before
    /// sorting ordinary results by file and source.
    pub(crate) fn finish_bases(&mut self) {
        self.bases = Some(self.seen);
        self.base_words = self.texts.len();
    }

    fn intern(&mut self, value: &'static str) -> Option<u8> {
        if let Some(i) = self.texts.iter().position(|text| text.value == value) {
            return Some(i as u8);
        }
        let i = u8::try_from(self.texts.len()).ok()?;
        self.texts.push(Text { value, id: 0 });
        Some(i)
    }

    fn reserve(&mut self, edge: &Edge, state: Resolution) -> Option<Pending> {
        let fact = u32::try_from(edge.fact).ok()?;
        let source = u32::try_from(edge.source).ok()?;
        let file = u16::try_from(edge.file).ok()?;
        // Fact IDs increase within each pass. Number only siblings with the
        // same fact. Wider IDs and unordered input take the exact SQL path.
        let ordinal = match self.rows.last() {
            _ if self.bases == Some(self.rows.len()) => 0,
            Some(prev) if prev.fact == fact => prev.ordinal.checked_add(1)?,
            Some(prev) if prev.fact > fact => return None,
            _ => 0,
        };
        let rule = self.intern(edge.rule)?;
        let reason = match edge.reason {
            Some(text) => Some(self.intern(text)?),
            None => None,
        };
        let dest = self.pool.encode(edge, &mut self.remaining)?;
        if self.rows.len() == self.rows.capacity() {
            let old = self.rows.capacity();
            let add = old
                .clamp(64, 4096)
                .min(self.remaining / size_of::<Pending>());
            if add == 0 {
                return None;
            }
            self.rows.try_reserve_exact(add).ok()?;
            let growth = (self.rows.capacity() - old) * size_of::<Pending>();
            self.remaining = self.remaining.checked_sub(growth)?;
        }
        Some(Pending {
            file,
            fact,
            source,
            dest,
            ordinal,
            state,
            rule,
            reason,
        })
    }

    pub(crate) fn push(&mut self, c: &Connection, edge: Edge) -> Result<()> {
        self.cancel.check()?;
        // Spilling empties rows, but the base prefix still has to be published first.
        self.seen += 1;
        if !self.spilled
            && let Some(row) = self.reserve(&edge, Relation::state(edge.state)?)
        {
            self.rows.push(row);
            return Ok(());
        }
        self.spill(c)?;
        let mut insert = c.prepare_cached(INSERT)?;
        edge.stage(&mut insert)
    }

    pub(crate) fn spilled(&self) -> bool {
        self.spilled
    }

    // Reader ranges are disjoint and joined in fact order. Spilled ranges
    // travel through SQL instead, after the writer flushes its earlier rows.
    pub(crate) fn append(&mut self, c: &Connection, mut range: Self) -> Result<()> {
        if range.spilled || range.bases.is_some() {
            return Err(super::invalid().into());
        }
        range.drain(|edge| self.push(c, edge))
    }

    /// Call before staging any fact via SQL to preserve the ordering of earlier rows.
    pub(crate) fn spill(&mut self, c: &Connection) -> Result<()> {
        if self.spilled {
            return Ok(());
        }
        self.spilled = true;
        let mut insert = c.prepare_cached(INSERT)?;
        self.drain(|edge| edge.stage(&mut insert))
    }

    fn drain(&mut self, mut emit: impl FnMut(Edge) -> Result<()>) -> Result<()> {
        for row in std::mem::take(&mut self.rows) {
            self.cancel.check()?;
            let (target, external) = self.pool.decode(row.dest)?;
            emit(Edge {
                file: row.file.into(),
                fact: row.fact.into(),
                source: row.source.into(),
                target,
                external,
                state: row.state.as_str(),
                rule: self.texts[row.rule as usize].value,
                reason: row.reason.map(|i| self.texts[i as usize].value),
            })?;
        }
        self.texts = Vec::new();
        self.pool = Pool::default();
        Ok(())
    }

    /// Transfer only the base prefix to the live relation view before an
    /// exceptional lookup needs its inheritance edges in SQLite.
    pub(crate) fn resume_sql(mut self, c: &Connection) -> Result<()> {
        // A lookup can switch to SQL before the base phase finishes.
        self.stage_sql(c, self.bases.unwrap_or(self.seen))
    }

    fn stage_sql(&mut self, c: &Connection, bases: usize) -> Result<()> {
        self.cancel.check()?;
        self.spill(c)?;
        if bases == 0 {
            return Ok(());
        }
        c.execute(
            "INSERT INTO relationships(fact_id,source_id,target_id,external_key,resolution,rule,reason)
             SELECT fact_id,source_id,target_id,external_key,resolution,rule,reason
             FROM resolution_relationships ORDER BY id LIMIT ?1",
            [bases],
        )?;
        self.cancel.check()?;
        let removed = c.execute(
            "DELETE FROM resolution_relationships WHERE id IN
             (SELECT id FROM resolution_relationships ORDER BY id LIMIT ?1)",
            [bases],
        )?;
        if removed != bases {
            return Err(super::invalid().into());
        }
        self.cancel.check()
    }

    // Base triggers intern rule then reason on first use. Only the remaining
    // labels pass through SELECT rule UNION SELECT reason in lexical order.
    fn resolve_texts(&mut self, c: &Connection) -> Result<()> {
        let mut slots = [0u8; WORDS];
        let order = &mut slots[..self.texts.len()];
        for (i, slot) in order.iter_mut().enumerate() {
            *slot = i as u8;
        }
        order[self.base_words..].sort_unstable_by_key(|&i| self.texts[i as usize].value);
        let mut insert = c.prepare("INSERT OR IGNORE INTO relation_texts(value) VALUES(?1)")?;
        let mut read = c.prepare("SELECT id FROM relation_texts WHERE value=?1")?;
        for &index in order.iter() {
            self.cancel.check()?;
            let text = &mut self.texts[index as usize];
            insert.execute([text.value])?;
            text.id = read.query_row([text.value], |r| r.get(0))?;
        }
        Ok(())
    }

    /// Publish the buffered pass. The caller still flushes SQL staging after a spill.
    pub(crate) fn publish(mut self, c: &Connection) -> Result<()> {
        self.cancel.check()?;
        let bases = self.bases.unwrap_or(0);
        if self.spilled {
            return self.stage_sql(c, bases);
        }
        if self.rows.is_empty() {
            return Ok(());
        }
        tracing::info!(
            rows = self.rows.len(),
            buffer_bytes = self.limit - self.remaining,
            "packed relationship batch"
        );
        let mut prior = Prior::new(c)?;
        if c.is_autocommit() || prior.active() {
            return self.stage_sql(c, bases);
        }
        self.resolve_texts(c)?;
        self.rows[bases..]
            .sort_unstable_by_key(|row| (row.file, row.source, row.fact, row.ordinal));
        self.cancel.check()?;
        let pages = if self.bases.is_none() {
            Pages::append(c, self.rows.len(), self.limit)?
        } else {
            Pages::begin(c, self.rows.len(), self.limit)?
        };
        let mut blocks = Blocks::open(c, true, pages.is_some())?;
        for row in self.rows {
            self.cancel.check()?;
            let (target, external) = self.pool.decode(row.dest)?;
            let mut link = Relation {
                id: 0,
                fact: row.fact.into(),
                source: row.source.into(),
                target,
                external,
                state: row.state,
                rule: self.texts[row.rule as usize].id,
                reason: row.reason.map(|i| self.texts[i as usize].id),
            };
            link.id = prior.assign(&link)?.0;
            blocks.push(row.file.into(), row.source.into(), link)?;
        }
        drop(self.pool);
        blocks.flush()?;
        drop(blocks);
        drop(prior);
        if let Some(pages) = pages {
            pages.finish(c, &self.cancel)?;
        }
        self.cancel.check()
    }
}

#[cfg(test)]
mod tests;
