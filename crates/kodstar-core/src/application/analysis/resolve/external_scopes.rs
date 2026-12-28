// Purpose: lookup scope 번호와 외부 후보의 분기 소유·멤버 경로 정리.
// Pattern: Scoped Resolution State.
// Usage: expression·module 해석과 외부 후보를 생성·정리하는 adapter가 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/work.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::{Error, Result};
use rusqlite::params;

pub(super) struct Frame {
    parent: usize,
    child: usize,
    present: bool,
}

impl Lookup<'_, '_> {
    pub(super) fn allocate_scope(&mut self) -> Result<usize> {
        self.scope_sequence = self
            .scope_sequence
            .checked_add(1)
            .ok_or_else(|| Error::operation("lookup scope overflow"))?;
        Ok(self.scope_sequence)
    }

    pub(super) fn external_scope(&mut self) -> Result<Frame> {
        let child = if self.external_present {
            self.materialize_externals()?;
            self.allocate_scope()?
        } else {
            self.external_scope_id
        };
        let frame = Frame {
            parent: self.external_scope_id,
            child,
            present: self.external_present,
        };
        self.external_scope_id = child;
        self.external_present = false;
        Ok(frame)
    }

    pub(super) fn finish_external_scope(&mut self, frame: Frame, keep: bool) -> Result<()> {
        if self.external_scope_id != frame.child {
            return Err(Error::operation("external lookup scope order mismatch"));
        }
        let present = self.external_present;
        if present && let Some(work) = &mut self.ram {
            if !keep {
                work.external.retain(|(scope, _)| *scope != frame.child);
            } else if frame.parent != frame.child {
                for (scope, _) in &mut work.external {
                    if *scope == frame.child {
                        *scope = frame.parent;
                    }
                }
                work.external.sort_unstable();
                work.external.dedup();
            }
        } else if present && frame.parent != frame.child {
            if keep {
                self.connection.cached_execute("INSERT OR IGNORE INTO resolution_externals SELECT ?1,key FROM resolution_externals WHERE scope=?2",params![frame.parent,self.external_scope_id])?;
            }
            self.connection.cached_execute(
                "DELETE FROM resolution_externals WHERE scope=?1",
                [self.external_scope_id],
            )?;
        } else if present && !keep && !self.pending_external.is_empty() {
            self.pending_external.clear();
        } else if present && !keep {
            self.connection.cached_execute(
                "DELETE FROM resolution_externals WHERE scope=?1",
                [frame.child],
            )?;
        }
        self.external_scope_id = frame.parent;
        self.external_present = frame.present || keep && present;
        Ok(())
    }

    // Root-scope results normally go directly to the relation buffer. Nested
    // scopes, SQL readers, large keys and spills use one authoritative table.
    pub(super) fn materialize_externals(&mut self) -> Result<()> {
        for key in self.pending_external.drain(..) {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_externals VALUES(0,?1)",
                [key],
            )?;
            self.prepared.externals_dirty.set(true);
        }
        Ok(())
    }

    fn can_defer(&self, extra: usize) -> bool {
        self.external_scope_id == 0
            && self.fact.is_some()
            && self.prepared.buffer.is_some()
            && !self.prepared.externals_dirty.get()
            && self.pending_external.len() < 32
            && self
                .pending_external
                .iter()
                .map(String::capacity)
                .sum::<usize>()
                .saturating_add(extra)
                <= 8192
    }

    pub(super) fn external_target(&mut self, key: &str) -> Result<()> {
        let scope = self.external_scope_id;
        if let Some(work) = &mut self.ram {
            let found = work
                .external
                .binary_search_by(|(id, value)| (*id, value.as_str()).cmp(&(scope, key)));
            if let Err(at) = found {
                work.charge(key.len().saturating_add(4 * size_of::<(usize, String)>()))?;
                work.external.insert(at, (scope, key.to_owned()));
            }
        } else if self.can_defer(key.len()) {
            if let Err(i) = self
                .pending_external
                .binary_search_by(|v| v.as_str().cmp(key))
            {
                self.pending_external.insert(i, key.to_owned());
            }
        } else {
            self.materialize_externals()?;
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_externals VALUES(?1,?2)",
                params![scope, key],
            )?;
            self.prepared.externals_dirty.set(true);
        }
        self.external_present = true;
        Ok(())
    }

    pub(super) fn has_externals(&self) -> bool {
        self.external_present
    }

    pub(super) fn clear_externals(&mut self) -> Result<()> {
        if self.external_present {
            let current = self.external_scope_id;
            if let Some(work) = &mut self.ram {
                work.external.retain(|(scope, _)| *scope != current);
            } else if !self.pending_external.is_empty() {
                self.pending_external.clear();
            } else {
                self.connection
                    .cached_execute("DELETE FROM resolution_externals WHERE scope=?1", [current])?;
            }
            self.external_present = false;
        }
        Ok(())
    }

    pub(super) fn external_members(&mut self, name: &str) -> Result<()> {
        if !self.has_externals() {
            return Ok(());
        }
        if let Some(work) = &mut self.ram {
            let current = self.external_scope_id;
            let extra = name.len().saturating_add(2);
            let count = work
                .external
                .iter()
                .filter(|(scope, _)| *scope == current)
                .count();
            work.charge(count.saturating_mul(extra))?;
            for (scope, key) in &mut work.external {
                if *scope == current {
                    key.try_reserve_exact(extra)
                        .map_err(|e| Error::caused_by("reserve external member path", e))?;
                    key.push_str("::");
                    key.push_str(name);
                }
            }
            // Appending a suffix can reorder two keys when one prefixes the other.
            work.external.sort_unstable();
        } else if !self.pending_external.is_empty()
            && self.can_defer((name.len() + 2).saturating_mul(self.pending_external.len()))
        {
            for key in &mut self.pending_external {
                key.try_reserve_exact(name.len() + 2)
                    .map_err(|e| Error::caused_by("reserve external member path", e))?;
                key.push_str("::");
                key.push_str(name);
            }
            self.pending_external.sort_unstable();
        } else {
            self.materialize_externals()?;
            self.connection.cached_execute(
                "UPDATE resolution_externals SET key=key||'::'||?2 WHERE scope=?1",
                params![self.external_scope_id, name],
            )?;
        }
        Ok(())
    }
}
