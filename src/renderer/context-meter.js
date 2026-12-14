// 세션 컨텍스트·토큰 효율 미터 — 메인 에이전트와 서브 에이전트의 창 점유율·캐시 적중률·누적 소비를 시각화한다.
// 순수 계산 함수(formatTokens · formatTokenDelta · analyzeContextEfficiency)는
// 브라우저 전역 없이 독립 실행 가능해 단위 테스트(scripts/test/context-meter.test.js)가 직접 검증한다.

const CTX_METER_POLL_MS = 5000;        // 실행 중 세션 폴링 주기
const CTX_METER_IDLE_TTL_MS = 12000;   // 유휴/완료 세션 재조회 최소 간격
const CTX_METER_DELTA_SPIKE = 35000;   // 직전 턴 대비 급증 강조 기준

function formatTokens(n) {
  const v = Math.max(0, Number(n) || 0);
  if (v >= 1_000_000) {
    const m = v / 1_000_000;
    return (m >= 10 ? m.toFixed(1) : m.toFixed(2)).replace(/\.0+$/, '').replace(/(\.\d)0$/, '$1') + 'M';
  }
  if (v >= 10_000) return Math.round(v / 1000) + 'K';
  if (v >= 1000) return (v / 1000).toFixed(1).replace(/\.0$/, '') + 'K';
  return String(Math.round(v));
}

function formatTokenDelta(delta) {
  if (typeof delta !== 'number' || !Number.isFinite(delta) || delta === 0) return '';
  const sign = delta > 0 ? '+' : '-';
  return sign + formatTokens(Math.abs(delta));
}

function agentDisplayName(agent) {
  return {
    claude: 'Claude',
    codex: 'Codex',
    antigravity: 'AGY',
    gemini: 'Gemini',
    opencode: 'opencode',
  }[agent] || (agent || '');
}

// 모델 ID → 상단 헤더 칩 표시용 간결한 모델명 (모델명을 알 수 없으면 에이전트명으로 폴백)
// 예: "claude-fable-6-2" → "Fable 6.2", "claude-opus-4-6[1m]" → "Opus 4.6 (1M)",
//     "anthropic/claude-sonnet-4-6-20260501" → "Sonnet 4.6", "gpt-5.4" → "gpt-5.4",
//     "agy-1532" (내부 숫자 ID) → "AGY"
function formatModelDisplayName(model, agent) {
  const fallback = agentDisplayName(agent);
  const raw = String(model || '').trim();
  if (!raw) return fallback;
  // Antigravity protobuf 의 불투명 숫자 enum ID(예: agy-1532)는 사람이 읽을 수 없으므로 폴백
  if (/^agy-\d+$/i.test(raw)) return fallback;

  // opencode 의 `provider/model` 형태면 모델명 부분만 취한다
  const slash = raw.lastIndexOf('/');
  const leaf = slash >= 0 && slash < raw.length - 1 ? raw.slice(slash + 1) : raw;

  const has1m = /\[1m\]/i.test(leaf);
  const core = leaf.replace(/\[1m\]/gi, '');
  const cm = /^claude-(fable|opus|sonnet|haiku|mythos)(?:[-_](.+))?$/i.exec(core);
  if (cm) {
    const fam = cm[1].charAt(0).toUpperCase() + cm[1].slice(1).toLowerCase();
    const rest = cm[2] || '';
    const nums = [];
    for (const tok of rest.split(/[-_]/).filter(Boolean)) {
      if (/^\d{8,}$/.test(tok)) break; // YYYYMMDD 스냅샷 날짜 꼬리 제외
      if (/^\d+\.\d+$/.test(tok)) {
        nums.push(...tok.split('.'));
        break;
      }
      if (/^\d{1,2}$/.test(tok)) {
        nums.push(tok);
        if (nums.length >= 2) break;
      } else {
        break;
      }
    }
    const ver = nums.length ? ' ' + nums.slice(0, 2).join('.') : '';
    return `${fam}${ver}${has1m ? ' (1M)' : ''}`;
  }
  return leaf;
}

// Claude Code 0턴 화면(배너·상태줄)에서 실제 실행 중인 모델+버전을 보조 감지한다 (순수 함수)
// 예: "Fable 6.2 · Claude Max" → "Fable 6.2", "Opus 5.5 (1M context) · API" → "Opus 5.5 (1M)"
function parseClaudeScreenModel(lines) {
  if (!Array.isArray(lines) || !lines.length) return null;
  const cap = (f) => f.charAt(0).toUpperCase() + f.slice(1).toLowerCase();
  const idRe = /\bclaude-(fable|opus|sonnet|haiku|mythos)-(\d+(?:[-.]\d+)?)(\[1m\])?/i;
  const nameRe = /\b(Fable|Opus|Sonnet|Haiku|Mythos)\s+(\d+(?:\.\d+)?)(?:\s*(?:\(|with\s+)?(1M)(?:\s+context)?\)?)?/i;
  const ctxHintRe = /(claude|max|pro|team|enterprise|api|context|model|set model|·|│|╭|╰|─)/i;

  for (let i = lines.length - 1; i >= 0; i--) {
    const raw = String(lines[i] || '').trim();
    if (!raw) continue;
    const mId = idRe.exec(raw);
    if (mId) {
      const fam = cap(mId[1]);
      const verParts = mId[2].replace(/\./g, '-').split('-').filter((p) => p.length < 8);
      const ver = verParts.slice(0, 2).join('.');
      const has1m = !!mId[3] || /\b1m(?:\s+context)?\b/i.test(raw);
      return `${fam}${ver ? ' ' + ver : ''}${has1m ? ' (1M)' : ''}`;
    }
    const mName = nameRe.exec(raw);
    if (mName && (ctxHintRe.test(raw) || raw.length <= 42)) {
      const fam = cap(mName[1]);
      const ver = mName[2];
      const has1m = !!mName[3] || /\b1m(?:\s+context)?\b/i.test(raw);
      return `${fam} ${ver}${has1m ? ' (1M)' : ''}`;
    }
  }
  return null;
}

