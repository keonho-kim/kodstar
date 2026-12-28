// Purpose: 조건부 투영의 정규 키를 바이트 그대로 대조하고 초과분만 디스크에 둔다.
// Pattern: Bounded Hash Index.
// Usage: Merger가 한 파일에서 이미 처리한 범위·정의·참조의 원래 ID를 얻는다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/spill.rs, crates/kodstar-core/src/infrastructure/parse/conditional/facts.rs.

use super::{INLINE, Spill, inline, key::Key};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use std::hash::{BuildHasher, RandomState};

const HEADER: usize = 7;

enum Recorded {
    Previous(u32),
    New,
    Spill,
}

pub(in crate::infrastructure::parse::conditional) struct Registry {
    hash: RandomState,
    slots: Vec<u32>,
    data: Vec<u8>,
    entries: usize,
    remaining: usize,
    limit: usize,
    spill: Option<Spill>,
}

impl Registry {
    pub(in crate::infrastructure::parse::conditional) fn new(
        limit: usize,
        source_bytes: usize,
    ) -> Self {
        // Leave room for remapping local IDs, spill statements and scratch.
        let bytes = limit.min(u32::MAX as usize) * 3 / 4;
        let desired = (source_bytes / 8).clamp(64, 1 << 18).next_power_of_two();
        let count = desired.min(limit / 64);
        let mut slots = Vec::new();
        if count > 0 && slots.try_reserve_exact(count).is_ok() {
            slots.resize(count, u32::MAX);
        }
        Self {
            hash: RandomState::new(),
            remaining: bytes.saturating_sub(slots.capacity() * size_of::<u32>()),
            slots,
            data: Vec::new(),
            entries: 0,
            limit,
            spill: None,
        }
    }

    // Each slot is a byte offset. Collisions and different key domains
    // always compare the complete spelling before reusing a canonical ID.
    fn memory(&mut self, kind: u8, key: &[u8], value: u32) -> Recorded {
        let n = self.slots.len();
        if n == 0 {
            return Recorded::Spill;
        }
        let mut slot = self.hash.hash_one((kind, key)) as usize % n;
        for _ in 0..64 {
            let offset = self.slots[slot];
            if offset == u32::MAX {
                if self.entries >= n * 3 / 4 || key.len() + HEADER > self.remaining {
                    return Recorded::Spill;
                }
                let bytes = HEADER + key.len();
                if self.data.capacity() - self.data.len() < bytes {
                    let grow = self
                        .remaining
                        .min(self.data.capacity().clamp(4096, 65536))
                        .max(bytes);
                    if self.data.try_reserve_exact(grow).is_err() {
                        self.remaining = 0;
                        return Recorded::Spill;
                    }
                }
                self.slots[slot] = self.data.len() as u32;
                self.data.push(kind);
                self.data
                    .extend_from_slice(&(key.len() as u16).to_le_bytes());
                self.data.extend_from_slice(&value.to_le_bytes());
                self.data.extend_from_slice(key);
                self.entries += 1;
                self.remaining -= bytes;
                return Recorded::New;
            }
            // Offsets originate only from the complete records written above.
            let record = &self.data[offset as usize..];
            let len = u16::from_le_bytes([record[1], record[2]]) as usize;
            if record[0] == kind && &record[HEADER..HEADER + len] == key {
                return Recorded::Previous(u32::from_le_bytes([
                    record[3], record[4], record[5], record[6],
                ]));
            }
            slot += 1;
            if slot == n {
                slot = 0;
            }
        }
        Recorded::Spill
    }

    /// Returns the earlier ID on a hit. The index is append-only. Once a
    /// key cannot fit, it will always use the same disk path on later visits.
    pub(in crate::infrastructure::parse::conditional) fn record<T: Key>(
        &mut self,
        key: &T,
        value: u32,
        cancel: &Cancellation,
    ) -> Result<Option<u32>> {
        cancel.check()?;
        let mut scratch = [0; INLINE];
        if let Some(bytes) = inline(key, &mut scratch)? {
            match self.memory(T::KIND, bytes, value) {
                Recorded::Previous(id) => return Ok(Some(id)),
                Recorded::New => return Ok(None),
                Recorded::Spill => {}
            }
        }
        let spill = match &mut self.spill {
            Some(spill) => spill,
            slot @ None => slot.insert(Spill::new(self.limit)?),
        };
        let existing = spill.find(key, cancel)?;
        if existing.is_none() {
            spill.insert(key, value, cancel)?
        }
        Ok(existing)
    }
}
