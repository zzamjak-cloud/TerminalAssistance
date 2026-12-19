// 사이드바: 프로젝트 목록(폴딩·포인터 드래그 정렬) + 프로젝트별 세션 목록 + 상태 시각화
// 세션 상태를 한글 태그로 표시 (원형 점보다 직관적)
// 명령이 0 이 아닌 종료 코드로 끝난 완료 상태인가 (셸 통합이 종료 코드를 알려 준 세션만 해당)
function isFailedDone(status, exitCode) {
  return status === 'done' && typeof exitCode === 'number' && exitCode !== 0;
}

function statusTag(status, exitCode) {
  const t = document.createElement('span');
  const failed = isFailedDone(status, exitCode);
  t.className = 'status-tag ' + status + (failed ? ' failed' : '');
  t.textContent = failed
    ? tr('실패')
    : { idle: tr('대기중'), running: tr('진행중'), waiting: tr('허가 대기'), done: tr('완료'), exited: tr('종료됨') }[status] || status;
  if (failed) t.title = tr('종료 코드 {code}', { code: exitCode });
  return t;
}

// 폴딩 상태는 렌더러 로컬 설정 (localStorage)
const Collapsed = {
  set: new Set(JSON.parse(localStorage.getItem('ta-collapsed') || '[]')),
  has(id) { return this.set.has(id); },
  toggle(id) {
    this.set.has(id) ? this.set.delete(id) : this.set.add(id);
    localStorage.setItem('ta-collapsed', JSON.stringify([...this.set]));
  }
};

// 프로젝트 정렬 드래그는 컨테이너에 1회만 배선 (렌더마다 중복 등록 방지)
let sidebarSortReady = false;
function initSidebarSort() {
  if (sidebarSortReady) return;
  sidebarSortReady = true;
  makeSortable({
    container: document.getElementById('project-list'),
    itemSelector: '.project[data-id]',
    axis: 'y',
    ignore: 'button, .chevron, .session-row',
    // 워크트리는 부모를 따라만 움직인다 — 자신이 끌리거나 드롭 대상이 되지 않게 막는다
    canDrop: (srcEl, dstEl) => !srcEl.dataset.parent && !dstEl.dataset.parent,
    onDrop: (srcId, dstId, before) => App.moveProject(srcId, dstId, before)
  });
}

// 프로젝트 이름 검색 — 부분 일치(대소문자 무시). 헤더 입력은 리스트 재렌더와 분리돼 포커스가 유지된다
let projectSearchQuery = '';
let projectSearchReady = false;
function initProjectSearch() {
  if (projectSearchReady) return;
  const input = document.getElementById('project-search');
  const clear = document.getElementById('project-search-clear');
  if (!input || !clear) return;
  projectSearchReady = true;
  const apply = () => {
    projectSearchQuery = input.value.trim().toLowerCase();
    clear.hidden = !input.value;
    renderSidebar();
  };
  input.addEventListener('input', apply);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && input.value) { e.preventDefault(); e.stopPropagation(); input.value = ''; apply(); }
  });
  clear.addEventListener('click', () => { input.value = ''; apply(); input.focus(); });
}
function matchesProjectSearch(name) {
  return !projectSearchQuery || String(name || '').toLowerCase().includes(projectSearchQuery);
}

let editingSessionId = null;
let sidebarSessionRenameKeyReady = false;

function isSessionRenameInput(target) {
  return !!(target && target.classList && target.classList.contains('session-rename'));
}

function isSessionRowControl(target) {
  return !!(target && (target.tagName === 'BUTTON' || (target.classList && target.classList.contains('session-close'))));
}

function initSidebarSessionRenameKeys() {
  if (sidebarSessionRenameKeyReady) return;
  sidebarSessionRenameKeyReady = true;
  document.addEventListener('keydown', (ev) => {
    if (ev.key !== 'F2') return;
    if (ev.target && (ev.target.tagName === 'INPUT' || ev.target.tagName === 'TEXTAREA' || ev.target.isContentEditable)) return;
    const id = App.state.activeId;
    if (!id) return;
    const s = App.state.sessions.find((x) => x.id === id);
    if (!s) return;
    ev.preventDefault();
    startSessionTitleRename(id);
  });
}

