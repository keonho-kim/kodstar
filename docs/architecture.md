# KodStar 아키텍처

[기능 명세](../kodstar-spec.md) · [도구 연동](integrations.md) · [개발](development.md)

CLI, JSONL, MCP는 입력과 권한을 확인한 뒤 같은 [명령](../crates/kodstar-core/src/application/execution/commands.rs)을 단일 바이너리의 분석 엔진에 전달한다. 엔진은 작업 파일을 읽고 사용자 홈에 파일 메타데이터와 분석 결과를 저장한다.

## 코드의 책임

| 크레이트 | 담당 영역 |
|---|---|
| [kodstar-cli](../crates/kodstar-cli/src) | 인자와 도구 입력 검증, 권한, 설치, 출력과 세션 수명 |
| [kodstar-core](../crates/kodstar-core/src) | 파일 변경 감지, 정의·관계 분석, 인덱스 갱신과 조회 |
| [kodstar-clang](../crates/kodstar-clang) | 내장 헤더와 검증한 프로젝트 파일을 사용한 C/C++ 의미 분석 |

코어의 [domain](../crates/kodstar-core/src/domain)은 요청·결과와 관계의 의미를 정의한다.
[application](../crates/kodstar-core/src/application)은 작업 순서를 결정하고, [infrastructure](../crates/kodstar-core/src/infrastructure)는 파일·DB·파서 접근을 담당한다.

## 로컬 저장소

[`~/.kodstar/projects.sqlite`](../crates/kodstar-core/src/infrastructure/installation/mod.rs)는 등록된 프로젝트의 절대 경로와 디렉터리의 장치 번호·inode를 기록한다. 같은 경로의 디렉터리가 교체되면 다시 등록해야 한다.

프로젝트별 캐시는 `~/.kodstar/<key>/`에 둔다.

| 파일 | 역할 |
|---|---|
| [`inventory.sqlite`](../crates/kodstar-core/src/infrastructure/inventory/mod.rs) | 현재 파일의 상대 경로, 메타데이터, 내용 해시, 디렉터리 정보와 최근 변경 목록 |
| [`index.sqlite`](../crates/kodstar-core/src/infrastructure/index/schema.rs) | 분석 세대, 심볼, 관계, 검색 키와 진단 정보 |
| `writer.lock` · `lease.lock` | 갱신 직렬화와 사용 중인 캐시 보호 |

[Diesel 어댑터](../crates/kodstar-core/src/infrastructure/orm.rs)는 rusqlite 연결에서 트랜잭션과 취소 처리를 공유한다. 트리거·가상 테이블·재귀 탐색에 필요한 SQL은 해당 Rust 모듈에서 관리한다. [조건부 분석의 임시 키](../crates/kodstar-core/src/infrastructure/parse/conditional/spill/key.rs)는 Protobuf로 기록한다.

새 분석 DB는 8KiB 페이지를 사용하며 기존 DB의 페이지 크기는 유지한다. [구문 저장](../crates/kodstar-core/src/infrastructure/index/facts.rs)은 스코프를 먼저 기록하고 바인딩과 사용 위치를 묶어 쓴다. 파일 128개 이상을 처음 인덱싱할 때 작업자가 4개 이상이면 [보조 인덱스](../crates/kodstar-core/src/infrastructure/index/records/mod.rs) 7개를 구문 저장 직후에 만든다. 기본 키, 고유 제약, 외래 키와 중복 선언 검사에 필요한 인덱스는 계속 유지한다.

전체 파일을 분석할 때는 [문자열 참조 수](../crates/kodstar-core/src/infrastructure/index/atoms/batch.rs)를 일괄 계산한다. 누락된 참조를 검사하고 증분 갱신용 트리거를 복구한 뒤 같은 트랜잭션에서 공개한다. 취소하거나 실패하면 스키마와 데이터가 함께 롤백된다.

## 조회 흐름

