# KodStar 개발

[개발 원칙](../AGENTS.md) · [기능 명세](../kodstar-spec.md) · [아키텍처](architecture.md)

## 개발 환경

배포 바이너리로 사용하려면 [설치 안내](../README.md#install)를 따른다. 소스 빌드에는 아래 도구가 필요하다.

| 항목 | 준비 사항 |
|---|---|
| Rust | rustup과 [고정 도구 체인](../rust-toolchain.toml) |
| C/C++ | macOS는 Xcode Command Line Tools, Linux는 C/C++ 빌드 도구 |
| LLVM/Clang | 23.1.7 헤더와 정적 라이브러리. 자동 탐색이 안 되면 `LLVM_CONFIG_PATH`에 `llvm-config` 경로 지정 |
| macOS 헤더 | 같은 LLVM의 libc++와 대상별 `__config_site`, Zig 0.17.1의 Darwin 헤더. 필요하면 `KODSTAR_ZIG_LIB_PATH`에 Zig 라이브러리 디렉터리 지정 |

## 빌드와 설치

저장소 루트에서 실행한다.

```sh
rustup show active-toolchain
cargo build --workspace --locked
./target/debug/kodstar --help
```

최적화 빌드는 `cargo build --release --locked -p kodstar-cli`로 만든다.
사용자 계정에 설치할 때는 `./install.sh`를 실행한다. 실행 파일은 `~/.local/bin/kodstar`에 설치된다.

## 검증

```sh
python3 -B scripts/checks/source.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

빌드와 설치 테스트는 같은 실행 파일을 사용하므로 순서대로 실행한다.
변경한 영역에 맞춰 다음 검사를 추가한다.

| 변경 영역 | 확인 방법 |
|---|---|
| 설치·세션·MCP | [프로세스 검사](../scripts/checks)에 빌드한 실행 파일의 절대 경로를 전달한다. |
| Rust 관계 해석 | `cargo bench --locked --profile dist -p kodstar-core --bench engine -- rust_resolution --noplot`으로 최초 구축과 함수 이름 변경을 측정한다. |
| 조회 성능 | [비교 스크립트](../scripts/benchmarks/query_latency.py)로 같은 빌드 프로필의 두 실행 파일을 비교한다. |
| 문법 | [파서 생성기](../scripts/grammars/generate.py)의 `--check`로 원본과 생성 결과를 확인한다. |
| 의존성 | [lockfile](../Cargo.lock), [출처와 고지](../LICENSES), [라이선스 정책](../.config/deny.toml)을 대조한다. |

```sh
python3 -B scripts/checks/mcp.py "$PWD/target/release/kodstar"
python3 -B scripts/benchmarks/query_latency.py --baseline /path/to/before \
  --candidate target/release/kodstar --output /tmp/kodstar-latency.json
```

상세 출력의 `resolution statement sample`은 해석이 끝난 시점의 고정 SQL(`fixed`)과 풀에 남은 SQL(`retained`)의 실행·스캔·정렬·재준비 횟수 및 메모리를 보여 준다. 반환되지 않았거나 이미 퇴출된 SQL은 포함하지 않는다.

시간은 결과가 일치할 때 비교한다. macOS에서는 `direct_ms`가 직접 실행, `runs_ms`가 측정 도구를 거친 실행이다.
문서만 바꾼 경우 상대 링크, 예시와 `git diff --check`를 확인한다.

Diesel의 SQLite 바인딩 수집 API는 버전 간 호환이 보장되지 않아 버전을 고정한다. 변경할 때는 `cargo tree --locked -i libsqlite3-sys`로 SQLite 링크가 하나인지 확인하고, [어댑터](../crates/kodstar-core/src/infrastructure/orm.rs)의 매개변수 처리와 체크아웃 롤백, 이전 DB 호환성, [동시 조회](../scripts/benchmarks/concurrency.py)를 다시 검증한다.

## 배포

[Release 워크플로](../.github/workflows/release.yml)는 macOS Apple Silicon과 Linux x86-64용 패키지를 만든다.
[도구 준비](../scripts/release/toolchain.sh)와 [패키지 검사](../scripts/release/package.py)를 거쳐 설치, 내장 Clang, MCP 동작을 확인한다. 게시하려면 `main`에서 `publish`를 선택한다.
