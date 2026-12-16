# KodStar 아키텍처

[기능 명세](../kodstar-spec.md) · [도구 연동](integrations.md) · [개발](development.md)

KodStar는 한 실행 파일 안에서 CLI, JSONL, MCP 요청을 같은 분석 엔진으로 처리한다. 원문과 분석 결과는 로컬 SQLite에 저장한다.

## 코드의 책임

| 크레이트 | 담당 영역 |
|---|---|
| [kodstar-cli](../crates/kodstar-cli/src) | 인자와 도구 입력 검증, 권한, 설치, 출력과 세션 수명 |
| [kodstar-core](../crates/kodstar-core/src) | 소스 수집과 복원, 정의·관계 분석, 인덱스 갱신과 조회 |
| [kodstar-clang](../crates/kodstar-clang) | 내장 헤더와 체크포인트의 파일을 사용한 C/C++ 의미 분석 |

코어의 [domain](../crates/kodstar-core/src/domain)은 요청·결과와 관계의 의미를 정의한다.
[application](../crates/kodstar-core/src/application)은 작업 순서를 결정하고, [infrastructure](../crates/kodstar-core/src/infrastructure)는 파일·DB·파서 접근을 담당한다.

## SQLite 접근

[이력](../crates/kodstar-core/src/infrastructure/history/schema.rs)과 [인덱스](../crates/kodstar-core/src/infrastructure/index/schema.rs)의 일반 조회·갱신에는 Diesel의 테이블 정의와 모델을 사용한다. [어댑터](../crates/kodstar-core/src/infrastructure/orm.rs)는 Diesel이 만든 쿼리와 바인딩을 호출자가 보유한 rusqlite 연결에서 실행한다. 이 방식으로 트랜잭션, 임시 테이블, 잠금 대기와 취소 처리를 공유한다.

SQLite 제약·트리거·가상 테이블, 재귀 탐색과 반복 실행하는 일괄 처리 쿼리는 담당 Rust 모듈에서 직접 관리한다. 설치하거나 실행할 때 별도 SQL 파일이나 마이그레이션 도구가 필요하지 않다.

## 조회 흐름

1. [실행기](../crates/kodstar-core/src/application/execution)가 루트와 설정을 확인하고 현재 파일, 저장된 분석, 지정 체크포인트 중 읽을 대상을 정한다.
2. [이력](../crates/kodstar-core/src/application/history)이 저장된 변경을 수집한다. 추적 상태가 바뀌면 원문을 체크포인트로 보존한다.
3. [분석기](../crates/kodstar-core/src/application/analysis)가 Tree-sitter와 내장 Clang에서 얻은 정의와 사용 위치를 연결한다. 변경의 영향 범위가 불확실하면 재분석 범위를 넓힌다.
4. [조회](../crates/kodstar-core/src/application/query)는 한 분석 세대에서 심볼과 관계를 읽고 `QuerySink`에 메타데이터, 결과 행, 요약을 보낸다.

Rust 단일 언어 프로젝트에서는 [변경 전후 검사](../crates/kodstar-core/src/infrastructure/index/invalidation/static_modules.rs)를 통과한 함수 파일과 그 파일을 참조했거나 찾지 못했던 코드만 다시 연결한다. 타입 소유권이나 가져오기 경로가 바뀔 수 있으면 전체 관계를 다시 계산한다. 지역 이름과 상위 스코프는 현재 파일 안에서만 재사용한다.

Rust 전체 해석에서는 소유자와 상속 관계가 정해지면 모듈과 한정 이름을 [읽기 전용 후보 인덱스](../crates/kodstar-core/src/application/analysis/resolve/rust/index.rs)에서 찾는다. 별칭이 있거나 예산이 부족하면 SQLite를 사용한다. 후보는 결과 저장 전에 해제한다.

분석기는 행 ID가 즉시 필요하지 않은 바인딩과 사용 위치를 묶어 저장한다. Rust 최초 구축에서는 [조회 기록 버퍼](../crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs)에 성공과 실패를 함께 모은다. 한도를 넘으면 입력 순서대로 SQLite에 옮긴다. 두 경로는 같은 트랜잭션과 저장 형식을 사용한다.

구문 저장과 관계 해석은 [고정 SQL](../crates/kodstar-core/src/infrastructure/index/fixed.rs)의 바인딩 해제와 메모리 측정 규칙을 공유하고, 단계별로 예산을 관리한다. [동적 SQL 캐시](../crates/kodstar-core/src/infrastructure/index/cached.rs)는 사용 중인 커서를 제외하고 오래된 문장부터 비운다.

## 동시 실행과 복구

- 이력 저장과 분석 갱신은 별도로 커밋한다. 분석이 실패해도 저장한 소스와 마지막 정상 분석을 유지한다.
- 같은 엔진에서 수집 전에 도착한 동일 조건의 조회는 갱신을 공유할 수 있다. 각 요청은 읽기 전에 저장소와 분석 시점을 검증한다.
- 저장 조회는 검증한 SQLite 스냅샷을 읽는다. 캐시 사용권이 유지되는 동안 정리 작업이 해당 인덱스를 삭제할 수 없다.
- 복원과 브랜치 전환은 현재 변경을 보존하고 충돌을 검사한 뒤 파일을 바꾼다. 중단되면 적용 기록과 실제 파일을 대조한다. MCP는 복구가 필요한 경우 로컬 처리를 요구한다.

[JSONL](../crates/kodstar-cli/src/session)은 요청을 순서대로 실행한다.
[MCP](../crates/kodstar-cli/src/mcp)는 권한에 따라 호출을 제한하고 동시 작업 수와 응답 크기를 관리한다. 프로그램을 제거하기 전에 다른 세션이 실행 중인지 확인한다.