1. [실행기](../crates/kodstar-core/src/application/execution)가 프로젝트와 설정을 확인한다. 저장 조회는 파일 검사를 생략하고 마지막으로 공개된 분석 세대를 읽는다.
2. [파일 검사](../crates/kodstar-core/src/infrastructure/inventory/refresh.rs)는 경로와 메타데이터를 대조하고 변경 후보의 해시를 계산한다. `--verify`는 전체 파일의 해시를 다시 계산한다. 분석에 사용할 파일을 읽을 때 [원본](../crates/kodstar-core/src/infrastructure/inventory/source.rs)이 바뀌었으면 갱신을 중단한다.
3. [분석기](../crates/kodstar-core/src/application/analysis)가 Tree-sitter와 내장 Clang에서 얻은 정의와 사용 위치를 연결한다. 변경의 영향 범위가 불확실하면 재분석 범위를 넓힌다.
4. [조회](../crates/kodstar-core/src/application/query)는 한 분석 세대에서 심볼과 관계를 읽고 `QuerySink`에 메타데이터, 결과 행, 요약을 보낸다.

[파일 목록 재사용](../crates/kodstar-core/src/infrastructure/inventory/listing.rs)은 디렉터리 구성과 제외 규칙, 경로 목록을 검증한 경우에만 허용한다. 이때도 파일별 메타데이터는 모두 확인한다. 하위 디렉터리에 별도 무시 규칙이 있거나 검사 한도를 넘으면 전체 트리를 순회한다. `--verify`는 항상 전체 순회를 사용한다.

[증분 입력](../crates/kodstar-core/src/application/analysis/incremental/inputs.rs)이 파일 하나로 확정되면 쓰기 연결에서 이전 상태를 읽고 파싱을 시작한다. 여러 입력을 병렬 처리할 때는 별도 읽기 연결로 이전 세대를 탐색한다.

Rust 단일 언어 프로젝트에서 함수 선언이 바뀌면 [변경 범위](../crates/kodstar-core/src/infrastructure/index/invalidation/static_modules.rs)를 확인해 해당 함수와 관련된 참조를 다시 해석한다. 이전에 대상을 찾지 못한 참조도 포함한다. 타입 소유권이나 가져오기 경로가 바뀔 수 있으면 전체 관계와 조회 근거 사전을 다시 계산한다.

모든 언어에서 [파일별 스코프](../crates/kodstar-core/src/application/analysis/resolve/scopes.rs), 이름, 로컬 심볼을 메모리에 준비한다. 혼합 프로젝트에서는 구문마다 해당 언어의 가시성·가져오기 규칙을 적용한다. 파일이 메모리 한도를 넘거나 다른 파일의 선언이 필요하면 SQLite에서 확인한다. Rust 단일 언어 분석은 조건이 맞으면 [프로젝트 전체 선언](../crates/kodstar-core/src/application/analysis/resolve/rust/index.rs)을 한 번에 읽는다.

상속·구현 관계를 확정하고 PHP trait의 별칭과 제외 규칙을 한 번 계산한다. 대규모 전체 분석에서는 [관계 해석 작업자](../crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs)가 구문을 나눠 처리한다. 쓰기 연결 하나가 결과를 구문 순서대로 합치며 취소·실패 시 기존 세대를 유지한다.

작업자는 쓰기 트랜잭션의 [읽기 전용 스냅샷](../crates/kodstar-core/src/infrastructure/index/snapshot.rs) 하나를 공유한다. 현재 인덱스 크기만큼 임시 공간을 사용할 수 있다. 모든 연결을 연 뒤 파일 이름을 지우고 페이지를 옮기며, 마지막 연결이 닫히면 공간이 반환된다. 작업자 수는 `jobs`와 메모리 예산으로 제한한다. 처리 순서가 결과에 영향을 주거나 임시 공간이 부족하면 순차 처리한다.

