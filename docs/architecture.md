# KodStar 아키텍처

[기능 명세](../kodstar-spec.md) · [도구 연동](integrations.md) · [개발](development.md)

CLI, JSONL, MCP는 입력과 권한을 확인한 뒤 같은 [명령](../crates/kodstar-core/src/application/execution/commands.rs)을 단일 바이너리의 분석 엔진에 전달한다. 엔진은 작업 파일을 읽고 사용자 홈에 파일 메타데이터와 분석 결과를 저장한다.

## 코드의 책임

| 크레이트 | 담당 영역 |
|---|---|
| [kodstar-cli](../crates/kodstar-cli/src) | 인자와 도구 입력 검증, 권한, 설치, 출력과 세션 수명 |
| [kodstar-core](../crates/kodstar-core/src) | 파일 변경 감지, 정의·관계 분석, 인덱스 갱신과 조회 |

코어의 [domain](../crates/kodstar-core/src/domain)은 요청·결과와 관계의 의미를 정의한다.
[application](../crates/kodstar-core/src/application)은 작업 순서를 결정하고, [infrastructure](../crates/kodstar-core/src/infrastructure)는 파일·DB·파서 접근을 담당한다.

| 모듈 | 책임 경계 |
|---|---|
| 분석 | [설정](../crates/kodstar-core/src/application/analysis/configurations)은 프로젝트 소속을 결정한다. [추출 작업자](../crates/kodstar-core/src/application/analysis/workers/extraction.rs)는 파일별 사실을 만들고 [쓰기 담당자](../crates/kodstar-core/src/application/analysis/pipeline/writer.rs)가 갱신을 마무리한다. |
| 관계 해석 | [입력 분류](../crates/kodstar-core/src/application/analysis/resolve/inputs.rs)는 언어와 표기를 구분한다. [파일 참조](../crates/kodstar-core/src/application/analysis/resolve/inputs/files.rs)와 [템플릿 참조](../crates/kodstar-core/src/application/analysis/resolve/inputs/templates.rs)는 각자 후보와 판정 근거를 정한다. |
| 조회 | [그래프 조회](../crates/kodstar-core/src/application/query/graph.rs)는 시작점과 탐색 범위를 정한다. [관계 행](../crates/kodstar-core/src/application/query/relationships/rows.rs)은 [심볼 복원](../crates/kodstar-core/src/infrastructure/index/reader/row.rs)을 거쳐 출력된다. |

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
3. [분석기](../crates/kodstar-core/src/application/analysis)가 Tree-sitter의 구문 트리에서 얻은 정의와 사용 위치를 연결한다. 변경의 영향 범위가 불확실하면 관계 해석 범위를 넓힌다.
4. [조회](../crates/kodstar-core/src/application/query)는 한 분석 세대에서 심볼과 관계를 읽고 `QuerySink`에 메타데이터, 결과 행, 요약을 보낸다.

[파일 목록 재사용](../crates/kodstar-core/src/infrastructure/inventory/listing.rs)은 디렉터리 구성과 제외 규칙, 경로 목록을 검증한 경우에만 허용한다. 이때도 파일별 메타데이터는 모두 확인한다. 하위 디렉터리에 별도 무시 규칙이 있거나 검사 한도를 넘으면 전체 트리를 순회한다. `--verify`는 항상 전체 순회를 사용한다.

[증분 입력](../crates/kodstar-core/src/application/analysis/incremental/inputs.rs)이 파일 하나로 확정되면 쓰기 연결에서 이전 상태를 읽고 파싱을 시작한다. 여러 입력을 병렬 처리할 때는 별도 읽기 연결로 이전 세대를 탐색한다.

Rust 단일 언어 프로젝트에서 함수 선언이 바뀌면 [변경 범위](../crates/kodstar-core/src/infrastructure/index/invalidation/static_modules.rs)를 확인해 해당 함수와 관련된 참조를 다시 해석한다. 이전에 대상을 찾지 못한 참조도 포함한다. 타입 소유권이나 가져오기 경로가 바뀔 수 있으면 전체 관계와 조회 근거 사전을 다시 계산한다.

