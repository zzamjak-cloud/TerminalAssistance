// 세션 내부 서브 에이전트 분류·방치 감지·깨우기 프롬프트 순수 함수 단위 테스트
const fs = require('fs');
const path = require('path');
const vm = require('vm');

function loadSubagents() {
  const src = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'renderer', 'subagents.js'), 'utf8');
  const box = {};
  vm.runInNewContext(src, box);
  return box;
}

module.exports = {
  name: '서브 에이전트 상태 판정 · 방치 감지',
  run(t) {
    const m = loadSubagents();
    const now = 1_700_000_000_000;

    // 1. 정상 실행 중
    const r1 = m.classifySubagent({ id: 'a1', state: 'running', startedAt: now - 30_000, updatedAt: now - 10_000 }, 'running', now - 10_000, now);
    t.check('최근 갱신된 running 은 정상', r1.state === 'running' && r1.attention === null);

    // 2. 5분 이상 갱신 없는 running → 무응답(hung)
    const r2 = m.classifySubagent({ id: 'a1', state: 'running', startedAt: now - 400_000, updatedAt: now - 305_000 }, 'running', now - 400_000, now);
    t.check('5분 이상 갱신 없는 running 은 무응답(hung)', r2.attention === 'hung');

    // 3. 서브 에이전트 done + 메인 running → 메인이 처리 중이므로 방치 아님
    const r3 = m.classifySubagent({ id: 'a1', state: 'done', startedAt: now - 300_000, updatedAt: now - 120_000 }, 'running', now - 200_000, now);
    t.check('메인이 running 중이면 완료된 서브도 방치 아님', r3.attention === null);

    // 4. 서브 에이전트 done + 메인 idle 이지만 90초 유예 미만 → 아직 방치 아님
    const r4 = m.classifySubagent({ id: 'a1', state: 'done', startedAt: now - 120_000, updatedAt: now - 45_000 }, 'idle', now - 30_000, now);
    t.check('메인 정지 90초 미만은 유예(방치 아님)', r4.attention === null);

    // 5. 서브 에이전트 done/idle + 메인 idle/done 90초 이상 → 방치(stalled)
    const r5 = m.classifySubagent({ id: 'a1', state: 'done', startedAt: now - 300_000, updatedAt: now - 100_000 }, 'idle', now - 95_000, now);
    t.check('완료 후 메인이 90초 이상 idle 이면 방치(stalled)', r5.attention === 'stalled');

    const r6 = m.classifySubagent({ id: 'a2', state: 'idle', startedAt: now - 300_000, updatedAt: now - 100_000 }, 'done', now - 120_000, now);
    t.check('유휴 서브 + 메인 done 90초 이상도 방치(stalled)', r6.attention === 'stalled');

    const r6b = m.classifySubagent({ id: 'a2', state: 'done', startedAt: now - 900_000, updatedAt: now - 600_000 }, 'done', now - 500_000, now);
    t.check('메인이 보고를 받고 턴을 마친 세션은 방치 아님', r6b.attention === null, r6b.attention);

    // 6. 허가 대기 / 오류 / 재시작 반복(loop)
    const r7 = m.classifySubagent({ id: 'a3', state: 'waiting', startedAt: now - 5_000, updatedAt: now - 5_000 }, 'running', now - 5_000, now);
    t.check('waiting 은 즉시 waiting 주의', r7.attention === 'waiting');
    const r8 = m.classifySubagent({ id: 'a4', state: 'error', startedAt: now - 5_000, updatedAt: now - 5_000 }, 'running', now - 5_000, now);
    t.check('error 는 즉시 error 주의', r8.attention === 'error');
    const r9 = m.classifySubagent({ id: 'a5', state: 'running', restarts: 3, startedAt: now - 60_000, updatedAt: now - 5_000 }, 'running', now - 5_000, now);
    t.check('재시작 3회 이상 running 은 loop 주의', r9.attention === 'loop' && r9.restarts === 3);

    // 7. summarizeSubagents 집계
    const sum = m.summarizeSubagents([
      { id: 'w1', name: 'Explorer', state: 'running', startedAt: now - 10_000, updatedAt: now - 5_000 },
      { id: 'w2', name: 'Reviewer', state: 'done', startedAt: now - 200_000, updatedAt: now - 110_000 },
      { id: 'w3', name: 'Tester', state: 'idle', startedAt: now - 200_000, updatedAt: now - 110_000 },
      { id: 'w4', name: 'Stuck', state: 'running', startedAt: now - 400_000, updatedAt: now - 360_000 },
      { id: 'w5', name: 'Looper', state: 'running', restarts: 4, startedAt: now - 80_000, updatedAt: now - 5_000 },
    ], 'idle', now - 100_000, now);
    t.check('요약 카운트 정확', sum.total === 5 && sum.running === 3 && sum.done === 1 && sum.idle === 1 && sum.stalled === 2 && sum.hung === 1 && sum.loop === 1 && sum.attentionCount === 4);

    // 8. 깨우기 프롬프트 생성
    const prompt = m.buildSubagentWakeupPrompt(sum.items);
    t.check('깨우기 프롬프트에 방치·무응답·반복 항목 이름 포함', prompt.includes('Reviewer') && prompt.includes('Tester') && prompt.includes('Stuck') && prompt.includes('Looper') && !prompt.includes('Explorer'));

    // 완료 항목 자동 숨김 — 실제 App.subagentsFor 경로로 확인
    const box = { App: { state: { subagents: { s1: [
      { id: 'old', state: 'done', updatedAt: now - 180_000 },
      { id: 'fresh', state: 'done', updatedAt: now - 179_000 },
      { id: 'idle', state: 'idle', updatedAt: now - 3_600_000 },
      { id: 'run', state: 'running', updatedAt: now - 3_600_000 },
      { id: 'err', state: 'error', updatedAt: now - 3_600_000 },
    ] } } } };
    vm.runInNewContext(fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'renderer', 'subagents.js'), 'utf8'), box);
    const ids = () => box.App.subagentsFor('s1', now).map((x) => x.id).join();
    t.check('완료 3분이 지난 항목만 목록에서 빠진다', ids() === 'fresh,idle,run,err', ids());
    t.check('요약에서도 빠진다', box.App.subagentSummaryFor({ id: 's1', status: 'idle' }, now).total === 4);
    box.App.state.subagents.s1[0] = { id: 'old', state: 'running', updatedAt: now };
    t.check('숨겨진 에이전트가 재개되면 다시 나타난다', ids().startsWith('old,'), ids());

    // 9. 경과 시간 표기
    t.check('시간 포맷(초/분/시간)', m.formatSubagentAge(42_000) === '42s' && m.formatSubagentAge(180_000) === '3m' && m.formatSubagentAge(5_400_000) === '1h30m');
  },
};
