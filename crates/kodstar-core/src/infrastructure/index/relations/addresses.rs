// Purpose: 정렬된 관계 ID에서 연속 구간을 만들고 블록 주소를 조회.
// Pattern: Interval Index.
// Usage: 관계 cursor·삭제·writer가 같은 물리 주소 계약을 사용.
// Related: crates/kodstar-core/src/infrastructure/index/relations/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/writer.rs.

use rusqlite::{Connection, OptionalExtension, Result, params, types::Value};

pub(super) type Ranges = smallvec::SmallVec<[(i64, i64); 4]>;

// The block codec accepts at most 128 strictly increasing positive IDs.
pub(super) fn ranges(ids: impl Iterator<Item = i64>) -> Result<Ranges> {
    let mut ranges = Ranges::new();
    for (index, id) in ids.enumerate() {
        if index >= 128 || id <= 0 {
            return Err(super::invalid());
        }
        if let Some((_, last)) = ranges.last_mut() {
            if id <= *last {
                return Err(super::invalid());
            }
            if id - *last == 1 {
                *last = id;
                continue;
            }
        }
        ranges.push((id, id));
    }
    Ok(ranges)
}

pub(super) fn find(c: &Connection, id: &Value, after: i64) -> Result<Option<i64>> {
    super::super::packed::statements::row(c,"SELECT block FROM relation_id_ranges
        WHERE first=(SELECT first FROM relation_id_ranges WHERE first<=?1 ORDER BY first DESC LIMIT 1)
          AND last>=?1 AND block>?2", params![id,after], |r| r.get(0)).optional()
}

#[test]
fn sparse_ranges_preserve_gaps_and_reject_out_of_order_ids() -> Result<()> {
    let ids = [1, 2, 5, 7, 8, i64::MAX - 1, i64::MAX];
    assert_eq!(
        &ranges(ids.into_iter())?[..],
        &[(1, 2), (5, 5), (7, 8), (i64::MAX - 1, i64::MAX)]
    );
    assert!(ranges([5, 5].into_iter()).is_err());
    assert!(ranges([5, 3].into_iter()).is_err());
    assert!(ranges(1..=129).is_err());
    Ok(())
}
