// Purpose: 제외 이벤트 필터가 rename·overflow·불명 경로의 재스캔을 보존하는지 검증.
// Pattern: Boundary Regression Test.
// Usage: watch adapter가 두 플랫폼의 callback과 같은 신호 처리를 검사.
// Related: crates/kodstar-core/src/infrastructure/watch.rs, crates/kodstar-core/src/infrastructure/scan/policy.rs.

use super::*;

#[test]
fn excluded_events_do_not_hide_overflow_or_renames_into_source() -> Result<()> {
    let signal = Signal {
        settings: Path::new("/project/.kodstar/config.toml").to_owned(),
        policy: Policy::new(
            Path::new("/project"),
            Path::new("/cache"),
            &["generated".into()],
        )?,
        dirty: AtomicBool::new(false),
        error: Mutex::new(None),
    };
    let ignored = Path::new("/project/target/log");
    let take = || signal.dirty.swap(false, Ordering::AcqRel);
    signal.event(
        [Path::new("/project/.kodstar/index.sqlite-wal")],
        false,
        false,
    );
    assert!(!take());
    signal.event([Path::new("/project/.kodstar/config.toml")], false, false);
    assert!(take());
    signal.event([ignored], false, false);
    assert!(!take());
    signal.event([Path::new("/project/vendor/lib/deps.php")], false, false);
    assert!(!take());
    signal.event(
        [Path::new("/project/tests/Fixtures/a/vendor/test.php")],
        false,
        false,
    );
    assert!(take());
    signal.event([ignored], false, true);
    assert!(take());
    assert!(signal.error.lock().unwrap().take().is_some());
    signal.event(
        [
            Path::new("/project/generated/api.rs"),
            Path::new("/project/src/api.rs"),
        ],
        false,
        false,
    );
    assert!(take());
    signal.event([], false, false);
    assert!(take());
    signal.event([Path::new("/project/.gitignore")], false, false);
    assert!(take());
    Ok(())
}
