// 컨텍스트·토큰 효율 계산(formatTokens · formatTokenDelta · analyzeContextEfficiency) 순수 함수 단위 테스트
const fs = require('fs');
const path = require('path');
const vm = require('vm');

function loadContextMeter() {
  const src = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'renderer', 'context-meter.js'), 'utf8');
  const box = {};
  vm.runInNewContext(src, box);
  return box;
}

module.exports = {
  name: '컨텍스트 · 토큰 효율 분석',
  run(t) {
    const m = loadContextMeter();

    // 1. 토큰 포맷
    t.check('1000 미만은 정수 표기', m.formatTokens(850) === '850');
    t.check('1K~10K 는 소수 1자리', m.formatTokens(2400) === '2.4K' && m.formatTokens(3000) === '3K');
    t.check('10K 이상은 반올림 K', m.formatTokens(118400) === '118K');
    t.check('1M 이상은 M 단위', m.formatTokens(1_450_000) === '1.45M' && m.formatTokens(12_300_000) === '12.3M');
    t.check('변화량 부호 표기', m.formatTokenDelta(14000) === '+14K' && m.formatTokenDelta(-62000) === '-62K' && m.formatTokenDelta(0) === '');

    // 2. 효율 양호 (낮은 점유율 + 높은 캐시율)
    const good = m.analyzeContextEfficiency({
      agent: 'claude',
      tokens: 80000,
      window: 200000,
      convId: 'c1',
      model: 'claude-sonnet-4-5',
      main: {
        current: 80000,
        delta: 4000,
        peak: 80000,
        inputTokens: 10000,
        cacheCreateTokens: 20000,
        cacheReadTokens: 470000,
        outputTokens: 5000,
        calls: 6,
      },
      subagents: [],
    });
    t.check('점유율·캐시율·실효 입력 정확', good.mainPct === 40 && good.mainCacheHitPct === 94 && good.mainEffectiveInput === 77000);
    t.check('효율 양호 판정', good.level === 'ok' && good.diagKey.includes('효율 양호'));

    // 3. 컨텍스트 80% 이상 → danger
    const full = m.analyzeContextEfficiency({
      agent: 'codex',
      tokens: 170000,
      window: 200000,
      convId: 'x1',
      main: {
        current: 170000, delta: 8000, peak: 170000,
        inputTokens: 20000, cacheCreateTokens: 0, cacheReadTokens: 300000, outputTokens: 4000, calls: 5,
      },
      subagents: [],
    });
    t.check('80% 이상은 danger', full.level === 'danger' && full.mainPct === 85);

    // 4. 낮은 캐시 적중률 → warn
    const coldCache = m.analyzeContextEfficiency({
      agent: 'antigravity',
      tokens: 120000,
      window: 1000000,
      convId: 'a1',
      main: {
        current: 120000, delta: 10000, peak: 120000,
        inputTokens: 200000, cacheCreateTokens: 0, cacheReadTokens: 100000, outputTokens: 3000, calls: 4,
      },
      subagents: [],
    });
    t.check('캐시 적중률 65% 미만은 경고', coldCache.level === 'warn' && coldCache.mainCacheHitPct === 33 && coldCache.diagKey.includes('캐시 적중률'));

    // 5. 서브 에이전트 비중 및 독립 창 점유율 분리 확인
    const withSubs = m.analyzeContextEfficiency({
      agent: 'claude',
      tokens: 50000,
      window: 200000,
      convId: 'c2',
      main: {
        current: 50000, delta: 2000, peak: 50000,
        inputTokens: 5000, cacheCreateTokens: 5000, cacheReadTokens: 90000, outputTokens: 2000, calls: 3,
      },
      subagents: [
        {
          id: 's1', name: 'Explore', role: 'explore', window: 200000, model: 'claude-haiku-5-5', task: '코드 구조 탐색',
          metrics: { current: 60000, peak: 60000, inputTokens: 10000, cacheCreateTokens: 10000, cacheReadTokens: 180000, outputTokens: 2000, calls: 4 },
        },
        {
          id: 's2', name: 'Reviewer', role: 'reviewer', window: 200000,
          metrics: { current: 40000, peak: 40000, inputTokens: 8000, cacheCreateTokens: 2000, cacheReadTokens: 90000, outputTokens: 2000, calls: 3 },
        },
      ],
    });
    t.check('메인 창 점유율은 서브와 합산하지 않는다', withSubs.mainPct === 25 && withSubs.subagents[0].pct === 30 && withSubs.subagents[1].pct === 20);
    t.check('누적 소비 비중은 메인+서브 합산 기준', withSubs.subCount === 2 && withSubs.subTotalAll === 304000 && withSubs.subSharePct === 75 && withSubs.mainSharePct === 25);
    t.check('서브 모델명·작업 요약 노출', withSubs.subagents[0].modelLabel === 'Haiku 5.5' && withSubs.subagents[0].task === '코드 구조 탐색');
    t.check('서브 모델을 모르면 모델 칩 없음', withSubs.subagents[1].modelLabel === null && withSubs.subagents[1].task === null);
    t.check('서브 비중 60% 이상은 경고 진단', withSubs.level === 'warn' && withSubs.diagKey.includes('서브 에이전트가 전체 토큰의'));

    // 6. 직전 턴 급증 감지
    const spike = m.analyzeContextEfficiency({
      agent: 'gemini',
      tokens: 90000,
      window: 1000000,
      convId: 'g1',
      main: {
        current: 90000, delta: 45000, peak: 90000,
        inputTokens: 15000, cacheCreateTokens: 0, cacheReadTokens: 135000, outputTokens: 1000, calls: 3,
      },
      subagents: [],
    });
    t.check('직전 턴 +35K 이상 급증은 경고', spike.level === 'warn' && spike.diagKey.includes('급증'));
    t.check('Gemini 급증 행동 지침에 /compress · /clear 포함', spike.guidance.shortHintKey === '→ 입력 축소'
      && spike.guidance.commands.includes('/compress') && spike.guidance.commands.includes('/clear'));

    // 7. 에이전트별 명령어·행동 지침 검증
    t.check('Codex 포화 시 /new · /compact 안내', full.guidance.shortHintParams.cmd === '/new'
      && full.guidance.commands[0] === '/new' && full.guidance.commands.includes('/compact'));
    t.check('Claude 양호 시 유지 지침 + 상단 경고 힌트 없음', good.guidance.shortHintKey === '' && good.guidance.tips.length === 1);
    t.check('낮은 캐시 적중률 시 묶어 요청 힌트', coldCache.guidance.shortHintKey === '→ 묶어 요청' && coldCache.guidance.tips.length === 2);
    t.check('서브 과소비 시 서브 범위 축소 힌트', withSubs.guidance.shortHintKey === '→ 서브 범위 축소' && withSubs.guidance.tips.length === 2);

    // 8. 복합 상황(창 포화 + 낮은 캐시)에서 보조 지침이 함께 붙는다
    const combo = m.analyzeContextEfficiency({
      agent: 'claude',
      tokens: 170000,
      window: 200000,
      convId: 'c3',
      main: {
        current: 170000, delta: 12000, peak: 170000,
        inputTokens: 200000, cacheCreateTokens: 0, cacheReadTokens: 100000, outputTokens: 2000, calls: 5,
      },
      subagents: [],
    });
    t.check('복합 상황은 최대 3개 지침에 캐시 보조 지침 포함', combo.guidance.tips.length === 3
      && combo.guidance.tips.some((x) => x.key.includes('프롬프트 캐시 유효 시간')));

    // 9. 상단 헤더 모델 표시명 포맷 및 폴백
    t.check('Claude Fable/Opus/Sonnet/Haiku 버전 포맷',
      m.formatModelDisplayName('claude-fable-6-2', 'claude') === 'Fable 6.2'
      && m.formatModelDisplayName('claude-fable-6-2[1m]', 'claude') === 'Fable 6.2 (1M)'
      && m.formatModelDisplayName('claude-opus-4-6-20260301', 'claude') === 'Opus 4.6'
      && m.formatModelDisplayName('anthropic/claude-sonnet-5-5', 'opencode') === 'Sonnet 5.5');
    t.check('Codex·Gemini 모델명 유지 및 불투명/누락 시 에이전트명 폴백',
      m.formatModelDisplayName('gpt-5.4', 'codex') === 'gpt-5.4'
      && m.formatModelDisplayName('gemini-2.5-pro', 'gemini') === 'gemini-2.5-pro'
      && m.formatModelDisplayName('agy-1532', 'antigravity') === 'AGY'
      && m.formatModelDisplayName(null, 'claude') === 'Claude');
    t.check('분석 결과에 modelLabel 포함', good.modelLabel === 'Sonnet 4.5');
    t.check('Claude 0턴 배너 모델 버전 감지',
      m.parseClaudeScreenModel(['╭── Claude Code ──╮', '│ Fable 6.2 · Claude Max │']) === 'Fable 6.2'
      && m.parseClaudeScreenModel(['Opus 5.5 (1M context) · API']) === 'Opus 5.5 (1M)'
      && m.isUnversionedClaudeModel('default') === true
      && m.isUnversionedClaudeModel('claude-fable-6-2') === false);
  },
};
