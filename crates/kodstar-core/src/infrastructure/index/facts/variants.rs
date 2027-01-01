// Purpose: Merge transfers when compilation conditions yield several bodies for one callable.
// Pattern: Set union with explicit uncertainty.
// Usage: The fact writer invokes this for grammars with conditional projections.
// Related: crates/kodstar-core/src/infrastructure/index/facts.rs, crates/kodstar-core/src/infrastructure/parse/conditional/facts.rs.

use super::FactWriter;
use crate::{Error, Result, domain::program::Program};
use prost::Message;
use rusqlite::params;

impl FactWriter<'_> {
    pub(super) fn store_variants(&mut self, file: i64, owner: u32, bytes: &[u8]) -> Result<()> {
        if self
            .connection
            .prepare_cached(
                "INSERT INTO program_ir VALUES(?,?,?) ON CONFLICT(file_id,local_id) DO NOTHING",
            )?
            .execute(params![file, owner, bytes])?
            != 0
        {
            return Ok(());
        }
        let previous: Vec<u8> = self
            .connection
            .prepare_cached("SELECT body FROM program_ir WHERE file_id=? AND local_id=?")?
            .query_row(params![file, owner], |r| r.get(0))?;
        if previous == bytes {
            return Ok(());
        }
        let mut merged = Program::read(&previous)?;
        let mut other = Program::read(bytes)?;
        merged.partial = true;
        if merged.params == other.params {
            let shift = merged.arguments.len() as u32;
            for frame in other.transfers_mut().flat_map(|t| &mut t.through) {
                if frame.environment > 0 {
                    frame.environment = frame
                        .environment
                        .checked_add(shift)
                        .ok_or_else(|| Error::operation("projected call index overflow"))?;
                }
            }
            for mut relay in other.relays {
                relay.environment = relay
                    .environment
                    .checked_add(shift)
                    .ok_or_else(|| Error::operation("projected relay overflow"))?;
                merged.relays.push(relay);
            }
            for relay in &mut merged.relays {
                relay.definite = false;
            }
            merged.relays.sort_unstable();
            merged.relays.dedup();
            if merged.constant != other.constant {
                merged.constant.clear();
            }
            if merged.producer != other.producer {
                merged.producer = None;
            }
            merged.arguments.extend(other.arguments);
            merged.returns.extend(other.returns);
            merged.returns.sort_unstable();
            merged.returns.dedup();
            merged.exit_stores.extend(other.exit_stores);
            merged.exit_stores.sort_unstable();
            merged.exit_stores.dedup();
            merged.overwritten.retain(|p| other.overwritten.contains(p));
            merged.stores.extend(other.stores);
            merged.stores.sort_unstable();
            merged.stores.dedup();
            merged.controls.extend(other.controls);
            merged.controls.sort_unstable();
            merged.controls.dedup();
        } else {
            merged = Program {
                partial: true,
                ..Program::default()
            }
        }
        if merged.encoded_len() > 32768 {
            merged = Program {
                partial: true,
                ..Program::default()
            }
        }
        self.connection
            .prepare_cached("UPDATE program_ir SET body=? WHERE file_id=? AND local_id=?")?
            .execute(params![merged.encode_to_vec(), file, owner])?;
        Ok(())
    }
}
