// Purpose: 선언과 정의의 병합·삭제 및 비UTF-8 경로 표시 검증.
// Pattern: Storage Regression Test.
// Usage: engine 통합 테스트가 관계 조회와 경로 원본을 확인.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/tests/support/snapshot.rs.

use crate::support::{snapshot::normalized_index, *};
use kodstar_core::Query;

#[test]
fn removing_a_definition_keeps_the_call_linked_to_its_declaration() -> TestResult {
    let p = Project::new()?;
    p.write("main.c", "int target(int input); int target(int input){return input;} int caller(){return target(1);}")?;
    p.build(false)?;
    let definitions = || -> std::result::Result<usize, Box<dyn std::error::Error>> {
        let rows = p.query(Query::Deps {
            selector: selector("main.c", "caller"),
        })?;
        let target = relationships(&rows)
            .into_iter()
            .find_map(|r| r.target.as_ref())
            .ok_or("target")?;
        assert_eq!(target.name, "target");
        Ok(target.definitions.len())
    };
    assert_eq!(definitions()?, 2);
    p.write(
        "main.c",
        "int target(int input); int caller(){return target(1);}",
    )?;
    let partial = p.build(false)?;
    // Only merged symbols carry an additional list of definition locations.
    assert_eq!(definitions()?, 0);
    assert_eq!(
        normalized_index(&partial)?,
        normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn derived_path_display_preserves_non_utf8_byte_identity() -> TestResult {
    let p = Project::new()?;
    p.write("api.py", "def target(): pass\n")?;
    let report = p.build(false)?;
    let c = rusqlite::Connection::open(std::path::Path::new(&report.cache).join("index.sqlite"))?;
    crate::support::postings::register(&c)?;
    // Exercise stored Unix bytes independently of filesystems that reject invalid UTF-8.
    c.execute(
        "UPDATE files SET path=?1 WHERE language='python'",
        [b"api-\xff.py".as_slice()],
    )?;
    let (bytes, display): (Vec<u8>, String) = c.query_row(
        "SELECT path,display_path FROM files WHERE language='python'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(bytes, b"api-\xff.py");
    assert_eq!(display, "api-\u{fffd}.py");
    Ok(())
}
