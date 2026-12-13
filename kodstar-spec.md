# KodStar 기능 명세

[빠른 시작](README.md#quick-start) · [도구 연동](docs/integrations.md) · [아키텍처](docs/architecture.md) · [개발](docs/development.md)

KodStar는 디스크에 저장된 소스를 읽어 정의와 사용 관계를 찾는다. 분석 중에 프로젝트 코드나 빌드 스크립트를 실행하거나 의존성을 설치하지 않는다.

## 프로젝트 준비

프로젝트 루트에서 `kodstar init`을 실행한다. 처음에는 저장 대상 경로를 확인한다. 자동화에서는 경로를 확인한 뒤 `kodstar init /work/project --yes`를 사용한다.

- **보존 범위**는 Git 무시 규칙, 기본 제외 규칙과 `exclude`를 적용한 파일이다. 분석할 수 없는 파일과 바이너리도 보존될 수 있으므로 민감한 파일은 초기화 전에 제외한다.
- **프로젝트 위치**는 현재 디렉터리에서 가장 가까운 등록 상위 경로다. `--root`로 지정할 수 있다. 파일 인자는 현재 디렉터리를 기준으로 해석한다.
- **분석 범위**는 `kodstar languages`로 확인한다. C/C++은 내장 Clang으로 구문 분석을 보강한다. 동적 호출이나 외부 환경에 의존하는 관계는 확정되지 않을 수 있다.

## 코드 조회

아래 명령 앞에 `kodstar`를 붙인다. `FILE`은 파일 경로, `NAME`은 심볼 이름이다.

| 목적 | 명령 |
|---|---|
| 프로젝트 구조와 주요 의존성 확인 | `overview` |
| 이름으로 정의 찾기 | `search NAME` · 접두어는 `--prefix`, 여러 단어는 `--ranked` |
| 파일의 정의 또는 연결된 파일 보기 | `symbols FILE` · `list FILE` |
| 심볼의 양방향 관계, 의존 대상, 사용처 보기 | `related FILE NAME` · `deps FILE NAME` · `refs FILE NAME` |
| 연결 근거와 대상을 찾지 못한 이유 확인 | `explain FILE NAME` |
| 두 심볼 사이의 최단 경로 찾기 | `path 'FILE::NAME' 'FILE::NAME'` |
| 파일 또는 심볼의 영향 후보 찾기 | `impact FILE [NAME]` |
| 체크포인트 이후 변경과 삭제의 영향 찾기 | `impact --since REV` |

같은 이름의 정의가 여러 개라면 한정 이름이나 `--at LINE:BYTE_COLUMN`으로 구분한다. 줄과 열은 1부터 센다.
`--sites`는 개별 사용 위치를, `--relation calls`는 호출 관계를 보여 준다.
`--depth N`으로 깊이를 정하거나 `--transitive`로 간접 관계를 따라간다.
후보와 외부 대상은 각각 `--include-candidates`, `--include-external`로 포함한다.
사용할 수 있는 옵션은 `kodstar refs --help`처럼 명령별 도움말에서 확인한다.

## 어떤 상태를 읽을까?

| 목적 | 방법 |
|---|---|
| 저장한 변경 반영 | 기본 조회가 파일 메타데이터를 확인한다. `--verify`는 내용 해시까지 확인한다. |
| 변경 검사 없이 빠르게 조회 | `--no-refresh`로 마지막 정상 분석을 읽는다. 최근 편집이 빠질 수 있다. |
| 작업 파일을 유지하며 특정 시점 조회 | `--rev REV`에 체크포인트 ID나 이름을 준다. |
| 저장할 때마다 갱신 | `kodstar watch`를 실행하고 종료할 때 Ctrl+C를 누른다. |

`kodstar status`에서 소스 체크포인트와 분석 시점을 비교한다. 둘이 다르거나 결과가 불완전하면 `kodstar doctor`로 실패·누락 원인을 확인한다. 전체 재분석은 `kodstar init --full`로 실행한다.

## 체크포인트와 브랜치

KodStar는 관찰한 변경을 로컬 체크포인트로 보존한다. `kodstar history`에서 ID와 이름을 확인한다.
`kodstar history save baseline`은 현재 상태에 이름을 붙인다. 한 체크포인트에 이름 하나만 붙일 수 있다.

- `kodstar history diff`는 최신 시점과 부모 사이의 파일 변경을 보여 준다. `--graph`를 추가하면 관계 변화를 비교한다. 두 시점을 지정하려면 `--from REV --to REV`를 함께 쓴다.
- `kodstar branch`는 KodStar 브랜치를 나열한다. `branch create NAME`으로 만든 뒤 `branch switch NAME`으로 전환한다. `branch delete NAME`은 현재 브랜치 이외의 참조를 삭제한다.
- **`kodstar history restore REV [PATH]`와 브랜치 전환은 작업 파일을 변경한다.** 현재 변경을 먼저 보존한다. 복원 경로를 생략하면 프로젝트 전체가 대상이다.

## 설정과 데이터 관리

설정은 기본값 → `~/.kodstar/config.toml` → `--config`로 지정한 TOML → CLI 옵션 순으로 적용한다.
프로젝트에 설정 파일을 두면 해당 파일을 사용할 명령마다 `--config ./kodstar.toml`을 지정한다.

```toml
exclude = ["generated/**", "secrets/**"]
jobs = 2
limit = 200
lock_timeout_ms = 5000
```

| 위치 | 용도와 관리 |
|---|---|
| 프로젝트의 `.kodstar/` | 원문과 체크포인트를 보관한다. 버전 관리에서 제외한다. 이력 형식 전환이 필요하면 `kodstar history upgrade`를 사용한다. |
| `~/.kodstar/` | 설정, 등록 정보와 재생성 가능한 분석 캐시를 보관한다. `kodstar cache list`로 사용량을 확인한다. |

`kodstar cache gc --dry-run`으로 정리 대상을 확인한다. `kodstar cache clean`은 현재 프로젝트의 유휴 분석 캐시를 지우고 체크포인트를 유지한다. `--all`은 전체 프로젝트에 적용된다.

**`kodstar uninstall`은 등록된 모든 프로젝트의 체크포인트까지 제거한다.** 실행 중인 서버와 감시를 먼저 종료한다. 원본 작업 파일은 유지된다.
