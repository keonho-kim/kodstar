// Purpose: 관계 버퍼의 대상 ID 또는 외부 이름을 정수 한 칸으로 표현한다.
// Pattern: String Pool.
// Usage: Buffer에 담을 때 인코딩하고 공개 또는 SQL 이관 시 원문을 복원한다.
// Related: crates/kodstar-core/src/infrastructure/index/relations/bulk.rs.

use super::Edge;
use std::hash::{BuildHasher, RandomState};

const SLOTS: usize = 16 * 1024;

/// Zero is absent, positive values are symbol IDs and negative values
/// encode an offset into the owning buffer's immutable string bytes.
#[derive(Clone, Copy)]
pub(super) struct Destination(i32);

#[derive(Default)]
pub(super) struct Pool {
    offsets: Vec<u32>,
    bytes: Vec<u8>,
    hash: RandomState,
}

impl Pool {
    pub(super) fn encode(&mut self, edge: &Edge, remaining: &mut usize) -> Option<Destination> {
        match (edge.target, &edge.external) {
            (None, None) => Some(Destination(0)),
            (Some(id), None) if id > 0 => Some(Destination(i32::try_from(id).ok()?)),
            (None, Some(name)) => self
                .intern(name, remaining)
                .map(|index| Destination(!(index as i32))),
            _ => None,
        }
    }

    fn intern(&mut self, name: &str, remaining: &mut usize) -> Option<u32> {
        let size = u16::try_from(name.len()).ok()?;
        if self.offsets.is_empty() && *remaining > SLOTS * size_of::<u32>() * 2 {
            self.offsets.try_reserve_exact(SLOTS).ok()?;
            *remaining = remaining.checked_sub(self.offsets.capacity() * size_of::<u32>())?;
            self.offsets.resize(SLOTS, u32::MAX);
        }
        // A collision evicts the shortcut, never the bytes an earlier edge owns.
        let slot = self.hash.hash_one(name) as usize % SLOTS;
        if let Some(&index) = self.offsets.get(slot)
            && index != u32::MAX
            && self.name(index) == name.as_bytes()
        {
            return Some(index);
        }
        let index = i32::try_from(self.bytes.len()).ok()? as u32;
        let needed = name.len() + 2;
        let free = self.bytes.capacity() - self.bytes.len();
        if needed > free {
            let old = self.bytes.capacity();
            let extra = needed.max(64 << 10).min(free + *remaining);
            if extra < needed {
                return None;
            }
            self.bytes.try_reserve_exact(extra).ok()?;
            *remaining = remaining.checked_sub(self.bytes.capacity() - old)?;
        }
        self.bytes.extend_from_slice(&size.to_le_bytes());
        self.bytes.extend_from_slice(name.as_bytes());
        if let Some(place) = self.offsets.get_mut(slot) {
            *place = index;
        }
        Some(index)
    }

    fn name(&self, index: u32) -> &[u8] {
        let record = &self.bytes[index as usize..];
        let size = u16::from_le_bytes([record[0], record[1]]) as usize;
        &record[2..2 + size]
    }

    pub(super) fn decode(
        &self,
        dest: Destination,
    ) -> rusqlite::Result<(Option<i64>, Option<String>)> {
        if dest.0 >= 0 {
            return Ok(((dest.0 > 0).then_some(dest.0.into()), None));
        }
        let name =
            std::str::from_utf8(self.name(!dest.0 as u32)).map_err(|_| super::super::invalid())?;
        Ok((None, Some(name.to_owned())))
    }
}