C/C++은 헤더와 구현 파일을 각각 파싱한다. [헤더 해석기](../crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs)는 직접 포함한 경로와 검색 루트에서 추정한 경로를 구분한다. `<pkg/header.h>`는 상위 디렉터리의 `pkg/include/pkg/header.h`도 확인한다. 추정 경로가 충돌하면 선택하지 않는다. 확정된 포함 경로는 [강결합 요소](../crates/kodstar-core/src/application/analysis/resolve/cxx/components.rs)별로 묶는다. 순환에 속한 헤더는 도달 가능한 파일 집합을 공유한다. 조건부 경로나 추정 경로는 이 집합을 넓히지 않는다. [전역 함수 조회](../crates/kodstar-core/src/application/analysis/resolve/cxx/wildcard.rs)는 호출 위치보다 앞선 포함 경로를 사용한다. 경로 의존성은 해당 include에 기록하고 호출마다 이름의 일치 여부를 남긴다. 다른 헤더의 조건은 해당 이름이 있는 경우에만 영향을 준다. 직접 연결되지 않은 경로는 후보로만 남긴다. 추정한 헤더에만 클래스가 보이면 [가시 멤버](../crates/kodstar-core/src/application/analysis/resolve/cxx/visibility.rs)를 후보로 남기고 소유자를 합치지 않는다. 클래스 외부에서 구현한 메서드는 [필드 타입](../crates/kodstar-core/src/application/analysis/resolve/cxx/fields.rs)을 통해 보이는 멤버를 후보로 찾는다.

[C 문법](../vendor/tree-sitter-c/grammar.js)과 [C++ 문법](../vendor/tree-sitter-cpp/grammar.js)은 선언 수식어, 함수 원형, 열거자 생성, 연산자·타입·빈 인자를 첫 구문 트리에 남긴다. [공통 스캐너](../vendor/tree-sitter-c/src/macro_scanner.h)는 문법이 허용한 위치에서 [주석과 리터럴을 구분하며](../vendor/tree-sitter-c/src/macro_lookahead.h) 최대 4,096자 앞까지 확인하고 식별자만 소비한다. 스캐너는 파일 간 상태를 보관하지 않는다. [열거자 추출기](../crates/kodstar-core/src/infrastructure/parse/cxx/enumerators.rs)는 같은 파일에서 순서와 조건이 맞는 정의를 빌리고, X 매크로의 모든 항목을 검증한 후 호출 위치에 필드를 기록한다.

[지역 매크로 치환](../crates/kodstar-core/src/infrastructure/parse/cxx/expansion.rs)은 같은 파일 안에서 확인한 함수 선언과 복수 호출 등을 제한된 구문으로 변환한다. 각 호출은 별도 스코프에서 인자형을 확인한 뒤 원래 호출의 바이트 범위로 돌려놓는다. [오버로드 판정](../crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs)은 인자형, 수신자의 상수성, 앞서 포함한 헤더의 타입 별칭을 사용한다. 헤더에서 쓰인 숫자 매크로는 직접 포함한 파일들이 한 타입에 동의해야 쓸 수 있다.

[매크로 가시성](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs)은 사용 위치 앞의 정의와 해제, 헤더 포함과 가드를 소스 순서대로 적용한다. 작업자들은 [지시문 색인](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/directives.rs)을 공유한다. 각 작업자는 한 파일에서 지시문 경계를 넘지 않은 동안만 판정을 재사용한다. 중첩 64단계 또는 지시문 2,048건 한도에 닿으면 관계를 확정하지 않는다.