// Claude 의 모델 문자열이 비어 있거나 버전 없는 별칭(default/fable/opus/sonnet/haiku)인지 판별
function isUnversionedClaudeModel(model) {
  const m = String(model || '').trim().toLowerCase().replace(/\[1m\]/g, '');
  return !m || ['default', 'best', 'fable', 'opus', 'sonnet', 'haiku', 'opusplan'].includes(m);
}

// 에이전트별 컨텍스트 초기화·압축 명령 (안내·복사용이며 자동 전송하지 않는다)
function agentContextCommands(agent) {
  switch (agent) {
    case 'claude': return { reset: '/clear', compact: '/compact' };
    case 'codex': return { reset: '/new', compact: '/compact' };
    case 'antigravity': return { reset: '/new', compact: '/compact' };
    case 'gemini': return { reset: '/clear', compact: '/compress' };
    case 'opencode': return { reset: '/new', compact: '/compact' };
    default: return { reset: '/clear', compact: '/compact' };
  }
}

// 현재 효율 지표에 맞춰 유저가 바로 취할 수 있는 행동 지침·짧은 힌트·복사 명령 생성 (순수 함수)
function buildContextGuidance(s) {
  const cmds = agentContextCommands(s.agent);
  const tips = []; // [{ key, params }]
  const commands = []; // ['/clear', '/compact']
  let shortHintKey = '';
  let shortHintParams = {};

  const pushCmd = (c) => {
    if (c && !commands.includes(c)) commands.push(c);
  };
  const pushTip = (key, params) => {
    if (tips.length < 3 && !tips.some((x) => x.key === key)) {
      tips.push({ key, params: params || {} });
    }
  };

  const isFull = (s.mainPct !== null && s.mainPct >= 80) || (s.mainPct === null && s.mainCurrent >= 220_000);
  const isHighCalls = s.mainPct !== null && s.mainPct >= 65 && s.mainCalls >= 8;
  const isLowCache = s.mainCacheHitPct !== null && s.mainCacheHitPct < 65 && s.mainCalls >= 3;
  const isHeavySub = s.subCount > 0 && s.subSharePct >= 60 && s.subTotalAll >= 40_000;
  const isSpike = s.mainDelta !== null && s.mainDelta >= CTX_METER_DELTA_SPIKE;
  const isCompacted = s.mainDelta !== null && s.mainDelta <= -30_000;
  const isMid = s.mainPct !== null && s.mainPct >= 60;

  if (isFull) {
    shortHintKey = '→ {cmd} 권장';
    shortHintParams = { cmd: cmds.reset };
    pushTip('주제가 바뀌었다면 {reset} 으로 새 대화를 시작하세요', { reset: cmds.reset });
    pushTip('같은 작업을 이어간다면 {compact} 로 이전 맥락을 요약해 줄이세요', { compact: cmds.compact });
    pushCmd(cmds.reset);
    pushCmd(cmds.compact);
  } else if (isHighCalls) {
    shortHintKey = '→ {cmd} 권장';
    shortHintParams = { cmd: cmds.compact };
    pushTip('{compact} 로 누적 맥락을 압축하면 매 턴 재전송 토큰이 크게 줄어듭니다', { compact: cmds.compact });
    pushTip('독립된 하위 작업은 새 세션으로 분리해 진행하세요');
    pushCmd(cmds.compact);
    pushCmd(cmds.reset);
  } else if (isLowCache) {
    shortHintKey = '→ 묶어 요청';
    pushTip('프롬프트 캐시 유효 시간(약 5분) 안에 연속으로 지시하면 재사용률이 올라갑니다');
    pushTip('작업을 잘게 나눠 여러 턴으로 묻기보다 요구사항을 한 번에 묶어 요청하세요');
  } else if (isHeavySub) {
    shortHintKey = '→ 서브 범위 축소';
    pushTip('서브 에이전트에 탐색할 폴더·파일 범위를 좁혀 지정하고 불필요한 병렬 실행을 줄이세요');
    pushTip('완료된 서브 작업은 정리하고 핵심 요약만 메인에 전달되도록 유도하세요');
  } else if (isSpike) {
    shortHintKey = '→ 입력 축소';
    pushTip('긴 로그·대용량 파일 전체 대신 필요한 줄 범위나 핵심 요약만 읽도록 지시하세요');
    pushTip('방금 쌓인 출력이 다음 단계에 필요 없다면 {compact} 나 {reset} 을 고려하세요', { compact: cmds.compact, reset: cmds.reset });
    pushCmd(cmds.compact);
    pushCmd(cmds.reset);
  } else if (isMid) {
    shortHintKey = '→ 마무리 후 {cmd}';
    shortHintParams = { cmd: cmds.reset };
    pushTip('현재 작업 단위가 끝나면 다음 주제는 {reset} 으로 새로 여는 편이 효율적입니다', { reset: cmds.reset });
    pushCmd(cmds.reset);
  } else if (isCompacted) {
    pushTip('컨텍스트가 줄어들어 효율이 회복되었습니다 — 가벼워진 상태로 이어서 작업하세요');
  } else if (s.mainCacheHitPct !== null && s.mainCacheHitPct >= 85) {
    pushTip('지금처럼 같은 주제 안에서 연속 작업하면 높은 캐시 재사용률을 유지할 수 있습니다');
  } else {
    pushTip('주제가 바뀔 때 {reset} 으로 분리하면 컨텍스트와 한도를 아낄 수 있습니다', { reset: cmds.reset });
    pushCmd(cmds.reset);
  }

  // 복합 상황 보강: 창 경고가 메인 원인이더라도 캐시 저하·서브 과소비가 겹치면 보조 지침 1개 추가
  if ((isFull || isHighCalls) && isHeavySub) {
    pushTip('서브 에이전트에 탐색할 폴더·파일 범위를 좁혀 지정하고 불필요한 병렬 실행을 줄이세요');
  } else if ((isFull || isHighCalls) && isLowCache) {
    pushTip('프롬프트 캐시 유효 시간(약 5분) 안에 연속으로 지시하면 재사용률이 올라갑니다');
  }

  return {
    shortHintKey,
    shortHintParams,
    tips,
    commands,
  };
}

