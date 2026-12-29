// 세션 내부 백그라운드 서브 에이전트 상태 판정 · 알림 · 터미널 상단 패널 UI.
// 순수 판정 함수(classifySubagent · summarizeSubagents · buildSubagentWakeupPrompt)는
// 브라우저 전역 없이 독립 실행 가능해 단위 테스트(scripts/test/subagents.test.js)가 직접 검증한다.

// running 인데 이 시간 동안 갱신(updatedAt)이 없으면 무응답(hung) 의심
const SUBAGENT_HUNG_MS = 5 * 60 * 1000;
// 서브 에이전트가 완료/유휴인데 메인 세션도 쉬는 상태가 이 시간 넘게 이어지면 방치(stalled) 의심
const SUBAGENT_STALLED_MS = 90 * 1000;
// 메인의 턴 종료가 상태에 반영되기까지의 지연(출력 정적으로 판정하는 세션은 5초 이상) — 이만큼 늦은 것은 순서를 따지지 않는다
const SUBAGENT_MAIN_LAG_MS = 10 * 1000;
// 완료된 항목은 이 시간이 지나면 목록에서 뺀다 — 방치 알림(90초)이 먼저 뜬 뒤 사라지게 더 길게 둔다
const SUBAGENT_DONE_HIDE_MS = 3 * 60 * 1000;
// 재시작 횟수가 이 이상 누적되면 재시작 루프 의심
const SUBAGENT_LOOP_RESTARTS = 3;
// 같은 서브 에이전트 경고로 알림을 반복 보내지 않는 최소 간격
const SUBAGENT_ALERT_COOLDOWN_MS = 10 * 60 * 1000;
const SUBAGENT_TICK_MS = 5000;

function formatSubagentAge(ms) {
  const sec = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
  if (sec < 60) return sec + 's';
  const min = Math.floor(sec / 60);
  if (min < 60) return min + 'm';
  const hr = Math.floor(min / 60);
  const rem = min % 60;
  return rem ? `${hr}h${rem}m` : `${hr}h`;
}

// 완료 후 오래된 항목인가. 상태 파일은 지우지 않으므로 같은 에이전트가 재개되면 다시 표시된다.
function isExpiredSubagent(sub, now) {
  return sub.state === 'done' && Number(sub.updatedAt) > 0 && now - sub.updatedAt >= SUBAGENT_DONE_HIDE_MS;
}

// 개별 서브 에이전트 상태 분류.
// mainStatus: 부모 터미널 세션의 현재 상태 ('idle' | 'running' | 'waiting' | 'done' | 'exited')
// mainLastChangeAt: 부모 세션의 마지막 상태 변화 시각(ms, 없으면 0)
function classifySubagent(sub, mainStatus, mainLastChangeAt, now) {
  const state = (sub && sub.state) || 'running';
  const tsNow = typeof now === 'number' ? now : Date.now();
  const startedAt = Number(sub && sub.startedAt) || 0;
  const updatedAt = Number(sub && sub.updatedAt) || startedAt;
  const restarts = Math.max(0, Number(sub && sub.restarts) || 0);
  const elapsedMs = startedAt > 0 ? Math.max(0, tsNow - startedAt) : 0;
  const sinceUpdateMs = updatedAt > 0 ? Math.max(0, tsNow - updatedAt) : 0;

  let attention = null; // 'waiting' | 'stalled' | 'hung' | 'loop' | 'error' | null
  if (state === 'waiting') {
    attention = 'waiting';
  } else if (state === 'error') {
    attention = 'error';
  } else if (state === 'running') {
    if (updatedAt > 0 && sinceUpdateMs >= SUBAGENT_HUNG_MS) attention = 'hung';
    else if (restarts >= SUBAGENT_LOOP_RESTARTS) attention = 'loop';
  } else if (state === 'done' || state === 'idle') {
    const mainIdle = mainStatus === 'idle' || mainStatus === 'done';
    // 메인이 서브가 끝난 뒤에 턴을 마쳤다면 보고를 받고 끝낸 것이라 방치가 아니다
    const unread = updatedAt + SUBAGENT_MAIN_LAG_MS >= (Number(mainLastChangeAt) || 0);
    if (mainIdle && unread && updatedAt > 0 && Math.max(0, tsNow - updatedAt) >= SUBAGENT_STALLED_MS) {
      attention = 'stalled';
    } else if (state === 'idle' && restarts >= SUBAGENT_LOOP_RESTARTS) {
      attention = 'loop';
    }
  }
  return { state, attention, restarts, elapsedMs, sinceUpdateMs };
}