function refreshSessionTitleSurfaces() {
  renderSidebar();
  if (App.renderTopbar) App.renderTopbar();
  if (App.renderPanePickers) App.renderPanePickers();
  if (App.renderPanePresets) App.renderPanePresets();
}

// 편집 중에 사이드바가 다시 그려지면 입력이 DOM 에서 빠진다. WebKit(맥 WKWebView)은 이때
// blur 를 쏘지 않아 finish 가 돌지 못하고 editingSessionId 잠금이 영영 남는다 → 이후 이름 변경이 전부 막힌다.
// 렌더 직전에 편집 상태를 걷어(잠금 해제) 두고, 렌더 뒤 같은 행에 그대로 되살린다.
function captureSessionRename() {
  if (!editingSessionId) return null;
  const input = document.querySelector('#project-list .session-rename');
  editingSessionId = null;
  if (!input) return null;
  const value = input.value;
  const start = typeof input.selectionStart === 'number' ? input.selectionStart : value.length;
  const end = typeof input.selectionEnd === 'number' ? input.selectionEnd : value.length;
  const id = input.dataset.sid;
  // 크로미움(윈도우 WebView2)은 제거 시 blur 를 쏜다 — 편집 중이던 중간값이 저장되지 않게 먼저 끈다
  if (input._abortRename) input._abortRename();
  return { id, value, start, end };
}

function restoreSessionRename(snapshot) {
  if (snapshot && snapshot.id) startSessionTitleRename(snapshot.id, snapshot);
}

function startSessionTitleRename(id, restore) {
  // 입력은 사라졌는데 잠금만 남은 상태를 스스로 푼다 (렌더 경로를 빠뜨려도 먹통이 되지 않게)
  if (editingSessionId && !document.querySelector('#project-list .session-rename')) editingSessionId = null;
  const s = App.state.sessions.find((x) => x.id === id);
  const row = s && document.querySelector(`#project-list .session-row[data-sid="${id}"]`);
  const titleEl = row && row.querySelector('.session-title');
  if (!s || !row || !titleEl || editingSessionId) return;

  const oldTitle = s.title;
  editingSessionId = id;

  const input = document.createElement('input');
  input.type = 'text';
  input.className = 'session-rename';
  input.dataset.sid = id;
  input.value = restore ? restore.value : oldTitle;
  input.spellcheck = false;
  titleEl.replaceWith(input);
  input.focus();
  if (restore) input.setSelectionRange(restore.start, restore.end);
  else input.select();

  let done = false;
  const finish = (commit) => {
    if (done) return;
    done = true;
    editingSessionId = null;

    const next = input.value.trim();
    if (!commit || !next || next === oldTitle) {
      renderSidebar();
      return;
    }

    s.title = next;
    refreshSessionTitleSurfaces();
    const rollback = (error) => {
      s.title = oldTitle;
      refreshSessionTitleSurfaces();
      if (App.showToast) App.showToast(tr('세션 제목을 바꾸지 못했습니다: {error}', { error: String(error) }));
      else console.warn('세션 제목 저장 실패:', error);
    };
    try {
      const result = ta.renameSession(id, next);
      if (result && typeof result.catch === 'function') result.catch(rollback);
    } catch (error) {
      rollback(error);
    }
  };

  // 재렌더가 편집을 옮겨 담을 때 쓰는 중단 스위치 — 이 입력의 blur 저장을 무효화한다
  input._abortRename = () => { done = true; editingSessionId = null; };

  input.onclick = (e) => e.stopPropagation();
  input.ondblclick = (e) => e.stopPropagation();
  input.onmousedown = (e) => e.stopPropagation();
  input.onkeydown = (e) => {
    e.stopPropagation();
    if (e.key === 'Enter') { e.preventDefault(); finish(true); }
    else if (e.key === 'Escape') { e.preventDefault(); finish(false); }
  };
  input.onblur = () => finish(true);
}

