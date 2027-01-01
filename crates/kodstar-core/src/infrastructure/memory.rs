// Purpose: 대규모 분석 단계가 끝나면 할당자가 보류한 빈 페이지를 반환한다.
// Pattern: Platform Adapter.
// Usage: 파서와 조회 작업자들이 합류한 뒤에만 호출한다.
// Related: crates/kodstar-core/src/application/analysis/pipeline.rs, crates/kodstar-core/src/application/analysis/resolve/mod.rs.

/// Best effort only. Never needed for correctness or budget accounting.
pub(crate) fn release_unused() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: malloc/malloc.h specifies NULL for all zones and zero for
        // reclaiming unused pages. No application pointer changes ownership.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc detaches only free pages. A zero pad requests no retained tail.
    unsafe {
        nix::libc::malloc_trim(0);
    }
}
