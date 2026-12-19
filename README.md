# Terminal Assistance

AI(Claude Code 등) 시대의 **멀티 프로젝트 터미널 워크스페이스**.
프로젝트를 미리 등록해 두고 클릭 한 번으로 터미널을 전환하며, 각 터미널이 **무슨 작업을 하고 있는지 / 끝났는지**를 한눈에 봅니다.

🌐 **소개·사용 설명서 페이지: https://zzamjak-cloud.github.io/TerminalAssistance/** (한국어 · English)

macOS · Windows 지원 (Tauri 2 — 시스템 WebView 기반이라 Electron 대비 메모리 점유가 낮습니다).

## 주요 기능

- **프로젝트 레지스트리** — 프로젝트(이름·경로·색상)를 등록해 두고 클릭 한 번으로 해당 경로의 터미널 열기/전환. `cd` 반복 끝.
- **멀티 세션 + 상태 시각화** — 세션마다 실시간 상태 표시:
  - 🟢 실행 중 (점멸) / ⚪ 대기 / 🔵 **완료** (배지 + 데스크톱 알림) / 🔴 종료됨
  - 완료 판정: Claude Code 훅이 설치된 세션은 `Stop` 훅 신호만을 완료로 본다 (도구 실행 중 출력 공백을 완료로 오판하지 않는다). 훅이 없는 세션은 3초 이상 돌던 작업이 5초 이상 조용해질 때 완료.
  - **셸 통합(zsh·bash)** — 셸이 명령의 시작·종료(OSC 133)를 알려 주면, 훅이 없는 세션은 명령이 끝나는 즉시 완료를 판정하고 0 이 아닌 종료 코드는 **실패**(붉은색·알림에 종료 코드)로 표시합니다. `Cmd/Ctrl+↑/↓` 로 이전·다음 프롬프트로 이동합니다. 셸 설정 파일은 수정하지 않으며 설정에서 끌 수 있습니다.
  - 다른 세션을 보고 있어도 백그라운드 작업 완료를 놓치지 않습니다.
