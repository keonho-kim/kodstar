# KodStar 기능 명세

[빠른 시작](README.md#quick-start) · [도구 연동](docs/integrations.md) · [아키텍처](docs/architecture.md) · [개발](docs/development.md)

KodStar는 디스크에 저장된 소스를 읽어 정의와 사용 관계를 찾는다. 분석 중에 프로젝트 코드나 빌드 스크립트를 실행하거나 의존성을 설치하지 않는다.

## 프로젝트 준비

프로젝트 루트에서 `kodstar init`을 실행한다. 처음에는 분석할 디렉터리를 확인한다. 자동화에서는 경로를 확인한 뒤 `kodstar init /work/project --yes`를 사용한다.

- **검사 대상**은 Git 무시 규칙, 기본 제외 규칙과 `exclude`를 적용한 일반 파일이다. 심볼릭 링크는 탐색하지 않는다. 민감한 파일은 초기화 전에 제외한다.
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

같은 이름의 정의가 여러 개라면 한정 이름이나 `--at LINE:BYTE_COLUMN`으로 구분한다. 줄과 열은 1부터 센다.
`--sites`는 개별 사용 위치를, `--relation calls`는 호출 관계를 보여 준다.
`--depth N`으로 깊이를 정하거나 `--transitive`로 간접 관계를 따라간다.
후보와 외부 대상은 각각 `--include-candidates`, `--include-external`로 포함한다.
사용할 수 있는 옵션은 `kodstar refs --help`처럼 명령별 도움말에서 확인한다.

## 변경 영향 확인

`kodstar impact src/cart.py`는 파일의 모든 정의를 참조하는 코드를 찾는다. `kodstar impact src/cart.py subtotal`은 지정한 심볼과 그 멤버로 범위를 좁힌다. 기본적으로 간접 영향까지 추적하며 결과 수와 방문 수 한도가 적용된다. 직접 호출자만 보려면 `--relation calls --depth 1`을 추가한다.

수정 전에 영향 후보를 확인하고, 저장한 뒤 같은 명령을 다시 실행한다. 정적 분석에서 찾은 연결이 실제 실행을 보장하지는 않는다.

## 어떤 상태를 읽을까?

| 목적 | 방법 |
|---|---|
| 저장한 변경 반영 | 기본 조회가 파일 메타데이터를 확인한다. `--verify`는 내용 해시까지 확인한다. |
| 변경 검사 없이 빠르게 조회 | `--no-refresh`로 마지막 정상 분석을 읽는다. 최근 편집이 빠질 수 있다. |
| 저장할 때마다 갱신 | `kodstar watch`를 실행하고 종료할 때 Ctrl+C를 누른다. |

`explain`은 문서 링크를 표시할 때 해당 파일만 읽어 분석 당시의 해시와 대조한다. 문서가 바뀌었거나 읽을 수 없으면 해당 링크에 `document_unavailable`을 표시하고 코드 조회 결과는 유지한다.

`kodstar status`에서 분석 세대와 범위를 확인한다. 결과가 불완전하면 `kodstar doctor`로 실패·누락 원인을 확인한다. 전체 재분석은 `kodstar init --full`로 실행한다.

## 설정과 데이터 관리

설정은 기본값 → `~/.kodstar/config.toml` → `--config`로 지정한 TOML → CLI 옵션 순으로 적용한다.
프로젝트에 설정 파일을 두면 해당 파일을 사용할 명령마다 `--config ./kodstar.toml`을 지정한다.

```toml
exclude = ["generated/**", "secrets/**"]
jobs = 2
limit = 200
lock_timeout_ms = 5000
```

`jobs` 또는 `--jobs`로 파싱 작업자 수를 지정할 수 있다. 생략하면 기본 2개를 사용한다. 최초 구축에서 파일이 128개 이상이고 C/C++ 입력이나 해당 언어로 지정한 규칙이 없으면 CPU와 메모리 여유에 따라 최대 4개까지 늘린다.

등록 정보와 분석 캐시는 `~/.kodstar/`에 저장한다. `kodstar cache list`로 사용량을 확인하고 `kodstar cache gc --dry-run`으로 정리 대상을 미리 본다.

- `kodstar cache clean`은 현재 프로젝트의 유휴 분석 캐시를 지운다. `--all`은 전체 프로젝트에 적용된다. 등록한 프로젝트는 다음 일반 조회 때 캐시를 다시 만든다.
- 인덱스 형식 19는 현재 형식 20과 호환되지 않는다. 진행 중인 복원이나 브랜치 전환은 구버전에서 마치고 서버와 감시를 종료한다. 구버전의 `uninstall`은 체크포인트까지 삭제할 수 있으므로 제거하지 않고 새 버전을 설치한다. 프로젝트 루트에서 새 CLI로 `kodstar cache clean --root .`과 `kodstar init`을 순서대로 실행한다.
- `kodstar uninstall`은 프로그램과 설정, 등록 정보, 관리 대상 분석 캐시를 제거한다. 먼저 실행 중인 서버와 감시를 종료한다.

캐시 정리와 프로그램 제거는 프로젝트 내부의 기존 `.kodstar/`와 작업 파일을 변경하지 않는다.