// 세션 하나에 속한 서브 에이전트 목록을 요약한다.
function summarizeSubagents(list, mainStatus, mainLastChangeAt, now) {
  const tsNow = typeof now === 'number' ? now : Date.now();
  const out = {
    total: 0,
    running: 0,
    idle: 0,
    waiting: 0,
    done: 0,
    error: 0,
    stalled: 0,
    hung: 0,
    loop: 0,
    attentionCount: 0,
    items: [],
  };
  for (const sub of list || []) {
    const info = classifySubagent(sub, mainStatus, mainLastChangeAt, tsNow);
    out.total++;
    if (info.state === 'running') out.running++;
    else if (info.state === 'idle') out.idle++;
    else if (info.state === 'waiting') out.waiting++;
    else if (info.state === 'done') out.done++;
    else if (info.state === 'error') out.error++;
    if (info.attention === 'stalled') out.stalled++;
    if (info.attention === 'hung') out.hung++;
    if (info.attention === 'loop') out.loop++;
    if (info.attention) out.attentionCount++;
    out.items.push({ sub, info });
  }
  return out;
}

// 메인 에이전트에 보낼 깨우기 프롬프트 생성 — 완료·유휴·방치·무응답 항목만 추려 간결하게 알린다.
function buildSubagentWakeupPrompt(summaryItems, labelFn) {
  const stateWord = (st, att) => {
    if (typeof labelFn === 'function') return labelFn(st, att);
    if (att === 'stalled') return st === 'done' ? '완료(방치)' : '유휴(방치)';
    if (att === 'hung') return '무응답';
    if (att === 'loop') return '재시작 반복';
    return { done: '완료', idle: '유휴', error: '오류', waiting: '허가 대기', running: '진행중' }[st] || st;
  };
  const targets = (summaryItems || []).filter(({ info }) =>
    info.attention === 'stalled'
    || info.attention === 'hung'
    || info.attention === 'loop'
    || info.state === 'done'
    || info.state === 'idle'
    || info.state === 'error'
  );
  if (!targets.length) return '';
  const names = targets.slice(0, 6).map(({ sub, info }) => {
    const label = (sub && (sub.name || sub.id)) || 'subagent';
    return `${label}(${stateWord(info.state, info.attention)})`;
  });
  const suffix = targets.length > 6 ? ` +${targets.length - 6}` : '';
  return `백그라운드 서브 에이전트 상태를 확인하고 남은 작업을 이어서 진행해 주세요: ${names.join(', ')}${suffix}`;
}

function subagentStateLabel(state, attention) {
  if (attention === 'stalled') return tr('방치');
  if (attention === 'hung') return tr('무응답');
  if (attention === 'loop') return tr('재시작 반복');
  return {
    running: tr('진행중'),
    idle: tr('유휴'),
    waiting: tr('허가 대기'),
    done: tr('완료'),
    error: tr('오류'),
  }[state] || state;
}

