# KodStar 아키텍처

[기능 명세](../kodstar-spec.md) · [도구 연동](integrations.md) · [개발](development.md)

CLI와 MCP는 입력과 권한을 확인한 뒤 같은 [명령](../crates/kodstar-core/src/application/execution/commands.rs)을 단일 바이너리의 분석 엔진에 전달한다. 엔진은 저장된 소스를 읽고 프로젝트의 `.kodstar/`에 파일 메타데이터와 분석 결과를 저장한다.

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

[프로젝트 선택](../crates/kodstar-core/src/application/workspace/mod.rs)은 명시한 루트 또는 가장 가까운 상위 [등록 표식](../crates/kodstar-core/src/infrastructure/project/registration.rs)을 확인한다. CLI와 MCP가 한 작업 디렉터리의 `.kodstar/`를 공유한다.

| 파일 | 역할 |
|---|---|
| [`inventory.sqlite`](../crates/kodstar-core/src/infrastructure/inventory/mod.rs) | 현재 파일의 상대 경로, 메타데이터, 내용 해시, 디렉터리 정보와 최근 변경 목록 |
| [`index.sqlite`](../crates/kodstar-core/src/infrastructure/index/schema.rs) | 분석 세대, 심볼, 관계, 함수 요약, 도달성·경로 인덱스, 검색 키와 진단 정보 |
| `project.json` | 루트와 저장 디렉터리의 장치 번호·inode, 등록 형식 버전. 수정 시각은 마지막 사용 시각이다. |
| `writer.lock` | 같은 프로젝트의 인벤토리 갱신과 분석 쓰기를 직렬화한다. |
| `config.toml` | 선택적 프로젝트 설정. 우선순위는 [기능 명세](../kodstar-spec.md#설정과-데이터-관리)를 따른다. |

등록 표식은 처음 한 번만 원자적으로 공개한다. 조회와 갱신은 표식에 공유 잠금을 보유한다. [정리](../crates/kodstar-core/src/infrastructure/cache/removal.rs)는 배타 잠금을 얻은 뒤 소유권을 다시 검사하고 열린 디렉터리에서 지정된 DB와 부속 파일만 삭제한다. 디렉터리를 이동하면 다음 갱신에서 경로 기반 ID와 인덱스 루트를 한 트랜잭션으로 바꾼다.

[`~/.kodstar/projects.sqlite`](../crates/kodstar-core/src/infrastructure/cache/registry.rs)는 전역 관리용 경로와 디렉터리 식별자만 기록한다. 로컬 커밋과 쓰기 잠금 해제 후 위치를 등록한다. 등록이나 자동 정리에 실패하면 관리 상태를 불완전으로 표시하고 정상 분석 결과를 보존한다. [캐시 목록](../crates/kodstar-core/src/infrastructure/cache/catalog.rs)은 공용 DB 읽기를 마친 묶음부터 로컬 표식을 검사한다. 자동 정리는 시간과 항목 수를 제한하고 다음 실행에서 중단된 행 다음부터 이어 간다. 불완전한 목록으로 용량 초과 여부를 판단하지 않는다. 명시적인 대량 정리는 메모리 예산을 넘으면 임시 SQLite에 정렬한다.

[Diesel 어댑터](../crates/kodstar-core/src/infrastructure/orm.rs)는 rusqlite 연결에서 트랜잭션과 취소 처리를 공유한다. 트리거·가상 테이블·재귀 탐색에 필요한 SQL은 해당 Rust 모듈에서 관리한다. [조건부 분석의 임시 키](../crates/kodstar-core/src/infrastructure/parse/conditional/spill/key.rs)는 Protobuf로 기록한다.

새 분석 DB는 8KiB 페이지를 사용하며 기존 DB의 페이지 크기는 유지한다. [구문 저장](../crates/kodstar-core/src/infrastructure/index/facts.rs)은 스코프를 먼저 기록하고 바인딩과 사용 위치를 묶어 쓴다. 파일 128개 이상을 처음 인덱싱할 때 작업자가 4개 이상이면 [보조 인덱스](../crates/kodstar-core/src/infrastructure/index/records/mod.rs) 7개를 구문 저장 직후에 만든다. 기본 키, 고유 제약, 외래 키와 중복 선언 검사에 필요한 인덱스는 계속 유지한다.

전체 파일을 분석할 때는 [문자열 참조 수](../crates/kodstar-core/src/infrastructure/index/atoms/batch.rs)를 일괄 계산한다. 누락된 참조를 검사하고 증분 갱신용 트리거를 복구한 뒤 같은 트랜잭션에서 공개한다. 취소하거나 실패하면 스키마와 데이터가 함께 롤백된다.

[설정 로더](../crates/kodstar-core/src/application/workspace/config.rs)는 각 계층의 파일을 다시 열고 내용과 명령 옵션이 일치할 때만 직전 설정을 재사용한다. 엔진당 입력 합계 64KiB 이하, 제외·언어 규칙 256개 이하인 설정 한 건만 유지한다. 프로젝트에 바인딩한 서버는 [등록 표식](../crates/kodstar-core/src/infrastructure/project/storage.rs)의 바이트와 디렉터리 식별자를 다시 확인하며 요청 사이에 프로젝트 잠금을 보유하지 않는다.

## 조회 흐름

1. [실행기](../crates/kodstar-core/src/application/execution)가 프로젝트와 설정을 확인한다. 저장 조회는 파일 검사를 생략하고 마지막으로 공개된 분석 세대를 읽는다.
2. [파일 검사](../crates/kodstar-core/src/infrastructure/inventory/refresh.rs)는 경로와 메타데이터를 대조하고 변경 후보의 해시를 계산한다. `--verify`는 전체 파일의 해시를 다시 계산한다. 분석에 사용할 파일을 읽을 때 [원본](../crates/kodstar-core/src/infrastructure/inventory/source.rs)이 바뀌었으면 갱신을 중단한다.
3. [분석기](../crates/kodstar-core/src/application/analysis)가 Tree-sitter의 구문 트리에서 얻은 정의와 사용 위치를 연결한다. 변경의 영향 범위가 불확실하면 관계 해석 범위를 넓힌다.
4. [조회](../crates/kodstar-core/src/application/query)는 한 분석 세대에서 심볼과 관계를 읽고 `QuerySink`에 메타데이터, 결과 행, 요약을 보낸다.

[파일 목록 재사용](../crates/kodstar-core/src/infrastructure/inventory/listing.rs)은 디렉터리 구성과 제외 규칙, 경로 목록을 검증한 경우에만 허용한다. 이때도 파일별 메타데이터는 모두 확인한다. 하위 디렉터리에 별도 무시 규칙이 있거나 검사 한도를 넘으면 전체 트리를 순회한다. `--verify`는 항상 전체 순회를 사용한다.

[증분 입력](../crates/kodstar-core/src/application/analysis/incremental/inputs.rs)이 파일 하나로 확정되면 쓰기 연결에서 이전 상태를 읽고 파싱을 시작한다. 여러 입력을 병렬 처리할 때는 별도 읽기 연결로 이전 세대를 탐색한다.

Rust 단일 언어 프로젝트에서 함수 선언이 바뀌면 [변경 범위](../crates/kodstar-core/src/infrastructure/index/invalidation/static_modules.rs)를 확인해 해당 함수와 관련된 참조를 다시 해석한다. 이전에 대상을 찾지 못한 참조도 포함한다. 타입 소유권이나 가져오기 경로가 바뀔 수 있으면 전체 관계와 조회 근거 사전을 다시 계산한다.

[.NET 프로젝트 소속](../crates/kodstar-core/src/application/analysis/configurations/dotnet/mod.rs)은 SDK와 Compile 항목, 인덱스 안의 [빌드 설정](../crates/kodstar-core/src/application/analysis/configurations/dotnet/imports.rs)을 대조한다. 두 프로젝트가 같은 파일을 공유하면 전체 소스 집합의 일치를 확인한 뒤에만 partial 선언을 묶는다. 직접 참조한 프로젝트의 네임스페이스를 가져올 때는 다른 프로젝트가 다시 가져온 이름을 제외한다. [C# 이름 색인](../crates/kodstar-core/src/application/analysis/resolve/namespaces/csharp.rs)은 프로젝트, 네임스페이스, 소유자 순으로 후보를 찾는다. 작업자는 같은 읽기 전용 색인을 공유하며 중간에 누락된 경로도 증분 무효화 근거로 남긴다.

C/C++은 헤더와 구현 파일을 각각 파싱한다. [헤더 해석기](../crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs)는 직접 포함한 경로와 검색 루트에서 추정한 경로를 구분한다. `<pkg/header.h>`는 상위 디렉터리의 `pkg/include/pkg/header.h`도 확인한다. [CMake 설정](../crates/kodstar-core/src/infrastructure/formats/auxiliary/cmake.rs)의 소스 디렉터리도 검색 후보에 포함한다. 추정 경로가 충돌하면 선택하지 않는다. 확정된 포함 경로는 [강결합 요소](../crates/kodstar-core/src/application/analysis/resolve/cxx/components.rs)별로 묶는다. 순환에 속한 헤더는 도달 가능한 파일 집합을 공유한다. 조건부 경로나 추정 경로는 이 집합을 넓히지 않는다. [전역 함수 조회](../crates/kodstar-core/src/application/analysis/resolve/cxx/wildcard.rs)는 호출 위치보다 앞선 포함 경로를 사용한다. 경로 의존성은 해당 include에 기록하고 호출마다 이름의 일치 여부를 남긴다. 다른 헤더의 조건은 해당 이름이 있는 경우에만 영향을 준다. 직접 연결되지 않은 경로는 후보로만 남긴다. 추정한 헤더에만 클래스가 보이면 [가시 멤버](../crates/kodstar-core/src/application/analysis/resolve/cxx/visibility.rs)를 후보로 남기고 소유자를 합치지 않는다. 클래스 외부에서 구현한 메서드는 [필드 타입](../crates/kodstar-core/src/application/analysis/resolve/cxx/fields.rs)을 통해 보이는 멤버를 후보로 찾는다.

언어별 문법 수정은 각 패키지의 `patch.json`과 로컬 스캐너에서 관리한다. [생성 도구](../scripts/grammars/generate.py)가 고정된 원본에 패치를 적용해 파싱 테이블과 노드 정의를 만든다. 생성물은 재현을 위해 분할하지 않는다. Go와 TypeScript는 [오류가 발생한 입력](../crates/kodstar-core/src/infrastructure/parse/input/expressions.rs)에서만 같은 길이의 토큰 치환을 시도하며, 새 트리와 치환 위치가 모두 유효한 경우에만 사용한다.

[C 문법](../vendor/tree-sitter-c/grammar.js)과 [C++ 문법](../vendor/tree-sitter-cpp/grammar.js)은 선언 수식어, 함수 원형, 열거자 생성, 연산자·타입·빈 인자를 첫 구문 트리에 남긴다. [공통 스캐너](../vendor/tree-sitter-c/src/macro_scanner.h)는 문법이 허용한 위치에서 [주석과 리터럴을 구분하며](../vendor/tree-sitter-c/src/macro_lookahead.h) 최대 4,096자 앞까지 확인하고 식별자만 소비한다. 스캐너는 파일 간 상태를 보관하지 않는다. [열거자 추출기](../crates/kodstar-core/src/infrastructure/parse/cxx/enumerators.rs)는 같은 파일에서 순서와 조건이 맞는 정의를 빌리고, X 매크로의 모든 항목을 검증한 후 호출 위치에 필드를 기록한다.

[지역 매크로 치환](../crates/kodstar-core/src/infrastructure/parse/cxx/expansion.rs)은 같은 파일 안에서 확인한 함수 선언과 복수 호출 등을 제한된 구문으로 변환한다. 각 호출은 별도 스코프에서 인자형을 확인한 뒤 원래 호출의 바이트 범위로 돌려놓는다. [오버로드 판정](../crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs)은 인자형, 수신자의 상수성, 앞서 포함한 헤더의 타입 별칭을 사용한다. 헤더에서 쓰인 숫자 매크로는 직접 포함한 파일들이 한 타입에 동의해야 쓸 수 있다.

[매크로 가시성](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs)은 사용 위치 앞의 정의와 해제, 헤더 포함과 가드를 소스 순서대로 적용한다. 작업자들은 [지시문 색인](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/directives.rs)을 공유한다. 각 작업자는 한 파일에서 지시문 경계를 넘지 않은 동안만 판정을 재사용한다. [구조 검증](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/proofs.rs)은 수식어·리터럴 타입·블록 경계를 검사한 뒤, 판단을 제한하는 구간을 파일별로 병합한다. 호출자와 대상의 위치는 각각 직전 구간의 끝과 비교한다. 중첩 64단계 또는 지시문 2,048건 한도에 닿으면 관계를 확정하지 않는다.

[매크로 전개기](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion.rs)는 구조를 확정할 수 없는 위치에서만 같은 인벤토리의 소스와 헤더를 검증해 읽는다. [토큰 치환](../crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs) 결과는 메모리에서 검사하며 소스 본문과 전개문은 DB에 저장하지 않는다. 한 번의 전개에서 같은 매크로를 반복 사용하면 각 분기에서 같은 정의를 적용한다. 열거자·선언·문장 등 사용 위치의 문법과 경계가 모든 대안에서 일치해야 검증된 것으로 처리한다. 중첩 참조의 원래 위치와 조건부 여부는 병렬 해석에도 전달한다.

[호출 위치](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/sites.rs)는 포함 경로를 해석한 뒤 결정한다. 포인터 타입 인자를 받는 대문자 호출은 이름 앞부분과 일치하는 미인덱스 시스템 헤더가 앞에 있으면 외부 매크로 후보가 될 수 있다. [요구 조건 검사](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/requirements.rs)와 [호출 판정](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs)은 같은 위치 정보를 사용한다. C 함수 [선언 래퍼](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/headers.rs)는 조건 양쪽과 전달 대상까지 확인한다. C++의 [멤버 호출](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/members.rs)은 겹치는 수식어나 템플릿 제약이 이름을 가리지 않는지 검사한다.

[C/C++ 구문 복구](../crates/kodstar-core/src/infrastructure/parse/cxx/repair/mod.rs)는 [손상된 값 버림 문장](../crates/kodstar-core/src/infrastructure/parse/cxx/repair/discard.rs)의 끝 토큰을 메모리에서만 바꾼다. 재파싱한 트리에 오류가 없고 같은 바이트 범위에 단일 형 변환 문장이 복원됐을 때만 결과를 채택한다. 원문 위치는 파일 진단에 남긴다.

모든 언어의 [파싱 작업자](../crates/kodstar-core/src/application/analysis/workers.rs)는 같은 크기 제한 큐에서 파일을 가져온다. 자동 설정에서는 쓰기 대기열이 차면 동시 처리 수를 줄이고, 입력이 쌓이고 대기열이 비면 하나씩 복귀한다. [입력 예약](../crates/kodstar-core/src/application/analysis/discovery.rs)은 파일과 처리 버퍼 크기를 반영한다. 256 KiB 이상인 파일은 예약량을 입력 예산의 절반보다 크게 잡는다. 한 분석에서 대형 구문 트리 두 개가 동시에 생기는 것을 막으면서 작은 파일은 병렬로 처리한다. 메모리 예산은 작업 할당 기준이며 운영체제의 프로세스 RSS 제한과 다르다.

[조건부 구문 분석](../crates/kodstar-core/src/infrastructure/parse/conditional/extraction.rs)은 원래 구문 트리에 오류가 있을 때만 분기별 복구를 시도한다. C/C++에서는 [충돌하지 않는 조건을 묶고](../crates/kodstar-core/src/infrastructure/parse/conditional/bundles.rs) 활성 영역 비트맵으로 중복과 누락을 검사한다. [분기별 사실 병합](../crates/kodstar-core/src/infrastructure/parse/conditional/facts.rs)은 열거자 참조를 포함한 지역 ID를 파일 기준으로 통일한 뒤 중복을 제거한다. [입력 버퍼](../crates/kodstar-core/src/infrastructure/parse/conditional/projection.rs)에는 변경된 구간만 다시 쓰고, 입력이 바뀌면 새 트리를 만든다. [중복 판정](../crates/kodstar-core/src/infrastructure/parse/conditional/spill/registry.rs)은 인코딩한 전체 키를 비교하고 예산을 넘는 키만 임시 저장소에 기록한다. 한도 안에서 확인하지 못한 영역은 부분 분석으로 보고한다. 이전 분석 지문이 없는 파일은 모든 언어에서 [구문 사실을 한 번에 한 묶음씩 전달](../crates/kodstar-core/src/application/analysis/workers/extraction.rs)한다. 추출이 실패하면 같은 트랜잭션에서 해당 파일의 기록을 회수한다.

[파일별 스코프](../crates/kodstar-core/src/application/analysis/resolve/scopes.rs)는 이름·위치와 바인딩 세부 정보를 분리해 저장한다. C/C++, C#, Python의 파일별 입력이 섞이면 [해당 스캔 안에서 재방문한 파일](../crates/kodstar-core/src/application/analysis/resolve/scopes/recent.rs)의 색인을 작업자 예산 안에서 재사용한다. 큰 파일은 상위 스코프만 보관하고 이름을 SQLite에서 찾을 수 있다. Rust 단일 언어 프로젝트는 조건이 맞으면 [전용 인덱스](../crates/kodstar-core/src/application/analysis/resolve/rust/index.rs)에서 기반 관계부터 해석한다.

Python은 [기반 클래스](../crates/kodstar-core/src/infrastructure/parse/inheritance.rs)의 한정 이름을 그대로 유지한다. 제네릭 인자와 메타클래스는 상속 경로에서 제외한다. [상속 깊이 검사](../crates/kodstar-core/src/application/analysis/resolve/facts/ordering.rs)는 Python의 기반 관계만 따라가며 선형화 순서에 영향을 줄 수 있는 깊은 계층은 순차 처리한다.

전체 분석의 공통 경로에서는 상속·구현 관계를 확정한 뒤 [읽기 전용 인덱스](../crates/kodstar-core/src/application/analysis/resolve/catalog.rs)를 작업자들이 공유한다. [PHP](../crates/kodstar-core/src/application/analysis/resolve/catalog/php.rs)는 이름 공간과 멤버 접근 권한을 확인한다. [Java·Kotlin](../crates/kodstar-core/src/application/analysis/resolve/catalog/jvm.rs)은 import 순서와 외부 모듈 후보를 보존한다. 헤더 도달 여부와 부분 분석된 파일·심볼의 [ID 집합](../crates/kodstar-core/src/application/analysis/resolve/sets.rs)은 분포에 따라 정렬 배열과 비트맵 중 작은 쪽을 사용한다. 메모리 예산 안에서 색인을 완성하지 못하거나 상속 탐색이 복잡하면 SQLite에서 확인한다. 증분 분석은 갱신 중인 관계를 직접 읽는다.

[관계 해석 작업자](../crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs)는 독립된 범위의 결과를 각각 [제한된 버퍼](../crates/kodstar-core/src/infrastructure/index/relations/bulk.rs)에 담는다. 내부 대상은 심볼 ID로, 반복되는 외부 이름은 버퍼 안의 위치로 저장한다. 버퍼가 가득 차거나 ID 범위를 넘으면 SQLite 임시 테이블로 옮긴다.

Rust 최초 분석은 [조회용 스냅샷](../crates/kodstar-core/src/application/analysis/resolve/prepared.rs)에 사용 가능한 메모리의 절반 이내를 먼저 배정한다. 남은 예산을 근거 기록과 관계 저장에 나눠 쓴다. 최초 분석의 근거 버퍼가 가득 차면 버퍼 소유권을 넘겨 작업자별 익명 파일에 [정렬해 저장](../crates/kodstar-core/src/infrastructure/index/dependencies/runs.rs)한다. 쓰기 연결은 묶음을 병합하며 같은 참조와 키의 마지막 판정을 보존한다. [역조회 항목](../crates/kodstar-core/src/infrastructure/index/dependencies/runs/postings.rs)은 1 MiB 단위로 정렬한 뒤 병합하며, 묶음 경계에서도 마지막 관측값을 유지한다. 중간 조회가 필요하거나 병합 예산을 넘으면 SQLite에서 처리한다. 취소·실패 시 임시 파일을 닫고 기존 세대를 유지한다.

작업자는 쓰기 트랜잭션의 [읽기 전용 스냅샷](../crates/kodstar-core/src/infrastructure/index/snapshot.rs) 하나를 공유한다. 현재 인덱스 크기만큼 임시 공간을 사용할 수 있다. 모든 연결을 연 뒤 파일 이름을 지우고 페이지를 옮기며, 마지막 연결이 닫히면 공간이 반환된다. 작업자 수는 `jobs`와 메모리 예산으로 제한한다. 처리 순서가 결과에 영향을 주거나 임시 공간이 부족하면 순차 처리한다.

전체 분석에서 관계를 대량으로 기록하면 먼저 확정한 상속 관계까지 포함해 [역조회 페이지](../crates/kodstar-core/src/infrastructure/index/relations/routing/initial.rs)와 공유 집합의 참조 수를 같은 트랜잭션에서 일괄 구성한다. 부분 갱신이나 메모리 예산이 부족한 경우에는 트리거가 블록별로 페이지를 갱신한다.

[조회 근거 사전](../crates/kodstar-core/src/infrastructure/index/dictionary/initial.rs)을 처음 만들 때는 정렬된 키마다 ID를 하나 발급한다. SQLite에 모은 근거는 파일·키·사용 위치 ID와 검색 성공 여부가 [64비트에 들어가는 경우](../crates/kodstar-core/src/infrastructure/index/dependencies/compact.rs)에 한해 정수로 묶어 정렬한다. 크기나 메모리 한도를 넘으면 SQLite 정렬을 사용한다.

재수출 해석은 파일과 이름에 맞는 선언을 찾고, 소유 범위를 확인한 뒤 이름을 명시한 선언을 와일드카드(`*`) 선언보다 우선한다.

확정된 내부 관계는 [양방향 인덱스](../crates/kodstar-core/src/infrastructure/index/links.rs)에서 탐색한다. 전체 해석은 이 인덱스를 만들면서 관계 통계를 집계하고, 구현체 후보를 찾을 때도 사용한다. 후보·외부 관계와 해석 근거가 필요한 조회에는 압축된 관계 원본을 사용한다. `doctor`는 두 표현의 일치 여부를 검사한다.

[`impact`](../crates/kodstar-core/src/application/query/traversal/impact.rs)는 파일 안의 정의 또는 지정한 심볼과 그 멤버에서 시작해 들어오는 관계를 따라간다. 전체 심볼이 방문 한도와 대기열 예산에 들어오면 깊이별로 탐색한다. 출력 한도를 넘는 관계가 확보돼도 방문 수는 끝까지 계산한다. 방문 순서에 따라 결과가 달라질 수 있으면 [정렬된 탐색](../crates/kodstar-core/src/application/query/traversal.rs)을 사용한다.

[관계 투영](../crates/kodstar-core/src/infrastructure/index/links.rs)은 확정·추론 링크를 같은 색인에 저장한다. 확정 링크만 상속과 디스패치 판단에 쓰며, [조회 정책](../crates/kodstar-core/src/application/query/traversal.rs)은 일반 탐색과 전체 근거 조회를 구분한다. 저장 형식 22는 프로젝트가 일치하는지 확인한 뒤 쓰기 잠금 안에서 23으로 갱신한다. 읽기 전용 모드에서 갱신 안내가 나오면 `kodstar init`을 실행한다.

[조회 범위](../crates/kodstar-core/src/application/query/scope.rs)는 입력 누락이 있는 세대에서만 읽기 트랜잭션의 임시 테이블에 선택한 파일과 심볼 ID를 모은다. 경로 탐색에서 버린 분기는 포함하지 않는다. [설정 경로](../crates/kodstar-core/src/application/query/scope/configurations.rs)는 분석기와 동일한 규칙으로 상속 관계를 따라간다. [통계 모듈](../crates/kodstar-core/src/infrastructure/index/statistics.rs)이 해당 범위와 진단을 대조하고, 읽기가 끝나면 임시 데이터는 롤백된다.

[영향 경로](../crates/kodstar-core/src/application/query/relationships/evidence.rs)는 너비 우선 탐색의 깊이 순서로 경로에서 가장 약한 근거를 전파한다. 같은 깊이에서 한 노드에 도착한 경로는 가장 강한 근거를 다음 단계로 전달한다. 두 계층만 유지하며 메모리 한도를 넘은 항목은 요청 전용 임시 테이블에 둔다.

[대형 C 입력](../crates/kodstar-core/src/infrastructure/parse/cxx/windows.rs)은 최상위 선언 사이에서 구문 트리를 해제한다. 각 구간은 열린 전처리 조건을 이어받는다. [위치 변환](../crates/kodstar-core/src/domain/facts/rebase.rs)이 로컬 ID와 원문 좌표를 하나의 파일 기준으로 맞춘다. 조건 안의 독립 선언이 수식을 끊으면 두 투영을 모두 파싱한 뒤 원래 가드로 합친다.

[매크로 검사](../crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion/models.rs)는 포함 순서와 실제 정의, 조건별 블록 경계를 검증한다. [정적 효과](../crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/effects.rs)는 호출 지점별로 `macro_effects`에 저장하고 관계를 읽을 때 해당 지점에만 결합한다. 저장 스키마 24는 쓰기 잠금과 루트 확인 후 기존 22·23 인덱스에 테이블을 추가한다.

[Swift 구문 복구](../crates/kodstar-core/src/infrastructure/parse/input/swift.rs)는 보정한 전체 구문이 유효할 때 선언을 추출한다. 누락 위치를 온전한 선언에 한정할 수 있으면 그 범위에만 후보 제한을 적용한다.

## 공통 의미 분석

[언어별 추출기](../crates/kodstar-core/src/application/analysis/extraction.rs)는 구문과 원본 위치를, [프레임워크 어댑터](../crates/kodstar-core/src/infrastructure/parse/framework.rs)는 등록·소비 규칙을 맡는다. [공통 의미 표현](../crates/kodstar-core/src/domain/semantic.rs)이 HTTP 작업, 주입 토큰, 메시지, 컴포넌트, 데이터 계약을 이름공간별로 분리한다. 파일 안에서 이미 대상을 확인한 간선은 로컬 ID를 쓴다. 삽입된 코드의 위치와 ID를 복원할 때 양 끝을 함께 변환한다.

[파일 경로 규칙](../crates/kodstar-core/src/application/analysis/extraction/conventions.rs)은 페이지·레이아웃·로더가 같은 추출 과정에서 만든 선언을 사용한다. [UI 분석기](../crates/kodstar-core/src/infrastructure/parse/framework/ui.rs)는 상태와 파생값을 심볼로 기록한다. 콜백 전달은 호출자가 속성에 넘긴 값과 자식이 실제로 읽은 매개변수를 함께 확인한다.

[관계 해석기](../crates/kodstar-core/src/application/analysis/resolve/semantic.rs)는 같은 세대에 있는 제공자를 찾아 기존 그래프에 기록한다. [HTTP 색인](../crates/kodstar-core/src/application/analysis/resolve/http/routes.rs)은 정확한 경로를 먼저 찾고 매개변수가 있는 경로는 첫 가변 구간 전까지의 고정 접두사로 후보를 줄인다. OpenAPI가 있으면 요청에서 명세를 거쳐 핸들러로 이동한다. 병렬 읽기 작업자도 같은 등록 목록을 사용한다.

## 정적 관계의 갱신과 질의

1. 언어별 [구문 어댑터](../crates/kodstar-core/src/infrastructure/parse/program/frontend.rs)가 선언과 인자의 위치를 정규화한다. [이름·스코프 스택](../crates/kodstar-core/src/application/analysis/resolve/paths.rs)은 별칭을 선언 지점에서 다시 해석하고 재수출 경계를 따라간다. 연속 메서드 호출은 반환 타입을 하나씩 소비한다. 탐색 중 확인한 이름과 실패한 조회도 갱신 대상으로 남긴다.
2. [제어 흐름](../crates/kodstar-core/src/infrastructure/parse/program/control.rs)에서 지배자와 후지배자를 구한다. [값 전파](../crates/kodstar-core/src/infrastructure/parse/program/values.rs)는 IFDS 입력 사실에 IDE 상수와 분기 조건을 결합한다. [할당 위치와 별칭](../crates/kodstar-core/src/infrastructure/parse/program/values/heap.rs)을 추적하고 대상이 유일한 쓰기만 이전 값을 제거한다. [호출과 필드 경로의 결합](../crates/kodstar-core/src/application/analysis/graph/synchronized.rs)은 반환 위치와 필드 경로를 함께 맞춘다. 읽기와 쓰기가 같은 경로를 가리키는 접두사만 소거하고 나머지는 다음 호출에 전달한다.
3. [함수 요약](../crates/kodstar-core/src/application/analysis/graph.rs)은 Tarjan 순서로 피호출자부터 계산한다. 최초 분석은 정렬한 묶음 안에서 이미 계산한 결과를 재사용한다. 증분 분석은 Salsa로 바뀐 인자와 요약을 결합하고 결과가 달라진 경우에만 호출자를 재예약한다. 재귀 그룹은 호출 지점별 대기 상태와 피호출자의 효과를 정렬 집합으로 관리한다. 새로 들어온 쪽만 상대 집합과 결합하고, 수정 시 현재 입력으로 그룹을 다시 계산한다. 유한한 작업 예산을 넘는 재귀 필드 경로는 호출자까지 `flow_partial`로 표시한다. 함수 사실과 결과는 Protobuf로 저장한다.
4. [경로 인덱스](../crates/kodstar-core/src/infrastructure/index/routes.rs)는 추가되거나 사라진 간선이 속한 약연결 영역만 교체한다. 강연결 요소별로 영역 안의 최대 64개 허브에 대한 양방향 비트를 보관한다. 희소한 영역에는 단위 비용의 수축 경로를 저장한다. 단일 방향의 최단 경로가 유일하고 필터를 만족하는지 확인한 뒤 사용한다. 동률이나 불충분한 인덱스는 순서를 보존하는 일반 탐색으로 확인한다.

[반사 호출](../crates/kodstar-core/src/infrastructure/parse/reflection.rs)은 구문에서 얻은 멤버 이름과 수신자를 결합한다. [주입 대상 해석](../crates/kodstar-core/src/application/analysis/resolve/injection.rs)은 등록을 선언한 파일에서 구현체를 찾는다. 한 토큰에 구현체가 여러 개이거나 별칭이 순환하면 특정 구현체를 확정하지 않는다. 두 경로가 만든 호출은 `inferred`로 공개한다. 입력의 언어와 증거에 따라 적용할 수 있는 규칙이 다르다.

초기화 중 같은 엔진의 [파일 지정 조회](../crates/kodstar-core/src/application/execution/demand.rs)는 고정된 인벤토리를 사용한다. [모듈 확장](../crates/kodstar-core/src/application/analysis/demand.rs)은 이전 단계에서 새로 찾은 파일만 분석하고 마지막에 한 번 연결한다. 프로젝트의 메모리 예산과 `max_nodes`를 적용한다. 이 임시 결과는 `index_building`으로 표시하며 프로젝트에 게시하지 않는다.

## 에이전트 조회

[검색 동작](../crates/kodstar-cli/src/search.rs)과 [관리 동작](../crates/kodstar-cli/src/manage.rs)은 CLI와 MCP의 입력을 같은 엔진 명령으로 변환한다. [MCP 도구 목록](../crates/kodstar-cli/src/mcp/schema.rs)은 권한에 맞는 동작과 허용 인자를 정한다. [응답](../crates/kodstar-cli/src/agent.rs)은 행과 직렬화 바이트 수를 제한하고 [정의 위치와 관계](../crates/kodstar-cli/src/agent/row.rs)를 후속 조회에 쓸 수 있는 형태로 보낸다. 전체 행 내보내기는 CLI의 JSONL 출력으로 분리한다.

[프로젝트 지도](../crates/kodstar-core/src/application/query/overview.rs)는 한 세대의 확정 관계에서 모듈·패키지 경계와 주요 정의를 집계한다. 파일 간 가져오기 그래프의 강한 연결 요소로 순환 그룹을 구한다. 서로 다른 결과를 번갈아 읽어 한 종류의 행이 첫 화면을 모두 차지하지 않게 한다.

[미사용 후보](../crates/kodstar-core/src/application/query/unused.rs)는 공개 진입점과 [값으로 전달한 함수](../crates/kodstar-core/src/infrastructure/parse/escapes.rs)를 보호한다. 후보 집합 밖에서 참조하거나 모호한 용례가 있는 정의를 시작점으로 삼아 재귀 질의로 도달 가능한 함수를 제외한다. 내부에서만 순환하는 함수는 함께 남는다. 탐색 한도 밖의 함수도 사용처로 간주하며 관계를 모두 읽을 수 없으면 후보 판정을 중단한다.

## 동시 실행과 복구

- [같은 엔진에서 갱신을 공유](../crates/kodstar-core/src/application/execution/refresh.rs)하려면 스캔 전에 요청이 도착하고 프로젝트·설정·검사 방식이 같아야 한다. 각 요청은 공개된 분석 세대와 파일 목록의 식별자를 확인한다.
- 파일 목록과 분석 결과는 각각 트랜잭션으로 확정한다. 갱신이 실패하면 마지막 정상 분석을 유지한다. 조회는 SQLite 스냅샷을 확보한 뒤 쓰기 잠금을 풀고 결과를 전송한다.
- 변경 없는 메타데이터 조회는 [인벤토리 검사](../crates/kodstar-core/src/infrastructure/inventory/probe.rs)와 인덱스 세대 고정을 공유 잠금 안에서 마친다. 루트 식별자, 파일 상태, 설정, 완료 토큰이 일치해야 한다. 검증되지 않으면 쓰기 잠금 아래 갱신한다. 활성 SQLite 트랜잭션은 연결 풀에 반환하지 않는다.
- 요청마다 새 읽기 트랜잭션을 열고 종료 시 필터와 방문 기록을 폐기한다. 캐시 파일이나 메모리 설정이 달라지면 연결을 다시 연다.
- 손상되거나 호환되지 않는 데이터는 자동으로 덮어쓰지 않는다. 캐시를 다시 만들려면 [설정과 데이터 관리](../kodstar-spec.md#설정과-데이터-관리)를 따른다.

[파일 감시](../crates/kodstar-core/src/infrastructure/watch.rs)는 변경 신호를 모아 다시 스캔한다. macOS에서는 감시를 시작할 때만 FSEvents를 불러오고 Linux에서는 `notify`를 사용한다.

[MCP 전송](../crates/kodstar-cli/src/mcp/transport/mod.rs)은 연결과 종료 신호를 관리한다. [실행기](../crates/kodstar-cli/src/mcp/execution.rs)는 최대 4개 작업을 실행하고 16개를 대기시킨다. 갱신 등은 동시에 2개까지만 실행한다. 대기열이 가득 차도 저장된 코드와 상태를 읽는 요청은 빈 작업자가 있으면 바로 실행한다. 프로그램을 제거하기 전에 다른 세션이 실행 중인지 확인한다.