function metricsTotalInput(m) {
  if (!m) return 0;
  return (Number(m.inputTokens) || 0)
    + (Number(m.cacheCreateTokens) || 0)
    + (Number(m.cacheReadTokens) || 0);
}

function metricsTotalAll(m) {
  if (!m) return 0;
  return metricsTotalInput(m) + (Number(m.outputTokens) || 0);
}

function metricsFreshInput(m) {
  if (!m) return 0;
  return (Number(m.inputTokens) || 0) + (Number(m.cacheCreateTokens) || 0);
}

function metricsCacheHitPct(m) {
  const tot = metricsTotalInput(m);
  if (tot <= 0) return null;
  return Math.round(((Number(m.cacheReadTokens) || 0) / tot) * 100);
}

// 캐시 읽기를 신규 입력의 10% 비중으로 환산한 실효 입력 근사치
function metricsEffectiveInput(m) {
  if (!m) return 0;
  const fresh = metricsFreshInput(m);
  const cached = Number(m.cacheReadTokens) || 0;
  return fresh + Math.round(cached * 0.1);
}

// 컨텍스트 사용량 객체 → UI 표시 및 효율 진단 요약 (순수 함수)
function analyzeContextEfficiency(usage) {
  if (!usage) return null;
  const main = usage.main || {
    current: Number(usage.tokens) || 0,
    delta: null,
    peak: Number(usage.tokens) || 0,
    inputTokens: Number(usage.tokens) || 0,
    cacheCreateTokens: 0,
    cacheReadTokens: 0,
    outputTokens: 0,
    calls: Number(usage.tokens) > 0 ? 1 : 0,
  };
  const windowSize = Number(usage.window) > 0 ? Number(usage.window) : null;
  const mainCurrent = Number(main.current) || 0;
  const mainPct = windowSize ? Math.min(100, Math.round((mainCurrent / windowSize) * 100)) : null;
  const mainTotalInput = metricsTotalInput(main);
  const mainFreshInput = metricsFreshInput(main);
  const mainCacheRead = Number(main.cacheReadTokens) || 0;
  const mainOutput = Number(main.outputTokens) || 0;
  const mainTotalAll = mainTotalInput + mainOutput;
  const mainEffectiveInput = metricsEffectiveInput(main);
  const mainCacheHitPct = metricsCacheHitPct(main);
  const mainCalls = Number(main.calls) || 0;
  const mainDelta = typeof main.delta === 'number' && Number.isFinite(main.delta) ? main.delta : null;

  const rawSubs = Array.isArray(usage.subagents) ? usage.subagents : [];
  const subagents = rawSubs.map((s) => {
    const sm = s.metrics || {};
    const sw = Number(s.window) > 0 ? Number(s.window) : null;
    const sc = Number(sm.current) || 0;
    const tot = metricsTotalAll(sm);
    return {
      id: s.id,
      name: s.name || s.id,
      role: s.role || null,
      model: s.model || null,
      // 모델을 알 수 없으면 에이전트명 폴백 대신 null — 칩을 아예 숨긴다
      modelLabel: s.model && formatModelDisplayName(s.model, usage.agent) !== agentDisplayName(usage.agent)
        ? formatModelDisplayName(s.model, usage.agent)
        : null,
      task: s.task || null,
      status: s.status || null,
      window: sw,
      current: sc,
      peak: Number(sm.peak) || sc,
      pct: sw ? Math.min(100, Math.round((sc / sw) * 100)) : null,
      cacheHitPct: metricsCacheHitPct(sm),
      totalInput: metricsTotalInput(sm),
      freshInput: metricsFreshInput(sm),
      cacheRead: Number(sm.cacheReadTokens) || 0,
      output: Number(sm.outputTokens) || 0,
      totalAll: tot,
      effectiveInput: metricsEffectiveInput(sm),
      calls: Number(sm.calls) || 0,
      delta: typeof sm.delta === 'number' && Number.isFinite(sm.delta) ? sm.delta : null,
      updatedAtMs: s.updatedAtMs || null,
    };
  });

  const subTotalAll = subagents.reduce((acc, x) => acc + x.totalAll, 0);
  const subTotalInput = subagents.reduce((acc, x) => acc + x.totalInput, 0);
  const subCacheRead = subagents.reduce((acc, x) => acc + x.cacheRead, 0);
  const subEffectiveInput = subagents.reduce((acc, x) => acc + x.effectiveInput, 0);
  const combinedTotalAll = mainTotalAll + subTotalAll;
  const combinedTotalInput = mainTotalInput + subTotalInput;
  const combinedCacheRead = mainCacheRead + subCacheRead;
  const combinedCacheHitPct = combinedTotalInput > 0
    ? Math.round((combinedCacheRead / combinedTotalInput) * 100)
    : mainCacheHitPct;
  const subSharePct = combinedTotalAll > 0 ? Math.round((subTotalAll / combinedTotalAll) * 100) : 0;
  const mainSharePct = combinedTotalAll > 0 ? 100 - subSharePct : 100;

  // 창 점유율·캐시율·서브 비중·급증 여부로 효율 등급과 한 줄 진단 결정
  let level = 'ok';
  let diagKey = '정상 — 현재 컨텍스트와 누적 소비를 모니터링 중입니다';
  let diagParams = {};

  if ((mainPct !== null && mainPct >= 80) || (mainPct === null && mainCurrent >= 220_000)) {
    level = 'danger';
    diagKey = '컨텍스트가 거의 가득 찼습니다 — 주제가 바뀌었다면 /clear 또는 /compact 를 권장합니다';
  } else if (mainPct !== null && mainPct >= 65 && mainCalls >= 8) {
    level = 'warn';
    diagKey = '컨텍스트가 큰 상태에서 호출이 누적 중입니다 — 매 턴 재전송량이 커집니다';
  } else if (mainCacheHitPct !== null && mainCacheHitPct < 65 && mainCalls >= 3) {
    level = 'warn';
    diagKey = '캐시 적중률이 낮습니다 ({pct}%) — 대기 시간 초과나 컨텍스트 변동으로 신규 토큰 소모가 큽니다';
    diagParams = { pct: mainCacheHitPct };
  } else if (subagents.length > 0 && subSharePct >= 60 && subTotalAll >= 40_000) {
    level = 'warn';
    diagKey = '서브 에이전트가 전체 토큰의 {pct}%를 사용 중입니다 — 위임 범위를 점검해 보세요';
    diagParams = { pct: subSharePct };
  } else if (mainDelta !== null && mainDelta >= CTX_METER_DELTA_SPIKE) {
    level = 'warn';
    diagKey = '직전 턴에서 컨텍스트가 +{delta} 급증했습니다 (큰 파일·명령 출력 포함)';
    diagParams = { delta: formatTokens(mainDelta) };
  } else if (mainPct !== null && mainPct >= 60) {
    level = 'warn';
    diagKey = '컨텍스트 사용량이 절반을 넘었습니다 — 작업 단위가 끝나면 새 대화를 고려하세요';
  } else if (mainCacheHitPct !== null && mainCacheHitPct >= 85 && (mainPct === null || mainPct < 60)) {
    level = 'ok';
    diagKey = '효율 양호 — 캐시 재사용({pct}%)이 잘 되고 컨텍스트 여유가 있습니다';
    diagParams = { pct: mainCacheHitPct };
  }

  const result = {
    agent: usage.agent,
    agentLabel: agentDisplayName(usage.agent),
    convId: usage.convId || '',
    model: usage.model || null,
    modelLabel: formatModelDisplayName(usage.model, usage.agent),
    window: windowSize,
    mainCurrent,
    mainPeak: Number(main.peak) || mainCurrent,
    mainPct,
    mainDelta,
    mainCalls,
    mainFreshInput,
    mainCacheRead,
    mainOutput,
    mainTotalInput,
    mainTotalAll,
    mainEffectiveInput,
    mainCacheHitPct,
    subagents,
    subCount: subagents.length,
    subTotalAll,
    subEffectiveInput,
    combinedTotalAll,
    combinedEffectiveInput: mainEffectiveInput + subEffectiveInput,
    combinedCacheHitPct,
    mainSharePct,
    subSharePct,
    level,
    diagKey,
    diagParams,
  };
  result.guidance = buildContextGuidance(result);
  return result;
}