// ── 앱 UI 연동 (브라우저 환경에서만 실행) ──
if (typeof App !== 'undefined') {
  Object.assign(App, {
    // 사이드바는 터미널 상단에 상세가 보이므로 기본 접힘, 배지 클릭 시 펼친다
    _sidebarSubagentsExpanded: new Set(),
    // 터미널 패널 상단 목록은 기본 펼침(6개면 6줄 즉시 표시), 헤더의 [접기]로 세션별 접기 가능
    _paneSubagentsCollapsed: new Set(),
    _paneSubHeightSigs: [], // 패널별 레이아웃 서명 — 높이가 실제로 바뀔 때만 xterm fit 호출
    _subagentNotified: new Map(), // `${sid}:${subId}:${attention}` → 마지막 알림 시각
    _subagentTimer: null,

    subagentsFor(sessionId, now) {
      const list = (App.state.subagents && App.state.subagents[sessionId]) || [];
      const tsNow = typeof now === 'number' ? now : Date.now();
      return list.filter((sub) => !isExpiredSubagent(sub, tsNow));
    },

    subagentSummaryFor(session, now) {
      if (!session) return summarizeSubagents([], 'idle', 0, now);
      const list = App.subagentsFor(session.id, now);
      const lastChange = App._lastChangeAt ? (App._lastChangeAt.get(session.id) || 0) : 0;
      return summarizeSubagents(list, session.status, lastChange, now);
    },

    setSubagents(map) {
      App.state.subagents = map && typeof map === 'object' ? map : {};
      // 사라진 항목의 알림 기록 정리
      const aliveKeys = new Set();
      for (const [sid, list] of Object.entries(App.state.subagents)) {
        for (const sub of list || []) aliveKeys.add(`${sid}:${sub.id}`);
      }
      for (const key of [...App._subagentNotified.keys()]) {
        const prefix = key.slice(0, key.lastIndexOf(':'));
        if (!aliveKeys.has(prefix)) App._subagentNotified.delete(key);
      }
      App.syncSubagentTimer();
      App.checkSubagentAlerts();
      App.refreshSubagentsUI();
    },

    // 서브 에이전트가 하나라도 있을 때만 5초 주기로 방치/경과시간을 재평가한다
    syncSubagentTimer() {
      const hasAny = Object.values(App.state.subagents || {}).some((l) => l && l.length > 0);
      if (hasAny && !App._subagentTimer) {
        App._subagentTimer = setInterval(() => {
          App.checkSubagentAlerts();
          if (document.visibilityState === 'visible') App.refreshSubagentsUI();
        }, SUBAGENT_TICK_MS);
      } else if (!hasAny && App._subagentTimer) {
        clearInterval(App._subagentTimer);
        App._subagentTimer = null;
      }
    },

    // 방치(stalled)·무응답(hung)·재시작 반복(loop) 새로 감지 시 데스크톱 알림
    checkSubagentAlerts(now) {
      const tsNow = typeof now === 'number' ? now : Date.now();
      const allowNotify = App.state.settings.notifyOnWaiting || App.state.settings.notifyOnDone;
      if (!allowNotify) return;
      for (const s of App.state.sessions) {
        const list = App.subagentsFor(s.id, tsNow);
        if (!list.length) continue;
        const summary = App.subagentSummaryFor(s, tsNow);
        const watching = s.id === App.state.activeId && document.hasFocus();
        if (watching) continue;
        for (const { sub, info } of summary.items) {
          if (info.attention !== 'stalled' && info.attention !== 'hung' && info.attention !== 'loop') continue;
          const key = `${s.id}:${sub.id}:${info.attention}`;
          const last = App._subagentNotified.get(key) || 0;
          if (tsNow - last < SUBAGENT_ALERT_COOLDOWN_MS) continue;
          App._subagentNotified.set(key, tsNow);
          const title = info.attention === 'stalled'
            ? tr('서브 에이전트 방치 — {label}', { label: App.sessionLabel(s) })
            : info.attention === 'loop'
              ? tr('서브 에이전트 재시작 반복 — {label}', { label: App.sessionLabel(s) })
              : tr('서브 에이전트 무응답 — {label}', { label: App.sessionLabel(s) });
          const body = info.attention === 'stalled'
            ? tr('{name} 이(가) 끝났거나 유휴 상태인데 메인 세션이 멈춰 있습니다.', { name: sub.name || sub.id })
            : info.attention === 'loop'
              ? tr('{name} 이(가) {n}회 재시작되었습니다.', { name: sub.name || sub.id, n: info.restarts })
              : tr('{name} 이(가) 오래 갱신되지 않고 있습니다.', { name: sub.name || sub.id });
          void ta.notify(title, body, s.id).catch((e) => console.warn('서브 에이전트 알림 실패:', e));
        }
      }
    },

    toggleSubagentsFold(sessionId) {
      if (App._sidebarSubagentsExpanded.has(sessionId)) App._sidebarSubagentsExpanded.delete(sessionId);
      else App._sidebarSubagentsExpanded.add(sessionId);
      renderSidebar();
    },

    togglePaneSubagentsFold(sessionId) {
      if (App._paneSubagentsCollapsed.has(sessionId)) App._paneSubagentsCollapsed.delete(sessionId);
      else App._paneSubagentsCollapsed.add(sessionId);
      App.renderPaneSubagents();
    },

    // 사용자가 명시적으로 눌렀을 때만 메인 세션에 확인 프롬프트를 보낸다
    wakeupSessionSubagents(sessionId) {
      const s = App.state.sessions.find((x) => x.id === sessionId);
      if (!s) return;
      if (s.status !== 'idle' && s.status !== 'done') {
        App.showToast(tr('메인 세션이 이미 실행 중이거나 허가 대기 중입니다'), 3000);
        return;
      }
      const summary = App.subagentSummaryFor(s);
      const prompt = buildSubagentWakeupPrompt(summary.items);
      if (!prompt) return;
      App.activateSession(sessionId, { toBottom: true });
      App.deliverDraft(sessionId, prompt);
      App.showToast(tr('메인 세션에 서브 에이전트 확인 프롬프트를 보냈습니다'), 3000);
    },

    async clearSessionSubagents(sessionId, doneOnly) {
      try {
        await ta.clearSubagents(sessionId, !!doneOnly);
      } catch (e) {
        App.showToast(tr('서브 에이전트 목록을 정리하지 못했습니다: {e}', { e }), 3500);
      }
    },

    async removeSessionSubagent(sessionId, subagentId) {
      try {
        await ta.removeSubagent(sessionId, subagentId);
      } catch (e) {
        App.showToast(tr('서브 에이전트 항목을 제거하지 못했습니다: {e}', { e }), 3500);
      }
    },

    // 터미널 패널 상단 서브 에이전트 보드 — 하나의 에이전트가 정확히 한 줄을 차지한다.
    // 단일 화면·분할 화면(최대 6패널) 각각 배정된 세션의 서브 에이전트를 독립 표시한다.
    renderPaneSubagents() {
      if (typeof TerminalView === 'undefined' || !TerminalView.paneSubagents || !TerminalView.paneSubagents.length) return;
      const count = typeof App.splitPaneCount === 'function' ? App.splitPaneCount() : 1;
      const now = Date.now();
      let heightChanged = false;

      for (let i = 0; i < TerminalView.paneSubagents.length; i++) {
        const pane = TerminalView.panes[i];
        const box = TerminalView.paneSubagents[i];
        if (!pane || !box) continue;

        const visible = i < count;
        const sid = visible && typeof App.paneSessionId === 'function' ? App.paneSessionId(i) : null;
        const sess = sid ? App.state.sessions.find((x) => x.id === sid) : null;
        const summary = sess ? App.subagentSummaryFor(sess, now) : null;

        if (!visible || !sess || !summary || !summary.total) {
          const prevSig = App._paneSubHeightSigs[i] || '';
          if (prevSig !== '') {
            App._paneSubHeightSigs[i] = '';
            heightChanged = true;
          }
          box.classList.add('hidden');
          box.textContent = '';
          pane.classList.remove('has-pane-subagents');
          continue;
        }

        const collapsed = App._paneSubagentsCollapsed.has(sess.id);
        const heightSig = `${sess.id}:${collapsed ? 0 : summary.total}`;
        if (App._paneSubHeightSigs[i] !== heightSig) {
          App._paneSubHeightSigs[i] = heightSig;
          heightChanged = true;
        }

        pane.classList.add('has-pane-subagents');
        box.classList.remove('hidden');
        box.textContent = '';

        // ── 1) 패널 상단 요약 헤더 ──
        const head = document.createElement('div');
        head.className = 'pane-sub-head';

        const title = document.createElement('span');
        title.className = 'pane-sub-title';
        title.textContent = tr('서브 에이전트 {n}', { n: summary.total });
        head.appendChild(title);

        const stats = document.createElement('span');
        stats.className = 'pane-sub-stats';
        const parts = [];
        if (summary.running) parts.push(tr('진행 {n}', { n: summary.running }));
        if (summary.idle) parts.push(tr('유휴 {n}', { n: summary.idle }));
        if (summary.done) parts.push(tr('완료 {n}', { n: summary.done }));
        if (summary.waiting) parts.push(tr('허가 대기 {n}', { n: summary.waiting }));
        if (summary.stalled) parts.push(tr('방치 {n}', { n: summary.stalled }));
        if (summary.hung) parts.push(tr('무응답 {n}', { n: summary.hung }));
        if (summary.loop) parts.push(tr('반복 {n}', { n: summary.loop }));
        const ctxStats = typeof App.contextStatsFor === 'function' ? App.contextStatsFor(sess.id) : null;
        if (ctxStats && ctxStats.subTotalAll > 0 && typeof formatTokens === 'function') {
          parts.push(tr('서브 누적 {tok}', { tok: formatTokens(ctxStats.subTotalAll) }));
        }
        stats.textContent = parts.join(' · ');
        head.appendChild(stats);

        const actions = document.createElement('span');
        actions.className = 'pane-sub-actions';
        const mainIdle = sess.status === 'idle' || sess.status === 'done';
        const hasWakeTarget = summary.stalled > 0 || summary.idle > 0 || summary.done > 0 || summary.hung > 0 || summary.loop > 0;
        if (mainIdle && hasWakeTarget) {
          const wake = document.createElement('button');
          wake.type = 'button';
          wake.className = 'subagent-act-btn' + (summary.stalled > 0 || summary.hung > 0 || summary.loop > 0 ? ' warn' : '');
          wake.textContent = tr('↻ 메인 깨우기');
          wake.title = tr('메인 에이전트에 서브 에이전트 상태를 확인하라는 프롬프트를 보냅니다');
          wake.onclick = (e) => {
            e.stopPropagation();
            App.wakeupSessionSubagents(sess.id);
          };
          actions.appendChild(wake);
        }
        if (summary.done > 0) {
          const clr = document.createElement('button');
          clr.type = 'button';
          clr.className = 'subagent-act-btn';
          clr.textContent = tr('완료 정리');
          clr.title = tr('완료된 서브 에이전트 항목만 목록에서 지웁니다');
          clr.onclick = (e) => {
            e.stopPropagation();
            void App.clearSessionSubagents(sess.id, true);
          };
          actions.appendChild(clr);
        }
        const fold = document.createElement('button');
        fold.type = 'button';
        fold.className = 'subagent-act-btn';
        fold.textContent = collapsed ? tr('펼치기') : tr('접기');
        fold.title = collapsed ? tr('서브 에이전트 목록 펼치기') : tr('서브 에이전트 목록 접기');
        fold.onclick = (e) => {
          e.stopPropagation();
          App.togglePaneSubagentsFold(sess.id);
        };
        actions.appendChild(fold);
        head.appendChild(actions);
        box.appendChild(head);

        // ── 2) 에이전트 1개 = 1줄 목록 ──
        if (!collapsed) {
          const rows = document.createElement('div');
          rows.className = 'pane-sub-rows';
          for (const { sub, info } of summary.items) {
            const row = document.createElement('div');
            const cls = info.attention ? `att-${info.attention}` : `st-${info.state}`;
            row.className = 'pane-sub-row ' + cls;

            // 서브 에이전트별 컨텍스트·캐시·모델·작업 (로그/DB 매칭이 있을 때만)
            const subCtx = typeof App.subagentContextFor === 'function' ? App.subagentContextFor(sess.id, sub.id) : null;
            const modelLabel = subCtx ? subCtx.modelLabel : null;
            const task = subCtx ? subCtx.task : null;
            // 한 줄 요약: 맡은 작업 · 지금 쓰는 도구
            const activity = [task, sub.detail].filter(Boolean).join(' · ');

            const tipParts = [sub.name || sub.id];
            if (sub.role && sub.role !== sub.name) tipParts.push(sub.role);
            if (modelLabel) tipParts.push(modelLabel);
            if (info.restarts > 0) tipParts.push(tr('재시작 {n}회', { n: info.restarts }));
            if (activity) tipParts.push(activity);
            if (sub.source) tipParts.push(`[${sub.source}]`);
            if (info.sinceUpdateMs > 0) tipParts.push(tr('갱신 {t} 전', { t: formatSubagentAge(info.sinceUpdateMs) }));
            row.title = tipParts.join(' · ');

            const dot = document.createElement('span');
            dot.className = 'subagent-dot ' + cls;
            row.appendChild(dot);

            const name = document.createElement('span');
            name.className = 'pane-sub-name';
            name.textContent = sub.name || sub.id;
            row.appendChild(name);

            if (sub.role && sub.role !== sub.name) {
              const role = document.createElement('span');
              role.className = 'pane-sub-role';
              role.textContent = sub.role;
              row.appendChild(role);
            }

            if (modelLabel) {
              const mdl = document.createElement('span');
              mdl.className = 'pane-sub-model';
              mdl.textContent = modelLabel;
              mdl.title = subCtx.model || modelLabel;
              row.appendChild(mdl);
            }

            if (info.restarts > 0) {
              const rs = document.createElement('span');
              rs.className = 'pane-sub-restarts' + (info.restarts >= SUBAGENT_LOOP_RESTARTS ? ' warn' : '');
              rs.textContent = `↻${info.restarts}`;
              rs.title = tr('재시작 {n}회', { n: info.restarts });
              row.appendChild(rs);
            }

            const detail = document.createElement('span');
            detail.className = 'pane-sub-detail';
            detail.textContent = activity;
            // 말줄임으로 잘려도 호버로 전체 작업 설명·도구를 볼 수 있게 한다
            if (activity) detail.title = activity;
            row.appendChild(detail);

            if (subCtx && subCtx.current > 0 && typeof formatTokens === 'function') {
              const ctxChip = document.createElement('span');
              const high = (subCtx.pct !== null && subCtx.pct >= 75) || (subCtx.pct === null && subCtx.current >= 200_000);
              ctxChip.className = 'pane-sub-ctx' + (high ? ' warn' : '');
              ctxChip.textContent = subCtx.pct !== null
                ? `${formatTokens(subCtx.current)} (${subCtx.pct}%)`
                : formatTokens(subCtx.current);
              const cTips = [
                subCtx.window
                  ? tr('컨텍스트 {cur} / {win} ({pct}%)', { cur: formatTokens(subCtx.current), win: formatTokens(subCtx.window), pct: subCtx.pct })
                  : tr('컨텍스트 {cur}', { cur: formatTokens(subCtx.current) }),
                tr('누적 {tok}', { tok: formatTokens(subCtx.totalAll) }),
              ];
              if (subCtx.cacheHitPct !== null) cTips.push(tr('캐시 {pct}%', { pct: subCtx.cacheHitPct }));
              if (subCtx.calls > 0) cTips.push(tr('호출 {n}회', { n: subCtx.calls }));
              ctxChip.title = cTips.join(' · ');
              row.appendChild(ctxChip);
            }

            const age = document.createElement('span');
            age.className = 'pane-sub-age';
            age.textContent = formatSubagentAge(info.state === 'running' ? info.elapsedMs : info.sinceUpdateMs);
            row.appendChild(age);

            const tag = document.createElement('span');
            tag.className = 'subagent-tag ' + cls;
            tag.textContent = subagentStateLabel(info.state, info.attention);
            row.appendChild(tag);

            const rm = document.createElement('button');
            rm.type = 'button';
            rm.className = 'subagent-rm';
            rm.textContent = '✕';
            rm.title = tr('이 서브 에이전트 항목 숨기기');
            rm.onclick = (e) => {
              e.stopPropagation();
              void App.removeSessionSubagent(sess.id, sub.id);
            };
            row.appendChild(rm);

            rows.appendChild(row);
          }
          box.appendChild(rows);
        }
      }

      if (heightChanged && typeof TerminalView.fitActive === 'function') {
        requestAnimationFrame(() => TerminalView.fitActive());
      }
    },

    // 상단바 서브 에이전트 집계 표시기
    renderSubagentIndicator() {
      const el = document.getElementById('subagent-indicator');
      if (!el) return;
      const now = Date.now();
      let total = 0;
      let attention = 0;
      let running = 0;
      const targets = [];
      for (const s of App.state.sessions) {
        const sum = App.subagentSummaryFor(s, now);
        if (!sum.total) continue;
        total += sum.total;
        attention += sum.attentionCount;
        running += sum.running;
        targets.push({ session: s, sum });
      }
      el.classList.toggle('hidden', !total);
      if (!total) return;
      el.classList.toggle('warn', attention > 0);
      if (attention > 0) {
        el.textContent = tr('서브 주의 {n}', { n: attention });
        el.title = tr('방치·무응답·허가 대기 중인 서브 에이전트가 있습니다 — 클릭해 해당 세션으로 이동');
      } else {
        el.textContent = tr('서브 {n}', { n: total });
        el.title = tr('실행 중인 서브 에이전트 {running}/{total} — 클릭해 해당 세션으로 이동', { running, total });
      }
      el.onclick = () => {
        const priority = targets.filter((t) => t.sum.attentionCount > 0);
        const pool = priority.length ? priority : targets;
        if (!pool.length) return;
        const idx = pool.findIndex((t) => t.session.id === App.state.activeId);
        const pick = pool[(idx + 1) % pool.length].session;
        App.activateSession(pick.id, { toBottom: true });
      };
    },

    refreshSubagentsUI() {
      App.renderSubagentIndicator();
      App.renderPaneSubagents();
      renderSidebar();
      if (App._dashOpen) App.refreshDashboard();
    },
  });
}