- **Git 워크트리 런처** — 프로젝트 행의 브랜치 아이콘으로 같은 저장소를 다른 브랜치의 형제 폴더로 펼치고 그 자리에서 세션을 엽니다. 브랜치마다 파일이 분리되므로 한 저장소에서 여러 에이전트를 동시에 돌려도 작업이 충돌하지 않습니다. 사이드바에는 부모 아래 들여쓰기로 붙고, 제거할 때는 열린 세션·커밋하지 않은 변경·push 하지 않은 커밋을 먼저 확인합니다.
- **변경 검토 패널** — 프로젝트·워크트리 행의 검토 아이콘으로 작업 중 변경과 기준 브랜치 대비 커밋분을 파일별 diff 로 봅니다. 고른 파일만 커밋하고, push 한 뒤 GitHub PR 작성 페이지를 바로 엽니다.
- **전 세션 대시보드** — `Cmd/Ctrl+Shift+D` 로 모든 세션의 상태를 한 화면에 봅니다. 상태 정렬에서는 **허가 대기 → 완료 → 진행중 → 대기중** 구역으로 나뉘어 내가 개입해야 할 세션을 먼저 보고, 프로젝트·최근 활동 정렬에서는 프로젝트 단위로 묶입니다. 허가 대기 카드만 주황으로 강조되고, 카드에는 "4분째 대기"·"2:12 진행중"·"18분 전 완료"처럼 경과 시간이 적힙니다. 카드 클릭은 그 세션으로 전환, **우클릭은 분할 패널 배정**(대시보드는 열린 채로 남아 연달아 배치할 수 있습니다).
- **재시작 세션 복원** — 앱을 다시 켜면 지난번 열려 있던 세션이 같은 경로·같은 이름으로, 분할 배치까지 그대로 다시 열립니다. 지난 화면 내용(탭당 최근 256KB)도 구분선과 함께 되살립니다 — 터미널 출력이 이 컴퓨터 디스크에 저장되므로 설정에서 끌 수 있습니다. 그 경로의 최근 Claude/Codex 기록이 있으면 `이어서 하기` 배너로 `--resume` 을 한 번에 실행합니다.
- **명령 프리셋** — 자주 쓰는 작업 지시를 전역/프로젝트별로 등록. 클릭=실행, Shift+클릭=입력만, 우클릭·✎=수정. 드롭다운은 전역/프로젝트 전용을 나눠 보이고, 프리셋마다 구분용 색 막대 지정 가능. 프리셋 관리 창에서 순서·색상 변경.
- **이미지 첨부** — 클립보드 이미지 `Cmd/Ctrl+V` 또는 파일 드래그앤드롭 → PNG 저장 후 경로 자동 입력(Claude Code 가 이미지로 인식). 하단 스트립에서 **어떤 이미지를 전달했는지 썸네일로 확인**, 클릭하면 원본 열기.
- **모바일 원격 제어** — 폰 브라우저(PWA)에서 세션 상태 확인, 출력 보기, 프롬프트·특수키(Esc·Ctrl+C·방향키·Enter) 입력, 프리셋 실행, 새 세션 열기, 사진 첨부. "제어" 버튼으로 터미널 크기를 폰에 맞추고, 데스크톱 배너에서 되찾을 수 있습니다. 완료·허가 대기는 ntfy 푸시로 받습니다. QR 페어링 기기별 토큰, 기본 꺼짐.
- **영어 UI** — 설정에서 한국어/English 전환. 모바일 웹앱은 폰 브라우저 언어를 따릅니다.
- **테마** — 다크/라이트 프리셋 12종 또는 배경색·강조색 직접 지정. 배경 밝기에 따라 글자·상태·프로젝트 색과 코드 하이라이트가 자동 보정됩니다.
- **자동 업데이트** — 새 버전이 릴리즈되면 앱이 알려주고 클릭 한 번으로 업데이트. 재시작 후 각 탭의 Claude Code·Codex 를 같은 대화로 자동으로 이어 실행하며, 작업 중이면 끝난 뒤 설치할 수 있습니다. 크래시로 꺼진 뒤에도 같은 방식으로 복구합니다.
- **백그라운드 프로세스 정리 (macOS·Linux)** — 탭·앱을 닫을 때 그 세션이 띄운 서버·백그라운드 작업도 함께 종료하고, 이미 남은 프로세스는 "백그라운드 N" 배지에서 CPU·메모리와 함께 보고 종료합니다.
- **컨텍스트 경고** — Claude Code·Codex 의 대화 컨텍스트가 기준(기본 Claude 200K · Codex 창의 60%) 이상이면 응답이 끝난 뒤 세션 하단에 오렌지 알림으로 `/clear`(Codex `/new`)를 권합니다. 앱은 명령을 대신 입력하지 않습니다.

## 설치