// ── 앱 UI 연동 (브라우저 환경에서만 실행) ──
if (typeof App !== 'undefined') {
  Object.assign(App, {
    _ctxUsage: new Map(),      // sessionId → { usage, stats, fetchedAt, sig }
    _ctxInFlight: new Set(),   // 중복 조회 방지
    _ctxPollTimer: null,
    _ctxProbeTimers: new Map(),// sessionId → timeout id[] (에이전트 실행 직후 0턴 모델 빠른 감지)
    _ctxHeightSigs: [],        // 패널별 표시 여부 서명 — 높이가 바뀔 때만 xterm fit
    _ctxPopover: null,         // { paneIdx, sessionId, el, cleanup }

    contextUsageFor(sessionId) {
      const e = App._ctxUsage.get(sessionId);
      return e ? e.usage : null;
    },

    contextStatsFor(sessionId) {
      const e = App._ctxUsage.get(sessionId);
      return e ? e.stats : null;
    },

    subagentContextFor(sessionId, subagentId) {
      if (!subagentId) return null;
      const st = App.contextStatsFor(sessionId);
      if (!st || !st.subagents.length) return null;
      return st.subagents.find((x) => x.id === subagentId) || null;
    },

    setContextUsage(sessionId, usage) {
      const now = Date.now();
      const prev = App._ctxUsage.get(sessionId);
      const stats = usage ? analyzeContextEfficiency(usage) : null;
      const sig = stats
        ? JSON.stringify([
            stats.agent, stats.convId, stats.model || '', stats.mainCurrent, stats.window, stats.mainCalls,
            stats.mainCacheHitPct, stats.mainDelta, stats.subCount, stats.subTotalAll,
            stats.subagents.map((s) => [s.id, s.current, s.calls, s.status, s.model, s.task]),
          ])
        : '';
      App._ctxUsage.set(sessionId, { usage: usage || null, stats, fetchedAt: now, sig });
      const recheckZeroBanner = !!(stats && stats.agent === 'claude' && stats.mainCurrent === 0 && isUnversionedClaudeModel(stats.model));
      if (!prev || prev.sig !== sig || recheckZeroBanner) {
        App.renderPaneContexts();
        if (App.renderClaudeUsage) App.renderClaudeUsage();
        if (App.renderPaneSubagents) App.renderPaneSubagents();
        if (typeof renderSidebar === 'function') renderSidebar();
        if (App._dashOpen && App.refreshDashboard) App.refreshDashboard();
        // 열려 있는 팝오버가 이 세션 것이면 내용을 최신 수치로 갱신
        if (App._ctxPopover && App._ctxPopover.sessionId === sessionId) {
          App.updateContextPopoverBody(App._ctxPopover.el, sessionId);
        }
      }
    },

    async refreshSessionContext(sessionId, opts) {
      if (!sessionId || App._ctxInFlight.has(sessionId)) return null;
      const s = App.state.sessions.find((x) => x.id === sessionId);
      if (!s || s.status === 'exited') return null;
      const force = !!(opts && opts.force);
      const cached = App._ctxUsage.get(sessionId);
      const ttl = s.status === 'running' ? CTX_METER_POLL_MS - 500 : CTX_METER_IDLE_TTL_MS;
      if (!force && cached && Date.now() - cached.fetchedAt < ttl) {
        return cached.usage;
      }
      App._ctxInFlight.add(sessionId);
      let usage = null;
      try {
        usage = await ta.contextUsage(sessionId);
      } catch (_) {
        usage = null;
      } finally {
        App._ctxInFlight.delete(sessionId);
      }
      // 조회 도중 닫힌 세션은 버린다
      if (!App.state.sessions.some((x) => x.id === sessionId)) return null;
      App.setContextUsage(sessionId, usage);
      return usage;
    },

    refreshVisibleContexts(opts) {
      if (document.visibilityState !== 'visible') return;
      const ids = new Set();
      if (typeof App.splitPaneCount === 'function' && typeof App.paneSessionId === 'function') {
        const count = App.splitPaneCount();
        for (let i = 0; i < count; i++) {
          const sid = App.paneSessionId(i);
          if (sid) ids.add(sid);
        }
      } else if (App.state.activeId) {
        ids.add(App.state.activeId);
      }
      for (const sid of ids) void App.refreshSessionContext(sid, opts);
    },

    startContextPolling() {
      if (App._ctxPollTimer) return;
      App._ctxPollTimer = setInterval(() => {
        if (document.visibilityState === 'visible') App.refreshVisibleContexts();
      }, CTX_METER_POLL_MS);
      App.refreshVisibleContexts({ force: true });
    },

    // 프리셋·터미널에서 에이전트를 실행한 직후 5초 폴링을 기다리지 않고 상단 모델명을 빠르게 표시한다
    scheduleContextProbe(sessionId) {
      if (!sessionId) return;
      App._clearContextProbes(sessionId);
      const timers = [500, 1800, 4200].map((delay) =>
        setTimeout(() => {
          if (App.state.sessions.some((s) => s.id === sessionId)) {
            void App.refreshSessionContext(sessionId, { force: true });
          }
        }, delay)
      );
      App._ctxProbeTimers.set(sessionId, timers);
    },

    _clearContextProbes(sessionId) {
      const list = App._ctxProbeTimers.get(sessionId);
      if (list) {
        for (const t of list) clearTimeout(t);
        App._ctxProbeTimers.delete(sessionId);
      }
    },

    disposeContextMeter(sessionId) {
      App._clearContextProbes(sessionId);
      App._ctxUsage.delete(sessionId);
      App._ctxInFlight.delete(sessionId);
      if (App._ctxPopover && App._ctxPopover.sessionId === sessionId) {
        App.closeContextPopover();
      }
      App.renderPaneContexts();
    },

    // 터미널 패널 상단 컨텍스트·효율 스트립 — 에이전트 사용 중인 세션에만 1줄로 표시한다
    renderPaneContexts() {
      if (typeof TerminalView === 'undefined' || !TerminalView.paneContexts || !TerminalView.paneContexts.length) return;
      const count = typeof App.splitPaneCount === 'function' ? App.splitPaneCount() : 1;
      let heightChanged = false;

      for (let i = 0; i < TerminalView.paneContexts.length; i++) {
        const pane = TerminalView.panes[i];
        const bar = TerminalView.paneContexts[i];
        if (!pane || !bar) continue;

        const visible = i < count;
        const sid = visible && typeof App.paneSessionId === 'function' ? App.paneSessionId(i) : null;
        const stats = sid ? App.contextStatsFor(sid) : null;

        if (!visible || !sid || !stats) {
          const prevSig = App._ctxHeightSigs[i] || '';
          if (prevSig !== '') {
            App._ctxHeightSigs[i] = '';
            heightChanged = true;
          }
          bar.classList.add('hidden');
          bar.textContent = '';
          pane.classList.remove('has-pane-context');
          if (App._ctxPopover && App._ctxPopover.paneIdx === i) App.closeContextPopover();
          continue;
        }

        const hasTokens = stats.mainCurrent > 0;
        const heightSig = '1';
        if (App._ctxHeightSigs[i] !== heightSig) {
          App._ctxHeightSigs[i] = heightSig;
          heightChanged = true;
        }

        pane.classList.add('has-pane-context');
        bar.classList.remove('hidden');
        bar.className = 'pane-context lv-' + stats.level + (hasTokens ? '' : ' is-zero');
        bar.textContent = '';

        // 0턴 상태에서는 팝오버를 닫고, 1턴 이상 토큰이 잡히면 클릭해 상세 효율 팝오버를 연다
        if (hasTokens) {
          bar.onclick = (ev) => {
            ev.stopPropagation();
            App.toggleContextPopover(i, sid, bar);
          };
          bar.title = tr('클릭해 토큰 효율·서브 에이전트 사용량 상세 보기');
        } else {
          if (App._ctxPopover && App._ctxPopover.paneIdx === i) App.closeContextPopover();
          bar.onclick = null;
          bar.title = '';
        }

        // 1) 현재 사용 중인 모델 칩 (Claude 0턴·별칭 상태에서는 화면 배너 버전으로 보조 보완)
        let displayModel = stats.modelLabel || stats.agentLabel;
        if (
          stats.agent === 'claude'
          && isUnversionedClaudeModel(stats.model)
          && typeof TerminalView.recentScreenLines === 'function'
        ) {
          const screenLabel = parseClaudeScreenModel(TerminalView.recentScreenLines(sid, 45));
          if (screenLabel) displayModel = screenLabel;
        }
        const agentEl = document.createElement('span');
        agentEl.className = 'pane-ctx-agent';
        agentEl.textContent = displayModel;
        if (stats.model && displayModel !== stats.agentLabel) {
          agentEl.title = `${stats.agentLabel} · ${stats.model}`;
        } else if (displayModel !== stats.agentLabel) {
          agentEl.title = `${stats.agentLabel} · ${displayModel}`;
        }
        bar.appendChild(agentEl);

        if (!hasTokens) continue;

        // 2) 미니 창 점유율 바 (창 크기를 알 때만)
        if (stats.mainPct !== null) {
          const track = document.createElement('span');
          track.className = 'pane-ctx-track';
          const fill = document.createElement('span');
          fill.className = 'pane-ctx-fill lv-' + stats.level;
          fill.style.width = Math.max(2, stats.mainPct) + '%';
          track.appendChild(fill);
          bar.appendChild(track);
        }

        // 3) 메인 컨텍스트 숫자: 118K / 200K (59%) 또는 118K
        const nums = document.createElement('span');
        nums.className = 'pane-ctx-nums';
        nums.textContent = stats.window
          ? `${formatTokens(stats.mainCurrent)} / ${formatTokens(stats.window)} (${stats.mainPct}%)`
          : formatTokens(stats.mainCurrent);
        bar.appendChild(nums);

        // 4) 캐시 적중률 (핵심 효율 신호)
        if (stats.mainCacheHitPct !== null) {
          const cacheEl = document.createElement('span');
          const lowCache = stats.mainCacheHitPct < 70 && stats.mainCalls >= 2;
          cacheEl.className = 'pane-ctx-chip' + (lowCache ? ' warn' : '');
          cacheEl.textContent = tr('캐시 {pct}%', { pct: stats.mainCacheHitPct });
          bar.appendChild(cacheEl);
        }

        // 5) 직전 턴 대비 변화량 (+14K / -60K)
        const deltaStr = formatTokenDelta(stats.mainDelta);
        if (deltaStr) {
          const dEl = document.createElement('span');
          const spike = stats.mainDelta >= CTX_METER_DELTA_SPIKE;
          const shrunk = stats.mainDelta < 0;
          dEl.className = 'pane-ctx-chip' + (spike ? ' warn' : shrunk ? ' good' : '');
          dEl.textContent = deltaStr;
          bar.appendChild(dEl);
        }

        // 6) 서브 에이전트 누적 소비 요약 (서브가 1개 이상일 때)
        if (stats.subCount > 0) {
          const subEl = document.createElement('span');
          subEl.className = 'pane-ctx-chip sub' + (stats.subSharePct >= 60 ? ' warn' : '');
          subEl.textContent = tr('서브 {n} · {tok}', {
            n: stats.subCount,
            tok: formatTokens(stats.subTotalAll),
          });
          bar.appendChild(subEl);
        }

        // 7) 주의/위험 상태일 때 짧은 행동 힌트 칩
        if (stats.guidance && stats.guidance.shortHintKey) {
          const hintEl = document.createElement('span');
          hintEl.className = 'pane-ctx-hint lv-' + stats.level;
          hintEl.textContent = tr(stats.guidance.shortHintKey, stats.guidance.shortHintParams);
          bar.appendChild(hintEl);
        }

        // 8) 우측 상세 토글 표시
        const more = document.createElement('span');
        more.className = 'pane-ctx-more';
        const isOpen = !!(App._ctxPopover && App._ctxPopover.paneIdx === i);
        more.textContent = isOpen ? tr('효율 ▴') : tr('효율 ▾');
        bar.appendChild(more);
      }

      if (heightChanged && typeof TerminalView.fitActive === 'function') {
        requestAnimationFrame(() => TerminalView.fitActive());
      }
    },

    closeContextPopover() {
      const p = App._ctxPopover;
      if (!p) return;
      App._ctxPopover = null;
      p.cleanup();
      p.el.remove();
      App.renderPaneContexts();
    },

    toggleContextPopover(paneIdx, sessionId, anchorEl) {
      const same = App._ctxPopover && App._ctxPopover.paneIdx === paneIdx && App._ctxPopover.sessionId === sessionId;
      App.closeContextPopover();
      if (same) return;

      const el = document.createElement('div');
      el.className = 'ctx-popover';
      el.setAttribute('role', 'dialog');
      App.updateContextPopoverBody(el, sessionId);
      document.body.appendChild(el);

      // 기준 스트립 바로 아래에 배치 (화면 밖으로 넘치지 않게 클램프)
      const ar = anchorEl.getBoundingClientRect();
      const pr = el.getBoundingClientRect();
      const left = Math.max(8, Math.min(ar.left + 8, window.innerWidth - pr.width - 8));
      const top = Math.max(8, Math.min(ar.bottom + 4, window.innerHeight - pr.height - 8));
      el.style.left = left + 'px';
      el.style.top = top + 'px';

      const onOutside = (e) => {
        if (!el.contains(e.target) && !anchorEl.contains(e.target)) App.closeContextPopover();
      };
      const onKey = (e) => {
        if (e.key === 'Escape') { e.stopPropagation(); App.closeContextPopover(); }
      };
      const onResize = () => App.closeContextPopover();
      document.addEventListener('mousedown', onOutside, true);
      document.addEventListener('keydown', onKey, true);
      window.addEventListener('resize', onResize);

      App._ctxPopover = {
        paneIdx,
        sessionId,
        el,
        cleanup: () => {
          document.removeEventListener('mousedown', onOutside, true);
          document.removeEventListener('keydown', onKey, true);
          window.removeEventListener('resize', onResize);
        },
      };
      App.renderPaneContexts();
    },

    updateContextPopoverBody(el, sessionId) {
      const stats = App.contextStatsFor(sessionId);
      el.textContent = '';
      if (!stats) return;

      // ── 헤더 ──
      const head = document.createElement('div');
      head.className = 'ctx-pop-head';
      const title = document.createElement('span');
      title.className = 'ctx-pop-title';
      title.textContent = tr('토큰 효율 · {agent}', { agent: stats.agentLabel });
      head.appendChild(title);
      if (stats.model && !/^agy-\d+$/i.test(stats.model)) {
        const mdl = document.createElement('span');
        mdl.className = 'ctx-pop-model';
        mdl.textContent = stats.modelLabel || stats.model;
        mdl.title = stats.model;
        head.appendChild(mdl);
      }
      const closeBtn = document.createElement('button');
      closeBtn.type = 'button';
      closeBtn.className = 'ctx-pop-close';
      closeBtn.textContent = '✕';
      closeBtn.title = tr('닫기');
      closeBtn.onclick = (e) => { e.stopPropagation(); App.closeContextPopover(); };
      head.appendChild(closeBtn);
      el.appendChild(head);

      // ── 1) 한 줄 효율 진단 + 권장 행동 지침 ──
      const diag = document.createElement('div');
      diag.className = 'ctx-pop-diag lv-' + stats.level;
      diag.textContent = tr(stats.diagKey, stats.diagParams);
      el.appendChild(diag);

      if (stats.guidance && stats.guidance.tips.length) {
        const guideBox = document.createElement('div');
        guideBox.className = 'ctx-pop-guide';
        const gTitle = document.createElement('div');
        gTitle.className = 'ctx-pop-guide-title';
        gTitle.textContent = tr('권장 행동');
        guideBox.appendChild(gTitle);

        const gList = document.createElement('ul');
        gList.className = 'ctx-pop-guide-list';
        for (const item of stats.guidance.tips) {
          const li = document.createElement('li');
          li.textContent = tr(item.key, item.params);
          gList.appendChild(li);
        }
        guideBox.appendChild(gList);

        if (stats.guidance.commands.length) {
          const cmdRow = document.createElement('div');
          cmdRow.className = 'ctx-pop-cmds';
          for (const cmd of stats.guidance.commands) {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'ctx-pop-cmd-btn';
            btn.textContent = tr('{cmd} 복사', { cmd });
            btn.title = tr('클립보드에 복사합니다 (직접 터미널에 붙여넣어 실행하세요)');
            btn.onclick = async (e) => {
              e.stopPropagation();
              try {
                if (navigator.clipboard && navigator.clipboard.writeText) {
                  await navigator.clipboard.writeText(cmd);
                }
                if (App.showToast) App.showToast(tr('{cmd} 명령을 복사했습니다 — 터미널에서 직접 실행하세요', { cmd }), 2500);
              } catch (_) {
                if (App.showToast) App.showToast(tr('복사하지 못했습니다'), 2000);
              }
            };
            cmdRow.appendChild(btn);
          }
          guideBox.appendChild(cmdRow);
        }
        el.appendChild(guideBox);
      }

      // ── 2) 메인 컨텍스트 창 ──
      const secWin = document.createElement('div');
      secWin.className = 'ctx-pop-sec';
      const winLabel = document.createElement('div');
      winLabel.className = 'ctx-pop-row';
      const wl = document.createElement('span');
      wl.className = 'ctx-pop-k';
      wl.textContent = tr('현재 컨텍스트 창');
      const wv = document.createElement('span');
      wv.className = 'ctx-pop-v';
      wv.textContent = stats.window
        ? `${formatTokens(stats.mainCurrent)} / ${formatTokens(stats.window)} (${stats.mainPct}%)`
        : formatTokens(stats.mainCurrent);
      winLabel.append(wl, wv);
      secWin.appendChild(winLabel);

      if (stats.mainPct !== null) {
        const bar = document.createElement('div');
        bar.className = 'ctx-pop-bar';
        const fill = document.createElement('div');
        fill.className = 'ctx-pop-bar-fill lv-' + stats.level;
        fill.style.width = Math.max(2, stats.mainPct) + '%';
        bar.appendChild(fill);
        secWin.appendChild(bar);
      }

      const winSub = document.createElement('div');
      winSub.className = 'ctx-pop-sub';
      const subParts = [
        tr('최대 {tok}', { tok: formatTokens(stats.mainPeak) }),
        tr('호출 {n}회', { n: stats.mainCalls }),
      ];
      const ds = formatTokenDelta(stats.mainDelta);
      if (ds) subParts.push(tr('직전 턴 {delta}', { delta: ds }));
      winSub.textContent = subParts.join(' · ');
      secWin.appendChild(winSub);
      el.appendChild(secWin);

      // ── 3) 캐시 효율 & 누적 소비 ──
      const secCache = document.createElement('div');
      secCache.className = 'ctx-pop-sec';
      const cacheHead = document.createElement('div');
      cacheHead.className = 'ctx-pop-row';
      const ck = document.createElement('span');
      ck.className = 'ctx-pop-k';
      ck.textContent = tr('캐시 재사용 효율');
      const cv = document.createElement('span');
      cv.className = 'ctx-pop-v';
      cv.textContent = stats.mainCacheHitPct !== null
        ? tr('적중 {pct}%', { pct: stats.mainCacheHitPct })
        : '-';
      cacheHead.append(ck, cv);
      secCache.appendChild(cacheHead);

      if (stats.mainTotalInput > 0) {
        const stack = document.createElement('div');
        stack.className = 'ctx-pop-stack';
        const cachedPct = Math.round((stats.mainCacheRead / stats.mainTotalInput) * 100);
        const segCached = document.createElement('div');
        segCached.className = 'ctx-seg cached';
        segCached.style.width = cachedPct + '%';
        const segFresh = document.createElement('div');
        segFresh.className = 'ctx-seg fresh';
        segFresh.style.width = (100 - cachedPct) + '%';
        stack.append(segCached, segFresh);
        secCache.appendChild(stack);
      }

      const cacheDetail = document.createElement('div');
      cacheDetail.className = 'ctx-pop-sub';
      cacheDetail.textContent = tr('재사용 {cached} · 신규·생성 {fresh} · 출력 {out}', {
        cached: formatTokens(stats.mainCacheRead),
        fresh: formatTokens(stats.mainFreshInput),
        out: formatTokens(stats.mainOutput),
      });
      secCache.appendChild(cacheDetail);

      const effRow = document.createElement('div');
      effRow.className = 'ctx-pop-sub';
      effRow.textContent = tr('누적 총 {tot} (캐시 가중 실효 입력 ~{eff})', {
        tot: formatTokens(stats.combinedTotalAll),
        eff: formatTokens(stats.combinedEffectiveInput),
      });
      secCache.appendChild(effRow);
      el.appendChild(secCache);

      // ── 4) 메인 vs 서브 에이전트 누적 비중 및 목록 ──
      if (stats.subCount > 0) {
        const secSub = document.createElement('div');
        secSub.className = 'ctx-pop-sec';
        const sh = document.createElement('div');
        sh.className = 'ctx-pop-row';
        const sk = document.createElement('span');
        sk.className = 'ctx-pop-k';
        sk.textContent = tr('메인 vs 서브 누적 비중');
        const sv = document.createElement('span');
        sv.className = 'ctx-pop-v';
        sv.textContent = tr('메인 {m}% · 서브 {s}%', { m: stats.mainSharePct, s: stats.subSharePct });
        sh.append(sk, sv);
        secSub.appendChild(sh);

        const shareBar = document.createElement('div');
        shareBar.className = 'ctx-pop-stack';
        const segM = document.createElement('div');
        segM.className = 'ctx-seg main';
        segM.style.width = stats.mainSharePct + '%';
        const segS = document.createElement('div');
        segS.className = 'ctx-seg sub';
        segS.style.width = stats.subSharePct + '%';
        shareBar.append(segM, segS);
        secSub.appendChild(shareBar);

        const list = document.createElement('div');
        list.className = 'ctx-pop-sublist';
        // 메인 요약 1줄 + 서브 에이전트 목록
        const addItem = (name, cur, win, pct, tot, cachePct, calls, isMain, modelLabel) => {
          const r = document.createElement('div');
          r.className = 'ctx-pop-subrow' + (isMain ? ' is-main' : '');
          const nEl = document.createElement('span');
          nEl.className = 'ctx-pop-subname';
          nEl.textContent = name;
          nEl.title = name;
          const mEl = document.createElement('span');
          mEl.className = 'ctx-pop-submeta';
          const parts = [pct !== null ? `${formatTokens(cur)} (${pct}%)` : formatTokens(cur)];
          if (modelLabel) parts.unshift(modelLabel);
          parts.push(tr('누적 {tok}', { tok: formatTokens(tot) }));
          if (cachePct !== null) parts.push(tr('캐시 {pct}%', { pct: cachePct }));
          if (calls > 0) parts.push(`${calls}×`);
          mEl.textContent = parts.join(' · ');
          r.append(nEl, mEl);
          list.appendChild(r);
        };
        addItem(
          tr('메인 세션'),
          stats.mainCurrent,
          stats.window,
          stats.mainPct,
          stats.mainTotalAll,
          stats.mainCacheHitPct,
          stats.mainCalls,
          true,
        );
        for (const sub of stats.subagents) {
          addItem(sub.name, sub.current, sub.window, sub.pct, sub.totalAll, sub.cacheHitPct, sub.calls, false, sub.modelLabel);
        }
        secSub.appendChild(list);

        const note = document.createElement('div');
        note.className = 'ctx-pop-note';
        note.textContent = tr('서브 에이전트는 독립된 컨텍스트 창을 사용합니다. 창 점유율(%)은 각자 창 기준이며, 비중은 누적 소비량 기준입니다.');
        secSub.appendChild(note);
        el.appendChild(secSub);
      }
    },
  });
}
