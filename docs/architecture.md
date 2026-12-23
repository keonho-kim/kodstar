# KodStar 아키텍처

[기능 명세](../kodstar-spec.md) · [도구 연동](integrations.md) · [개발](development.md)

CLI, JSONL, MCP는 입력과 권한을 확인한 뒤 같은 [명령](../crates/kodstar-core/src/application/execution/commands.rs)을 단일 바이너리의 분석 엔진에 전달한다. 원문과 분석 결과는 로컬 SQLite에 저장한다.

## 코드의 책임

| 크레이트 | 담당 영역 |
|---|---|
| [kodstar-cli](../crates/kodstar-cli/src) | 인자와 도구 입력 검증, 권한, 설치, 출력과 세션 수명 |
| [kodstar-core](../crates/kodstar-core/src) | 소스 수집과 복원, 정의·관계 분석, 인덱스 갱신과 조회 |
| [kodstar-clang](../crates/kodstar-clang) | 내장 헤더와 체크포인트의 파일을 사용한 C/C++ 의미 분석 |

코어의 [domain](../crates/kodstar-core/src/domain)은 요청·결과와 관계의 의미를 정의한다.
[application](../crates/kodstar-core/src/application)은 작업 순서를 결정하고, [infrastructure](../crates/kodstar-core/src/infrastructure)는 파일·DB·파서 접근을 담당한다.

## SQLite 접근

[이력](../crates/kodstar-core/src/infrastructure/history/schema.rs)과 [인덱스](../crates/kodstar-core/src/infrastructure/index/schema.rs)의 일반 조회·갱신에는 Diesel을 사용한다. [어댑터](../crates/kodstar-core/src/infrastructure/orm.rs)는 기존 rusqlite 연결에서 쿼리를 실행해 트랜잭션과 취소 처리를 공유한다. 트리거, 가상 테이블, 재귀 탐색 등 SQLite 전용 SQL은 담당 Rust 모듈에서 관리한다.

코어는 [그래프 비교 캐시](../crates/kodstar-core/src/application/history/graph/cache.rs)의 요약과 [조건부 분석의 임시 키](../crates/kodstar-core/src/infrastructure/parse/conditional/spill/key.rs)에 Protobuf를 쓴다. CLI·JSONL·MCP의 응답 형식과 원문 이력은 독립적이다.

`graph-diff.sqlite`의 기존 JSON 요약은 읽을 수 있다. 새로운 비교 결과를 저장할 때 요약과 근거, 캐시 버전 2를 한 트랜잭션으로 확정한다. 이전 바이너리에서 이 캐시를 읽지 못하면 해당 프로젝트의 세션을 종료하고 `kodstar cache clean` 후 `kodstar init`으로 분석 캐시를 다시 만든다. 체크포인트는 유지된다.

## 조회 흐름

1. [실행기](../crates/kodstar-core/src/application/execution)가 루트와 설정을 확인하고 현재 파일, 저장된 분석, 지정 체크포인트 중 읽을 대상을 정한다.
2. [이력](../crates/kodstar-core/src/application/history/capture.rs)은 파일을 수집할 때 변경 여부를 판정하고 확정된 체크포인트 ID를 분석기에 전달한다. 최초 수집 이후에는 파일 추가·삭제, 내용·권한·종류 변경을 기록한다. 수정 시각만 바뀌면 새 체크포인트를 만들지 않는다.
3. [분석기](../crates/kodstar-core/src/application/analysis)가 Tree-sitter와 내장 Clang에서 얻은 정의와 사용 위치를 연결한다. 변경의 영향 범위가 불확실하면 재분석 범위를 넓힌다.
4. [조회](../crates/kodstar-core/src/application/query)는 한 분석 세대에서 심볼과 관계를 읽고 `QuerySink`에 메타데이터, 결과 행, 요약을 보낸다.

Rust 단일 언어 프로젝트에서 함수 선언이 바뀌면 [변경 범위](../crates/kodstar-core/src/infrastructure/index/invalidation/static_modules.rs)를 확인해 해당 함수와 관련된 참조를 다시 해석한다. 이전에 대상을 찾지 못한 참조도 포함한다. 타입 소유권이나 가져오기 경로가 바뀔 수 있으면 전체 관계를 다시 계산한다.

Rust 전체 해석에서는 메모리 한도 안에서 후보와 조회 기록을 보관한다. 한도를 넘으면 SQLite를 사용하며 같은 트랜잭션과 저장 형식을 유지한다.

## 동시 실행과 복구

- 이력 저장과 분석 갱신은 별도로 커밋한다. 분석이 실패해도 저장한 소스와 마지막 정상 분석을 유지한다.
- 같은 엔진에서 수집 전에 도착한 동일 조건의 조회는 갱신을 공유할 수 있다. 각 요청은 읽기 전에 저장소와 분석 시점을 검증한다.
- 저장 조회는 같은 SQLite 스냅샷에서 읽은 세대와 저장소·체크포인트 정보를 함께 검증한다. 캐시 사용권이 유지되는 동안 정리 작업이 해당 인덱스를 삭제할 수 없다.
- 복원과 브랜치 전환은 현재 변경을 보존하고 충돌을 검사한 뒤 파일을 바꾼다. 중단되면 적용 기록과 실제 파일을 대조한다. MCP는 복구가 필요한 경우 로컬 처리를 요구한다.

[JSONL](../crates/kodstar-cli/src/session)은 요청을 순서대로 실행한다.
[MCP](../crates/kodstar-cli/src/mcp)는 권한에 따라 호출을 제한하고 동시 작업 수와 응답 크기를 관리한다. 프로그램을 제거하기 전에 다른 세션이 실행 중인지 확인한다.
