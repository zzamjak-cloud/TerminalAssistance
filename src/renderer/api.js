// Tauri IPC 어댑터 — 렌더러의 나머지 코드는 window.ta 만 사용한다.
// (백엔드 구현이 바뀌어도 이 파일만 교체하면 되도록 격리)
(function () {
  const { invoke, convertFileSrc } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  window.ta = {
    setUiLanguage: (lang) => invoke('set_ui_language', { lang }),
    getState: () => invoke('get_state'),

    addProject: (p) => invoke('add_project', {
      name: p.name,
      path: p.path,
      color: p.color || null,
      // 워크트리 프로젝트일 때만 함께 넘긴다 (부모 id + 체크아웃한 브랜치)
      parentId: p.parentId || null,
      branch: p.branch || null
    }),
    updateProject: (id, patch) => invoke('update_project', { id, name: patch.name ?? null, path: patch.path ?? null, color: patch.color ?? null }),
    removeProject: (id) => invoke('remove_project', { id }),

    // 재시작 복원: 지난 실행에서 열려 있던 세션을 되살린다 (부팅 중 1회)
    restoreSessions: () => invoke('restore_sessions'),

    // ── git 워크트리 ──
    repoInfo: (cwd) => invoke('repo_info', { cwd }),
    worktreeAdd: (o) => invoke('worktree_add', {
      root: o.root, path: o.path, branch: o.branch, createNew: !!o.createNew, base: o.base || null
    }),
    worktreeCheck: (root, path) => invoke('worktree_check', { root, path }),
    worktreeRemove: (root, path, force) => invoke('worktree_remove', { root, path, force: !!force }),

    // ── 변경 검토 ──
    reviewStatus: (cwd) => invoke('review_status', { cwd }),
    reviewDiff: (cwd, path, scope) => invoke('review_diff', { cwd, path, scope }),
    reviewCommit: (cwd, message, paths) => invoke('review_commit', { cwd, message, paths }),
    reviewPush: (cwd) => invoke('review_push', { cwd }),

    reorderProjects: (ids) => invoke('reorder_projects', { ids }),
    pickFolder: () => invoke('pick_folder'),

    addPreset: (p) => invoke('add_preset', { label: p.label, command: p.command, projectId: p.projectId || null, color: p.color || null }),
    updatePreset: (id, patch) => invoke('update_preset', {
      id,
      label: patch.label ?? null,
      command: patch.command ?? null,
      projectId: patch.projectId ?? null,
      clearProject: patch.clearProject ?? null,
      color: patch.color ?? null
    }),
    removePreset: (id) => invoke('remove_preset', { id }),
    reorderPresets: (ids) => invoke('reorder_presets', { ids }),

    addRecipe: (r) => invoke('add_recipe', { label: r.label, commands: r.commands, projectId: r.projectId || null }),
    updateRecipe: (id, patch) => invoke('update_recipe', {
      id,
      label: patch.label ?? null,
      commands: patch.commands ?? null,
      projectId: patch.projectId ?? null,
      clearProject: patch.clearProject ?? null
    }),
    removeRecipe: (id) => invoke('remove_recipe', { id }),

    updateSettings: (patch) => invoke('update_settings', {
      fontSize: patch.fontSize ?? null,
      fontFamily: patch.fontFamily ?? null,
      shell: patch.shell ?? null,
      notifyOnDone: patch.notifyOnDone ?? null,
      notifyOnWaiting: patch.notifyOnWaiting ?? null,
      showPromptInput: patch.showPromptInput ?? null,
      lineHeight: patch.lineHeight ?? null,
      letterSpacing: patch.letterSpacing ?? null,
      minContrast: patch.minContrast ?? null,
      claudeClassicRenderer: patch.claudeClassicRenderer ?? null,
      restoreScreen: patch.restoreScreen ?? null,
      shellIntegration: patch.shellIntegration ?? null,
      killBackgroundOnClose: patch.killBackgroundOnClose ?? null,
      keepRunningOnClose: patch.keepRunningOnClose ?? null,
      agentControl: patch.agentControl ?? null,
      contextWarnClaudeK: patch.contextWarnClaudeK ?? null,
      contextWarnCodexPct: patch.contextWarnCodexPct ?? null,
      subagentAutoWake: patch.subagentAutoWake ?? null
    }),

    // 설치된 셸 자동 감지 목록 — [{ label, value }] (설정 드롭다운용, 빈 value = OS 기본)
    listShells: () => invoke('list_shells'),

    // 시스템 글꼴 폴더에서 글꼴 파일 선택 → 패밀리 이름 (취소 시 null)
    pickFont: () => invoke('pick_font'),

    // AI 도구 연동 상태 { claude, codex } / 설치·제거 (허가 대기 감지)
    hooksStatus: () => invoke('hooks_status'),
    setClaudeHooks: (enable) => invoke('set_claude_hooks', { enable }),
    setCodexHooks: (enable) => invoke('set_codex_hooks', { enable }),
    // Gemini CLI·Copilot CLI 훅, opencode 플러그인 — agent: 'gemini' | 'copilot' | 'opencode'
    setAgentHooks: (agent, enable) => invoke('set_agent_hooks', { agent, enable }),
    // UserPromptSubmit 훅이 마지막으로 받은 프롬프트 { hooked, id, prompt } (예약 큐 전송 확정용)
    hookPrompt: (sessionId) => invoke('hook_prompt', { sessionId }),
    // 세션별 백그라운드 서브 에이전트 상태 목록 { [sessionId]: SubagentInfo[] }
    listSubagents: () => invoke('list_subagents'),
    clearSubagents: (sessionId, doneOnly) => invoke('clear_subagents', { sessionId, doneOnly: !!doneOnly }),
    removeSubagent: (sessionId, subagentId) => invoke('remove_subagent', { sessionId, subagentId }),

    createSession: (projectId) => invoke('create_session', { projectId: projectId || null }),
    // Claude Code 가 저장해 둔 세션 목록 (cwd 기준) — [{ id, mtimeMs, preview }]
    listClaudeSessions: (cwd) => invoke('list_claude_sessions', { cwd }),
    // 터미널 세션에서 마지막으로 돌던 Claude 세션 UUID (훅 기록, 없으면 null)
    contextUsage: (sessionId) => invoke('context_usage', { sessionId }),
    lastClaudeSession: (sessionId) => invoke('last_claude_session', { sessionId }),
    // 세션 열람 팝업용: 저장된 세션 기록 → 대화 메시지 [{ role, kind, text }]
    claudeSessionMessages: (cwd, id) => invoke('claude_session_messages', { cwd, id }),
    // Codex 가 저장해 둔 세션 목록 (cwd 기준) — [{ id, mtimeMs, preview }]
    listCodexSessions: (cwd) => invoke('list_codex_sessions', { cwd }),
    // 세션 열람 팝업용: 저장된 Codex 기록 → 대화 메시지 [{ role, kind, text }]
    codexSessionMessages: (cwd, id) => invoke('codex_session_messages', { cwd, id }),
    // 통합 문서 (계획 + 프로젝트 내부 Markdown 메모)
    listPlanDocs: (cwd) => invoke('list_plan_docs', { cwd }),
    getPlanDoc: (cwd, id) => invoke('get_plan_doc', { cwd, id }),
    addPlanDoc: (cwd, sessionId, text) => invoke('add_plan_doc', { cwd, sessionId, text }),
    registerPlanFile: (cwd, path) => invoke('register_plan_file', { cwd, path }),
    dismissPlanDoc: (cwd, id) => invoke('dismiss_plan_doc', { cwd, id }),
    createMemoDoc: (cwd, title, markdown, legacyId) => invoke('create_memo_doc', {
      cwd, title, markdown, legacyId: legacyId || null
    }),
    updateMemoDoc: (cwd, id, title, markdown) => invoke('update_memo_doc', { cwd, id, title, markdown }),
    deleteMemoDoc: (cwd, id) => invoke('delete_memo_doc', { cwd, id }),
    // 탐색기: 디렉토리 1단계 목록 [{ name, path, isDir }] (지연 로딩)
    listDir: (path) => invoke('list_dir', { path }),
    // git 변경 파일 { root, files: { 상대경로: 상태문자 } } | null (저장소 아님)
    gitStatus: (cwd) => invoke('git_status', { cwd }),
    // 미리보기용 텍스트 읽기 { content, truncated, size } — 바이너리면 reject
    readTextFile: (path) => invoke('read_text_file', { path }),
    // 편집기 저장 (임시 파일 → rename 원자적 교체)
    writeTextFile: (path, content) => invoke('write_text_file', { path, content }),
    // 탐색기 '+' — 폴더에 빈 파일 생성 → 만들어진 절대경로 (같은 이름이 있으면 reject)
    createFile: (dir, name) => invoke('create_file', { dir, name }),
    // 탐색기 컨텍스트 메뉴 삭제 (파일만)
    deleteFile: (path) => invoke('delete_file', { path }),
    // 탐색기 '새로 만들기' — 폴더 생성 → 만들어진 절대경로
    createDir: (dir, name) => invoke('create_dir', { dir, name }),
    // 드래그 이동 · F2 이름 변경 공통 → 옮겨진 절대경로 (덮어쓰기는 거부)
    movePath: (from, to) => invoke('move_path', { from, to }),
    // 터미널 파일 링크 해석: cwd/rel 직접 대응 → 단독 파일명이면 프로젝트 내 검색 (없으면 null)
    resolveProjectFile: (cwd, rel) => invoke('resolve_project_file', { cwd, rel }),
    resolveLinkCandidates: (cwd, candidates) => invoke('resolve_link_candidates', { cwd, candidates }),
    write: (id, data) => invoke('write_session', { id, data }),
    resize: (id, cols, rows) => invoke('resize_session', { id, cols, rows }),
    closeSession: (id) => invoke('close_session', { id }),
    renameSession: (id, title) => invoke('rename_session', { id, title }),
    ackSession: (id) => invoke('ack_session', { id }),
    // 웹뷰 리로드/크래시 복구용 스크롤백 스냅샷 { data, off, seed, sizes: [[길이, cols, rows]] }
    getScrollback: (id) => invoke('get_scrollback', { id }),
    // 출력 소비 확인 (flow control) — xterm 기록 완료 바이트 수
    ackData: (id, bytes) => invoke('ack_data', { id, bytes }),

    // 시스템 메모리 현황 { pct, usedGb, totalGb }
    getMemory: () => invoke('get_memory'),
    // 작업 폴더의 git 브랜치 (없으면 null)
    gitBranch: (cwd) => invoke('git_branch', { cwd }),
    // 원격 대비 상태 { branch, hasUpstream, behind, ahead, fetchFailed } | null(=git 저장소 아님)
    // fetch=true 는 네트워크를 타므로 세션 시작 등 명시적 시점에만 쓴다
    gitRemoteState: (cwd, fetch) => invoke('git_remote_state', { cwd, fetch: !!fetch }),
    // git pull --ff-only 실행
    // → { ok, message, kind, files: [{ path, status, untracked }], raw }
    // kind: '' 성공 / local_changes / untracked / conflict / diverged / other
    gitPull: (cwd) => invoke('git_pull', { cwd }),
    // 지정 경로의 로컬 수정 버리기 (pull 충돌 팝업의 되돌리기) — 복구 불가, 확인 후 호출
    // paths 는 gitPull 이 돌려준 저장소 루트 기준 상대 경로
    // → { ok, done: [경로], failed: [{ path, message }] }
    gitDiscardPaths: (cwd, paths) => invoke('git_discard_paths', { cwd, paths }),
    // 코덱스 사용량 { windows: [{windowMinutes, usedPercent, resetsAt}], plan, mtimeMs } | null
    codexUsage: () => invoke('codex_usage'),
    // Claude Code 사용량 — 코덱스와 같은 모양 { windows, plan, mtimeMs } + groups(모델별 한도) | null
    claudeUsage: () => invoke('claude_usage'),
    // Antigravity 사용량 — 같은 모양 + groups: [{name, windows}] (agy usage --json 으로 조회)
    antigravityUsage: () => invoke('antigravity_usage'),
    // 이 PC 에 설치된 AI CLI { claude, codex, antigravity } — 설치된 도구의 게이지만 상단바에 띄운다
    aiToolsInstalled: () => invoke('ai_tools_installed'),
    // 초안·예약 저장소. memo:<projectId>는 실제 Markdown 파일로 이전할 구버전 데이터다.
    setDrafts: (key, drafts) => invoke('set_drafts', { key, drafts }),

    checkUpdate: () => invoke('check_update'),
    // 설치 파일만 미리 받아 둔다 ('작업 끝나면 설치') — 진행률은 onUpdateProgress
    downloadUpdate: () => invoke('download_update'),
    // 설치 + 재시작. 실행 중인 에이전트는 재시작 뒤 이어 실행되도록 기록해 둔다
    installUpdate: () => invoke('install_update'),
    // 업데이트 재시작 직후 1회 — [{ sessionId, command }] (30분 지난 기록은 빈 목록)
    takePendingResume: () => invoke('take_pending_resume'),
    // 셸에서 실행한 claude/codex 명령 줄 (재개 시 플래그 출처)
    noteAgentCommand: (sessionId, line) => invoke('note_agent_command', { sessionId, line }),
    // 작업 중 종료 확인 모달의 [종료] — 레이아웃 저장 후 확인 없이 종료
    confirmQuit: () => invoke('confirm_quit'),
    // 남은 백그라운드 프로세스 [{ pgid, pids, command, cwd, projectId, startedAt, ports, fromApp }] (Windows 는 빈 목록)
    listOrphans: () => invoke('list_orphans'),
    killOrphan: (pgid) => invoke('kill_orphan', { pgid }),
    // 한 번의 재스캔으로 여러 개 종료 → [{ pgid, ok, error }]
    killOrphans: (pgids) => invoke('kill_orphans', { pgids }),
    // 에이전트(claude/codex)가 실행·허가 대기 중인 탭 id — 업데이트 대기의 작업 중 판정
    busyAgentSessions: () => invoke('busy_agent_sessions'),
    openUrl: (url) => invoke('open_url', { url }),

    clipboardImage: () => invoke('clipboard_image'),
    clipboardText: () => invoke('clipboard_text'),
    openPath: (p) => invoke('open_path', { path: p }),
    // 파일이 든 폴더를 OS 탐색기(Finder)로 열고 해당 파일을 선택한다
    revealPath: (p) => invoke('reveal_path', { path: p }),
    // sessionId 를 함께 넘기면 알림 클릭 시 그 세션으로 창을 열어 준다
    notify: (title, body, sessionId) => invoke('notify', { title, body, sessionId: sessionId || null }),
    fileSrc: (p) => convertFileSrc(p),

    // ── 모바일 원격 제어 (설정 UI) — 응답은 RemoteView { enabled, bind, port, running, error, bindWarning, urls, devices, push } ──
    remoteGetConfig: () => invoke('remote_get_config'),
    // cfg = { enabled, bind, port, push: { kind: 'off'|'ntfy', url, topic, onDone, onWaiting } }
    remoteSetConfig: (cfg) => invoke('remote_set_config', { cfg }),
    // → { code, url, qrSvg, expiresMs } (서버 미실행 시 거부)
    remoteStartPairing: () => invoke('remote_start_pairing'),
    remoteRevokeDevice: (id) => invoke('remote_revoke_device', { id }),
    remoteTestPush: () => invoke('remote_test_push'),
    // 폰 알림 원클릭 — ntfy 켜기 → { view, subscribeUrl, deepLink, qrSvg }
    remoteEnablePush: () => invoke('remote_enable_push'),
    // 📱 마법사 상태 → { macTailscale, selfDnsName, httpsAvailable, phones: [{ ip, hostName, os, online, lastSeen }], pairedDevices, pushConfigured, hostOs }
    remoteSetupStatus: () => invoke('remote_setup_status'),
    remoteOpenTailscale: () => invoke('remote_open_tailscale'),
    // http(s) URL → QR SVG 문자열
    remoteQr: (text) => invoke('remote_qr', { text }),
    // ntfy 로 '폰에서 열기' 푸시 (알림 클릭 = 원격 앱의 해당 세션). 푸시 미설정이면 'no-push' 로 거부
    remoteOpenOnPhone: (sessionId) => invoke('remote_open_on_phone', { sessionId: sessionId || null }),
    // '폰 연결' 원클릭 — Tailscale IP 자동 바인드로 켜고 페어링 코드 발급.
    // → { ok: true, view, pairing } | { ok: false, reason: 'no-tailscale'|'start-failed', error?, view? }
    remoteQuickConnect: () => invoke('remote_quick_connect'),
    // 폰이 쥔 제어권(PTY 크기)을 데스크톱이 되찾는다
    remoteReleaseControl: (id) => invoke('remote_release_control', { id }),

    onData: (cb) => listen('ta:data', (e) => cb(e.payload)),
    onStatus: (cb) => listen('ta:status', (e) => cb(e.payload)),
    onExit: (cb) => listen('ta:exit', (e) => cb(e.payload)),
    // 업데이트 다운로드 진행 { done, total|null }
    onUpdateProgress: (cb) => listen('ta:update-progress', (e) => cb(e.payload)),
    // 작업 중 세션이 있는데 창 닫기·종료 요청이 왔다 { sessions: [{ id, title }] }
    onConfirmQuit: (cb) => listen('ta:confirm-quit', (e) => cb(e.payload)),
    // 원격(모바일)에서 만든 세션 — payload 는 createSession 반환값과 같은 모양
    // 에이전트(MCP·ta 명령)의 조작 요청 { reqId, kind, sessionId, command?, text?, ticket?, lines? } — 반드시 agentApiReply 로 답한다
    onAgentReq: (cb) => listen('ta:agent-req', (e) => cb(e.payload)),
    agentApiReply: (reqId, ok, value, error) => invoke('agent_api_reply', { reqId, ok, value: value ?? null, error: error ?? null }),
    // 큐에서 전달 없이 빠진 에이전트 예약 (취소·입력창으로 되돌림)
    agentPromptCancelled: (ticket) => invoke('agent_prompt_cancelled', { ticket }),
    agentPromptDelivered: (ticket) => invoke('agent_prompt_delivered', { ticket }),
    agentApiStatus: () => invoke('agent_api_status'),
    agentMcpRegisterCodex: (enable) => invoke('agent_mcp_register_codex', { enable }),
    agentTree: () => invoke('agent_tree'),
    onAgentTree: (cb) => listen('ta:agent-tree', (e) => cb(e.payload)),
    onSubagents: (cb) => listen('ta:subagents', (e) => cb(e.payload)),
    onSessionCreated: (cb) => listen('ta:session-created', (e) => cb(e.payload)),
    // 원격 제어권 변화 { id, holder: deviceId|null, deviceName, cols, rows }
    onRemoteControl: (cb) => listen('ta:remote-control', (e) => cb(e.payload)),
    // 폰이 해당 세션에 입력함 { id } (세션별 200ms 스로틀)
    onRemoteInput: (cb) => listen('ta:remote-input', (e) => cb(e.payload)),
    // 폰이 이미지를 올림 { sessionId, path }
    onRemoteImage: (cb) => listen('ta:remote-image', (e) => cb(e.payload)),
    // 원격 서버·기기 상태 변화 — payload 는 RemoteView (connectedDevices 포함)
    onRemoteStatus: (cb) => listen('ta:remote-status', (e) => cb(e.payload)),
    // 데스크톱 알림 클릭 → 백엔드가 창을 앞으로 올린 뒤 대상 세션 id 를 보낸다
    onActivateSession: (cb) => listen('ta:activate-session', (e) => cb(e.payload)),
    // Tauri 는 파일 드롭을 웹뷰 대신 네이티브 이벤트로 준다 (실제 경로 포함)
    onFileDrop: (cb) => listen('tauri://drag-drop', (e) => cb(e.payload))
  };
})();
