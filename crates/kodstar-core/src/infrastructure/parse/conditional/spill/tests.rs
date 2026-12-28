// Purpose: spill의 해시 충돌 정확 대조와 디스크 예산 실패 계약 검증.
// Pattern: Unit Test.
// Usage: conditional spill adapter의 private SQLite 자원으로 실행.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/spill.rs.

use super::*;
use crate::domain::facts::Fact;

fn module(name: impl Into<String>) -> Fact {
    Fact::Module {
        name: name.into(),
        declaration_only: false,
    }
}

#[test]
fn digest_collision_still_compares_every_key_byte() -> Result<()> {
    let cancel = Cancellation::default();
    let spill = Spill::new(8192)?;
    let a = module("abcd".repeat(5000));
    let b = module("abce".repeat(5000));
    spill.insert(&a, 9, &cancel)?;
    let (digest, _) = stream::digest(&b, &cancel)?;
    spill
        .connection
        .execute("UPDATE keys SET digest=?1", [digest.as_bytes().as_slice()])?;
    assert_eq!(spill.find(&b, &cancel)?, None);
    spill.insert(&b, 10, &cancel)?;
    assert_eq!(spill.find(&b, &cancel)?, Some(10));
    Ok(())
}

#[test]
fn chunk_write_exhaustion_is_a_limit_failure() -> Result<()> {
    let cancel = Cancellation::default();
    let spill = Spill::new(4096)?;
    let error = spill
        .insert(&module("x".repeat(256 * 1024)), 1, &cancel)
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Limit);
    Ok(())
}

#[test]
fn optional_fields_and_chunk_boundaries_distinguish_binding_targets() -> Result<()> {
    use crate::domain::{facts::Binding, source::SourceSpan};

    let spill = Spill::new(16384)?;
    let cancel = Cancellation::default();
    let binding = |target, module| {
        Fact::Binding(Binding {
            scope: 0,
            name: "이름".repeat(4096),
            target,
            module,
            imported_name: None,
            type_name: None,
            kind: "local",
            span: SourceSpan::at(b"abc", 0, 3),
        })
    };
    spill.insert(&binding(None, None), 8, &cancel)?;
    assert_eq!(spill.find(&binding(Some(0), None), &cancel)?, None);
    assert_eq!(
        spill.find(&binding(None, Some(String::new())), &cancel)?,
        None
    );
    assert_eq!(spill.find(&binding(None, None), &cancel)?, Some(8));
    Ok(())
}

#[test]
fn similar_keys_at_the_inline_boundary_remain_distinct() -> Result<()> {
    let cancel = Cancellation::default();
    let spill = Spill::new(8192)?;
    for n in 500..520 {
        let key = module("x".repeat(n));
        assert_eq!(spill.find(&key, &cancel)?, None);
        spill.insert(&key, n as u32, &cancel)?;
    }
    for n in 500..520 {
        assert_eq!(spill.find(&module("x".repeat(n)), &cancel)?, Some(n as u32));
    }
    Ok(())
}
