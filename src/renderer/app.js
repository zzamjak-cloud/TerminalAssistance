// 앱 상태·부트스트랩·세션 수명주기.
// 나머지 책임은 파일로 분리: 초안 drafts.js / AI 세션 기록 열람 claude-sessions.js /
// 패널 레이아웃 panel-layout.js / 모달 modals.js / 사이드바 렌더 sidebar.js /
// 분할·패널 헤더(프리셋 드롭다운) split-view.js /
// 터미널 terminal-view.js. 각 파일이 Object.assign(App, ...) 으로 메서드를 붙인다.
const GIT_REMOTE_FETCH_MIN_MS = 15_000;
const GIT_REMOTE_POLL_MS = 60_000;
// 사용량 값이 이보다 오래되면 게이지를 옅게 표시한다 (마지막 값은 유지)
const USAGE_STALE_MS = 10 * 60_000;
// 남은 양이 이 이하(%)면 한도 임박으로 본다
const USAGE_WARN_LEFT = 25;

const App = {
  state: {
    projects: [],
    presets: [],
    recipes: [],
    settings: {
      fontSize: 13, fontFamily: '', shell: '', notifyOnDone: true, notifyOnWaiting: true,
      lineHeight: 1, letterSpacing: 0, minContrast: 1, showPromptInput: true,
      contextWarnClaudeK: 200, contextWarnCodexPct: 60
    },
    sessions: [],   // { id, projectId, title, status, cwd }
    activeId: null,
    agentTree: {},  // { 자식 세션 id: 부모 세션 id } — 에이전트가 띄운 탭
    subagents: {},  // { 세션 id: SubagentInfo[] } — 세션 안에서 백그라운드로 도는 서브 에이전트
    platform: '',   // 백엔드가 알려주는 OS (windows | macos | linux)
    branches: {},   // sessionId → git 브랜치명 (헤더 표시용, 2초 폴링)
    gitRemote: {},  // cwd → { branch, hasUpstream, behind, ahead, fetchFailed } | null(=git 저장소 아님)
                    // 보이는 cwd 만 공유하며 브랜치 전환·앱 복귀·저빈도 폴링 때 갱신한다
    drafts: {},     // projectId/queued:<sessionId>, memo:<projectId>는 Markdown 이전 전 구버전 데이터
    projectEmptyId: null // 세션 없는 프로젝트 선택 시 '새 세션 시작' 화면 대상
  },

  // 프로젝트별 마지막 선택 세션 — 프로젝트 클릭 시 이 세션으로 복귀 (렌더러 로컬 설정)
  lastSessionByProject: JSON.parse(localStorage.getItem('ta-last-session-by-project') || '{}'),

  async boot() {
    // 크래시 복구 감지 — sessionStorage 는 렌더러 리로드에는 살아남고 새 프로세스에선 비어 있다.
    // 값이 이미 있으면 이번 boot 는 리로드(크래시 자동 복구 또는 수동 새로고침)다.
    // 언어 변경으로 다시 불러온 경우는 복구가 아니다 (토스트·복구 기록 없이)
    const langReload = sessionStorage.getItem('ta-lang-reload') === '1';
    sessionStorage.removeItem('ta-lang-reload');
    const recovered = !langReload && sessionStorage.getItem('ta-booted') === '1';
    sessionStorage.setItem('ta-booted', '1');
    I18N.apply(document.body); // 정적 마크업(index.html) 번역 — 온보딩 안내 보관보다 먼저
    await ta.setUiLanguage(I18N.lang).catch(() => {}); // 백엔드 오류 문구 언어 — 다른 IPC 보다 먼저
    TerminalView.init();
    // 기본 온보딩 안내(index.html 정적 마크업)를 보관 — 빈 프로젝트 화면과 번갈아 쓴다
    App._emptyDefault = document.getElementById('empty-state').innerHTML;
    // 재시작 복원은 getState 보다 먼저 — 되살린 세션이 st.sessions 에 함께 실려오면
    // 아래의 터미널 생성·스크롤백 주입·분할 배치 복원 경로를 그대로 탄다.
    // (웹뷰 리로드일 때는 백엔드에 세션이 이미 살아 있어 아무것도 하지 않는다)
    const restoreResult = await App.restoreSessions();
    // 원격 생성 세션 이벤트는 getState 보다 먼저 받는다 — 그 사이 만들어진 세션을 놓치지 않게.
    // 부팅이 끝날 때까지는 모아 두었다가 처리한다 (id 중복은 adoptRemoteSession 이 거른다)
    const createdDuringBoot = [];
    const controlDuringBoot = [];
    let booted = false;
    await ta.onSessionCreated((info) => {
      if (booted) void App.adoptRemoteSession(info);
      else createdDuringBoot.push(info);
    });
    // 제어권도 같은 이유로 먼저 받는다. 부팅 끝에 순서대로 재생하면 getState 스냅샷보다
    // 오래된 이벤트가 섞여도 마지막 이벤트가 최종 상태가 된다 (변화마다 이벤트가 나간다)
    await ta.onRemoteControl((p) => {
      if (booted) TerminalView.setRemoteControl(p);
      else controlDuringBoot.push(p);
    });
    // 에이전트 부모 관계 — 구독을 먼저 걸고 현재 값을 읽는다(사이에 온 이벤트를 놓치지 않게).
    // 이벤트가 이미 왔으면 그 값이 더 새롭다. 렌더는 부팅 뒤부터 (부팅 중엔 값만 갱신)
    let treeEventSeen = false;
    await ta.onAgentTree((tree) => {
      treeEventSeen = true;
      App.state.agentTree = tree || {};
      if (booted) { renderSidebar(); if (App.renderPanePresets) App.renderPanePresets(); }
    });
    const initialTree = await ta.agentTree().catch(() => ({})) || {};
    if (!treeEventSeen) App.state.agentTree = initialTree;
    // 세션 내부 백그라운드 서브 에이전트 상태 — 구독을 먼저 걸고 현재 스냅샷을 읽는다
    let subagentsEventSeen = false;
    await ta.onSubagents((map) => {
      subagentsEventSeen = true;
      if (booted && App.setSubagents) App.setSubagents(map || {});
      else App.state.subagents = map || {};
    });
    const initialSubagents = await ta.listSubagents().catch(() => ({})) || {};
    if (!subagentsEventSeen) App.state.subagents = initialSubagents;
    const st = await ta.getState();
    Object.assign(App.state, {
      projects: st.projects, presets: st.presets, recipes: st.recipes || [], settings: st.settings, sessions: st.sessions,
      drafts: st.drafts || {}, platform: st.platform || ''
    });
    // 업데이트 재시작이면 이어 실행할 에이전트 목록 — 예약 프롬프트 큐보다 먼저 붙잡아 둔다
    const autoResumePlan = await App.takeAutoResume(restoreResult);
    await App.cleanupDeadQueuedPrompts();
    App.restoreComposerTexts(); // 리로드·재시작 전 작성 중이던 프롬프트 복원
    // 리로드·종료 직전 작성 중 텍스트를 즉시 저장 (스로틀 대기분 포함)
    window.addEventListener('pagehide', () => App.flushComposerPersists());

    // 웹뷰 리로드/크래시 복구: 백엔드에 살아있는 세션의 터미널 뷰를 먼저 frozen 으로 만들어
    // 리스너 등록 후 도착하는 라이브 출력을 큐에 담아 두고, 스크롤백 주입 뒤 이어붙인다.
    const restoring = st.sessions.slice();
    for (const s of restoring) {
      TerminalView.create(s, App.state.settings.fontSize, { frozen: true });
      TerminalView.applySessionControl(s);
    }

    ta.onData((p) => {
      TerminalView.feed(p);
      App.noteOutput(p.sessionId); // 자동 이어하기가 셸 프롬프트를 기다리는 근거
    });
    ta.onStatus(({ sessionId, status, busyMs, exitCode }) => {
      const s = App.state.sessions.find((x) => x.id === sessionId);
      if (!s) return;
      const prevStatus = s.status;
      s.status = status;
      s.exitCode = typeof exitCode === 'number' ? exitCode : null; // 셸 통합이 알려 준 종료 코드 (완료 표시용)
      // 예약 큐의 전달 확인 1순위 근거 — 보낸 프롬프트로 실제 턴이 시작됐다는 뜻이다
      if (status === 'running') PromptQueue.onSessionRunning(sessionId);
      if (status === 'done') {
        App.onDone(s, busyMs, s.exitCode);
        // 반복 done 이벤트가 다음 예약까지 소진하지 않도록 실제 실행 완료 전이만 처리한다.
        if (prevStatus === 'running') App.handleQueuedDone(sessionId);
      } else if (status === 'idle' && prevStatus === 'running' && App.queueHeadFromAgent(sessionId)) {
        // 에이전트가 보낸 예약은 짧은 출력 뒤 idle 로 끝난 턴에서도 진행한다 — 막 띄운 codex 처럼
        // 시작 출력이 짧으면 done 을 거치지 않아 큐가 영영 깨지 않는다
        App.handleQueuedDone(sessionId);
      } else {
        App.clearDoneTimers(sessionId); // 새 작업 시작/입력 등으로 done 이탈 → 확인 추적 취소
      }
      if (status === 'waiting') App.onWaiting(s);
      // done→idle(열람·키 입력 확인)에는 배너를 유지한다 — 새 턴(running)·허가 대기에서만 걷는다
      if (status === 'done') void App.checkContextWarn(sessionId);
      else if (status !== 'idle') App.hideContextBanner(sessionId);
      if (status !== 'done' && App.refreshSessionContext) void App.refreshSessionContext(sessionId, { force: status === 'running' });
      App.noteStatusForDashboard(sessionId, status); // 진행 시작 시각 기록 + 열려 있으면 즉시 갱신
      updateSessionStatus(s); // 전체 재구축 대신 해당 행만 갱신 (호버·드래그 유지)
      App.refreshPickerStatus(s); // 피커·패널 헤더의 상태 태그만 최신화 (단일 화면 헤더 포함)
      if (App.renderPaneContexts) App.renderPaneContexts();
      if (App.renderPaneSubagents) App.renderPaneSubagents();
      App.renderTopbar();
      App.renderComposerQueue(); // 보이는 패널 전부의 예약 목록 갱신
    });
    // 폰이 입력했다 — 데스크톱이 추적하던 입력 줄 내용은 더 이상 믿을 수 없다
    ta.onRemoteInput((p) => App.onRemoteInput(p));
    ta.onRemoteImage((p) => App.onRemoteImage(p));
    // 📱 배지(연결된 폰)·폰 연결 모달 갱신
    ta.onRemoteStatus((v) => App.onRemoteStatus(v));
    ta.remoteGetConfig().then((v) => App.onRemoteStatus(v)).catch(() => {});
    ta.onExit(({ sessionId }) => {
      TerminalView.write(sessionId, '\r\n\x1b[31m[' + tr('세션 종료됨 — 닫기(✕)로 정리') + ']\x1b[0m\r\n');
    });
    ta.onFileDrop((payload) => {
      const paths = payload && payload.paths ? payload.paths : [];
      if (paths.length) App.handleDrop(paths, payload.position);
    });
    // 데스크톱 알림 클릭 → 창은 백엔드가 이미 앞으로 올렸고, 여기서 세션을 화면에 띄운다
    ta.onActivateSession((sessionId) => App.revealSession(sessionId));
    // 다른 앱에 있다가 돌아오거나 숨었던 창이 다시 보이면, 보이는 저장소의 Pull 상태도 갱신한다.
    // macOS 웹뷰는 focus와 visibilitychange를 연달아 보낼 수 있어 cwd별 fetch TTL로 합친다.
    const refreshAfterAppResume = () => {
      App.checkDoneViewed(App.state.activeId);
      void App.refreshBranch();
      App.refreshVisibleGitRemote({ fetch: true });
      if (App.refreshVisibleContexts) App.refreshVisibleContexts({ force: true });
    };
    window.addEventListener('focus', refreshAfterAppResume);
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') refreshAfterAppResume();
    });
    window.addEventListener('online', () => {
      App.refreshVisibleGitRemote({ fetch: true, forceFetch: true });
    });
    // 허가 대기 배지 클릭 → 대기 중인 세션으로 점프 (여러 개면 클릭할 때마다 순환)
    document.getElementById('waiting-indicator').onclick = () => {
      const ws = App.state.sessions.filter((x) => x.status === 'waiting');
      if (!ws.length) return;
      const i = ws.findIndex((x) => x.id === App.state.activeId);
      // toBottom: 이미 패널에 보이는 세션이라도 허가 프롬프트가 보이게 바닥으로 점프
      App.activateSession(ws[(i + 1) % ws.length].id, { toBottom: true });
    };

    document.getElementById('btn-add-project').onclick = () => App.showProjectModal();
    document.getElementById('btn-clear-sessions').onclick = () => App.showClearSessionsModal();
    document.getElementById('btn-settings').onclick = () => App.showSettingsModal();
    document.getElementById('btn-phone').onclick = () => App.showPhoneConnectModal();
    document.getElementById('btn-dashboard').onclick = () => App.toggleDashboard();
    document.getElementById('btn-dashboard-close').onclick = () => App.closeDashboard();
    document.getElementById('btn-help').onclick = () => App.showHelpModal();
    document.getElementById('btn-toggle-prompts').onclick = () => App.togglePromptPanel();
    document.getElementById('btn-claude-refresh').onclick = () => App.renderClaudeList(true);
    document.getElementById('btn-plan-refresh').onclick = () => App.renderPlanList(true);
    document.getElementById('btn-memo-add').onclick = () => App.showMemoModal();
    // 시스템 메모리 폴링 (2초)
    setInterval(() => App.pollStatus(), 2000);
    App.pollStatus();
    // 앱을 계속 열어 둔 동안 생긴 원격 변경도 놓치지 않는다. 숨김 상태에서는 네트워크를 쓰지 않는다.
    setInterval(() => {
      if (document.visibilityState === 'visible') App.refreshVisibleGitRemote({ fetch: true });
    }, GIT_REMOTE_POLL_MS);
    // AI 사용량 폴링 — 실제 API 호출 간격은 Rust 쪽이 정한다(성공 1분, 실패는 종류별 재시도·429 백오프).
    // 프런트 주기가 짧아도 호출은 늘지 않고, 토큰 갱신·일시 오류 뒤 회복만 빨라진다. 숨김 상태에서는 건너뛴다.
    const pollUsage = () => { App.pollCodexUsage(); App.pollClaudeUsage(); App.pollAntigravityUsage(); };
    setInterval(() => { if (document.visibilityState === 'visible') App.pollCodexUsage(); }, 15000);
    setInterval(() => { if (document.visibilityState === 'visible') App.pollClaudeUsage(); }, 20000);
    setInterval(() => { if (document.visibilityState === 'visible') App.pollAntigravityUsage(); }, 20000);
    // 창으로 돌아오면 바로 갱신 (캐시 덕에 네트워크는 분당 최대 1회)
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') pollUsage();
    });
    pollUsage();
    if (localStorage.getItem('ta-prompt-panel') === '1') {
      document.getElementById('prompt-panel').classList.remove('hidden');
    }
    App.initPanelUI();
    App.initSplitUI();
    App.restoreSplitState(); // 세션 목록이 채워진 뒤 분할 모드·패널 배정 복원
    App.initExplorer();
    App.initTerminalSearchUI();

    // 터미널 밖에 포커스가 있을 때의 단축키
    window.addEventListener('keydown', (ev) => {
      App.handleAppShortcut(ev);
    });

    // 세션 내용 복원: 스냅샷을 병렬 조회하고 도착 즉시 주입 (세션 간 순서 의존성 없음)
    await Promise.all(restoring.map(async (s) => {
      try {
        const snap = await ta.getScrollback(s.id);
        if (snap && snap.data && snap.off > (snap.seed || 0)) App.noteOutput(s.id); // 복원 시드만 있는 세션은 셸 출력 전
        TerminalView.restore(s.id, snap);
      } catch (_) {
        TerminalView.restore(s.id, null); // 스냅샷 실패해도 라이브 출력은 살린다
      }
    }));
    if (restoring.length) {
      // 리로드 전 활성 세션 우선, 없으면 마지막 세션
      const saved = localStorage.getItem('ta-active-session');
      let target = restoring.find((s) => s.id === saved) || restoring[restoring.length - 1];
      // 분할 복원 중: 저장된 활성 세션이 패널 배정에 없으면 배정된 세션을 우선한다
      // (activateSession 이 포커스 패널 배정을 덮어써 복원 레이아웃이 유실되는 것 방지)
      if (App.isSplit() && !App.splitVisiblePanes().includes(target.id)) {
        const fallback = App.split.panes[App.split.focused] || App.splitVisiblePanes().find(Boolean);
        const alive = fallback && restoring.find((s) => s.id === fallback);
        if (alive) target = alive;
      }
      App.activateSession(target.id);
    }

    App.renderAll();
    // 복원 결과 알림 + '이어서 하기' 배너 (기록 조회가 있으므로 UI 를 막지 않게 뒤에서 돈다)
    App.afterSessionRestore(restoreResult);
    void App.runAutoResume(autoResumePlan);
    if (recovered) App.noteRecovery(); // UI 가 그려진 뒤 복구 사실을 알린다
    App.refreshVisibleGitRemote({ fetch: true }); // 복원 뒤 실제로 보이는 cwd만 fetch

    // 자동 업데이트 확인 (백그라운드 — 실패는 조용히 무시, 6시간마다 재확인) + 종료 확인 수신
    App.initUpdateUI();
    App.initOrphans();
    if (App.syncSubagentTimer) App.syncSubagentTimer();
    if (App.renderSubagentIndicator) App.renderSubagentIndicator();
    if (App.renderPaneContexts) App.renderPaneContexts();
    if (App.renderPaneSubagents) App.renderPaneSubagents();
    if (App.startContextPolling) App.startContextPolling();

    booted = true;
    for (const info of createdDuringBoot.splice(0)) void App.adoptRemoteSession(info);
    for (const p of controlDuringBoot.splice(0)) TerminalView.setRemoteControl(p);
  },

  // ── 크래시 복구 가시화 ──
  // 리로드 복구가 일어났음을 토스트로 알리고 누적 횟수·시각을 기록한다.
  // (수동 새로고침도 같은 경로로 감지되지만, 알림이 무해하므로 구분하지 않는다)
  noteRecovery() {
    let count = 0;
    try {
      count = (parseInt(localStorage.getItem('ta-recovery-count'), 10) || 0) + 1;
      localStorage.setItem('ta-recovery-count', String(count));
      // 최근 복구 시각 30건 보관 — 깜빡임 원인 추적용 (콘솔에서 ta-recovery-log 조회)
      let log = [];
      try { log = JSON.parse(localStorage.getItem('ta-recovery-log') || '[]'); } catch (_) {}
      log.push(new Date().toISOString());
      localStorage.setItem('ta-recovery-log', JSON.stringify(log.slice(-30)));
    } catch (_) {}
    App.showToast(tr('⟳ 화면이 복구되었습니다 — 작성 중이던 프롬프트는 보존됩니다') + (count ? tr(' (누적 {n}회)', { n: count }) : ''));
  },

  // 하단 중앙 토스트 — 자동으로 사라진다 (복구 알림 등 가벼운 공지용)
  showToast(message, ms) {
    let el = document.getElementById('app-toast');
    if (!el) {
      el = document.createElement('div');
      el.id = 'app-toast';
      document.body.appendChild(el);
    }
    el.textContent = message;
    el.classList.add('show');
    clearTimeout(App._toastTimer);
    App._toastTimer = setTimeout(() => el.classList.remove('show'), ms || 7000);
  },

  // 다른 토스트가 떠 있으면 사라진 뒤에 띄운다 — 부팅 직후 복원·업데이트·백그라운드 알림이 서로 덮지 않게
  showToastWhenFree(message, ms) {
    const deadline = Date.now() + 30000;
    const tryShow = () => {
      const el = document.getElementById('app-toast');
      if (el && el.classList.contains('show') && Date.now() < deadline) {
        setTimeout(tryShow, 1000);
        return;
      }
      App.showToast(message, ms);
    };
    tryShow();
  },

  // 테마 변경 후 — JS 로 직접 칠한 색(프로젝트 이름 등)을 새 테마 기준으로 다시 계산
  refreshThemedColors() {
    if (!App.state.projects.length && !App.state.sessions.length) return;
    renderSidebar();
    App.renderTopbar();
    App.renderEmptyState();
    App.renderPanePickers();
    App.renderPanePresets(); // 패널 헤더는 단일 화면에도 있다
  },

  renderAll() {
    renderSidebar();
    App.renderExplorer();
    App.renderSplit(); // renderPanePresets(패널 헤더·프리셋 드롭다운) 포함
    App.renderTopbar();
    App.renderClaudeList();
    App.renderPlanList();
    void App.migrateLegacyMemos();
    App.renderComposerQueue();
    App.renderEmptyState();
  },

  isOverlayOpen(id) {
    const el = document.getElementById(id);
    return el && !el.classList.contains('hidden');
  },

  isShortcutBlocked(ev, opts) {
    if (ev.isComposing || ev.keyCode === 229) return true;
    if (App.isOverlayOpen('modal-backdrop')) return true;
    if (opts && opts.fromTerminal) return false;
    const t = ev.target;
    return !!(t && (t.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(t.tagName)));
  },

  handleAppShortcut(ev, opts) {
    // Tab/Shift+Tab = 분할 패널 순회 + 그 패널 프롬프트 입력창 포커스.
    // 터미널 안에서는 셸 자동완성이 우선이므로 가로채지 않는다.
    if (ev.key === 'Tab' && !ev.metaKey && !ev.ctrlKey && !ev.altKey
        && !(opts && opts.fromTerminal) && !App.isShortcutBlocked(ev, opts)) {
      if (App.cyclePaneFocus(ev.shiftKey ? -1 : 1)) { ev.preventDefault(); return true; }
      return false;
    }
    const mod = App.state.platform === 'macos' ? ev.metaKey : ev.ctrlKey;
    if (!mod || ev.altKey) return false;
    if (App.isShortcutBlocked(ev, opts)) return false;
    // Shift 조합은 여기서만 처리한다. 대시보드에 Mod+D 를 주지 않는 이유:
    // Windows·Linux 는 mod = Ctrl 이라 터미널의 Ctrl+D(EOF·셸 종료)를 삼켜버린다.
    if (ev.shiftKey) {
      if (ev.key.toLowerCase() === 'd') {
        ev.preventDefault();
        App.toggleDashboard();
        return true;
      }
      // R: 터미널 화면 강제 재그리기 — WebGL 글리프가 뭉개졌을 때의 수동 복구
      if (ev.key.toLowerCase() === 'r') {
        ev.preventDefault();
        TerminalView.redrawVisible();
        return true;
      }
      return false;
    }
    const key = ev.key.toLowerCase();
    if (key === 'f') {
      ev.preventDefault();
      App.openTerminalSearch();
      return true;
    }
    if (ev.key >= '1' && ev.key <= '9') {
      ev.preventDefault();
      App.activateByIndex(Number(ev.key) - 1);
      return true;
    }
    if (key === 't') {
      ev.preventDefault();
      App.newSessionInActiveProject();
      return true;
    }
    // 패널 폴딩 토글 3종 — P: 우측 패널, I: 좌측 프로젝트 사이드바, O: 탐색기
    // (preventDefault 로 브라우저 기본 동작(인쇄/파일 열기)을 막는다)
    if (key === 'p') {
      ev.preventDefault();
      App.togglePromptPanel();
      return true;
    }
    if (key === 'i') {
      ev.preventDefault();
      App.toggleLeftSidebar();
      return true;
    }
    if (key === 'o') {
      ev.preventDefault();
      App.toggleExplorer();
      return true;
    }
    // J: 현재 패널의 터미널 ↔ 프롬프트 입력창 커서 토글
    if (key === 'j') {
      ev.preventDefault();
      if (App.isPromptInputEnabled()) App.toggleTerminalPromptFocus();
      return true;
    }
    return false;
  },

  // 프롬프트 입력창(textarea) 안에서만 유효한 단축키 —
  // 이 입력창의 keydown 은 xterm 과 섞이지 않게 stopPropagation 되므로
  // 전역 핸들러가 보지 못한다. 여기서 화이트리스트로 직접 처리한다.
  handleComposerShortcut(ev) {
    if (ev.isComposing || ev.keyCode === 229) return false;
    const mod = App.state.platform === 'macos' ? ev.metaKey : ev.ctrlKey;
    if (!mod || ev.altKey) return false;
    if (ev.shiftKey) {
      // Shift+Enter(예약 발송)는 이 입력창의 keydown 핸들러가 먼저 처리하므로 여기 오지 않는다
      if (ev.key.toLowerCase() === 'd') {
        ev.preventDefault();
        ev.stopPropagation();
        App.toggleDashboard();
        return true;
      }
      // R: 터미널 화면 강제 재그리기 — 입력창에 포커스가 있어도 쓸 수 있어야 한다
      if (ev.key.toLowerCase() === 'r') {
        ev.preventDefault();
        ev.stopPropagation();
        TerminalView.redrawVisible();
        return true;
      }
      return false;
    }
    const key = ev.key.toLowerCase();
    // 패널 폴딩 3종(P 우측 패널 · I 좌측 사이드바 · O 탐색기) + J(터미널↔입력창 커서)
    const actions = {
      p: App.togglePromptPanel,
      i: App.toggleLeftSidebar,
      o: App.toggleExplorer,
      j: App.toggleTerminalPromptFocus
    };
    const run = actions[key];
    if (!run) return false;
    ev.preventDefault();
    ev.stopPropagation();
    if (key === 'j' && !App.isPromptInputEnabled()) return true;
    run.call(App);
    return true;
  },

  // ── 터미널 ↔ 프롬프트 입력창 커서 토글 (Cmd/Ctrl+J) ──
  // 대상은 항상 "현재 포커스된 패널"의 세션이다 (분할 모드의 패널 간 이동은 Tab 이 담당).
  // 이 단축키의 본래 용도는 "터미널에 실수로 프롬프트를 치다가 아차 싶을 때" 라서,
  // 터미널에서 넘어올 때는 커서만 옮기지 않고 치던 내용을 잘라내 입력창으로 가져온다.
  // (잘라내기는 추적이 확실할 때만 — 확신이 없으면 터미널 내용을 건드리지 않고 커서만 옮긴다)
  // 프롬프트 입력창에 있으면 터미널로 되돌리고, 그 밖(사이드바·탐색기 등)에 있으면
  // 입력창으로 들여보낸다. 세션이 죽어 입력창이 잠긴 경우에만 터미널로 보낸다.
  isPromptInputEnabled() {
    return App.state.settings.showPromptInput !== false;
  },

  toggleTerminalPromptFocus() {
    if (!App.isPromptInputEnabled()) return false;
    const id = (App.isSplit() ? App.paneSessionId(App.split.focused) : null) || App.state.activeId;
    if (!id || !TerminalView.views.has(id)) return false;
    const c = TerminalView.composerForSession(id);
    const usable = !!(c && !c.input.disabled);
    const ae = document.activeElement;
    if (usable && ae === c.input) {
      TerminalView.focusTerminal(id);
      return true;
    }
    if (!usable) {
      TerminalView.focusTerminal(id);
      return true;
    }
    // 터미널 본문(xterm 헬퍼 textarea)에서 넘어올 때만 잘라내기 — 사이드바 등에서 누른
    // Cmd/Ctrl+J 가 터미널 입력 라인을 지우면 의도와 다르다.
    const fromTerminal = !!(ae && ae.classList && ae.classList.contains('xterm-helper-textarea'));
    const cut = fromTerminal ? TerminalView.cutTypedLine(id) : '';
    if (cut) {
      App.insertComposerText(c, id, cut); // 커서 위치 삽입 + 입력창 포커스
      App.showToast(tr('✂ 터미널에 치던 내용을 프롬프트 입력창으로 옮겼습니다'), 4000);
      return true;
    }
    c.input.focus();
    const why = fromTerminal ? TerminalView.cutFailReason(id) : '';
    if (why === 'invalid') {
      App.showToast(tr('커서만 옮겼습니다 — 방향키·Tab 등으로 입력 라인을 따라갈 수 없어 터미널 내용은 그대로 뒀습니다'), 5000);
    } else if (why === 'mismatch') {
      App.showToast(tr('커서만 옮겼습니다 — 터미널 화면과 추적 내용이 달라 안전하게 그대로 뒀습니다'), 5000);
    }
    return true;
  },

  bindPlanCaptureButton(id) {
    const btn = document.getElementById(id);
    const holdSelection = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      TerminalView.rememberSelectionSoon(App.state.activeId);
    };
    btn.onmousedown = holdSelection;
    btn.onclick = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      void App.captureSelectionAsPlan();
    };
  },

  // ── 메인 영역 빈 화면 ──
  // 세션 없는 프로젝트를 선택하면 해당 프로젝트의 '새 세션 시작' 화면,
  // 세션이 하나도 없으면 기본 온보딩 안내, 그 외에는 숨김.
  showProjectEmpty(projectId) {
    App.state.projectEmptyId = projectId;
    App.renderAll();
  },

  renderEmptyState() {
    const el = document.getElementById('empty-state');
    // 분할 중에는 오버레이가 화면 전체(다른 패널 터미널)를 덮지 않게 포커스 패널 안으로 이동
    const host = App.isSplit()
      ? document.getElementById('term-pane-' + App.split.focused)
      : document.getElementById('term-area');
    if (el.parentElement !== host) host.appendChild(el);
    const pid = App.state.projectEmptyId;
    const proj = pid && App.state.projects.find((p) => p.id === pid);
    // 선택한 프로젝트에 세션이 생겼거나 프로젝트가 삭제됐으면 선택 해제
    if (!proj || App.state.sessions.some((s) => s.projectId === pid)) {
      App.state.projectEmptyId = null;
      el.textContent = '';
      // 분할 중에는 세션이 하나도 없어도 온보딩 오버레이를 띄우지 않는다 —
      // 각 패널의 피커('+ 세션 추가' 포함)가 빈 화면 안내를 대신한다.
      if (App.state.sessions.length || App.isSplit()) {
        el.style.display = 'none';
      } else {
        el.style.display = 'flex';
        el.innerHTML = App._emptyDefault;
      }
      return;
    }
    el.style.display = 'flex';
    el.textContent = '';
    const h = document.createElement('h2');
    h.textContent = proj.name;
    h.style.color = proj.color ? Theme.adjustText(proj.color) : '';
    const p = document.createElement('p');
    p.textContent = tr('아직 이 프로젝트에 세션이 없습니다.');
    const btn = document.createElement('button');
    btn.id = 'btn-empty-new';
    btn.textContent = tr('＋ 새 세션 시작');
    btn.onclick = () => App.createSession(proj.id); // activateSession 이 화면을 터미널로 전환
    el.append(h, p, btn);
  },

  // 화면에 보이는 세션(활성 + 분할 패널)의 브랜치 갱신 — 값이 바뀐 경우에만 재렌더.
  // 분할 패널 헤더도 브랜치를 표시하므로 활성 세션 하나만 폴링하면 나머지가 비어 보인다.
  async refreshBranch() {
    const sessions = App.visibleGitSessions();
    const byCwd = new Map();
    for (const s of sessions) {
      if (!byCwd.has(s.cwd)) byCwd.set(s.cwd, []);
      byCwd.get(s.cwd).push(s);
    }
    let changed = false;
    await Promise.all([...byCwd.entries()].map(async ([cwd, cwdSessions]) => {
      try {
        const branch = await ta.gitBranch(cwd);
        const cachedRemote = App.state.gitRemote[cwd];
        // 처음 화면에 올라온 세션이어도 cwd 공유 캐시가 다른 브랜치를 가리키면 stale 상태다.
        let branchChanged = !!(cachedRemote && cachedRemote.branch !== branch);
        for (const s of cwdSessions) {
          if (App.state.branches[s.id] !== branch) {
            branchChanged = branchChanged || App.state.branches[s.id] !== undefined;
            App.state.branches[s.id] = branch;
            changed = true;
          }
        }
        // GitFork·터미널 등 외부 checkout은 기존 원격 캐시의 branch/behind가 더는 유효하지 않다.
        if (branchChanged) {
          delete App.state.gitRemote[cwd]; // 새 브랜치에 이전 브랜치의 Pull 배지를 잠시라도 표시하지 않는다
          void App.refreshGitRemote(cwd, { fetch: true, forceFetch: true });
        }
      } catch (_) { /* 조회 실패는 무시 */ }
    }));
    if (!changed) return;
    App.renderTopbar();
    App.renderPanePresets(); // 패널 헤더의 ⎇브랜치 갱신 (단일 화면 포함)
  },

  // ── git 원격 상태 (패널 헤더 Pull 버튼) ──
  // 활성 + 분할 패널에 보이는 세션만 고르고 같은 cwd는 한 번만 조회한다.
  visibleGitSessions() {
    const paneIds = App.isSplit && App.isSplit() ? App.splitVisiblePanes() : [];
    const ids = new Set([App.state.activeId, ...paneIds].filter(Boolean));
    return [...ids]
      .map((id) => App.state.sessions.find((s) => s.id === id))
      .filter((s) => s && s.cwd);
  },

  refreshVisibleGitRemote(opts) {
    const seen = new Set();
    for (const s of App.visibleGitSessions()) {
      if (seen.has(s.cwd)) continue;
      seen.add(s.cwd);
      void App.refreshGitRemote(s.cwd, opts);
    }
  },

  // 네트워크 fetch는 cwd별 TTL로 제한하고, 로컬 카운트 재계산(fetch=false)은 즉시 수행한다.
  // fetch=false 진행 중 fetch=true가 들어오면 기존 작업 뒤에 강한 요청을 이어서 실행한다.
  async refreshGitRemote(cwd, opts) {
    if (!cwd) return;
    let fetch = !!(opts && opts.fetch);
    const forceFetch = !!(opts && opts.forceFetch);
    let preserveFetchFailure = false;
    App._gitRemoteInflight = App._gitRemoteInflight || new Map();
    App._gitRemoteLastFetchAt = App._gitRemoteLastFetchAt || new Map();
    if (fetch && !forceFetch) {
      const lastFetchAt = App._gitRemoteLastFetchAt.get(cwd) || 0;
      if (Date.now() - lastFetchAt < GIT_REMOTE_FETCH_MIN_MS) {
        // focus·visibility 이벤트가 겹쳐도 네트워크만 생략하고, 외부 pull/reset 등 로컬 변화는 즉시 센다.
        fetch = false;
        preserveFetchFailure = true;
      }
    }
    const running = App._gitRemoteInflight.get(cwd);
    if (running) {
      // 강제 요청(브랜치 변경)은 기존 fetch가 있더라도 그 응답보다 뒤에서 다시 확인해야 한다.
      if (fetch && (!running.fetch || forceFetch)) running.followUpFetch = true;
      return running.promise;
    }
    if (fetch) App._gitRemoteLastFetchAt.set(cwd, Date.now());
    const entry = { promise: null, fetch, followUpFetch: false };
    const job = (async () => {
      let st = null;
      try { st = await ta.gitRemoteState(cwd, fetch); } catch (_) { return; } // 조회 실패 = 상태 유지
      const prev = App.state.gitRemote[cwd];
      const knownBranch = App.visibleGitSessions().find((s) => s.cwd === cwd);
      const currentBranch = knownBranch && App.state.branches[knownBranch.id];
      // 조회 중 checkout이 일어나 이전 브랜치 결과가 돌아오면 표시하지 않고 새 fetch를 이어 붙인다.
      if (st && currentBranch && st.branch !== currentBranch) {
        entry.followUpFetch = true;
        return;
      }
      if (st && preserveFetchFailure && prev && prev.fetchFailed) st.fetchFailed = true;
      App.state.gitRemote[cwd] = st || null;
      if (JSON.stringify(prev) !== JSON.stringify(st || null)) App.renderPanePresets();
    })();
    entry.promise = job;
    App._gitRemoteInflight.set(cwd, entry);
    try {
      await job;
    } finally {
      if (App._gitRemoteInflight.get(cwd) === entry) App._gitRemoteInflight.delete(cwd);
      if (entry.followUpFetch) void App.refreshGitRemote(cwd, { fetch: true, forceFetch: true });
    }
  },

  // 새 세션 생성 시 해당 cwd의 최신 상태 확인
  refreshGitRemoteForSessions(sessions) {
    const seen = new Set();
    for (const s of sessions) {
      if (!s || !s.cwd || seen.has(s.cwd)) continue;
      seen.add(s.cwd);
      void App.refreshGitRemote(s.cwd, { fetch: true });
    }
  },

  // Pull 실행(runGitPull)과 실패 진단 팝업은 git-pull.js 에 있다

  // ── AI 도구 남은 사용량 (상단바 표시) ──
  // 설치된 도구는 항상 표시한다. 사용량을 못 구하면 값 자리를 '--' 로 두고 게이지는 유지.
  // u 형태: { windows: [{windowMinutes, usedPercent, resetsAt}], plan, mtimeMs }
  // scoped: 지금 쓰는 모델의 전용 한도 그룹({name, windows}) — 있으면 칩의 기본 표시 대상이 된다
  renderUsageGauge(elId, name, u, installed, scoped) {
    const el = document.getElementById(elId);
    if (!el) return;
    if (!installed) {            // 설치되지 않은 도구는 자리조차 차지하지 않는다
      el.className = 'hidden';
      el.textContent = '';
      return;
    }
    const reason = App.usageErrorText(name, u);
    if (!u || !u.windows.length) {   // 한 번도 값을 구하지 못했을 때만 비운다
      el.className = 'gauge idle';
      el.textContent = name + ' --';
      el.title = tr('{name} 남은 사용량을 가져오지 못했습니다', { name }) + '\n' + (reason || tr('로그인·네트워크를 확인하세요'));
      return;
    }
    const label = (m) => m === 300 ? tr('5시간') : m === 10080 ? tr('주간') : tr('{n}시간', { n: Math.round(m / 60) });
    // 칩에는 가장 적게 남은 윈도우 하나만 이름과 함께 보인다 — 나머지 윈도우는 툴팁.
    // 여유가 있을 때는 중립색으로 두고, 바닥이 가까울 때만 색으로 알린다.
    const left = (w) => Math.max(0, 100 - Math.round(w.usedPercent));
    let worst = u.windows.reduce((a, w) => (left(w) < left(a) ? w : a));
    let worstLabel = label(worst.windowMinutes);
    const sw = scoped && scoped.windows.reduce((a, w) => (left(w) < left(a) ? w : a), scoped.windows[0]);
    if (sw) {
      // 모델 전용 한도를 쓰는 중이면 그 한도가 기본. 5시간이 먼저 바닥나면 5시간을,
      // 전체 주간은 임박했고 모델 한도보다 적게 남았을 때만 대신 보인다.
      const five = u.windows.find((w) => w.windowMinutes === 300);
      const week = u.windows.find((w) => w.windowMinutes === 10080);
      worst = sw;
      worstLabel = scoped.name;
      if (week && left(week) <= USAGE_WARN_LEFT && left(week) <= left(worst)) {
        worst = week;
        worstLabel = label(week.windowMinutes);
      }
      if (five && left(five) < left(worst)) {
        worst = five;
        worstLabel = label(five.windowMinutes);
      }
    }
    const worstLeft = left(worst);
    const level = worstLeft <= 10 ? 'crit' : worstLeft <= USAGE_WARN_LEFT ? 'warn' : 'ok';
    // 마지막 조회가 실패했거나 값이 오래됐으면 마지막 값을 그대로 두되 옅게 표시한다
    const stale = !!u.error || Date.now() - u.mtimeMs > USAGE_STALE_MS;
    el.className = 'gauge usage ' + level + (stale ? ' stale' : '');
    el.textContent = '';
    const meter = document.createElement('span');
    meter.className = 'u-meter';
    const fill = document.createElement('i');
    fill.style.width = worstLeft + '%';   // 막대는 남은 양 — 쓸수록 줄어든다
    meter.appendChild(fill);
    const pct = document.createElement('span');
    pct.className = 'u-pct';
    pct.textContent = worstLeft + '%';
    const win = document.createElement('span');
    win.className = 'u-win';
    win.textContent = worstLabel;
    el.append(name, meter, pct, win);
    el.title = tr('{name} 남은 사용량:', { name }) + '\n' + u.windows.map((w) =>
      tr('{label} {pct}% 남음', { label: label(w.windowMinutes), pct: (100 - w.usedPercent).toFixed(1) }) +
      (w.resetsAt ? ' (' + tr('리셋 {time}', { time: new Date(w.resetsAt * 1000).toLocaleString() }) + ')' : '')
    ).join('\n') + (u.groups && u.groups.length ? '\n' + u.groups.map((g) =>
      `[${g.name}] ` + g.windows.map((w) => `${label(w.windowMinutes)} ${(100 - w.usedPercent).toFixed(1)}%`).join(' · ')
    ).join('\n') : '') + (u.plan ? '\n' + tr('플랜: {plan}', { plan: u.plan }) : '') +
      '\n' + tr('마지막 갱신: {time}', { time: new Date(u.mtimeMs).toLocaleString() }) +
      (reason ? `\n⚠ ${reason}` : '');
  },

  // AI 사용량 칩 뒤의 "남은 양" 꼬리표 — 숫자를 사용률로 오독하지 않게 칩이 하나라도 보일 때만 붙인다
  syncUsageHint() {
    const hint = document.getElementById('usage-hint');
    if (!hint) return;
    const any = ['panel-codex', 'panel-claude', 'panel-antigravity']
      .some((id) => { const e = document.getElementById(id); return e && !e.classList.contains('hidden'); });
    hint.textContent = tr('남은 양');
    hint.classList.toggle('hidden', !any);
  },

  // 사용량 조회 실패 이유 → 툴팁 문구 (실패가 아니면 '')
  usageErrorText(name, u) {
    if (!u || !u.error) return '';
    const retry = u.retryAtMs ? Math.max(1, Math.ceil((u.retryAtMs - Date.now()) / 60000)) : 0;
    const after = retry ? tr(' — 약 {n}분 뒤 재시도', { n: retry }) : '';
    switch (u.error) {
      case 'token_expired': return tr('로그인 토큰 만료 — Claude Code 를 실행하면 자동 갱신됩니다');
      case 'forbidden': return tr('사용량 API 접근 거부(403) — Claude Code 에서 /login 으로 다시 로그인해 보세요');
      case 'no_data': return tr('사용량 API 가 한도 정보를 주지 않았습니다 (한도 없는 플랜일 수 있음)');
      case 'rate_limited': return tr('사용량 API 호출 제한(429)') + after;
      case 'network': return tr('네트워크·서버 오류') + after;
      case 'no_credentials': return tr('Claude Code 로그인 정보가 없습니다 (claude 에서 /login)');
      case 'not_running': return tr('Antigravity CLI(agy)를 찾지 못했습니다');
      case 'unavailable': return tr('{name} 사용량 API 조회 실패 — 코덱스를 실행하면 토큰이 갱신됩니다', { name });
      default: return tr('조회 실패 ({error})', { error: u.error });
    }
  },

  // 코덱스가 세션 기록에 남기는 rate_limits 를 읽는다. 리셋이 지난 윈도우는 0% 로 환산된다.
  async pollCodexUsage() {
    let u = null, installed = false;
    try {
      installed = !!(await ta.aiToolsInstalled()).codex;   // 앱 실행 중 설치돼도 반영되도록 매번 확인
      if (installed) u = await ta.codexUsage();
    } catch (_) { return; /* IPC 실패 — 직전 표시를 그대로 둔다 */ }
    App.renderUsageGauge('panel-codex', 'Codex', u, installed);
    App.syncUsageHint();
  },

  // Claude Code 는 사용률을 로컬에 남기지 않아 Rust 쪽에서 Anthropic 사용량 API 를 조회한다.
  async pollClaudeUsage() {
    let u = null, installed = false;
    try {
      installed = !!(await ta.aiToolsInstalled()).claude;
      if (installed) u = await ta.claudeUsage();
    } catch (_) { return; /* IPC 실패 — 직전 표시를 그대로 둔다 */ }
    App._claudeUsage = { u, installed };
    App.renderClaudeUsage();
  },

  // 모델이 바뀌면 폴링을 기다리지 않고 칩을 다시 그릴 수 있게 마지막 값으로 렌더를 분리한다
  renderClaudeUsage() {
    const c = App._claudeUsage;
    if (!c) return;
    App.renderUsageGauge('panel-claude', 'Claude', c.u, c.installed, App.claudeScopedGroup(c.u));
    App.syncUsageHint();
  },

  // 포커스된 Claude 세션의 모델에 전용 한도 그룹(Fable 등)이 있으면 그 그룹
  claudeScopedGroup(u) {
    if (!u || !u.groups || !u.groups.length || !App.contextStatsFor) return null;
    const id = (App.isSplit() ? App.paneSessionId(App.split.focused) : null) || App.state.activeId;
    const st = id ? App.contextStatsFor(id) : null;
    if (!st || st.agent !== 'claude') return null;
    const model = `${st.model || ''} ${st.modelLabel || ''}`.toLowerCase();
    return u.groups.find((g) => g.name && model.includes(g.name.toLowerCase())) || null;
  },

  // Antigravity 는 `agy usage --json` 으로 그룹별 잔여량을 얻는다.
  // 게이지 값은 윈도우마다 가장 적게 남은 그룹 기준, 그룹별 값은 툴팁에 표시한다.
  async pollAntigravityUsage() {
    let u = null, installed = false;
    try {
      installed = !!(await ta.aiToolsInstalled()).antigravity;
      if (installed) u = await ta.antigravityUsage();
    } catch (_) { return; /* IPC 실패 — 직전 표시를 그대로 둔다 */ }
    App.renderUsageGauge('panel-antigravity', 'Antigravity', u, installed);
    App.syncUsageHint();
  },

  // ── 시스템 CPU·메모리 폴링 (상단바 표시) ──
  async pollStatus() {
    App.refreshBranch(); // 같은 2초 주기에 브랜치도 함께 갱신 (checkout 반영)
    try {
      const m = await ta.getMemory();
      const level = (pct) => {
        if (pct >= 85) return 'crit';       // ≥ 85% : 위험 (빨강, 점멸)
        if (pct >= 75) return 'warn';       // ≥ 75% : 버거움 (주황)
        if (pct >= 60) return 'mid';        // ≥ 60% : 주의 (노랑)
        return 'ok';                        // < 60% : 원활 (녹색)
      };
      const cpuEl = document.getElementById('panel-cpu');
      cpuEl.className = 'gauge sys ' + level(m.cpu);
      cpuEl.textContent = `cpu ${m.cpu}%`;
      cpuEl.title = tr('시스템 CPU 사용률 {n}%', { n: m.cpu });
      const el = document.getElementById('panel-mem');
      el.className = 'gauge sys ' + level(m.pct);
      el.textContent = `mem ${m.pct}%`;
      el.title = tr('시스템 메모리 {used} / {total} GB', { used: m.usedGb, total: m.totalGb });
    } catch (_) { /* 조회 실패는 무시 */ }
  },

  // ── 프리셋/프로젝트 드래그 정렬 ──
  async movePreset(srcId, targetId, before) {
    const arr = App.state.presets;
    const from = arr.findIndex((p) => p.id === srcId);
    if (from < 0) return;
    const [moved] = arr.splice(from, 1);
    let to = arr.findIndex((p) => p.id === targetId);
    if (to < 0) { arr.splice(from, 0, moved); return; }
    if (!before) to += 1;
    arr.splice(to, 0, moved);
    App.renderPanePresets();
    await ta.reorderPresets(arr.map((p) => p.id)).catch((e) => console.warn('프리셋 순서 저장 실패:', e));
  },

  async moveProject(srcId, targetId, before) {
    const arr = App.state.projects;
    const order = arr.map((p) => p.id).join(' ');
    // 딸린 워크트리를 통째로 데려간다 (워크트리 자체는 부모를 따라만 움직인다)
    moveProjectGroup(arr, srcId, targetId, before);
    if (arr.map((p) => p.id).join(' ') === order) return; // 순서가 그대로면 저장하지 않는다
    renderSidebar();
    await ta.reorderProjects(arr.map((p) => p.id)).catch((e) => console.warn('프로젝트 순서 저장 실패:', e));
  },

  // '프로젝트명 — S2' 형태의 세션 식별 라벨 (헤더·알림·팬아웃 공용)
  sessionLabel(s) {
    const proj = App.state.projects.find((p) => p.id === s.projectId);
    return proj ? proj.name + ' — ' + s.title : s.title;
  },

  renderTopbar() {
    // 허가 대기 집계 배지 — 어느 세션을 보고 있든 대기 발생을 놓치지 않게 헤더에 상시 표시
    const waiting = App.state.sessions.filter((x) => x.status === 'waiting');
    const wi = document.getElementById('waiting-indicator');
    wi.classList.toggle('hidden', !waiting.length);
    if (waiting.length) wi.textContent = tr('허가 대기 {n}', { n: waiting.length });
    if (App.renderSubagentIndicator) App.renderSubagentIndicator();
    const el = document.getElementById('active-info');
    // 분할 중에는 패널마다 헤더 바(상태·프로젝트명 — 세션명 ⎇브랜치)가 따로 붙으므로
    // 루트 헤더의 활성 세션 표기는 생략한다 — 같은 정보를 두 곳에 중복해 두지 않는다.
    if (App.isSplit && App.isSplit()) { el.textContent = ''; el.title = ''; return; }
    const s = App.state.sessions.find((x) => x.id === App.state.activeId);
    if (!s) { el.textContent = tr('세션 없음'); el.title = ''; return; }
    el.textContent = '';
    el.title = s.cwd; // 경로는 표시 대신 호버 툴팁으로
    el.appendChild(statusTag(s.status, s.exitCode));
    const t = document.createElement('span');
    t.textContent = App.sessionLabel(s);
    el.appendChild(t);
    const b = App.state.branches[s.id];
    if (b) {
      const g = document.createElement('span');
      g.style.cssText = 'color:var(--fg-dim);font-weight:400;font-size:11px';
      g.textContent = '⎇ ' + b;
      el.appendChild(g);
    }
  },

  // ── 세션 ──
  async createSession(projectId, opts) {
    try {
      const info = await ta.createSession(projectId);
      App.state.sessions.push(info);
      App.refreshGitRemoteForSessions([info]); // 세션 시작 시 1회 fetch → Pull 버튼 상태 결정
      TerminalView.create(info, App.state.settings.fontSize);
      const targetPane = opts && Number.isInteger(opts.paneIdx) ? opts.paneIdx : -1;
      if (App.isSplit() && targetPane >= 0 && targetPane < App.splitPaneCount()) {
        App.split.panes[targetPane] = info.id;
        App.split.focused = targetPane;
        App.saveSplitState();
        App.activateSession(info.id);
        return info; // AI 세션 재개 등 후속 입력용
      }
      // 분할 중 새 세션은 빈 패널부터 채운다 — 포커스 패널이 이미 차 있으면 첫 빈 패널로
      // 포커스를 옮겨, activateSession 이 그 자리에 배정 + 선택하게 한다.
      // (포커스 패널 자체가 빈 패널이면 그대로 — 피커의 '+ 세션 추가'가 지정한 자리 유지)
      if (App.isSplit()) {
        const panes = App.splitVisiblePanes();
        if (panes[App.split.focused]) {
          const empty = panes.indexOf(null);
          if (empty >= 0) App.split.focused = empty;
        }
      }
      App.activateSession(info.id);
      return info; // AI 세션 재개 등 후속 입력용
    } catch (e) {
      alert(tr('세션 생성 실패: {e}', { e }));
    }
  },

  // 원격(모바일)에서 만든 세션을 들인다. 사용자가 보던 화면은 빼앗지 않는다 —
  // 활성 세션이 없을 때만 띄운다. 이벤트가 늦게 와 그 사이 출력이 지나갔을 수 있으므로
  // frozen 으로 만들고 스크롤백 스냅샷으로 복원한다 (부팅 복구와 같은 경로).
  async adoptRemoteSession(info) {
    if (!info || !info.id || App.state.sessions.some((s) => s.id === info.id)) return false;
    App.state.sessions.push(info);
    App.refreshGitRemoteForSessions([info]);
    TerminalView.create(info, App.state.settings.fontSize, { frozen: true });
    TerminalView.applySessionControl(info);
    try {
      TerminalView.restore(info.id, await ta.getScrollback(info.id));
    } catch (_) {
      TerminalView.restore(info.id, null);
    }
    if (!App.state.activeId) App.activateSession(info.id);
    else App.renderAll();
    await App.resyncAdoptedStatus(info.id);
    return true;
  },

  // 이벤트에는 입력 내용이 없어 줄이 비었는지 알 수 없다 — reset(빈 줄로 확정) 대신
  // invalidate 로 다음 Enter 까지 추적을 멈춘다 (틀린 내용으로 잘라내기·복원하지 않게)
  onRemoteInput(p) {
    if (p && p.id) TerminalView.invalidateTypedLine(p.id);
  },

  // 경로 삽입은 폰이 자기 입력창에서 한다 — 데스크톱에서 또 넣으면 경로가 두 번 들어간다.
  // 데스크톱은 무엇이 왔는지만 알린다.
  onRemoteImage(p) {
    if (!p || !p.path) return;
    const s = App.state.sessions.find((x) => x.id === p.sessionId);
    App.showToast(tr('📱 이미지 수신') + (s ? ' — ' + App.sessionLabel(s) : '') + ' · ' + p.path, 5000);
  },

  // 세션이 목록에 들어가기 전 도착한 ta:status 는 버려졌다 — 백엔드의 현재 상태로 맞춘다
  async resyncAdoptedStatus(id) {
    let st;
    try { st = await ta.getState(); } catch (_) { return; }
    const live = (st.sessions || []).find((x) => x.id === id);
    const s = App.state.sessions.find((x) => x.id === id);
    if (!live || !s || live.status === s.status) return;
    s.status = live.status;
    App.noteStatusForDashboard(id, live.status);
    updateSessionStatus(s);
    App.refreshPickerStatus(s);
    App.renderTopbar();
  },

  activateSession(id, opts) {
    // 분할 중: 이미 다른 패널에 보이는 세션이면 그 패널로 포커스만 이동, 아니면 포커스 패널에 배정
    const sp = App.split;
    if (App.isSplit && App.isSplit()) {
      const idx = App.splitVisiblePanes().indexOf(id);
      if (idx >= 0) sp.focused = idx;
      else {
        // 새로 보여줄 세션은 0번 패널부터 훑어 첫 빈 패널에 넣는다 —
        // 포커스가 뒤쪽 패널에 있어도 화면이 앞에서부터 순서대로 채워진다.
        // 빈 패널이 없을 때만 포커스 패널의 세션을 교체한다.
        const slot = App.firstEmptyPane();
        const target = slot >= 0 ? slot : sp.focused;
        sp.panes[target] = id;
        sp.focused = target;
      }
      App.saveSplitState();
    }
    App.state.activeId = id;
    App.renderClaudeUsage(); // 포커스 세션의 모델에 따라 칩이 보여 줄 한도가 달라진다
    App.state.projectEmptyId = null; // 세션 활성화 = 빈 프로젝트 시작 화면 해제
    localStorage.setItem('ta-active-session', id); // 웹뷰 리로드 복구 시 활성 세션 유지용
    const cur = App.state.sessions.find((x) => x.id === id);
    if (cur && cur.projectId) {
      App.lastSessionByProject[cur.projectId] = id;
      localStorage.setItem('ta-last-session-by-project', JSON.stringify(App.lastSessionByProject));
    }
    TerminalView.activate(id, opts);
    App.checkDoneViewed(id); // 즉시 해제 대신 열람 카운트다운 — 무엇이 끝났는지 볼 시간을 준다
    App.renderAll();
    App.refreshBranch(); // 전환 즉시 브랜치 표시 (다음 폴링까지 기다리지 않게)
    App.refreshVisibleGitRemote({ fetch: true }); // 새로 활성화된 패널의 Pull 상태도 TTL 범위에서 갱신
    if (App.isOverlayOpen && App.isOverlayOpen('term-search')) App.updateTerminalSearch();
  },

  activateByIndex(i) {
    const s = App.state.sessions[i];
    if (s) App.activateSession(s.id);
  },

  newSessionInActiveProject() {
    const s = App.state.sessions.find((x) => x.id === App.state.activeId);
    App.createSession(s ? s.projectId : null);
  },

  async closeSession(id) {
    await ta.closeSession(id);
    await App.clearQueuedPrompts(id);
    App._composerTexts.delete(id);
    App.disposeContextWarn(id);
    App.dropComposerPersist(id); // 저장분·예약 타이머 정리
    App.state.sessions = App.state.sessions.filter((s) => s.id !== id);
    delete App.state.branches[id];
    App.clearDoneTimers(id);
    App._lastNotifyAt.delete(id);
    App.releasePaneSession(id); // 분할 패널 배정 해제 — 빈 패널은 피커로 복귀
    TerminalView.dispose(id);
    // 에이전트가 이 탭을 띄우며 늘린 분할이 있으면 되돌린다
    if (typeof AgentBridge !== 'undefined') AgentBridge.onSessionClosed(id);
    if (App.state.activeId === id) {
      const next = App.state.sessions[App.state.sessions.length - 1];
      App.state.activeId = null;
      if (next) App.activateSession(next.id);
    }
    App.renderAll();
  },

  // 열려 있는 세션을 전부 닫는다 (사이드바 상단 ‘세션 모두 초기화’).
  // closeSession 을 그대로 재사용해 정리 로직이 갈라지지 않게 하되,
  // 활성 세션을 먼저 비워 둘러가며 ‘다음 세션 활성화’가 매번 도는 헛수고를 막는다.
  async closeAllSessions() {
    const ids = App.state.sessions.map((s) => s.id);
    if (!ids.length) return 0;
    App.state.activeId = null;
    App.state.projectEmptyId = null;
    localStorage.removeItem('ta-active-session');
    for (const id of ids) await App.closeSession(id);
    // 존재하지 않는 세션을 가리키는 ‘마지막 선택’ 기록도 함께 비운다
    App.lastSessionByProject = {};
    localStorage.removeItem('ta-last-session-by-project');
    App.renderAll();
    App.showToast(tr('세션 {n}개를 모두 닫았습니다', { n: ids.length }));
    return ids.length;
  },

  ackIfDone(id) {
    const s = App.state.sessions.find((x) => x.id === id);
    if (s && s.status === 'done') ta.ackSession(id);
  },

  // ── 완료 배지 확인 추적 ──
  // 단순 타임아웃이 아니라 "사용자가 봤는가"가 기준: 열람(활성 세션 + 창 포커스)하면
  // 그때부터 DONE_VIEW_MS 후 해제, 끝내 안 보면 DONE_FALLBACK_MS 폴백 해제.
  // 키 입력(ackIfDone)은 여전히 즉시 해제, 새 작업 시작은 추적 자체를 취소한다.
  DONE_VIEW_MS: 5000,
  DONE_FALLBACK_MS: 5 * 60 * 1000,
  doneTimers: new Map(), // sessionId → { view, fallback }

  // 같은 세션에 이 간격 안에서 완료 알림을 두 번 보내지 않는다 — 백엔드가 상태를
  // 오판했더라도(짧은 running↔done 왕복) 팝업이 연달아 뜨는 것을 막는 안전망.
  NOTIFY_GAP_MS: 15000,
  _lastNotifyAt: new Map(), // sessionId → 마지막 완료 알림 시각

  // 작업 완료: 확인 추적 시작 + 보고 있지 않은 세션이면 데스크톱 알림
  onDone(s, busyMs, exitCode) {
    App.clearDoneTimers(s.id);
    App.doneTimers.set(s.id, {
      view: null,
      fallback: setTimeout(() => ta.ackSession(s.id), App.DONE_FALLBACK_MS)
    });
    App.checkDoneViewed(s.id); // 이미 보고 있으면 곧장 열람 카운트다운
    const watching = s.id === App.state.activeId && document.hasFocus();
    const now = Date.now();
    const last = App._lastNotifyAt.get(s.id) || 0;
    if (!watching && App.state.settings.notifyOnDone && now - last >= App.NOTIFY_GAP_MS) {
      App._lastNotifyAt.set(s.id, now);
      const secs = Math.round((busyMs || 0) / 1000);
      const failed = isFailedDone('done', exitCode);
      const title = failed ? tr('작업 실패 — {label}', { label: App.sessionLabel(s) }) : tr('작업 완료 — {label}', { label: App.sessionLabel(s) });
      const body = failed
        ? tr('{n}초 동안 실행되던 작업이 실패 (종료 코드 {code}) 로 끝났습니다.', { n: secs, code: exitCode })
        : tr('{n}초 동안 실행되던 작업이 끝났습니다.', { n: secs });
      void ta.notify(title, body, s.id)
        .catch((error) => console.warn('완료 알림 전송 실패:', error));
    }
  },

  // 완료 세션이 열람 중이면 해제 카운트다운 시작 (세션 전환·창 포커스 복귀 시 호출)
  checkDoneViewed(id) {
    const s = App.state.sessions.find((x) => x.id === id);
    if (!s || s.status !== 'done') return;
    if (!(id === App.state.activeId && document.hasFocus())) return;
    const t = App.doneTimers.get(id);
    if (!t || t.view) return; // 추적 없음(비정상) 또는 이미 카운트다운 중
    t.view = setTimeout(() => ta.ackSession(id), App.DONE_VIEW_MS);
  },

  clearDoneTimers(id) {
    const t = App.doneTimers.get(id);
    if (t) {
      clearTimeout(t.view);
      clearTimeout(t.fallback);
      App.doneTimers.delete(id);
    }
  },

  // 알림 클릭으로 지목된 세션 띄우기 — 이미 닫힌 세션이면 무시한다.
  // toBottom: 완료·허가 프롬프트가 보이도록 바닥으로 붙인다.
  revealSession(sessionId) {
    if (!sessionId) return;
    const s = App.state.sessions.find((x) => x.id === sessionId);
    if (!s) return;
    App.activateSession(sessionId, { toBottom: true });
  },

  // 허가 대기: 보고 있는 세션은 화면에 이미 프롬프트가 떠 있으므로 비활성 세션만 알림
  onWaiting(s) {
    const watching = s.id === App.state.activeId && document.hasFocus();
    if (!watching && App.state.settings.notifyOnWaiting) {
      void ta.notify(tr('허가 대기 — {label}', { label: App.sessionLabel(s) }), tr('AI 도구가 실행 허가를 기다리고 있습니다.'), s.id)
        .catch((error) => console.warn('허가 대기 알림 전송 실패:', error));
    }
  },

  // ── 붙여넣기 / 드롭 / 이미지 ──
  async pasteToSession(id) {
    const imgPath = await ta.clipboardImage();
    if (imgPath) { App.attachImage(id, imgPath); return; }
    const text = await ta.clipboardText();
    if (text) TerminalView.paste(id, text);
  },

  // 패널 입력창에 붙여넣기 — 클립보드에 이미지가 있으면 경로 첨부, 아니면 텍스트 삽입
  async pasteToComposer(sessionId, composer, clipboardText) {
    if (!sessionId || !composer) return;
    let imgPath = null;
    try { imgPath = await ta.clipboardImage(); } catch (_) { /* 이미지 없음 */ }
    if (imgPath) { App.attachImage(sessionId, imgPath, composer); return; }
    let text = clipboardText;
    if (!text) text = await ta.clipboardText().catch(() => '');
    if (text) App.insertComposerText(composer, sessionId, text);
  },

  // 커서 위치에 텍스트 삽입 + 작성 중 내용 기억 + 높이 재조정
  insertComposerText(composer, sessionId, text) {
    const el = composer.input;
    if (el.disabled) return;
    const start = el.selectionStart != null ? el.selectionStart : el.value.length;
    const end = el.selectionEnd != null ? el.selectionEnd : el.value.length;
    el.value = el.value.slice(0, start) + text + el.value.slice(end);
    const caret = start + text.length;
    el.selectionStart = el.selectionEnd = caret;
    App.rememberComposerText(sessionId, el.value);
    TerminalView.resizeComposer(composer);
    el.focus();
  },

  // 활성 세션의 프롬프트 입력창에 경로 삽입 — 입력창이 없거나 잠겨 있으면 터미널로 대체
  insertPathToActiveInput(path) {
    const id = App.state.activeId;
    if (!id) return;
    const composer = TerminalView.composerForSession(id);
    if (composer && !composer.input.disabled) App.insertComposerText(composer, id, quotePath(path, true) + ' ');
    else TerminalView.paste(id, quotePath(path, true) + ' ');
  },

  // 화면 좌표 아래의 패널 작성기 (입력창·예약 목록 등 작성기 영역 전체)
  composerAtPoint(x, y) {
    const el = document.elementFromPoint(x, y);
    const root = el && el.closest ? el.closest('.pane-prompt') : null;
    if (!root) return null;
    return TerminalView.composers.find((c) => c.root === root) || null;
  },

  // composer 를 주면 그 입력창에, 없으면 터미널에 경로를 넣는다
  attachImage(id, path, composer) {
    if (composer) App.insertComposerText(composer, id, quotePath(path) + ' ');
    else TerminalView.paste(id, quotePath(path) + ' ');
  },

  // position: Tauri drag-drop 물리 좌표 — 분할 중이면 드롭 지점 아래 패널의 세션을 대상으로
  handleDrop(paths, position) {
    let id = null;
    let composer = null;
    if (position && typeof position.x === 'number') {
      // wry(macOS)는 드롭 좌표를 이미 논리 좌표(pt)로 넘긴다 — 여기서 또 나누면 좌표가
      // 절반으로 줄어 항상 첫 패널로 판정된다. Windows/Linux 는 실제 물리 픽셀이다.
      const scale = App.state.platform === 'macos' ? 1 : (window.devicePixelRatio || 1);
      const x = position.x / scale, y = position.y / scale;
      // 프롬프트 입력창 위에 놓았으면 그 패널 작성기에, 터미널 위면 터미널에 삽입한다
      composer = App.composerAtPoint(x, y);
      id = composer ? App.paneSessionId(composer.paneIdx) : App.sessionAtPoint(x, y);
    }
    id = id || App.state.activeId;
    if (!id) return;
    if (id !== App.state.activeId) App.activateSession(id, { noFocus: true });
    for (const p of paths) {
      if (/\.(png|jpe?g|gif|bmp|tiff?|webp)$/i.test(p)) App.attachImage(id, p, composer);
      else if (composer) App.insertComposerText(composer, id, quotePath(p) + ' ');
      else TerminalView.paste(id, quotePath(p) + ' ');
    }
  },

  // sessionId 지정 시 해당 세션 기준으로 {branch}/{projectPath} 등 치환 (분할 패널 프리셋용)
  async expandPresetCommand(command, slotValues, sessionId) {
    const s = App.state.sessions.find((x) => x.id === (sessionId || App.state.activeId));
    const project = s && App.state.projects.find((p) => p.id === s.projectId);
    const clipboard = command.includes('{clipboard}') ? (await ta.clipboardText().catch(() => '') || '') : '';
    let out = command.replace(/\{(branch|projectPath|projectName|session|clipboard)\}/g, (_, name) => {
      if (name === 'branch') return s ? (App.state.branches[s.id] || '') : '';
      if (name === 'projectPath') return s ? s.cwd : '';
      if (name === 'projectName') return project ? project.name : '';
      if (name === 'session') return s ? App.sessionLabel(s) : '';
      if (name === 'clipboard') return clipboard;
      return '';
    });
    const labels = [...new Set([...out.matchAll(/\{input:([^{}]+)\}/g)].map((m) => m[1].trim()).filter(Boolean))];
    for (const label of labels) {
      const value = slotValues && Object.prototype.hasOwnProperty.call(slotValues, label)
        ? slotValues[label]
        : await App.promptPresetSlot(label);
      if (value === null) return null;
      if (slotValues) slotValues[label] = value;
      out = out.replaceAll('{input:' + label + '}', value);
    }
    return out;
  },

  promptPresetSlot(label) {
    return new Promise((resolve) => {
      let done = false;
      App.modal(`
        <h3>${tr('프리셋 입력값')}</h3>
        <label>${escapeHtml(label)}</label><input type="text" id="m-slot-value">
        <div class="modal-actions"><button id="m-cancel">${tr('취소')}</button><button id="m-save">${tr('계속')}</button></div>`,
        (m, close) => {
          const input = m.querySelector('#m-slot-value');
          const finish = (value) => {
            if (done) return;
            done = true;
            document.removeEventListener('keydown', esc);
            close();
            resolve(value);
          };
          const esc = (ev) => { if (ev.key === 'Escape') finish(null); };
          document.addEventListener('keydown', esc);
          m.querySelector('#m-cancel').onclick = () => finish(null);
          m.querySelector('#m-save').onclick = () => finish(input.value);
          input.onkeydown = (ev) => {
            if (ev.key === 'Enter') {
              ev.preventDefault();
              finish(input.value);
            }
          };
          input.focus();
        });
    });
  },

  // sessionId 지정 시 그 세션에 실행 (분할 패널 프리셋 바) — 대상 패널로 포커스도 이동
  async runPreset(preset, execute, sessionId) {
    const id = sessionId || App.state.activeId;
    if (!id) return;
    if (id !== App.state.activeId) App.activateSession(id, { noFocus: true });
    const command = await App.expandPresetCommand(preset.command, undefined, id);
    if (command === null) return;
    // 프리셋 클릭 후에는 작성기가 아니라 터미널에 포커스를 둔다 —
    // /model 처럼 즉시 방향키 선택이 필요한 대화형 명령이 바로 조작 가능해야 한다.
    TerminalView.activate(id, { noFocus: true });
    TerminalView.focusTerminal(id);
    if (execute) {
      TerminalView.noteSubmittedLine(id, command);
      // 명령과 Enter 는 따로, 간격을 두고 쓴다. 한 덩어리로 쓰면 TUI 가 빠른 입력 묶음을 붙여넣기로 보고
      // 끝의 Enter 를 줄바꿈으로 넣는다 — 긴 '! cmd //c start ...' 프리셋이 실행되지 않던 원인(실측).
      // Claude Code 는 30ms 간격이면 충분하지만 Codex 는 붙여넣기 직후 약 120ms 안의 Enter 를 줄바꿈으로 처리한다.
      ta.write(id, command);
      TerminalView.resetTypedLine(id);
      await new Promise((r) => setTimeout(r, App.PRESET_ENTER_DELAY_MS));
      if (!TerminalView.views.has(id)) return;
      ta.write(id, '\r');
      TerminalView.resetTypedLine(id);
    } else {
      TerminalView.paste(id, command);
    }
  },

  // 프리셋 즉시 실행 시 명령 쓰기와 Enter 사이 간격 (Codex 붙여넣기 판정 창보다 넉넉하게)
  PRESET_ENTER_DELAY_MS: 250,

  async runRecipe(recipe) {
    const commands = (recipe.commands || []).map((c) => c.trim()).filter(Boolean);
    if (!commands.length) return;
    const active = App.state.sessions.find((s) => s.id === App.state.activeId);
    const projectId = recipe.projectId || (active ? active.projectId : null);
    const slotValues = {};
    for (const raw of commands) {
      const info = await App.createSession(projectId);
      if (!info) continue;
      const command = await App.expandPresetCommand(raw, slotValues);
      if (command === null) return;
      setTimeout(() => {
        TerminalView.paste(info.id, command);
        TerminalView.noteSubmittedLine(info.id, command);
        ta.write(info.id, '\r');
        TerminalView.resetTypedLine(info.id);
      }, 600);
    }
  }
};

document.addEventListener('DOMContentLoaded', () => App.boot());
