// Purpose: 제한된 역조회 페이지의 차이값과 블록의 정렬된 조회 key 인코딩.
// Pattern: Bounded Encoding.
// Usage: routing SQL 함수와 writer·doctor가 동일한 바이트 경계를 사용.
// Related: crates/kodstar-core/src/infrastructure/index/relations/routing/mod.rs.

use crate::infrastructure::index::packed::codec::{self, Input};
use rusqlite::Result;

pub(super) const WIDTH: i64 = 1024;

fn visit(bytes: &[u8], mut consume: impl FnMut(i64)) -> Result<i64> {
    let mut input = Input(bytes);
    let mut previous = -1i64;
    while !input.0.is_empty() {
        let gap = input.id()?;
        let next = previous.checked_add(gap).ok_or_else(codec::invalid)?;
        // Strictly positive gaps and the slot bound also bound the entry count.
        if gap == 0 || next >= WIDTH {
            return Err(codec::invalid());
        }
        consume(next);
        previous = next;
    }
    Ok(previous)
}

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<i64>> {
    let mut values = Vec::new();
    visit(bytes, |id| values.push(id))?;
    Ok(values)
}

pub(super) fn change(bytes: &[u8], slot: i64, add: bool) -> Result<Vec<u8>> {
    if !(0..WIDTH).contains(&slot) {
        return Err(codec::invalid());
    }
    // Newly published blocks normally append in ascending order. Validate the
    // entire prefix but keep its canonical bytes, including a duplicate tail.
    if add {
        let last = visit(bytes, |_| {})?;
        if slot >= last {
            let mut out = Vec::with_capacity(bytes.len() + 2);
            out.extend_from_slice(bytes);
            if slot != last {
                codec::integer(&mut out, (slot - last) as u64);
            }
            return Ok(out);
        }
    }
    let mut values = decode(bytes)?;
    match (values.binary_search(&slot), add) {
        (Err(at), true) => values.insert(at, slot),
        (Ok(at), false) => {
            values.remove(at);
        }
        _ => return Ok(bytes.to_vec()),
    }
    let mut out = Vec::with_capacity(bytes.len() + 2);
    let mut previous = -1;
    for value in values {
        codec::integer(&mut out, (value - previous) as u64);
        previous = value;
    }
    Ok(out)
}

pub(super) fn absolute(page: i64, slot: i64) -> Result<i64> {
    page.checked_mul(WIDTH)
        .and_then(|n| n.checked_add(slot))
        .and_then(|n| n.checked_add(1))
        .filter(|n| *n > 0)
        .ok_or_else(codec::invalid)
}

pub(super) fn pairs(bytes: &[u8]) -> Result<Vec<(i64, i64)>> {
    let mut pairs = Vec::new();
    visit_pairs(bytes, |kind, entity| {
        pairs.push((kind, entity));
        Ok(())
    })?;
    Ok(pairs)
}

pub(super) fn visit_pairs(
    bytes: &[u8],
    mut visit: impl FnMut(i64, i64) -> Result<()>,
) -> Result<()> {
    let mut input = Input(bytes);
    let mut total = 0;
    let mut previous_kind = 0;
    while !input.0.is_empty() {
        let kind = input.id()?;
        let count = input.integer()?;
        if !matches!(kind, 1 | 3 | 6)
            || kind <= previous_kind
            || count == 0
            || count > 256
            || total + count > 512
        {
            return Err(codec::invalid());
        }
        let mut entity = 0i64;
        for _ in 0..count {
            let gap = input.id()?;
            entity = entity.checked_add(gap).ok_or_else(codec::invalid)?;
            if gap == 0 {
                return Err(codec::invalid());
            }
            visit(kind, entity)?;
        }
        total += count;
        previous_kind = kind;
    }
    Ok(())
}