[호출 위치](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/sites.rs)는 포함 경로를 해석한 뒤 결정한다. 포인터 타입 인자를 받는 대문자 호출은 이름 앞부분과 일치하는 미인덱스 시스템 헤더가 앞에 있으면 외부 매크로 후보가 될 수 있다. [요구 조건 검사](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/requirements.rs)와 [호출 판정](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs)은 같은 위치 정보를 사용한다. C 함수 [선언 래퍼](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/headers.rs)는 조건 양쪽과 전달 대상까지 확인한다. C++의 [멤버 호출](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/members.rs)은 겹치는 수식어나 템플릿 제약이 이름을 가리지 않는지 검사한다.

[C/C++ 구문 복구](../crates/kodstar-core/src/infrastructure/parse/cxx/repair/mod.rs)는 [손상된 값 버림 문장](../crates/kodstar-core/src/infrastructure/parse/cxx/repair/discard.rs)의 끝 토큰을 메모리에서만 바꾼다. 재파싱한 트리에 오류가 없고 같은 바이트 범위에 단일 형 변환 문장이 복원됐을 때만 결과를 채택한다. 원문 위치는 파일 진단에 남긴다.

모든 언어의 [파싱 작업자](../crates/kodstar-core/src/application/analysis/workers.rs)는 같은 크기 제한 큐에서 파일을 가져온다. 자동 설정에서는 쓰기 대기열이 차면 동시 처리 수를 줄이고, 입력이 쌓이고 대기열이 비면 하나씩 복귀한다. 메모리 예산은 작업 할당 기준이며 운영체제의 프로세스 RSS 제한과 다르다.

[조건부 구문 분석](../crates/kodstar-core/src/infrastructure/parse/conditional/extraction.rs)은 원래 구문 트리에 오류가 있을 때만 분기별 복구를 시도한다. C/C++에서는 [충돌하지 않는 조건을 묶고](../crates/kodstar-core/src/infrastructure/parse/conditional/bundles.rs) 활성 영역 비트맵으로 중복과 누락을 검사한다. [분기별 사실 병합](../crates/kodstar-core/src/infrastructure/parse/conditional/facts.rs)은 열거자 참조를 포함한 지역 ID를 파일 기준으로 통일한 뒤 중복을 제거한다. [입력 버퍼](../crates/kodstar-core/src/infrastructure/parse/conditional/projection.rs)에는 변경된 구간만 다시 쓰고, 입력이 바뀌면 새 트리를 만든다. [중복 판정](../crates/kodstar-core/src/infrastructure/parse/conditional/spill/registry.rs)은 인코딩한 전체 키를 비교하고 예산을 넘는 키만 임시 저장소에 기록한다. 한도 안에서 확인하지 못한 영역은 부분 분석으로 보고한다. 이전 분석 지문이 없는 파일은 모든 언어에서 [구문 사실을 한 번에 한 묶음씩 전달](../crates/kodstar-core/src/application/analysis/workers/extraction.rs)한다. 추출이 실패하면 같은 트랜잭션에서 해당 파일의 기록을 회수한다.

[파일별 스코프](../crates/kodstar-core/src/application/analysis/resolve/scopes.rs)는 이름·위치와 바인딩 세부 정보를 분리해 저장한다. C/C++의 파일별 입력이 섞이면 [해당 스캔 안에서 재방문한 파일](../crates/kodstar-core/src/application/analysis/resolve/scopes/recent.rs)의 색인을 작업자 예산 안에서 재사용한다. 큰 파일은 상위 스코프만 보관하고 이름을 SQLite에서 찾을 수 있다. Rust 단일 언어 프로젝트는 조건이 맞으면 [전용 인덱스](../crates/kodstar-core/src/application/analysis/resolve/rust/index.rs)에서 기반 관계부터 해석한다.

