# macOS 릴리스용 셀프 호스티드 러너

GitHub 호스티드 macOS 러너가 부족해 릴리스가 취소되는 일을 피하려고, macOS 빌드를 개인 Mac에서 돌린다.
저장소 변수 `MAC_RUNNER`가 있을 때만 셀프 호스티드를 쓰고, 지우면 바로 `macos-latest`로 돌아간다.

## 기존 사용자 업데이트를 지키는 조건

- **코드사인 인증서는 새로 만들지 않는다.** 반드시 `~/.tauri/terminalassistance-codesign.p12`(CI secret과 같은 원본)를 쓴다.
  인증서가 바뀌면 업데이트는 되지만 모든 사용자의 macOS 권한(전체 디스크 접근 등)이 초기화된다.
  워크플로의 「macOS 서명 신원 일치 확인 (게시 전)」 단계가 직전 릴리스와 서명 조건을 비교해, 다르면 게시 전에 멈춘다.
- **유니버설 빌드 유지.** Rust 타깃 `aarch64-apple-darwin`, `x86_64-apple-darwin`이 모두 설치돼 있어야 한다.
- 빌드 후 검증 단계는 아키텍처(x86_64·arm64)와 최소 macOS 버전이 직전 릴리스보다 올라가지 않았는지도 확인한다.
- 릴리스는 **초안으로 만들어 업로드**하고, 모든 검증이 통과해야만 공개한다. 업데이터는 공개된 최신 릴리스의
  `latest.json`만 보므로, 어느 단계가 실패해도 초안으로 남을 뿐 기존 사용자에게는 보이지 않는다.
  공개 직전 `.github/scripts/verify_latest_json.py`가 latest.json의 버전·플랫폼(Windows, macOS arm64/x64)·
  다운로드 URL을 확인하고, 각 업데이트 파일의 서명을 앱에 내장된 공개키로 실제 검증한다.

## 실패했을 때

- macOS·Windows 빌드 실패(러너 부족 포함): Actions에서 「Re-run failed jobs」. 같은 초안에 이어서 올리고 공개까지 진행한다.
- 「latest.json 무결성 확인」 실패(예: 두 플랫폼이 latest.json을 동시에 갱신해 한쪽 항목이 빠짐): 「Re-run all jobs」.
  기존 초안을 재사용해 다시 올린다. 원인이 서명·URL 문제면 고친 뒤 새 버전으로 태그한다.
- 초안은 공개 전까지 사용자에게 보이지 않으므로 서두를 필요 없다.

## 1회 준비

1. **인증서 확인** — 로그인 키체인에 원본 인증서가 있는지 본다. 없으면 원본 p12를 가져온다(새로 만들지 않음).
   ```bash
   security find-certificate -c "Terminal Assistance Code Signing" -Z ~/Library/Keychains/login.keychain-db | grep SHA-1
   # 기대값: AF3E52B26ED7CBAFE54E3E5FE156D503FCABC63C
   bash scripts/macos-selfsign.sh cert   # 없을 때만 — ~/.tauri 의 p12 를 가져온다
   ```
2. **codesign 키 접근 허용** — 이걸 안 하면 서명 단계가 허락 창 없이 `errSecInternalComponent`로 실패할 수 있다.
   아래 명령은 로그인 암호를 묻는다(한 번만).
   ```bash
   security set-key-partition-list -S apple-tool:,apple:,codesign: -s ~/Library/Keychains/login.keychain-db >/dev/null
   ```
3. **Rust 타깃**
   ```bash
   rustup target add aarch64-apple-darwin x86_64-apple-darwin
   ```
4. **러너 등록** — GitHub 저장소 → Settings → Actions → Runners → New self-hosted runner(macOS, ARM64)의 명령을 따른다.
   - 설치 위치는 보호 폴더(데스크톱·문서·iCloud) 밖: `~/actions-runner`
   - `config.sh` 단계에서 라벨 추가: `--labels ta-release`
   - 서비스로 등록: `./svc.sh install`
   - 시작 전에 서비스 설정에서 `SessionCreate`를 뺀다. 남아 있으면 러너가 별도 보안 세션에서 돌아 로그인 키체인을
     쓰지 못하고 서명이 `errSecInternalComponent`로 실패한다. `svc.sh install`을 다시 하면 되살아나므로 그때도 뺀다.
     ```bash
     /usr/libexec/PlistBuddy -c 'Delete :SessionCreate' \
       ~/Library/LaunchAgents/actions.runner.zzamjak-cloud-TerminalAssistance.*.plist
     ./svc.sh start
     ```
     (LaunchAgent라 **로그인해 있을 때만** 작업을 받는다. 로그아웃 상태면 작업이 대기열에 머문다.)
   - `cargo`·`node`·`gh`가 PATH에 있는 셸에서 `svc.sh install`을 실행해야 서비스가 같은 PATH를 쓴다.
5. **보안** — 공개 저장소라 포크 PR이 내 Mac에서 코드를 실행하지 못하게 한다.
   - Settings → Actions → General → Fork pull request workflows: 「Require approval for all outside collaborators」
   - 워크플로에 `pull_request` 트리거를 추가하지 않는다(현재 Release는 태그·수동 실행, Pages는 main 푸시만).

## 전환

1. 러너가 온라인인지 확인
   ```bash
   gh api repos/zzamjak-cloud/TerminalAssistance/actions/runners --jq '.runners[] | "\(.name) \(.status) \([.labels[].name])"'
   ```
2. 변수 설정
   ```bash
   gh variable set MAC_RUNNER --body '["self-hosted","ta-release"]'
   ```
3. **리허설** — 게시 없이 빌드·검증만 한다.
   ```bash
   gh workflow run release.yml --ref main && gh run watch
   ```
4. 리허설이 통과하면 평소처럼 태그를 푸시한다.

## 되돌리기

```bash
gh variable delete MAC_RUNNER   # 다음 릴리스부터 macos-latest
```
