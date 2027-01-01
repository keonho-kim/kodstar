# 도구 연동

[빠른 시작](../README.md) · [CLI와 설정](../kodstar-spec.md) · [아키텍처](architecture.md)

| 필요한 작업 | 인터페이스 |
|---|---|
| 스크립트에서 한 번 조회 | 기본 JSON 또는 `--format jsonl --all`로 전체 행 내보내기 |
| AI 클라이언트에서 도구 탐색·호출 | [MCP server](#mcp-server) |
| Rust에서 직접 호출 | [kodstar-core](../crates/kodstar-core/src/lib.rs)의 `Engine::execute`와 `QuerySink` |

## CLI 결과 읽기

```sh
kodstar search inspect src/cart.py subtotal --direction in --sites
```

코드 조회의 CLI 기본 JSON과 MCP `structuredContent`는 같은 버전 5 객체를 반환한다. 결과는 stdout에, 오류와 `--verbose true`로 요청한 진행 정보는 stderr에 기록한다. `kodstar manage watch`는 기본적으로 JSONL을 스트리밍한다.

- `results`를 사용하기 전에 `complete`, `truncated`, `reasons`를 확인한다. `coverage`는 프로젝트 전체 통계다. 일반 조회에서는 값이 있는 제한 사항만 담으며 모두 0이면 생략한다.
- `freshness`는 메타데이터 확인 시 `metadata_checked`, 내용 검증 시 `content_verified`, 검사 생략 시 `not_checked`다.
- `generation`으로 같은 프로젝트의 연속 조회가 같은 분석 세대를 읽었는지 확인한다.

종료 코드는 완료 `0`, 작업 오류 `1`, 잘못된 인자 `2`, 한도 초과·불완전한 결과 `3`, 대상 없음·모호함 `4`, 취소 `130`이다.

## MCP server

Bind one server to one project. Use [stdio client configuration](../README.md#connect-an-mcp-client) when an agent launches the process, or HTTP when several clients share a local server.

```sh
kodstar serve --root /path/to/project
kodstar serve --transport http --root /path/to/project --bind 127.0.0.1:8765
```

For HTTP, connect to `http://127.0.0.1:8765/mcp`. Read the token for the required scope from the private credential file named on stderr and send `Authorization: Bearer <token>`. The server accepts loopback connections and rejects browser Origin headers. Include a progress token to receive SSE progress events.

### Choose a permission scope

`--access` sets the stdio scope and the highest HTTP token scope. Each level includes the preceding actions.

| Scope | Tool | Actions |
|---|---|---|
| `current` (default) | `search` | `map`, `find`, `inspect`, `impact`, `trace`, `unused`, `status` |
| `write` | `manage` | `init`, `doctor`, `languages`, `watch`, `cache-list`, `cache-clean` |
| `admin` | `manage` | `cache-gc`, `uninstall`, and `all` for listing or cleaning caches |

On `not_initialized`, run `kodstar init` at the project root, then retry in the same session. With write access and explicit approval, a client can call `manage` with `{"action":"init","params":{"confirm":true}}`.

### Follow a symbol through the project

Use the tool names in `tools/list`. Each call takes an `action` and an optional `params` object. All paths are relative to the bound root. These `tools/call` parameters work with the [Python example](../README.md#try-a-two-hop-change).

```jsonl
{"name":"search","arguments":{"action":"map"}}
{"name":"search","arguments":{"action":"find","params":{"name":"subtotal"}}}
{"name":"search","arguments":{"action":"inspect","params":{"file":"cart.py","name":"subtotal","direction":"in","relations":["calls"],"sites":true}}}
{"name":"search","arguments":{"action":"trace","params":{"from":"cart.py::place_order","to":"cart.py::subtotal","direction":"out"}}}
{"name":"search","arguments":{"action":"impact","params":{"file":"cart.py","name":"subtotal"}}}
{"name":"search","arguments":{"action":"unused"}}
```

Use `inspect` with `file` alone for definitions. Add `name` for direct links. Copy `file`, `name` and `at` from a hit to select a specific overload. Both `at` and `site` use one-based [line, UTF-8 byte column] pairs. A site belongs to the source file unless `site_file` is present. Use `view=files` for neighboring files or `view=explain` for resolution evidence about a named definition.

For parameter and branch dependencies, use the same `search` tool with a function selector.

```json
{"action":"inspect","params":{"file":"cart.py","name":"checkout","view":"flow"}}
```

Read `inputs` on return, write and state rows. A `contract` row lists declared dependencies of a SQL, Protobuf, GraphQL, OpenAPI or CSS symbol. An omitted `inputs` list is empty. `flow_partial` means some transfers are unknown. `flow_unavailable` means this declaration has no supported body. Both require further inspection. Check the target and its call sites before acting on an inferred reflection or dependency injection edge. The analyzer follows explicit bindings in source and does not load the application's runtime configuration.

Use the same tool to follow a derived value or a CSS custom property. Pass the exact symbol name from `inspect`.

```json
{"action":"inspect","params":{"file":"Widget.tsx","name":"Widget::doubled","view":"flow"}}
```

```json
{"action":"inspect","params":{"file":"style.css","name":"--btn","view":"flow"}}
```

### Read results and recover

- During the first authorized initialization in the same engine, a scoped query can return `freshness=building`, `complete=false` and `index_building` before publication. Repeat after initialization to see project-wide results.

- Use `refresh=metadata` (default) to detect saved edits, `verify` to hash contents or `none` to use the saved index. Check `generation`, `freshness`, `complete`, `truncated` and `reasons`. Use `status` for full project counts.
- Code queries default to 10 rows. Set `limit` to 1–200 within the byte budget. For a detailed local stream use `--format jsonl --all`.
- The default evidence includes resolved and inferred links. Use `evidence=strict` for resolved links or `all` to include candidates. Check `path_evidence` for indirect impact and `resolution` for individual targets, including sites with a `macro_effect`.
- Review `unused_candidate` entries manually. `incoming` counts distinct users within the isolated set. Runtime registration and external use can escape static analysis.
- On `isError`, inspect `code`, `message` and `retryable`. Back off on busy reads. Check status before retrying an interrupted write or relying on a pending watch update. Supply `seconds` from 1–60 for `watch`.
- Preview global cleanup using `cache-gc` with `dry_run=true`. Deletion requires explicit approval and `confirm=true`. Uninstall needs separate approval and `confirm="remove_kodstar"`. It ends server access and preserves project directories.
