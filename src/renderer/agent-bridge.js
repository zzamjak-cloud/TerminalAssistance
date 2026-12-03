// 에이전트 조작 브리지 — 백엔드(ta:agent-req)가 넘긴 run/prompt/output 요청을 처리하고 반드시 한 번 답한다.
// 프롬프트는 예약 큐 규칙을 그대로 따르고, 키 입력을 직접 보내는 경로는 run 명령뿐이다.

// 렌더된 버퍼의 마지막 줄 n개를 뽑는다. 아래쪽 빈 줄은 버린다.
// lineAt(y) 는 y 행의 텍스트(없으면 null), total 은 버퍼 전체 줄 수.
function tailBufferLines(lineAt, total, n) {
  let end = total - 1;
  while (end >= 0 && !(lineAt(end) || '').trim()) end--;
  if (end < 0) return '';
  const count = Math.max(1, Math.min(Number(n) || 1, end + 1));
  const out = [];
  for (let y = end - count + 1; y <= end; y++) out.push((lineAt(y) || '').replace(/\s+$/, ''));
  return out.join('\n');
}

// 에이전트가 띄운 세션을 부모 바로 아래로 모은 표시 순서. tree = { childId: parentId }.
// 부모가 같은 목록에 없으면(다른 프로젝트·이미 닫힘) 일반 세션으로 둔다. 순환은 끊는다.
// 반환: [{ session, depth, parent }] (parent 는 부모 세션 또는 null)
function orderSessionsWithAgentChildren(sessions, tree) {
  const list = sessions || [];
  const map = tree || {};
  const ids = new Set(list.map((s) => s.id));
  const parentOf = (s) => (map[s.id] && map[s.id] !== s.id && ids.has(map[s.id]) ? map[s.id] : null);
  const kids = new Map();
  for (const s of list) {
    const p = parentOf(s);
    if (!p) continue;
    if (!kids.has(p)) kids.set(p, []);
    kids.get(p).push(s);
  }
  const byId = new Map(list.map((s) => [s.id, s]));
  const out = [];
  const seen = new Set();
  const walk = (s, depth, parent) => {
    if (seen.has(s.id)) return;
    seen.add(s.id);
    out.push({ session: s, depth, parent });
    for (const c of kids.get(s.id) || []) walk(c, depth + 1, s);
  };
  for (const s of list) if (!parentOf(s)) walk(s, 0, null);
  for (const s of list) walk(s, 0, parentOf(s) ? byId.get(parentOf(s)) : null); // 순환에 갇힌 세션도 누락 없이
  return out;
}