[Releases](https://github.com/zzamjak-cloud/TerminalAssistance/releases/latest) 에서 다운로드:

| OS | 파일 |
|---|---|
| macOS (Intel/Apple Silicon 공용) | `Terminal.Assistance_x.y.z_universal.dmg` |
| Windows | `Terminal.Assistance_x.y.z_x64-setup.exe` |

> macOS 에서 "확인되지 않은 개발자" 경고가 뜨면: 우클릭 → 열기.
> Windows SmartScreen 경고가 뜨면: 추가 정보 → 실행.

## 사용법

1. **프로젝트 등록**: 좌측 하단 `+ 프로젝트 등록` → 폴더 선택. 
2. **터미널 열기/전환**: 사이드바에서 프로젝트 클릭. 이미 세션이 있으면 전환, 없으면 새로 엽니다.
   - `Cmd/Ctrl+1~9` 세션 전환 · `Cmd/Ctrl+T` 현재 프로젝트에 새 세션
   - `Cmd/Ctrl+J` 터미널 ↔ 프롬프트 입력창 커서 전환. 터미널에 프롬프트를 잘못 치고 있었다면 **치던 내용을 잘라내 입력창으로 옮겨줍니다** (분할 모드에서 `Tab` 은 패널 순회)
3. **작업 지시 프리셋**: 상단 `+ 프리셋` 으로 등록 → 칩 클릭으로 실행.
4. **이미지 전달**: 화면 캡처 후 터미널에서 `Cmd/Ctrl+V`, 또는 이미지 파일을 창에 드롭.
5. **상태 확인**: 사이드바의 세션 점 색으로 진행/완료 확인. 비활성 세션이 끝나면 알림이 옵니다.
6. **폰에서 보기 (모바일 원격 제어)**:
   - PC와 폰에 [Tailscale](https://tailscale.com) 을 설치하고 같은 계정으로 로그인합니다. 폰은 Tailscale 앱에서 VPN On Demand(iOS)·상시 VPN(Android)을 켜 두면 항상 연결됩니다. (평문 HTTP 서버라 공개 Wi-Fi·인터넷에 직접 열지 마세요)
   - 갤럭시에서 **삼성 월렛(삼성페이)이 "VPN 해제"를 요구**하면 Tailscale 앱 → 프로필 아이콘 → **App-based split tunneling** 에서 삼성 월렛·삼성 패스를 체크해 제외하세요. 앱 목록은 이름 순이라 한글 이름 앱은 맨 아래에 있고, 검색창에 `spay` 를 치면 바로 나옵니다.
   - 상단 `📱` 버튼 → Tailscale IP 를 자동으로 찾아 서버를 켜고 QR·코드를 보여줍니다. 폰 카메라로 QR 스캔(5분 유효, 1회용) → 연결.
   - 터미널 글씨가 작으면 터미널 영역을 **두 손가락으로 벌려** 글꼴만 키웁니다(하단 입력창·특수키는 그대로). 두 번 탭하면 화면 폭 맞춤으로 돌아갑니다. 배율은 기기에 기억됩니다.
   - **최적보기**: 터미널 크기(열·행)를 폰 화면에 맞춰 TUI 가 폰 폭으로 다시 그려집니다. 그동안 PC 터미널은 폰 크기로 고정되고 PC 배너의 "되찾기"로 돌아옵니다. 입력 자체는 최적보기 없이도 언제나 가능합니다.
   - 기본 설정(설정 → "Claude Code 를 클래식 렌더러로 실행")에서는 Claude Code 대화가 터미널 스크롤백에 남아 폰에서도 네이티브로 매끄럽게 스크롤됩니다. 이 설정을 끄면 Claude Code 가 전체 화면(대체 버퍼) 모드로 실행되어 스크롤백이 없고, 폰의 스와이프는 PC 의 마우스 휠처럼 TUI 에 전달되어 휠 이벤트 단위로 움직입니다(Claude Code 안에서 `/scroll-speed` 로 속도 조절 가능).
   - 안내에 따라 홈 화면에 추가하면 이후엔 아이콘만 눌러 바로 열립니다. iPhone 홈 화면 앱은 Safari 와 저장소가 분리되어 처음 한 번 `📱` 의 8자 코드를 입력합니다.
   - 한 번 연결하면 앱을 다시 켜도 서버가 자동으로 뜨고 폰은 그대로 접속됩니다. 기기는 `📱` 창에서 폐기할 수 있고 30일간 미사용 시 자동 만료됩니다.
   - 푸시 알림: 설정 → `모바일 원격 제어` 에서 ntfy 를 켜고, 폰 ntfy 앱에서 표시된 토픽을 구독합니다.

## 소스에서 빌드

요구사항: [Rust](https://rustup.rs), Node.js 20+, (Windows: WebView2 — Win11 기본 내장)

```bash
git clone https://github.com/zzamjak-cloud/TerminalAssistance.git
cd TerminalAssistance
npm install
npm run dev      # 개발 실행
npm run dev:isolated  # 설치본과 설정·데이터를 분리해 개발 실행 (최초 1회 설치본 프로젝트·프리셋 복사)
npm test         # 렌더러 단위 테스트 (scripts/test/*.test.js — 순수 node, 의존성 없음)
npm run build    # 배포 빌드 (dmg / exe)
```

### macOS: 권한 팝업이 반복되는 경우

서명 인증서 없이 빌드하면 앱이 ad-hoc(linker) 서명 상태로 남습니다. ad-hoc 서명은 인증서 체인이
없어서 macOS 가 권한 기록(TCC csreq)을 실행 파일의 cdhash 에만 고정하는데, cdhash 는 빌드마다
바뀝니다. 그래서 "전체 디스크 접근"을 허용해도 다음 빌드에서 무효화되고, 터미널에서 `claude` 가
홈 디렉터리를 훑을 때 문서·데스크탑·다운로드·음악·사진 폴더 권한 팝업이 매번 다시 뜹니다.

자체서명 인증서로 서명하면 csreq 가 `identifier + certificate leaf` 기준이 되어 재빌드해도
권한이 유지됩니다.

```bash
npm run sign:mac    # 최초 1회: 인증서 생성 + 현재 빌드 서명 (관리자 권한 불필요)
npm run build:mac   # 이후 빌드는 이 명령으로 — 빌드 중 자동 서명됨

bash scripts/macos-selfsign.sh reset    # 낡은 cdhash 에 묶인 기존 허용 기록 초기화
bash scripts/macos-selfsign.sh verify   # designated requirement 확인 (cdhash 가 없으면 정상)
```

`reset` 후에는 시스템 설정 → 개인정보 보호 및 보안 → 전체 디스크 접근에서 기존
`Terminal Assistance` 항목을 지우고 서명된 앱을 다시 등록하면 됩니다.

릴리즈도 같은 인증서로 서명되므로(아래 참고), 자동 업데이트 후에도 권한이 유지됩니다.
서명되지 않은 예전 버전을 쓰고 있다면 설치된 앱을 직접 재서명할 수도 있습니다.

```bash
bash scripts/macos-selfsign.sh installed   # /Applications 의 앱을 재서명
```

### 알림·Dock 에 옛 아이콘이 보일 때 (macOS)

알림 센터는 번들 ID 로 아이콘을 찾습니다. 빌드 산출물(`src-tauri/target/*/bundle`)과
언마운트된 dmg 사본이 같은 번들 ID 로 LaunchServices 에 남아 있으면 그중 오래된 번들의
아이콘이 알림에 쓰입니다. 아래 스크립트가 낡은 등록을 정리하고 아이콘 캐시를 갱신합니다.

```bash
bash scripts/macos-refresh-icon.sh
```

### macOS 릴리즈 서명 설정 (메인테이너용, 최초 1회)

릴리즈 빌드를 서명하지 않으면 **모든 사용자**가 업데이트마다 같은 권한 팝업을 다시 겪습니다.
CI 가 로컬과 동일한 자체서명 인증서를 쓰도록 secret 을 등록하세요.

```bash
bash scripts/macos-selfsign.sh export   # secret 값을 파일로 저장
```

`~/.tauri/terminalassistance-codesign-secrets.txt` 의 값들을 리포 Settings → Secrets and
variables → Actions 에 등록하고, **등록 후 파일을 삭제하세요**
(`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `KEYCHAIN_PASSWORD`).

- 인증서와 비밀번호는 `~/.tauri/terminalassistance-codesign.p12` / `.pass` 에 있습니다.
  **분실하면 재발급이 불가능하고**, 새로 만들면 designated requirement 의 leaf 해시가 바뀌어
  전체 사용자의 권한 허용이 한 번 초기화됩니다. 백업해 두세요.
- 개인키이므로 터미널·로그·리포에 노출되지 않게 다루세요. 유출되면 그 인증서로 서명된
  다른 앱이 사용자가 이 앱에 부여한 권한을 물려받을 수 있습니다.
- 릴리즈 워크플로에 검증 단계가 있어, 서명이 빠지면 릴리즈가 실패합니다.
- 공증(notarization)은 하지 않으므로 첫 실행 시 Gatekeeper 경고는 그대로 남습니다
  (현재 ad-hoc 상태와 동일). 이를 없애려면 Apple Developer ID 가 필요합니다.

> `npm run dev` 는 `.app` 번들이 아닌 실행 파일을 직접 띄우므로 이 방식으로 서명할 수 없습니다.
> 권한 동작을 확인할 때는 `npm run build:mac` 으로 만든 번들을 사용하세요.

## 릴리즈 (메인테이너용)

버전 태그를 푸시하면 GitHub Actions 가 macOS/Windows 를 빌드해 릴리즈를 게시하고,
설치된 앱들은 다음 실행 시 업데이트 팝업(변경 사항 링크: [CHANGELOG.md](CHANGELOG.md))을 띄웁니다.

```bash
# 1) src-tauri/tauri.conf.json 과 package.json 의 version 을 올리고
# 2) CHANGELOG.md 에 변경 사항 기록 후
git tag v0.2.0 && git push origin v0.2.0
```

필요 시크릿: `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (업데이트 서명 키).

서명 키는 GitHub 시크릿에만 있으면 되고, 로컬에는 필요 없다.
`.env` 파일은 동작하지 않는다 — Tauri v2 는 서명 키를 프로세스 환경변수에서만 읽는다.
개인키를 잃으면 기존 사용자에게 자동 업데이트를 내려보낼 수 없으니 저장소 밖에 백업해 둔다.

로컬에서 서명 포함 릴리즈 빌드를 확인해야 할 때 (Windows):

```powershell
# 키를 ~\.tauri\terminalassistance.key 에 두고
.\scripts\build-signed.ps1
```

서명 없이 `npm run build` 를 돌리면 msi/nsis 설치본까지는 만들어지고
업데이터 서명 단계에서만 실패한다 — 개발/동작 확인 목적이면 그대로 써도 된다.

## 아키텍처

```
src-tauri/          Rust 백엔드
  src/pty.rs        PTY 세션 관리 + 상태 머신 (portable-pty, 500ms 폴링 스레드 1개)
  src/store.rs      프로젝트·프리셋·설정 JSON 영속화
  src/main.rs       IPC 커맨드 + 플러그인 배선 (clipboard/dialog/notification/opener/updater)
  src/remote/       모바일 원격 서버 (axum HTTP/WS, 페어링·토큰 인증, 업로드, ntfy 푸시)
src/mobile/         모바일 웹앱 (원격 서버가 정적 서빙, PWA)
src/renderer/       프론트엔드 (순수 웹, 번들러 없음)
  terminal-view.js  xterm.js 세션 뷰 (비활성 세션도 버퍼 유지 → 전환 비용 0)
  sidebar.js        프로젝트/세션 목록 + 상태 시각화
  presets.js        명령 프리셋 바 (전역)
  split-view.js     분할 패널 배치·패널 헤더·프로젝트 프리셋 드롭다운
  drafts.js         패널별 프롬프트 작성기 (즉시 전송·예약 FIFO·일괄 전송)
  theme.js          배경·강조색 2값에서 전체 팔레트 파생 (라이트/다크 자동 판별)
  app.js            상태·모달·업데이트 확인
```

설계 배경과 로드맵은 [docs/PLAN.md](docs/PLAN.md) 참고.

## 라이선스

GNU General Public License v3.0 only (`GPL-3.0-only`).

이 프로젝트는 오픈소스 상태를 강제하기 위해 GPLv3로 배포됩니다. 복사, 수정, 배포, 파생물 배포는 GPLv3 조건을 따라야 하며, 파생물 역시 동일한 라이선스와 소스 공개 의무를 유지해야 합니다.

저작권 및 저작자 처리는 [AUTHORS.md](AUTHORS.md)를 참고하세요.