// 상태 전이 시 전체 재구축 대신 해당 세션 행의 태그만 교체.
// 전체 재구축은 호버 표시가 깜빡이고 드래그 중이던 요소가 DOM 에서 떨어져 나가는 부작용이 있다.
// 행이 없으면(프로젝트 접힘 → mini-dots 표시 등) 전체 렌더로 폴백.
// 허가 대기로 들어가거나 빠지는 전이는 상단 바로가기 목록도 바뀌므로 전체를 다시 그린다.
function updateSessionStatus(s) {
  const row = document.querySelector(`#project-list .session-row[data-sid="${s.id}"]`);
  const hasSubs = typeof App.subagentsFor === 'function' && App.subagentsFor(s.id).length > 0;
  if (!row || hasSubs || row.dataset.status === 'waiting' || s.status === 'waiting') { renderSidebar(); return; }
  row.dataset.status = s.status;
  row.className = sessionRowClass(s, App.state.activeId);
  const tag = row.querySelector('.status-tag');
  if (tag) tag.replaceWith(statusTag(s.status, s.exitCode));
}

// 폴딩 표시 겸 프로젝트 색 표시 — 한 자리에 둔다. 펼침 = 프로젝트 색 ❯(90도),
// 접힘·세션 없음 = 프로젝트 색 막대. 색이 없으면 기본 글자색 계열.
function foldMarker(foldable, folded, color, onToggle) {
  const el = document.createElement('span');
  const open = foldable && !folded;
  el.className = 'chevron ' + (open ? 'open' : 'bar');
  el.textContent = open ? '❯' : '';
  if (color) el.style.color = color;
  if (foldable) {
    el.title = folded ? tr('펼치기') : tr('접기');
    el.onclick = (e) => { e.stopPropagation(); onToggle(); };
  }
  return el;
}

function sessionRowClass(s, activeId) {
  return 'session-row s-' + s.status + (s.id === activeId ? ' active' : '');
}

// 허가 대기 세션 바로가기 — 목록 맨 위에 복제해 보여줄 뿐, 원래 자리(⌘1~9 순서)는 그대로 둔다
function renderWaitingQuick(list, sessions, projects) {
  const waiting = sessions.filter((s) => s.status === 'waiting');
  if (!waiting.length) return;
  const box = document.createElement('div');
  box.className = 'waiting-quick';
  const head = document.createElement('div');
  head.className = 'waiting-quick-head';
  head.textContent = tr('허가 대기 {n}', { n: waiting.length });
  box.appendChild(head);
  for (const s of waiting) {
    const row = document.createElement('div');
    row.className = 'waiting-quick-row';
    const t = document.createElement('span');
    t.className = 'wq-title';
    t.textContent = s.title;
    const p = projects.find((x) => x.id === s.projectId);
    const pn = document.createElement('span');
    pn.className = 'wq-proj';
    pn.textContent = p ? p.name : tr('일반 터미널');
    row.appendChild(t);
    row.appendChild(pn);
    row.title = tr('이 세션으로 이동 — 터미널에서 직접 답하세요');
    row.onclick = () => App.activateSession(s.id);
    box.appendChild(row);
  }
  list.appendChild(box);
}

