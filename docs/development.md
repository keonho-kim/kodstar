# KodStar 개발

[개발 원칙](../AGENTS.md) · [기능 명세](../kodstar-spec.md) · [아키텍처](architecture.md)

## 개발 환경

배포 바이너리로 사용하려면 [설치 안내](../README.md#install)를 따른다. 소스 빌드에는 아래 도구가 필요하다.

| 항목 | 준비 사항 |
|---|---|
| Rust | rustup과 [고정 도구 체인](../rust-toolchain.toml) |
| C/C++ | macOS는 Xcode Command Line Tools, Linux는 C/C++ 빌드 도구 |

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

소스 검사는 500줄부터 책임 분리 검토 대상을 표시하고, 600줄을 초과하면 실패한다.

빌드가 끝난 뒤 변경한 영역에 맞춰 다음 검사를 추가한다.

| 변경 영역 | 확인 방법 |
|---|---|
| 설치·MCP 전송·권한 | [프로세스 검사](../scripts/checks)에 빌드한 실행 파일의 절대 경로를 전달한다. |
| 성능 | 같은 빌드 프로필과 입력으로 [분석·조회](../scripts/benchmarks) 결과가 일치하는지 확인한 뒤 실행 시간을 비교한다. 저장 위치나 인덱스 형식이 다르면 `graph.py`에 `--independent-indexes`를 준다. |
| 문법 | [파서 생성기](../scripts/grammars/generate.py)의 `--check`로 원본과 생성 결과를 확인한다. |
| 의존성 | [lockfile](../Cargo.lock), [출처와 고지](../LICENSES), [라이선스 정책](../.config/deny.toml)을 대조한다. |

C/C++ 문법을 바꿀 때는 각 vendor 디렉터리의 `patch.json`과 [공통 스캐너](../vendor/tree-sitter-c/src/macro_scanner.h)를 수정한다. `SOURCE.json`에 명시한 버전의 Tree-sitter로 `python3 scripts/grammars/generate.py --grammar tree-sitter-c --tree-sitter /path/to/tree-sitter`를 실행한다. [C++ 의존성](../vendor/tree-sitter-cpp/SOURCE.json)의 C 문법·스캐너 해시를 맞추고 `--grammar tree-sitter-cpp`로 다시 생성한 뒤 `--check`로 검증한다. 업스트림 문법과 생성된 파서 테이블은 재현성을 위해 파일을 나누지 않는다.

Diesel 버전을 바꾸면 `cargo tree --locked -i libsqlite3-sys`로 SQLite 링크가 하나인지 확인한다. [바인딩 처리](../crates/kodstar-core/src/infrastructure/orm.rs), 갱신 실패 시 롤백, 캐시 형식 검사와 [동시 조회](../scripts/benchmarks/concurrency.py)도 검증한다.

## 배포

[Release 워크플로](../.github/workflows/release.yml)는 macOS Apple Silicon과 Linux x86-64에서 고정된 Rust 도구 체인으로 배포 바이너리를 빌드한다. [패키지 검사](../scripts/release/package.py)는 아카이브를 풀어 임시 홈에 설치한 뒤 C++ 오버로드 조회, MCP, 제거를 확인한다.

알파 배포는 Cargo의 `X.Y.Z-aYYYYMMDD`를 공개 태그 `vX.Y.ZaYYYYMMDD`로 변환한다. [.github/release.md](../.github/release.md)에 해당 태그와 변경 내용을 작성하고 README의 다운로드 링크를 맞춘다. GitHub 사전 릴리즈로 게시하려면 `main`에서 `publish`를 선택한다. 워크스페이스 버전의 태그가 이미 있으면 빌드 전에 중단한다. 두 패키지가 통과하면 실행 대상 커밋에 태그를 만들고 아카이브와 `SHA256SUMS`를 게시한다. 태그 생성 후 게시가 중단되면 기존 태그의 커밋과 릴리즈 상태를 확인한 뒤 같은 실행의 검증된 산출물로 게시를 마무리한다.
