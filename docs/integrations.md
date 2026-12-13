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

결과는 stdout, 진행과 오류는 stderr로 나온다. 일반 진행 메시지는 `--verbose false`로 끈다.

- `results`를 사용하기 전에 `complete`, `truncated`, `reasons`를 확인한다. `coverage`는 분석 범위, `unresolved_count`는 대상을 확정하지 못한 관계 수다.
- `freshness`는 메타데이터 확인 시 `metadata_checked`, 내용 검증 시 `content_verified`, 검사 생략 시 `not_checked`, 지정 시점 조회 시 `checkpoint`다.
- `history.checkpoint`는 선택한 소스 시점이고 `history.analysis_checkpoint`는 실제 분석에 반영된 시점이다.

종료 코드는 완료 `0`, 작업 오류 `1`, 잘못된 인자 `2`, 한도 초과·불완전한 결과 `3`, 대상 없음·모호함 `4`, 취소 `130`이다.

## MCP 서버

클라이언트가 직접 프로세스를 실행하면 stdio를, 여러 클라이언트가 한 서버를 공유하면 HTTP를 사용한다.
서버 하나는 `--root`로 지정한 한 프로젝트에 연결된다. 기본 권한은 `source`다.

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
| `history` | 체크포인트 목록·지정 시점 조회·변경 영향·그래프 비교 |
| `source` | 원문 차이 조회 |
| `write` | 초기화·재분석, 진단·감시, 체크포인트 저장·복원, 브랜치와 프로젝트 캐시 관리 |
| `admin` | 전체 캐시 관리와 프로그램 제거. 신뢰하는 관리자에게만 부여한다. |

미등록 프로젝트는 `--access write`로 서버를 열고 `init`을 호출한다. 일반 조회도 변경 확인 과정에서 원문을 보존할 수 있다. 저장된 분석만 필요하면 `refresh`를 `none`으로 지정한다.

### 도구 호출

`tools/list`에서 현재 권한의 도구와 인자를 확인한다. 아래 각 줄은 `tools/call`에 전달하는 `params` 예시다.

```jsonl
{"name":"inspect","arguments":{"kind":"refs","file":"src/cart.py","name":"subtotal","sites":true}}
{"name":"history","arguments":{"action":"save","name":"before-edit"}}
{"name":"impact","arguments":{"since":"before-edit"}}
```

| 목적 | 도구 |
|---|---|
| 코드 탐색 | `search`, `inspect`, `trace`, `impact`, `overview` |
| 프로젝트 관리 | `init`, `status`, `doctor`, `languages`, `watch` |
| 이력·환경 관리 | `history`, `branch`, `cache`, `uninstall` |

초기화, 복원, 이력 업그레이드, 브랜치 전환·삭제와 실제 캐시 삭제에는 `confirm: true`가 필요하다.
**프로그램 제거는 등록된 모든 이력을 삭제한다.** `admin` 권한과 `confirm` 값 `remove_all_histories`가 모두 필요하다.

결과는 `structuredContent`의 `metadata`, `results`, `summary`에서 읽는다. 응답은 최대 200행·1 MiB이며 `watch`는 요청당 1~60초다.
`isError`가 참이면 `code`, `message`, `retryable`을 확인한다. 변경 요청 중 연결이 끊기면 재시도 전에 실제 상태를 확인한다.

## JSONL 세션

`kodstar serve --stdio`는 KodStar 전용 JSONL v2 세션을 연다. 프로젝트 루트에서 실행한 뒤 요청마다 한 줄을 보낸다.

```jsonl
{"protocol_version":2,"id":"q1","method":"query","params":{"query":{"kind":"symbols","file":"src/cart.py"}}}
```

응답을 `id`로 구분하고 `complete` 이벤트의 `exit_code`까지 읽는다. 실행 중인 요청을 취소하려면 별도 ID로 `cancel`을 보내고 `params.request_id`에 원래 ID를 넣는다. stdin을 닫으면 접수한 작업을 마친 뒤 종료한다.