전체 분석의 공통 경로에서는 상속·구현 관계를 확정한 뒤 [읽기 전용 인덱스](../crates/kodstar-core/src/application/analysis/resolve/catalog.rs)를 작업자들이 공유한다. [PHP](../crates/kodstar-core/src/application/analysis/resolve/catalog/php.rs)는 이름 공간과 멤버 접근 권한을 확인한다. [Java·Kotlin](../crates/kodstar-core/src/application/analysis/resolve/catalog/jvm.rs)은 import 순서와 외부 모듈 후보를 보존한다. 헤더 도달 여부와 부분 분석된 파일·심볼의 [ID 집합](../crates/kodstar-core/src/application/analysis/resolve/sets.rs)은 분포에 따라 정렬 배열과 비트맵 중 작은 쪽을 사용한다. 메모리 예산 안에서 색인을 완성하지 못하거나 상속 탐색이 복잡하면 SQLite에서 확인한다. 증분 분석은 갱신 중인 관계를 직접 읽는다.

[관계 해석 작업자](../crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs)는 독립된 범위의 결과를 각각 [제한된 버퍼](../crates/kodstar-core/src/infrastructure/index/relations/bulk.rs)에 담는다. 내부 대상은 심볼 ID로, 반복되는 외부 이름은 버퍼 안의 위치로 저장한다. 버퍼가 가득 차거나 ID 범위를 넘으면 SQLite 임시 테이블로 옮긴다.

큰 프로젝트의 최초 분석에서는 조회 근거를 작업자별 익명 파일에 [정렬해 저장](../crates/kodstar-core/src/infrastructure/index/dependencies/runs.rs)한다. 쓰기 연결은 묶음을 병합하며 같은 참조와 키의 마지막 판정을 보존한다. 중간 조회가 필요하거나 병합 예산을 넘으면 SQLite에서 처리한다. 취소·실패 시 임시 파일을 닫고 기존 세대를 유지한다.

작업자는 쓰기 트랜잭션의 [읽기 전용 스냅샷](../crates/kodstar-core/src/infrastructure/index/snapshot.rs) 하나를 공유한다. 현재 인덱스 크기만큼 임시 공간을 사용할 수 있다. 모든 연결을 연 뒤 파일 이름을 지우고 페이지를 옮기며, 마지막 연결이 닫히면 공간이 반환된다. 작업자 수는 `jobs`와 메모리 예산으로 제한한다. 처리 순서가 결과에 영향을 주거나 임시 공간이 부족하면 순차 처리한다.

전체 분석에서 관계를 대량으로 기록하면 먼저 확정한 상속 관계까지 포함해 [역조회 페이지](../crates/kodstar-core/src/infrastructure/index/relations/routing/initial.rs)와 공유 집합의 참조 수를 같은 트랜잭션에서 일괄 구성한다. 부분 갱신이나 메모리 예산이 부족한 경우에는 트리거가 블록별로 페이지를 갱신한다.

[조회 근거 사전](../crates/kodstar-core/src/infrastructure/index/dictionary/initial.rs)을 처음 만들 때는 정렬된 키마다 ID를 하나 발급한다. SQLite에 모은 근거는 파일·키·사용 위치 ID와 검색 성공 여부가 [64비트에 들어가는 경우](../crates/kodstar-core/src/infrastructure/index/dependencies/compact.rs)에 한해 정수로 묶어 정렬한다. 크기나 메모리 한도를 넘으면 SQLite 정렬을 사용한다.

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

[JSONL](../crates/kodstar-cli/src/session/dispatch.rs)은 활성 요청 ID를 등록하고 작업을 순서대로 실행한다. 대기열에 넣지 못한 요청은 즉시 등록을 회수한다.
[MCP 전송](../crates/kodstar-cli/src/mcp/transport/mod.rs)은 연결과 종료 신호를 관리한다. [실행기](../crates/kodstar-cli/src/mcp/execution.rs)는 최대 4개 작업을 실행하고 16개를 대기시킨다. 갱신 등은 동시에 2개까지만 실행한다. 대기열이 가득 차도 저장된 코드와 상태를 읽는 요청은 빈 작업자가 있으면 바로 실행한다. 프로그램을 제거하기 전에 다른 세션이 실행 중인지 확인한다.
