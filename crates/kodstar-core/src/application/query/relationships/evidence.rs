// Purpose: 영향도 결과의 각 링크에 그 링크를 거치는 최단 경로의 근거를 표시한다.
// Pattern: Layered Dynamic Programming.
// Usage: 깊이 순 결과 스트림이 현재와 직전 계층을 번갈아 사용한다.
// Related: crates/kodstar-core/src/application/query/relationships.rs, crates/kodstar-core/src/application/query/traversal/impact.rs.

use crate::domain::{
    diagnostics::{Error, Result},
    results::Relationship,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

// A smaller rank means stronger evidence. A path takes its weakest link,
// and competing paths to a node retain their strongest proof. No real-
// valued probabilities, independence assumptions or path enumeration.
const CAPACITY: usize = 4096;
#[derive(Default)]
struct Layer {
    ranks: HashMap<i64, u8>,
    spilled: bool,
}

pub(super) struct Paths<'a> {
    db: &'a Connection,
    depth: usize,
    prior: Layer,
    current: Layer,
}

impl<'a> Paths<'a> {
    pub(super) fn new(db: &'a Connection) -> Self {
        Self {
            db,
            depth: 1,
            prior: Layer::default(),
            current: Layer::default(),
        }
    }
    pub(super) fn annotate(&mut self, row: &mut Relationship) -> Result<()> {
        if row.depth != self.depth {
            if row.depth != self.depth + 1 {
                return Err(Error::operation(
                    "impact evidence requires consecutive levels",
                ));
            }
            std::mem::swap(&mut self.prior, &mut self.current);
            self.depth = row.depth;
            self.current.ranks.clear();
            if self.current.spilled {
                self.db
                    .execute("DELETE FROM impact_proofs WHERE depth<?1", [self.depth - 1])?;
                self.current.spilled = false;
            }
        }
        let link = match row.resolution.as_str() {
            "resolved" => 0,
            "inferred" => 1,
            _ => 2,
        };
        let rank = if self.depth == 1 {
            link
        } else {
            let target = row
                .target
                .as_ref()
                .ok_or_else(|| Error::operation("impact edge has no internal target"))?
                .id;
            let prior = if let Some(r) = self.prior.ranks.get(&target) {
                Some(*r)
            } else if self.prior.spilled {
                self.db
                    .prepare_cached("SELECT rank FROM impact_proofs WHERE depth=?1 AND id=?2")?
                    .query_row(params![self.depth - 1, target], |r| r.get(0))
                    .optional()?
            } else {
                None
            };
            link.max(prior.ok_or_else(|| Error::operation("missing preceding impact layer"))?)
        };
        let id = row.source.id;
        if let Some(r) = self.current.ranks.get_mut(&id) {
            *r = rank.min(*r)
        } else if self.current.ranks.len() < CAPACITY {
            self.current.ranks.insert(id, rank);
        } else {
            if !self.current.spilled {
                self.db.execute_batch(
                    "CREATE TEMP TABLE IF NOT EXISTS impact_proofs(
                    depth INTEGER,id INTEGER,rank INTEGER,PRIMARY KEY(depth,id)) WITHOUT ROWID;",
                )?;
                self.current.spilled = true;
            }
            self.db
                .prepare_cached(
                    "INSERT INTO impact_proofs VALUES(?1,?2,?3)
                ON CONFLICT(depth,id) DO UPDATE SET rank=min(rank,excluded.rank)",
                )?
                .execute(params![self.depth, id, rank])?;
        }
        row.path_evidence = Some(match rank {
            0 => "resolved",
            1 => "inferred",
            _ => "uncertain",
        });
        Ok(())
    }
}