const AgentBridge = {
  VIEW_WAIT_MS: 8000,
  VIEW_POLL_MS: 100,
  SHELL_START_MS: 600, // App.runRecipe 와 같은 셸 기동 대기

  _sleep(ms) { return new Promise((r) => setTimeout(r, ms)); },

  async _waitView(id) {
    const until = Date.now() + this.VIEW_WAIT_MS;
    while (!TerminalView.views.has(id)) {
      if (Date.now() >= until) return false;
      await this._sleep(this.VIEW_POLL_MS);
    }
    return true;
  },

  // 백엔드가 이미 시간 초과로 포기한 요청은 실행하지 않는다 — 호출 측이 재시도해 중복 실행되는 것을 막는다
  _expired(req) {
    return Number(req.deadlineMs) > 0 && Date.now() > Number(req.deadlineMs);
  },

  // 화면이 가득 찼을 때 한 단계 큰 분할로 — 기존 패널 배치는 setSplitMode 가 유지한다
  NEXT_SPLIT: { '1x1': '2x1', '2x1': '2x2', '1x2': '2x2', '2x2': '3x2', '3x1': '3x2', '1x3': '2x3', '4x1': '3x2' },

  // 부모 탭이 화면에 보이면 자식 탭을 옆 분할 패널에 띄운다 (포커스는 부모에 그대로).
  // 부모가 화면에 없으면 사이드바에만 추가된다 — 사용자가 보던 화면을 바꾸지 않는다.
  _place(childId, parentId) {
    if (!parentId || App.paneIndexForSession(parentId) < 0) return;
    if (App.splitVisiblePanes().includes(childId)) return;
    if (App.firstEmptyPane() < 0 || !App.isSplit()) {
      const from = App.split.mode;
      const next = this.NEXT_SPLIT[from];
      if (!next) return;
      App.setSplitMode(next);
      this._grown.push({ child: childId, from, to: next });
    }
    const idx = App.firstEmptyPane();
    if (idx < 0) return;
    App.split.panes[idx] = childId;
    App.saveSplitState();
    App.renderSplit();
    TerminalView.syncLayout();
  },

  // 자식 탭 때문에 늘린 분할 기록 { child, from, to } — 자식이 닫히면 되돌린다
  _grown: [],

  // 탭이 닫힌 뒤 — 그 탭(또는 앞서 닫힌 자식) 때문에 늘렸던 분할을 한 단계씩 되돌린다.
  // 사용자가 그사이 분할 모양을 직접 바꿨거나(현재 모드 ≠ 늘린 모드) 남은 탭이 작은 분할에
  // 다 들어가지 않으면 그대로 둔다.
  onSessionClosed(id) {
    if (!this._grown.some((g) => g.child === id)) return;
    const alive = (sid) => !!sid && App.state.sessions.some((x) => x.id === sid);
    const cells = (mode) => {
      const m = (typeof SPLIT_MODES !== 'undefined' ? SPLIT_MODES : []).find((x) => x.id === mode);
      return m ? m.cols * m.rows : 1;
    };
    for (;;) {
      const i = this._grown.findIndex((g) => g.to === App.split.mode && !alive(g.child));
      if (i < 0) break;
      const g = this._grown[i];
      const used = App.splitVisiblePanes().filter(alive).length;
      if (used > cells(g.from)) break;
      this._grown.splice(i, 1);
      App.setSplitMode(g.from);
    }
    // 되돌릴 수 없게 된 기록(자식이 사라졌는데 모드가 이미 달라짐)은 버린다
    this._grown = this._grown.filter((g) => alive(g.child) || g.to === App.split.mode);
  },

  // 에이전트가 띄운 탭을 배치하고 명령을 실행한다 — 포커스·활성 세션은 건드리지 않는다
  async _run(req) {
    const { sessionId: id, command, parentId } = req;
    if (!(await this._waitView(id))) throw new Error('no_view');
    try { this._place(id, parentId); } catch (e) { console.warn('분할 배치 실패:', e); }
    if (!command) return null;
    await this._sleep(this.SHELL_START_MS);
    if (!TerminalView.views.has(id)) throw new Error('no_view');
    if (this._expired(req)) throw new Error('expired');
    TerminalView.noteSubmittedLine(id, command);
    ta.write(id, command);
    TerminalView.resetTypedLine(id);
    await this._sleep(App.PRESET_ENTER_DELAY_MS);
    if (!TerminalView.views.has(id)) throw new Error('no_view');
    ta.write(id, '\r');
    TerminalView.resetTypedLine(id);
    return null;
  },

  // 항상 예약 큐로 넣는다 — 큐만 붙여넣기 확인·남은 입력 검사·훅 확인을 거친다. 즉시 전송(deliverDraft)은
  // 확인 없이 Enter 를 보내, 연달아 온 프롬프트가 합쳐지거나 남는 Enter 가 허가 창을 누를 수 있다.
  // 쉬는 탭이면 큐를 바로 깨운다.
  async _prompt(req) {
    const { sessionId: id, text, ticket } = req;
    const session = App.state.sessions.find((s) => s.id === id);
    if (!session || !String(text || '').trim() || !TerminalView.views.has(id)) throw new Error('not_ready');
    if (!['idle', 'done', 'running', 'waiting'].includes(session.status)) throw new Error('not_ready');
    if (this._expired(req)) throw new Error('expired');
    const key = App.queueKey(id);
    const before = App.state.drafts[key] || [];
    const next = [...before, ticket ? { id: newLocalId(), text, ticket } : { id: newLocalId(), text }];
    App.state.drafts[key] = next;
    App.renderComposerQueue();
    try {
      await App.persistDraftList(key, next);
    } catch (e) {
      // 후속 예약이 이미 추가됐다면 최신 배열을 롤백으로 덮지 않는다
      if (App.state.drafts[key] === next) App.state.drafts[key] = before;
      App.renderComposerQueue();
      throw e;
    }
    const idle = session.status === 'idle' || session.status === 'done';
    if (idle) void PromptQueue.onSessionDone(id);
    return { queued: !idle };
  },

  _output({ sessionId: id, lines }) {
    const v = TerminalView.views.get(id);
    const buf = v && v.term && v.term.buffer && v.term.buffer.active;
    if (!buf) throw new Error('no_view');
    return { text: tailBufferLines((y) => { const l = buf.getLine(y); return l ? l.translateToString(true) : ''; }, buf.length, lines) };
  },

  async handle(req) {
    let ok = true, value = null, error = null;
    try {
      if (req.kind === 'run') value = await this._run(req);
      else if (req.kind === 'prompt') value = await this._prompt(req);
      else if (req.kind === 'output') value = this._output(req);
      else if (req.kind === 'close') { await App.closeSession(req.sessionId); value = null; }
      else throw new Error('unknown_kind');
    } catch (e) {
      ok = false;
      error = String((e && e.message) || e);
    }
    try { await ta.agentApiReply(req.reqId, ok, value, error); }
    catch (e) { console.warn('에이전트 요청 응답 실패:', e); }
  },
};

ta.onAgentReq((req) => { void AgentBridge.handle(req); });