빈 관계 저장소에 대량으로 기록할 때는 [역조회 페이지](../crates/kodstar-core/src/infrastructure/index/relations/routing/initial.rs)를 모아 한 번씩 쓴다. 이때 [조회 근거 정렬](../crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs)은 별도 작업자에서 병행할 수 있다. SQLite 쓰기는 한 연결이 담당한다. 부분 갱신이나 예산이 부족한 경우에는 트리거가 블록별로 페이지를 갱신한다.

재수출 해석은 파일과 이름에 맞는 선언을 찾고, 소유 범위를 확인한 뒤 이름을 명시한 선언을 와일드카드(`*`) 선언보다 우선한다.

확정된 내부 관계는 [양방향 인덱스](../crates/kodstar-core/src/infrastructure/index/links.rs)에서 탐색한다. 전체 해석은 이 인덱스를 만들면서 관계 통계를 집계하고, 구현체 후보를 찾을 때도 사용한다. 후보·외부 관계와 해석 근거가 필요한 조회에는 압축된 관계 원본을 사용한다. `doctor`는 두 표현의 일치 여부를 검사한다.

[`impact`](../crates/kodstar-core/src/application/query/traversal/impact.rs)는 파일 안의 정의 또는 지정한 심볼과 그 멤버에서 시작해 들어오는 관계를 따라간다. 전체 심볼이 방문 한도와 대기열 예산에 들어오면 깊이별로 탐색한다. 출력 한도를 넘는 관계가 확보돼도 방문 수는 끝까지 계산한다. 방문 순서에 따라 결과가 달라질 수 있으면 [정렬된 탐색](../crates/kodstar-core/src/application/query/traversal.rs)을 사용한다.

## 동시 실행과 복구

- [같은 엔진에서 갱신을 공유](../crates/kodstar-core/src/application/execution/refresh.rs)하려면 스캔 전에 요청이 도착하고 프로젝트·설정·검사 방식이 같아야 한다. 각 요청은 공개된 분석 세대와 파일 목록의 식별자를 확인한다.
- 파일 목록과 분석 결과는 각각 트랜잭션으로 확정한다. 갱신이 실패하면 마지막 정상 분석을 유지한다. 조회는 SQLite 스냅샷을 확보한 뒤 쓰기 잠금을 풀고 결과를 전송한다.
- 엔진은 [읽기 전용 연결](../crates/kodstar-core/src/infrastructure/index/idle.rs) 하나와 빈 탐색 테이블을 재사용한다. 최신성을 검사하는 조회도 기존 인덱스를 먼저 읽는다. 분석 갱신이 필요하면 프로젝트 쓰기 잠금을 유지한 채 쓰기 연결을 열고 작업이 끝나면 닫는다.
- 요청마다 새 읽기 트랜잭션을 열고 종료 시 필터와 방문 기록을 폐기한다. 캐시 파일이나 메모리 설정이 달라지면 연결을 다시 연다.
- 손상되거나 호환되지 않는 데이터는 자동으로 덮어쓰지 않는다. 캐시를 다시 만들려면 [설정과 데이터 관리](../kodstar-spec.md#설정과-데이터-관리)를 따른다.

[파일 감시](../crates/kodstar-core/src/infrastructure/watch.rs)는 변경 신호를 모아 다시 스캔한다. macOS에서는 감시를 시작할 때만 FSEvents를 불러오고 Linux에서는 `notify`를 사용한다.

[JSONL](../crates/kodstar-cli/src/session)은 요청을 순서대로 실행한다.
[MCP](../crates/kodstar-cli/src/mcp)는 최대 4개 작업을 실행하고 16개를 대기시킨다. 갱신 등은 동시에 2개까지만 실행한다. 대기열이 가득 차도 저장된 코드와 상태를 읽는 요청은 빈 작업자가 있으면 바로 실행한다. 프로그램을 제거하기 전에 다른 세션이 실행 중인지 확인한다.
