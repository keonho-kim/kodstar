// Purpose: CLI 실행 파일의 타깃별 링크 설정과 내장 고지를 준비한다.
// Pattern: Build Adapter.
// Usage: Cargo가 kodstar 바이너리를 빌드할 때 실행한다.
// Related: crates/kodstar-cli/src/output/licenses.rs, LICENSES/third-party-notices.txt, scripts/release/package.py.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("CARGO_CFG_TARGET_OS")? == "macos" {
        // No plug-in resolves symbols from the CLI. Keep static Clang/LLVM
        // definitions local so dyld can rebase pointers without symbol lookup.
        println!("cargo:rustc-link-arg-bin=kodstar=-Wl,-no_exported_symbols");
    }

    let source = "../../LICENSES/third-party-notices.txt";
    println!("cargo:rerun-if-changed={source}");
    let bytes = std::fs::read(source)?;
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    std::fs::write(output.join("notices.zst"), zstd::bulk::compress(&bytes, 9)?)?;
    Ok(())
}
