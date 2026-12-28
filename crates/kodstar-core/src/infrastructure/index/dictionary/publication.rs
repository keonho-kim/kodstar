// Purpose: 정렬된 조회 키를 한 블록씩 합치고 안정 ID를 할당.
// Pattern: Streaming Merge.
// Usage: dependencies가 생성된 ID를 직접 사용하거나 dictionary_pending을 소비.
// Related: crates/kodstar-core/src/infrastructure/index/dictionary/mod.rs, crates/kodstar-core/src/infrastructure/index/dependencies/mod.rs.

use super::super::packed::{codec::invalid, statements};
use rusqlite::{Connection, OptionalExtension, Result, params};

struct Pending {
    block: i64,
    kind: String,
    keys: Vec<(i64, String)>,
    next: Option<String>,
    dirty: bool,
}

impl Pending {
    fn fits(&self, kind: &str, key: &str) -> bool {
        self.kind == kind
            && self
                .keys
                .first()
                .is_none_or(|(_, first)| first.as_str() <= key)
            && self.next.as_ref().is_none_or(|next| key < next.as_str())
            && (self.keys.len() < 32
                || self
                    .keys
                    .last()
                    .is_some_and(|(_, last)| key <= last.as_str()))
    }

    fn load(c: &Connection, kind: String, key: &str) -> Result<Self> {
        let old: Option<(i64, String, usize, Vec<u8>)> = statements::row(
            c,
            "SELECT id,last,count,payload FROM dictionary_blocks
             WHERE kind=?1 AND first<=?2 ORDER BY first DESC LIMIT 1",
            params![kind, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
        let (block, keys) = match old {
            Some((id, last, count, bytes)) if count < 32 || last.as_str() >= key => {
                (id, super::codec::decode(&bytes, count)?)
            }
            _ => (0, Vec::new()),
        };
        let next = statements::row(
            c,
            "SELECT first FROM dictionary_blocks WHERE kind=?1 AND first>?2 ORDER BY first LIMIT 1",
            params![kind, key],
            |r| r.get(0),
        )
        .optional()?;
        Ok(Self {
            block,
            kind,
            keys,
            next,
            dirty: false,
        })
    }

    fn flush(self, c: &Connection) -> Result<()> {
        if self.dirty {
            super::store(c, self.block, &self.kind, &self.keys)?;
        }
        Ok(())
    }

    fn split(&mut self, c: &Connection) -> Result<()> {
        if self.keys.len() <= 32
            && (self.keys.len() <= 1
                || self.keys.iter().map(|(_, k)| k.len()).sum::<usize>() <= 65536)
        {
            return Ok(());
        }
        let (mut part, mut bytes) = (Vec::new(), 0);
        for key in std::mem::take(&mut self.keys) {
            if !part.is_empty() && (part.len() == 32 || bytes + key.1.len() > 65536) {
                super::store(c, self.block, &self.kind, &part)?;
                self.block = 0;
                part.clear();
                bytes = 0;
            }
            bytes += key.1.len();
            part.push(key);
        }
        self.block = super::store(c, self.block, &self.kind, &part)?;
        self.keys = part;
        self.dirty = false;
        Ok(())
    }
}

pub(crate) fn publish(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TEMP TABLE dictionary_pending(kind TEXT,lookup_key TEXT,key_id INTEGER,PRIMARY KEY(kind,lookup_key)) WITHOUT ROWID;
")?;
    let mut select = c.prepare(
        "SELECT DISTINCT kind,lookup_key FROM resolution_dependencies ORDER BY kind,lookup_key",
    )?;
    let mut input = select.query([])?;
    let mut mapped = c.prepare("INSERT INTO dictionary_pending VALUES(?1,?2,?3)")?;
    let mut keys = SortedKeys::new(c)?;
    while let Some(row) = input.next()? {
        let kind = row.get_ref(0)?.as_str()?;
        let key = row.get_ref(1)?.as_str()?;
        let id = keys.intern(kind, key)?;
        mapped.execute(params![kind, key, id])?;
    }
    keys.finish()
}

/// Input must be sorted by (kind, lookup_key). Finish before publishing postings.
struct SortedKeys<'a> {
    c: &'a Connection,
    next: i64,
    fresh: bool,
    current: Option<Pending>,
}

impl<'a> SortedKeys<'a> {
    pub fn new(c: &'a Connection) -> Result<Self> {
        let fresh = c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM dictionary_blocks)",
            [],
            |r| r.get(0),
        )?;
        Ok(Self {
            c,
            next: super::routing::next(c)?,
            fresh,
            current: None,
        })
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(old) = self.current.take() {
            old.flush(self.c)?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.flush()
    }

    pub fn intern(&mut self, kind: &str, key: &str) -> Result<i64> {
        if key.len() > 65536 {
            self.flush()?;
            return super::large::intern(self.c, kind, key, &mut self.next);
        }
        if !self.current.as_ref().is_some_and(|p| p.fits(kind, key)) {
            self.flush()?;
            self.current = Some(if self.fresh {
                Pending {
                    block: 0,
                    kind: kind.to_owned(),
                    keys: Vec::with_capacity(32),
                    next: None,
                    dirty: false,
                }
            } else {
                Pending::load(self.c, kind.to_owned(), key)?
            });
        }
        let pending = self.current.as_mut().ok_or_else(invalid)?;
        match pending.keys.binary_search_by(|(_, v)| v.as_str().cmp(key)) {
            Ok(at) => Ok(pending.keys[at].0),
            Err(at) => {
                self.next = self.next.checked_add(1).ok_or_else(invalid)?;
                pending.keys.insert(at, (self.next, key.to_owned()));
                pending.dirty = true;
                pending.split(self.c)?;
                Ok(self.next)
            }
        }
    }
}
