# 에이전트 런타임 계획 — 끊기지 않는 세션 · 에이전트 조작 · 에이전트 협업 · 다중 AI 도구

브랜치: `feat/agent-runtime`

## 목표

Herdr(https://github.com/herdrdev/herdr, Apache-2.0)의 장점을 터미널 어시스턴스에 들여온다.
화면 중심 장점(분할 뷰·대시보드·프리셋·워크트리·사용량 칩·허가 대기 강조·폰 원격)은 그대로 유지한다.

| Herdr 장점 (README 확인) | 우리 앱 도입 방식 |
|---|---|
| 클라이언트를 닫아도 백그라운드 서버가 터미널 유지. 재시작 후엔 배치 복원 + 지원 에이전트 이어하기(원 프로세스는 못 살림) | 1단계 트레이 상주 → 3단계 별도 세션 프로세스 |
| 에이전트가 CLI·소켓 API로 창 생성·서로 지시·상대가 막힐 때까지 대기 | 4단계 MCP 서버 + `ta` CLI |
| Claude Code·Codex·Cursor·opencode·Grok 등 다수 에이전트 상태 표시 | 2단계 에이전트 목록(레지스트리) |
| 여러 머신 한 창 | 범위 밖 (폰 원격이 자리 비움 시나리오를 맡는다) |

## 현재 구조의 제약

- PTY·상태 판정·훅 읽기·원격 서버가 모두 Tauri 앱 프로세스 안에 있다
  (`src-tauri/src/pty.rs` PtyManager, `hooks.rs`, `remote/*`).
- 그래서 **창 닫기 = 앱 종료**이고(`main.rs` intercept_quit, RunEvent::ExitRequested),
  **앱 종료·비정상 종료·자동 업데이트 때 실행 중인 에이전트가 모두 끝난다.**
  지금은 재실행 후 `--resume` 배너(`resume.rs`, `session-restore.js`)로 대화만 이어 간다.
- Claude·Codex 처리가 곳곳에 하드코딩돼 있다: `hooks.rs`(훅 설치·상태 파일), `resume.rs`(agent_cmd),
  `claude.rs`·`codex.rs`, 사용량 칩(`*_usage.rs`, `app.js`).

## 단계

### 1단계 — 창을 닫아도 앱 상주 (1~2일)

- 창 닫기(X·Cmd+W) → 앱 종료 대신 창 숨김. 세션·폰 원격·푸시 알림은 계속 동작.
- 메뉴 막대(macOS)·트레이(Windows) 아이콘: 열기 · 허가 대기 N · 종료. 허가 대기가 있으면 아이콘 옆에 숫자.
- 다시 열기: 트레이 클릭, macOS Dock 아이콘 클릭(RunEvent::Reopen).
- 완전 종료: Cmd+Q·트레이 '종료'. 기존 작업 중 확인 모달(intercept_quit) 그대로.
- 설정 '에이전트 > 세션 실행'에 "창을 닫아도 백그라운드에서 계속 실행" (기본 켜짐).
  처음 창을 닫을 때 한 번 안내 알림.
- 한계: 앱 종료·비정상 종료·업데이트에는 여전히 끊긴다 → 3단계.
- 확인할 위험: 숨긴 웹뷰의 타이머 지연(WKWebView·WebView2). 상태 판정·알림은 백엔드 이벤트 기반이라
  영향이 작을 것으로 보지만 실기기에서 숨긴 채 완료·허가 대기 알림이 오는지 확인한다.

### 2단계 — 에이전트 목록(레지스트리) (3~5일)

에이전트마다 한 곳에 정의를 모은다.

```
id, 표시 이름, 실행 명령 감지 패턴, 이어하기 인자(--resume 등),
상태 감지 방법: hook(설치·제거 함수) | osc(알림 시퀀스) | output(화면 문구, 깨지기 쉬움 표시),
사용량 출처(있으면), 아이콘·색
```

- 기존 Claude·Codex를 이 구조로 옮기는 리팩터부터(동작 변화 없음, 테스트로 고정).
- 이후 Gemini CLI·opencode·Cursor CLI 등을 하나씩 추가. 추가 전 각 도구 문서에서 훅·알림 지원을 확인하고,
  화면 문구 감지만 가능한 도구는 설정에 "추정" 표시.

### 3단계 — 별도 세션 프로세스 (보류)

보류 (2026-12-04). 1단계(창을 닫아도 상주)와 업데이트 후 `--resume` 이어하기로 일상 사용은 충분하다.
남는 이득(앱 업데이트·비정상 종료에도 실행 중 작업이 끊기지 않음)에 비해 비용(2~4주, Windows 업데이트 시
실행 파일 잠금, sidecar 서명·공증)이 크다. 끊김이 실제로 불편해지면 다시 검토한다.
재검토 시 메모: Windows 는 세션 프로세스를 버전별 사본 위치에서 실행해 설치 파일 잠금을 피하고,
배포 전 0.29.x → 새 버전 실제 업데이트를 두 OS 에서 시험한다.

### 4단계 — 에이전트가 앱을 조작 (1~2주)

설정 '에이전트 > 에이전트 조작'(기본 꺼짐)을 켜면 동작한다. 켠 뒤 새로 연 탭부터 쓸 수 있다.

**로컬 API** (`src-tauri/src/agent_api.rs`)
- 127.0.0.1 임의 포트의 HTTP 서버(axum, 폰 원격과 별개). 앱 실행마다 비밀값을 새로 만든다.
- 탭(PTY)마다 환경변수 주입: `TA_API`(주소), `TA_TOKEN`(탭 id 와 비밀값으로 만든 토큰), `TA_SESSION_ID`(기존),
  `PATH` 앞에 `~/.terminal-assistance/bin`(`ta` 실행 래퍼).
- 인증: `Authorization: Bearer <탭id>.<토큰>` → 호출한 탭을 안다. `Origin` 헤더가 있는 요청(브라우저)과
  Host 가 127.0.0.1 이 아닌 요청은 거부한다(DNS rebinding 방지).
- **조작 범위**: 목록은 모든 탭을 보이되, 프롬프트·출력 읽기·대기는 **호출 탭이 띄운 탭과 그 하위 탭만** 허용한다
  (사용자가 연 탭은 건드릴 수 없다 — 프롬프트 주입된 에이전트가 권한 우회 모드 탭을 조종하는 것을 막는다).
- `GET /v1/sessions` — 탭 목록 {id, title, projectId, cwd, status, parent, mine(조작 가능), self}
- `POST /v1/sessions` {projectId?, command?} — 새 탭(기본: 호출 탭과 같은 프로젝트). command 는 화면이 프리셋과
  같은 방식(명령과 Enter 를 간격을 두고)으로 실행한다. 부모-자식 관계를 기록한다.
  상한: 탭당 살아 있는 자식 8, 깊이 3, 전체 세션 상한(원격과 같음).
- `POST /v1/sessions/{id}/prompt` {text} → {ticket}
  - 대상 탭 전경에 **에이전트가 있을 때만** 받는다(훅 상태 또는 전경 프로세스 판별). 셸이 앞이면 409 `no_agent` —
    셸 명령으로 실행되는 사고를 막는다.
  - 화면 예약 큐로 넘긴다: 쉬는 탭이면 바로 전송, 작업 중·허가 대기면 예약(끝나면 전송). 전달 확인·재시도는
    기존 예약 큐 규칙 그대로. 화면이 전달을 마치면 ticket 을 백엔드에 알린다. 화면이 응답하지 않으면 503.
- `GET /v1/sessions/{id}/output?lines=N` — **화면(xterm)에 그려진 버퍼**의 끝 N 줄. 원시 스크롤백은 TUI 의 커서 이동·
  다시 그리기로 읽을 수 없어서 쓰지 않는다.
- `GET /v1/sessions/{id}/wait?for=ready|agent|done|waiting&timeout=초` — 한 번에 최대 45초(MCP 도구 시간 제한 안쪽).
  아직이면 {status:"pending"} 을 돌려주고 호출 측이 다시 부른다(CLI 는 내부에서 반복).
  - agent: 전경에 에이전트가 뜰 때까지 (새 탭에서 codex 실행 직후 등).
  - ready: 에이전트가 떠서 입력을 기다리는 상태(시작 출력이 끝남) — 프롬프트를 보내기 전에 쓴다.
  - done: 이 탭에 보낸 프롬프트가 모두 전달됐고, **마지막 전달 이후에** 쉬는 상태(done·idle)로 바뀐 경우만.
    API 로 프롬프트를 보낸 적이 없으면 현재 쉬는 상태도 인정.
  - waiting: 사람의 허가 결정을 기다림(입력 대기가 아니다).
- **허가 우회 금지**: 승인·거부 키를 보내는 API 는 없다. 원시 키 입력 API 도 두지 않는다(예약 큐만).
- 화면 요청·응답 통로: 백엔드가 `ta:agent-req {reqId, kind, ...}` 이벤트를 보내고 화면이 `agent_api_reply(reqId, value)`로
  답한다(prompt 접수·output 읽기·명령 실행). 화면이 숨어 있어도 웹뷰는 돈다(1단계 확인).

**`ta` CLI · MCP** — 별도 바이너리 없이 앱 실행 파일이 `ta` 인자로 실행되면 Tauri 를 띄우지 않고 CLI 로 동작한다
(sidecar 서명 문제 회피). `~/.terminal-assistance/bin/ta`(Windows `ta.cmd`)가 앱 실행 파일을 부른다.
Windows 릴리즈 빌드는 GUI 서브시스템이라 콘솔 출력은 `AttachConsole(ATTACH_PARENT_PROCESS)` 가 필요하다(MCP 의 파이프
입출력은 상속된다). Windows 동작은 실기기 확인 전까지 '미확인'으로 둔다.
- `ta list` · `ta new [--project ID] [--cmd "..."]` · `ta prompt <id> <text>` · `ta read <id> [--lines N]` ·
  `ta wait <id> [--for done] [--timeout S]` · `ta mcp`(MCP stdio 서버, 같은 기능을 도구로 노출)
- 설정 화면에 Claude Code·Codex 등록 명령을 복사 버튼으로 보여 준다
  (`claude mcp add --scope user terminal-assistance -- ~/.terminal-assistance/bin/ta mcp` 등).

**완료 조건**: Claude Code 탭에서 MCP 로 새 탭을 띄워 codex 실행 → 프롬프트 전달 → 완료 대기 → 출력 읽기까지
실앱에서 확인. 허가 대기 탭에 보낸 프롬프트는 예약으로만 들어가는지 확인.

### 5단계 — 에이전트끼리 일 나누기

4단계 API 위에 "맡기기 → 기다리기 → 결과 받기" 흐름과 화면 표시를 얹는다.

**결과 받기 — 마지막 응답 원문** (`ta result <id>`, MCP `read_result`, `GET /v1/sessions/{id}/result`)
- 화면 버퍼(5,000줄 한도·TUI 장식)가 아니라 그 탭 에이전트의 대화 기록에서 마지막 응답을 원문으로 읽는다.
  - Claude: 훅이 기록한 대화 id → `~/.claude/projects/**/<id>.jsonl` 의 마지막 assistant 텍스트.
  - Codex: 탭 생성 이후·같은 경로의 최신 rollout → 마지막 agent 메시지.
  - 그 밖의 도구: 아직 기록 형식을 확인하지 못해 `{source:"screen"}` 으로 화면 끝 200줄을 돌려준다.
- 응답 {agent, source: "transcript"|"screen", text, conversationId?}. 크기 상한 256KB(넘으면 끝부분).

**화면 표시**
- 사이드바: 에이전트가 띄운 탭을 부모 탭 아래에 들여 쓰고 "↳ S1" 표시. 패널 헤더에도 부모 표시.
- 부모 관계는 백엔드 `agent_tree()` 명령과 `ta:agent-tree` 이벤트로 화면에 전달(앱 재시작 시 사라짐 — 세션도 끝난다).

**에이전트 안내** — MCP `initialize` 의 instructions 에 권장 흐름을 적는다:
`new_session(command)` → `wait(ready)` → `send_prompt` → `wait(done)`(pending 이면 반복) → `read_result`.
자식 탭은 허가가 필요하면 사람에게 묻는다는 점, 같은 폴더에서 동시에 파일을 고치면 충돌한다는 점도 적는다.

**위임 프리셋** — 설정 '에이전트 조작'에 "위임 프리셋 추가" 버튼: 전역 프리셋 두 개를 더한다
(이미 있으면 건너뜀). "Codex 에게 변경 리뷰 맡기기", "다른 에이전트와 나눠서 조사". 프롬프트 프리셋이라
에이전트 탭에서 누르면 그 에이전트가 MCP 도구로 위임을 수행한다.

## 지키는 원칙

- 화면 클라이언트가 계속 주인공: 분할·대시보드·프리셋·워크트리·사용량·폰 원격은 단계마다 그대로 동작해야 한다.
- 허가(승인·거부)는 사람만 한다.
- 단계마다 `main`에 병합 가능한 상태로 끝낸다(테스트 통과, 실앱 확인). 1·2단계는 3단계 없이도 쓸모가 있어야 한다.

## 결정 필요 (단계 진입 전)

- 3단계: 세션 프로세스를 앱 번들 sidecar로 둘지, 별도 설치(launchd·서비스)로 둘지. 기본안은 sidecar + 앱이 필요할 때 띄움.
- 4단계: 외부 에이전트 조작 기본값(꺼짐 권장)과 허용 범위.
