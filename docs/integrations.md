# 도구 연동

[빠른 시작](../README.md) · [CLI와 설정](../kodstar-spec.md) · [아키텍처](architecture.md)

| 필요한 작업 | 인터페이스 |
|---|---|
| 스크립트에서 한 번 조회 | CLI에 `--format json` 또는 `--format jsonl` 추가 |
| AI 클라이언트에서 도구 탐색·호출 | [MCP 서버](#mcp-서버) |
| 자체 프로그램에서 여러 요청과 취소 처리 | [JSONL 세션](#jsonl-세션) |
| Rust에서 직접 호출 | [kodstar-core](../crates/kodstar-core/src/lib.rs)의 `Engine::execute`와 `QuerySink` |

## CLI 결과 읽기

```sh
kodstar refs src/cart.py subtotal --sites --format json
```

분석 결과의 `schema_version`은 3이다. 결과는 stdout, 진행과 오류는 stderr로 나온다. 일반 진행 메시지는 `--verbose false`로 끈다.

- `results`를 사용하기 전에 `complete`, `truncated`, `reasons`를 확인한다. `coverage`는 분석 범위, `unresolved_count`는 대상을 확정하지 못한 관계 수다.
- `freshness`는 메타데이터 확인 시 `metadata_checked`, 내용 검증 시 `content_verified`, 검사 생략 시 `not_checked`다.
- `generation`으로 같은 프로젝트의 연속 조회가 같은 분석 세대를 읽었는지 확인한다.

종료 코드는 완료 `0`, 작업 오류 `1`, 잘못된 인자 `2`, 한도 초과·불완전한 결과 `3`, 대상 없음·모호함 `4`, 취소 `130`이다.

## MCP 서버

클라이언트가 직접 프로세스를 실행하면 stdio를, 여러 클라이언트가 한 서버를 공유하면 HTTP를 사용한다.
서버 하나는 `--root`로 지정한 한 프로젝트에 연결된다. 기본 권한은 `current`다.

```sh
kodstar serve --protocol mcp --transport stdio --root /path/to/project
kodstar serve --protocol mcp --transport http --root /path/to/project --bind 127.0.0.1:8765
```

HTTP 클라이언트는 `http://127.0.0.1:8765/mcp`에 연결한다.
시작 시 stderr에 표시된 인증 파일에서 필요한 토큰 하나만 읽어 `Authorization: Bearer <token>`으로 보낸다.
서버는 루프백에서만 수신하며 브라우저의 Origin 헤더가 있는 요청을 거절한다. 진행 토큰을 보내면 SSE로 진행 상황을 받을 수 있다.

### 권한 선택

`--access`는 stdio 클라이언트의 권한이자 HTTP 서버가 발급할 최대 권한이다. 아래로 갈수록 앞선 권한에 작업이 추가된다.

| 권한 | 허용 작업 |
|---|---|
| `current` | 현재 코드 조회와 상태 확인 |
| `write` | 초기화·재분석, 진단·감시, 프로젝트 캐시 관리 |
| `admin` | 전체 캐시 관리와 프로그램 제거. 신뢰하는 관리자에게만 부여한다. |

미등록 프로젝트는 `--access write`로 서버를 열고 사용자 확인을 거쳐 `init`에 `confirm: true`를 전달한다.

### 도구 호출

`initialize` 또는 `server/discover` 응답의 `instructions`에 현재 권한에 맞는 사용법이 있다. `tools/list`에서 도구별 필수 인자와 허용값을 확인한다.

정의 위치를 모르면 `search`로 찾고, 파일을 알면 바로 `inspect`를 호출한다. 아래는 `tools/call`에 전달하는 `params` 예시다.

```jsonl
{"name":"search","arguments":{"name":"subtotal","limit":5}}
{"name":"inspect","arguments":{"kind":"refs","file":"src/cart.py","name":"subtotal","relations":["calls"],"sites":true}}
{"name":"impact","arguments":{"file":"src/cart.py","name":"subtotal","relations":["calls"],"depth":1}}
{"name":"trace","arguments":{"from":"src/cart.py::checkout","to":"src/cart.py::subtotal","relations":["calls"]}}
```

동명이면 `name`에 `qualified_name`을 쓰거나 `at`에 1부터 시작하는 정의 위치 `[행, UTF-8 바이트 열]`을 추가한다. 변경 영향은 `impact`에 `file`과 선택 인자 `name`을 전달한다. `name`을 생략하면 파일의 모든 정의에서 출발한다.

일반 코드 조회의 `refresh` 기본값은 `metadata`다. 이때 `current` 권한에서도 분석 캐시를 갱신할 수 있다. 내용까지 확인하려면 `verify`, 저장된 분석을 재사용하려면 `none`을 쓴다. `status`는 기본값이 `none`이므로 현재 파일과 일치하는지 확인하려면 `metadata`를 명시한다.

| 목적 | 도구 |
|---|---|
| 코드 탐색 | `search`, `inspect`, `trace`, `impact`, `overview` |
| 프로젝트 관리 | `init`, `status`, `doctor`, `languages`, `watch` |
| 환경 관리 | `cache`, `uninstall` |

초기화와 실제 캐시 삭제에는 `confirm: true`가 필요하다. 프로그램과 설정, 전체 분석 캐시를 제거하는 `uninstall`에는 `admin` 권한과 `confirm: "remove_kodstar"`가 필요하다. 프로젝트 파일은 유지된다.

분석 결과의 `metadata.schema_version`은 3이다. 결과는 `structuredContent`의 `metadata`, `results`, `summary`에서 읽는다. 여러 조회를 합칠 때는 `metadata.generation`을 대조하고, `summary.complete`가 거짓이면 `truncated`와 `reasons`를 확인한다. 응답은 최대 200행·1 MiB이며 `watch`는 요청당 1~60초다.

`watch`가 끝날 때 반영하지 못한 변경이 있으면 `watch_update_pending`, 갱신에 실패했으면 `watch_update_failed`가 `reasons`에 포함된다. 이때는 `status`에 `refresh: "metadata"`를 지정해 현재 상태를 다시 확인한다.

`isError`가 참이면 `code`, `message`, `retryable`을 확인한다. `invalid_arguments`는 안내에 따라 인자를 고쳐 호출한다. 변경 요청 중 연결이 끊기면 재시도 전에 실제 상태를 확인한다.

## JSONL 세션

`kodstar serve --stdio`는 KodStar 전용 JSONL v2 세션을 연다. 프로젝트 루트에서 실행한 뒤 요청마다 한 줄을 보낸다. 한 줄의 JSON은 줄바꿈(LF 또는 CRLF)을 제외하고 최대 64KiB다.

```jsonl
{"protocol_version":2,"id":"q1","method":"query","params":{"query":{"kind":"symbols","file":"src/cart.py"}}}
```

응답을 `id`로 구분하고 `complete` 이벤트의 `exit_code`까지 읽는다. 실행 중인 요청을 취소하려면 별도 ID로 `cancel`을 보내고 `params.request_id`에 원래 ID를 넣는다. stdin을 닫으면 접수한 작업을 마친 뒤 종료한다.