function renderSidebar() {
  initSidebarSessionRenameKeys();
  initProjectSearch();
  const pendingRename = captureSessionRename(); // 진행 중이던 제목 편집 보존
  const list = document.getElementById('project-list');
  list.textContent = '';
  const { projects, sessions, activeId } = App.state;

  // 에이전트가 띄운 세션은 부모 아래에 들여 쓰고, 세션 내부 서브 에이전트도 바로 아래에 펼친다
  const orderedRows = (list) => orderSessionsWithAgentChildren(list, App.state.agentTree);
  const renderSubagentList = (s, summary, depth) => {
    if (!summary || !summary.total) return null;
    // 터미널 상단 패널에 1줄씩 전부 표시되므로 사이드바는 기본 접힘(배지 클릭 시 펼침)으로 유지한다
    if (!App._sidebarSubagentsExpanded || !App._sidebarSubagentsExpanded.has(s.id)) return null;
    const wrap = document.createElement('div');
    wrap.className = 'subagent-list';
    if (depth) wrap.style.marginLeft = (26 + depth * 12) + 'px';

    for (const { sub, info } of summary.items) {
      const item = document.createElement('div');
      const cls = info.attention ? `att-${info.attention}` : `st-${info.state}`;
      item.className = 'subagent-row ' + cls;
      const tipParts = [sub.name || sub.id];
      if (sub.role && sub.role !== sub.name) tipParts.push(sub.role);
      if (sub.detail) tipParts.push(sub.detail);
      if (sub.source) tipParts.push(`[${sub.source}]`);
      if (info.sinceUpdateMs > 0) tipParts.push(tr('갱신 {t} 전', { t: formatSubagentAge(info.sinceUpdateMs) }));
      item.title = tipParts.join(' · ');

      const dot = document.createElement('span');
      dot.className = 'subagent-dot ' + cls;
      item.appendChild(dot);

      const main = document.createElement('span');
      main.className = 'subagent-name';
      main.textContent = sub.name || sub.id;
      item.appendChild(main);

      if (sub.detail) {
        const det = document.createElement('span');
        det.className = 'subagent-detail';
        det.textContent = sub.detail;
        item.appendChild(det);
      }

      const age = document.createElement('span');
      age.className = 'subagent-age';
      age.textContent = formatSubagentAge(info.state === 'running' ? info.elapsedMs : info.sinceUpdateMs);
      item.appendChild(age);

      const tag = document.createElement('span');
      tag.className = 'subagent-tag ' + cls;
      tag.textContent = subagentStateLabel(info.state, info.attention);
      item.appendChild(tag);

      const rm = document.createElement('button');
      rm.type = 'button';
      rm.className = 'subagent-rm';
      rm.textContent = '✕';
      rm.title = tr('이 서브 에이전트 항목 숨기기');
      rm.onclick = (e) => {
        e.stopPropagation();
        void App.removeSessionSubagent(s.id, sub.id);
      };
      item.appendChild(rm);

      item.onclick = (e) => {
        e.stopPropagation();
        if (s.id !== App.state.activeId) App.activateSession(s.id);
      };
      wrap.appendChild(item);
    }

    // 메인이 쉬고 있는데 완료·유휴·방치 서브 에이전트가 있으면 '메인 깨우기' 버튼 제공
    const mainIdle = s.status === 'idle' || s.status === 'done';
    const hasWakeTarget = summary.stalled > 0 || summary.idle > 0 || summary.done > 0 || summary.hung > 0;
    const hasDone = summary.done > 0;
    if ((mainIdle && hasWakeTarget) || hasDone) {
      const bar = document.createElement('div');
      bar.className = 'subagent-actions';
      if (mainIdle && hasWakeTarget) {
        const wake = document.createElement('button');
        wake.type = 'button';
        wake.className = 'subagent-act-btn' + (summary.stalled > 0 || summary.hung > 0 ? ' warn' : '');
        wake.textContent = tr('↻ 메인 깨우기');
        wake.title = tr('메인 에이전트에 서브 에이전트 상태를 확인하라는 프롬프트를 보냅니다');
        wake.onclick = (e) => {
          e.stopPropagation();
          App.wakeupSessionSubagents(s.id);
        };
        bar.appendChild(wake);
      }
      if (hasDone) {
        const clr = document.createElement('button');
        clr.type = 'button';
        clr.className = 'subagent-act-btn';
        clr.textContent = tr('완료 정리');
        clr.title = tr('완료된 서브 에이전트 항목만 목록에서 지웁니다');
        clr.onclick = (e) => {
          e.stopPropagation();
          void App.clearSessionSubagents(s.id, true);
        };
        bar.appendChild(clr);
      }
      wrap.appendChild(bar);
    }
    return wrap;
  };
  const sessionRow = (s, depth = 0, parent = null, summary = null) => {
    const row = document.createElement('div');
    row.className = sessionRowClass(s, activeId) + (depth ? ' agent-child' : '');
    if (depth) row.style.marginLeft = (depth * 12) + 'px';
    row.dataset.sid = s.id; // 상태 전이 시 증분 갱신용
    row.dataset.status = s.status;
    const t = document.createElement('span');
    t.className = 'session-title';
    t.textContent = s.title;
    row.appendChild(t);
    if (parent) {
      const b = document.createElement('span');
      b.className = 'agent-parent-tag';
      b.textContent = '↳ ' + parent.title;
      b.title = tr('{name} 이(가) 띄움', { name: parent.title });
      row.appendChild(b);
    }
    if (summary && summary.total > 0) {
      const sb = document.createElement('button');
      sb.type = 'button';
      const warnCount = summary.attentionCount;
      const expanded = App._sidebarSubagentsExpanded && App._sidebarSubagentsExpanded.has(s.id);
      sb.className = 'subagent-badge' + (warnCount > 0 ? ' warn' : '');
      sb.textContent = warnCount > 0 ? `⚠ ${warnCount}/${summary.total}` : tr('서브 {n}', { n: summary.total });
      sb.title = expanded ? tr('서브 에이전트 목록 접기') : tr('서브 에이전트 목록 펼치기');
      sb.onclick = (e) => {
        e.stopPropagation();
        App.toggleSubagentsFold(s.id);
      };
      row.appendChild(sb);
    }
    // 재시작으로 되살린 세션은 아직 아무것도 돌지 않았음을 알린다 (첫 입력·실행 시 사라짐)
    if (App._restoredSessions && App._restoredSessions.has(s.id)) {
      const r = document.createElement('span');
      r.className = 'restored-tag';
      r.textContent = tr('복원됨');
      r.title = tr('재시작 전 열려 있던 세션 — 셸이 다시 열렸습니다. 지난 화면은 구분선 위에 복원됩니다 (설정에서 끌 수 있음)');
      row.appendChild(r);
    }
    // 캐시된 컨텍스트 점유율 미니 칩 (사이드바 공간은 최소로 유지)
    const ctxStats = typeof App.contextStatsFor === 'function' ? App.contextStatsFor(s.id) : null;
    if (ctxStats && ctxStats.mainCurrent > 0 && typeof formatTokens === 'function') {
      const cb = document.createElement('span');
      cb.className = 'ctx-mini lv-' + ctxStats.level;
      cb.textContent = ctxStats.mainPct !== null ? `${ctxStats.mainPct}%` : formatTokens(ctxStats.mainCurrent);
      const tips = [
        ctxStats.window
          ? tr('컨텍스트 {cur} / {win} ({pct}%)', { cur: formatTokens(ctxStats.mainCurrent), win: formatTokens(ctxStats.window), pct: ctxStats.mainPct })
          : tr('컨텍스트 {cur}', { cur: formatTokens(ctxStats.mainCurrent) }),
      ];
      if (ctxStats.mainCacheHitPct !== null) tips.push(tr('캐시 {pct}%', { pct: ctxStats.mainCacheHitPct }));
      if (ctxStats.subCount > 0) tips.push(tr('서브 {n} · {tok}', { n: ctxStats.subCount, tok: formatTokens(ctxStats.subTotalAll) }));
      cb.title = tips.join(' · ');
      row.appendChild(cb);
    }
    row.appendChild(statusTag(s.status, s.exitCode));
    // 닫기 버튼: 첫 클릭 = "삭제 확인" 표시(재클릭 시 실제 닫기) — 실수 방지
    const x = document.createElement('button');
    const armed = ArmedConfirm.isArmed(['session-close', s.id]);
    x.className = 'session-close' + (armed ? ' confirm' : '');
    x.textContent = armed ? tr('삭제 확인') : '✕';
    x.title = armed ? tr('한 번 더 클릭하면 닫기') : tr('세션 닫기');
    x.onclick = (e) => {
      e.stopPropagation();
      if (armed) {
        ArmedConfirm.disarm();
        App.closeSession(s.id);
      } else {
        ArmedConfirm.arm(['session-close', s.id], renderSidebar);
      }
    };
    row.appendChild(x);
    row.oncontextmenu = (e) => {
      if (isSessionRenameInput(e.target)) return;
      e.preventDefault();
      App.showSessionPhoneMenu(e, s.id);
    };
    row.onclick = (e) => {
      if (isSessionRenameInput(e.target) || isSessionRowControl(e.target)) return;
      if (e.detail >= 2) {
        startSessionTitleRename(s.id);
        return;
      }
      if (s.id !== App.state.activeId) App.activateSession(s.id);
    };
    row.ondblclick = (e) => {
      if (isSessionRenameInput(e.target) || isSessionRowControl(e.target)) return;
      e.preventDefault();
      e.stopPropagation();
      if (s.id !== App.state.activeId) App.activateSession(s.id);
      startSessionTitleRename(s.id);
    };
    return row;
  };

  if (!projectSearchQuery) renderWaitingQuick(list, sessions, projects);

  // ── '일반 터미널' 고정 블록 (목록 최상단) ──
  // 프로젝트에 속하지 않은 세션(홈 디렉토리 터미널)의 상주 프로젝트.
  // 세션이 없어도 항상 표시 — 신규 일반 세션은 여기의 ＋ 로 추가한다. (검색 중엔 이름이 일치할 때만)
  let shownCount = 0;
  if (matchesProjectSearch(tr('일반 터미널'))) {
    shownCount++;
    const HOME_FOLD_KEY = '__home__'; // Collapsed 저장용 가상 id (실프로젝트 id 와 충돌 없음)
    const orphans = sessions.filter((s) => !s.projectId || !projects.some((p) => p.id === s.projectId));
    const folded = Collapsed.has(HOME_FOLD_KEY);
    const box = document.createElement('div');
    box.className = 'project'; // data-id 없음 → 드래그 정렬 대상에서 제외 (상단 고정)
    const row = document.createElement('div');
    row.className = 'project-row' + (orphans.some((s) => s.id === activeId) ? ' active' : '');

    const chev = foldMarker(!!orphans.length, folded, '', () => { Collapsed.toggle(HOME_FOLD_KEY); renderSidebar(); });
    row.appendChild(chev);

    const name = document.createElement('span');
    name.className = 'project-name';
    name.textContent = tr('일반 터미널');
    name.style.color = 'var(--fg-dim)';
    row.appendChild(name);

    if (folded && orphans.length) {
      const mini = document.createElement('span');
      mini.className = 'mini-dots';
      for (const s of orphans.slice(0, 5)) {
        const md = document.createElement('span');
        md.className = 'mini-dot ' + s.status + (isFailedDone(s.status, s.exitCode) ? ' failed' : '');
        mini.appendChild(md);
      }
      row.appendChild(mini);
    }

    const actions = document.createElement('span');
    actions.className = 'project-actions';
    const addBtn = document.createElement('button');
    addBtn.textContent = '＋';
    addBtn.title = tr('새 일반 터미널 세션 (홈 디렉토리)');
    addBtn.onclick = (e) => {
      e.stopPropagation();
      if (Collapsed.has(HOME_FOLD_KEY)) Collapsed.toggle(HOME_FOLD_KEY); // 새 세션이 바로 보이도록 펼침
      App.createSession(null);
    };
    actions.appendChild(addBtn);
    row.appendChild(actions);

    // 클릭 = 세션이 없으면 즉시 새 일반 세션, 있으면 마지막 세션으로 복귀 (접힘이면 펼침)
    row.onclick = () => {
      if (Collapsed.has(HOME_FOLD_KEY)) Collapsed.toggle(HOME_FOLD_KEY);
      if (!orphans.length) { App.createSession(null); return; }
      App.activateSession(orphans[orphans.length - 1].id);
    };
    row.title = tr('홈 디렉토리에서 여는 일반 터미널');
    box.appendChild(row);
    if (!folded) {
      const now = Date.now();
      for (const o of orderedRows(orphans)) {
        const sum = typeof App.subagentSummaryFor === 'function' ? App.subagentSummaryFor(o.session, now) : null;
        box.appendChild(sessionRow(o.session, o.depth, o.parent, sum));
        const subEl = renderSubagentList(o.session, sum, o.depth);
        if (subEl) box.appendChild(subEl);
      }
    }
    list.appendChild(box);
  }

  // 검색 중: 이름이 일치하는 프로젝트 + 일치하는 워크트리의 부모 + 일치하는 부모의 워크트리를 표시
  const searching = !!projectSearchQuery;
  const visibleIds = new Set();
  if (searching) {
    const byId = new Map(projects.map((p) => [p.id, p]));
    for (const p of projects) {
      if (!matchesProjectSearch(p.name)) continue;
      visibleIds.add(p.id);
      if (p.parentId && byId.has(p.parentId)) visibleIds.add(p.parentId);
    }
    for (const p of projects) {
      if (p.parentId && visibleIds.has(p.parentId) && matchesProjectSearch(byId.get(p.parentId).name)) visibleIds.add(p.id);
    }
  }

  // 워크트리는 부모 바로 아래 들여쓰기로 붙는다 (부모를 접으면 함께 숨는다 — 검색 중엔 일치 항목을 보이도록 무시)
  for (const { project: p, depth } of orderProjectsWithWorktrees(projects)) {
    const isWorktree = depth > 0;
    if (searching && !visibleIds.has(p.id)) continue;
    if (!searching && isWorktree && Collapsed.has(p.parentId)) continue;
    shownCount++;
    const mySessions = sessions.filter((s) => s.projectId === p.id);
    const folded = Collapsed.has(p.id);
    // 현재 활성 세션이 이 프로젝트 소속(또는 빈 프로젝트 선택 중)이면 프로젝트 행도 파랑으로 강조
    const hasActive = mySessions.some((s) => s.id === activeId) || p.id === App.state.projectEmptyId;

    const box = document.createElement('div');
    box.className = 'project' + (isWorktree ? ' worktree' : '');
    box.dataset.id = p.id;
    if (isWorktree) box.dataset.parent = p.parentId;

    const row = document.createElement('div');
    row.className = 'project-row' + (hasActive ? ' active' : '');

    // 폴딩 토글: 접힘 ❯(희미) / 펼침은 CSS 로 90도 회전(선명).
    // 세션이 없으면 접을 것도 없으므로 아이콘 없이 자리만 맞춘다
    // 라이트 테마에서 밝은 프로젝트 색이 배경에 묻히지 않도록 명도를 눌러 쓴다
    const chev = foldMarker(!!mySessions.length, folded, p.color ? Theme.adjustText(p.color) : '',
      () => { Collapsed.toggle(p.id); renderSidebar(); });
    row.appendChild(chev);

    // 프로젝트 색은 폴딩 표시에만 쓴다 — 이름까지 칠하면 상태색(완료=파랑 등)과 헷갈린다
    // 워크트리는 브랜치를 다루는 항목이라는 걸 이름 앞에서 바로 알린다
    if (isWorktree) {
      const mark = document.createElement('span');
      mark.className = 'worktree-mark';
      mark.innerHTML = branchIconSvg(11);
      mark.title = tr('워크트리 — {branch}', { branch: p.branch || '' });
      row.appendChild(mark);
    }

    const name = document.createElement('span');
    name.className = 'project-name';
    name.textContent = p.name;
    row.appendChild(name);

    // 접힌 상태에서도 세션 상태가 보이도록 미니 점 요약
    if (folded && mySessions.length) {
      const mini = document.createElement('span');
      mini.className = 'mini-dots';
      for (const s of mySessions.slice(0, 5)) {
        const md = document.createElement('span');
        md.className = 'mini-dot ' + s.status + (isFailedDone(s.status, s.exitCode) ? ' failed' : '');
        mini.appendChild(md);
      }
      row.appendChild(mini);
    }

    const actions = document.createElement('span');
    actions.className = 'project-actions';
    // git 저장소인 최상위 프로젝트에만 붙는 조건부 버튼 — 고정 버튼(＋·✎)의 자리가
    // 흔들리지 않도록 목록 맨 왼쪽에 둔다 (액션 영역은 행 오른쪽 끝에 붙어 있다)
    if (!isWorktree && App.isGitRepo(p)) {
      const wtBtn = document.createElement('button');
      wtBtn.className = 'icon-btn';
      wtBtn.innerHTML = branchIconSvg(13);
      wtBtn.title = tr('워크트리 만들기 — 다른 브랜치를 별도 폴더로 열기');
      wtBtn.onclick = (e) => { e.stopPropagation(); App.showWorktreeModal(p); };
      actions.appendChild(wtBtn);
    }
    if (App.isGitRepo(p)) {
      const rvBtn = document.createElement('button');
      rvBtn.className = 'icon-btn';
      rvBtn.innerHTML = reviewIconSvg(13);
      rvBtn.title = tr('변경 검토 — 변경을 diff 로 확인하고 커밋·push');
      rvBtn.onclick = (e) => { e.stopPropagation(); App.showReviewModal(p); };
      actions.appendChild(rvBtn);
    }
    const addBtn = document.createElement('button');
    addBtn.textContent = '＋';
    addBtn.title = tr('새 세션');
    addBtn.onclick = (e) => {
      e.stopPropagation();
      // 접힌 프로젝트에 세션을 추가하면 자동으로 펼친다 — 새 세션이 바로 보이도록
      if (Collapsed.has(p.id)) Collapsed.toggle(p.id);
      App.createSession(p.id); // activateSession → renderAll 이 펼침 상태로 다시 그린다
    };
    const editBtn = document.createElement('button');
    editBtn.textContent = '✎';
    editBtn.title = tr('수정');
    editBtn.onclick = (e) => { e.stopPropagation(); App.showProjectModal(p); };
    actions.appendChild(addBtn);
    actions.appendChild(editBtn);
    if (isWorktree) {
      const delBtn = document.createElement('button');
      delBtn.textContent = '✕';
      delBtn.title = tr('워크트리 제거');
      delBtn.onclick = (e) => { e.stopPropagation(); App.removeWorktree(p); };
      actions.appendChild(delBtn);
    }
    row.appendChild(actions);
    // 클릭 = 프로젝트 선택: 세션이 없으면 즉시 새 세션 시작,
    // 있으면 이 프로젝트에서 마지막으로 선택했던 세션으로 복귀 (접힘 상태면 펼침).
    // 폴딩 접기/펼치기는 chevron 으로만 한다. 경로는 호버 툴팁으로만 표시.
    row.onclick = () => {
      if (Collapsed.has(p.id)) Collapsed.toggle(p.id); // 선택한 세션이 바로 보이도록 펼침
      if (!mySessions.length) { App.createSession(p.id); return; }
      const lastId = App.lastSessionByProject[p.id];
      const target = mySessions.find((s) => s.id === lastId) || mySessions[mySessions.length - 1];
      App.activateSession(target.id);
    };
    row.title = isWorktree ? tr('워크트리 · {branch}', { branch: p.branch }) + '\n' + p.path : p.path;
    box.appendChild(row);

    if (!folded) {
      const now = Date.now();
      for (const o of orderedRows(mySessions)) {
        const sum = typeof App.subagentSummaryFor === 'function' ? App.subagentSummaryFor(o.session, now) : null;
        box.appendChild(sessionRow(o.session, o.depth, o.parent, sum));
        const subEl = renderSubagentList(o.session, sum, o.depth);
        if (subEl) box.appendChild(subEl);
      }
    }
    list.appendChild(box);
  }

  if (searching && !shownCount) {
    const empty = document.createElement('div');
    empty.className = 'project-search-empty';
    empty.textContent = tr('일치하는 프로젝트가 없습니다');
    list.appendChild(empty);
  }

  initSidebarSort();
  restoreSessionRename(pendingRename);
}
