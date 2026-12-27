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

번들 SQLite의 [빌드 설정](../.cargo/config.toml)은 병렬 관계 해석용 [페이지 읽기](https://www.sqlite.org/dbpage.html)를 활성화한다. `LIBSQLITE3_FLAGS`를 직접 설정할 때 `-DSQLITE_ENABLE_DBPAGE_VTAB`를 생략하면 관계 해석은 순차로 실행된다.

## 검증

```sh
python3 -B scripts/checks/source.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

빌드가 끝난 뒤 변경한 영역에 맞춰 다음 검사를 추가한다.

| 변경 영역 | 확인 방법 |
|---|---|
| 설치·세션·MCP | [프로세스 검사](../scripts/checks)에 빌드한 실행 파일의 절대 경로를 전달한다. |
| 성능 | 같은 빌드 프로필과 입력으로 [분석·조회](../scripts/benchmarks) 결과가 일치하는지 확인한 뒤 실행 시간을 비교한다. 인덱스 형식이 다르면 `graph.py`에 `--independent-indexes`를 준다. |
| 문법 | [파서 생성기](../scripts/grammars/generate.py)의 `--check`로 원본과 생성 결과를 확인한다. |
| 의존성 | [lockfile](../Cargo.lock), [출처와 고지](../LICENSES), [라이선스 정책](../.config/deny.toml)을 대조한다. |

Diesel 버전을 바꾸면 `cargo tree --locked -i libsqlite3-sys`로 SQLite 링크가 하나인지 확인한다. [바인딩 처리](../crates/kodstar-core/src/infrastructure/orm.rs), 갱신 실패 시 롤백, 캐시 형식 검사와 [동시 조회](../scripts/benchmarks/concurrency.py)도 검증한다.

## 배포

[Release 워크플로](../.github/workflows/release.yml)는 기본적으로 macOS Apple Silicon과 Linux x86-64용 아카이브를 만들어 검증만 한다. [도구 준비](../scripts/release/toolchain.sh)에서 캐시된 원본도 SHA-256으로 확인한다. [패키지 검사](../scripts/release/package.py)는 아카이브를 풀어 임시 홈에 설치한 뒤 내장 Clang, MCP, 제거를 확인한다.

게시하려면 `main`에서 `publish`를 선택한다. 워크스페이스 버전의 태그가 이미 있으면 빌드 전에 중단한다. 두 패키지가 통과하면 실행 대상 커밋에 태그를 만들고 아카이브와 `SHA256SUMS`를 게시한다. 태그 생성 후 게시가 중단되면 기존 태그의 커밋과 릴리즈 상태를 확인한 뒤 같은 실행의 검증된 산출물로 게시를 마무리한다.
