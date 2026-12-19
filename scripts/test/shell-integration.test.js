// 셸 통합(OSC 133) 프론트 쪽 — 프롬프트 간 이동 판정과 완료 상태의 '실패' 표시.
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const DIR = path.join(__dirname, '..', '..', 'src', 'renderer');

function loadTerminalView() {
  return vm.runInNewContext(fs.readFileSync(path.join(DIR, 'terminal-view.js'), 'utf8') + ';TerminalView', {
    document: { getElementById: () => null, createElement: () => ({}) },
    window: { addEventListener() {} },
    requestAnimationFrame: (fn) => fn(),
    ta: { write() {}, resize() {} },
    App: { state: { platform: 'macos' }, isSplit: () => false },
    SPLIT_MAX_PANES: 6,
    console: { log() {}, warn() {}, error() {} },
  });
}

// 마커·스크롤 호출을 기록하는 가짜 뷰
function fakeView(lines, o) {
  const opts = o || {};
  const calls = { scrollToLine: [], scrollToBottom: 0 };
  const markers = lines.map((line) => ({ line, isDisposed: false, dispose() { this.isDisposed = true; } }));
  const view = {
    promptMarkers: markers,
    term: {
      buffer: { active: { type: opts.type || 'normal', viewportY: opts.viewportY || 0 } },
      scrollToLine: (l) => calls.scrollToLine.push(l),
    },
  };
  return { view, calls, markers };
}

exports.name = '셸 통합 — 프롬프트 이동·실패 표시';

exports.run = function run(t) {
  const TV = loadTerminalView();

  // ── 순수 판정 ──
  t.check('이전 프롬프트: 화면 맨 위보다 앞선 가장 가까운 줄', TV.promptJumpLine([5, 20, 40], 30, -1) === 20);
  t.check('이전 프롬프트는 현재 맨 위 줄 자신을 건너뛴다', TV.promptJumpLine([5, 20, 40], 20, -1) === 5);
  t.check('더 앞선 프롬프트가 없으면 null', TV.promptJumpLine([5, 20], 5, -1) === null);
  t.check('다음 프롬프트: 맨 위보다 뒤의 가장 가까운 줄', TV.promptJumpLine([5, 20, 40], 20, 1) === 40);
  t.check('다음 프롬프트가 없으면 맨 아래', TV.promptJumpLine([5, 20], 20, 1) === 'bottom');
  t.check('중복·무순서 입력도 안전', TV.promptJumpLine([40, 5, 5, 20], 10, 1) === 20);

  // ── 뷰 동작 ──
  const a = fakeView([5, 20, 40], { viewportY: 30 });
  TV.views.set('s1', a.view);
  t.check('이전 이동은 처리하고 그 줄로 스크롤', TV.jumpToPrompt('s1', -1) === true && a.calls.scrollToLine.join() === '20');

  const b = fakeView([5, 20], { viewportY: 20 });
  TV.views.set('s2', b.view);
  let bottomForced = false;
  TV.scrollToBottom = (id, force) => { bottomForced = id === 's2' && force === true; };
  t.check('다음 프롬프트가 없으면 맨 아래로', TV.jumpToPrompt('s2', 1) === true && bottomForced && b.calls.scrollToLine.length === 0);

  const c = fakeView([5, 20], { viewportY: 10 });
  c.markers[0].isDisposed = true; // 스크롤백에서 밀려난 마커
  TV.views.set('s3', c.view);
  t.check('폐기된 마커는 걸러진다', TV.jumpToPrompt('s3', -1) === true && c.calls.scrollToLine.length === 0 && c.view.promptMarkers.length === 1);

  const d = fakeView([5, 20], { viewportY: 10, type: 'alternate' });
  TV.views.set('s4', d.view);
  t.check('전체 화면 앱(대체 버퍼)에서는 키를 앱에 넘긴다', TV.jumpToPrompt('s4', -1) === false && d.calls.scrollToLine.length === 0);

  TV.views.set('s5', fakeView([]).view);
  t.check('프롬프트 표식이 없으면 키를 가로채지 않는다', TV.jumpToPrompt('s5', -1) === false);
  t.check('없는 세션도 안전', TV.jumpToPrompt('nope', 1) === false);

  // ── 완료 상태의 실패 표시 (sidebar.js) ──
  const sandbox = {
    document: { createElement: () => ({ className: '', textContent: '', title: '' }), getElementById: () => null, querySelector: () => null },
    localStorage: { getItem: () => null, setItem() {} },
    App: { state: {} }, Date, Map, Set, console,
  };
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(path.join(DIR, 'sidebar.js'), 'utf8') + ';globalThis.__s = { statusTag, isFailedDone };', sandbox);
  const { statusTag, isFailedDone } = sandbox.__s;
  t.check('종료 코드가 0 이 아닌 완료만 실패', isFailedDone('done', 1) && isFailedDone('done', 130));
  t.check('0·없음·완료가 아닌 상태는 실패가 아니다',
    !isFailedDone('done', 0) && !isFailedDone('done', null) && !isFailedDone('done', undefined) && !isFailedDone('idle', 1) && !isFailedDone('running', 2));
  const bad = statusTag('done', 2);
  t.check('실패 태그: 클래스·문구·툴팁', bad.className === 'status-tag done failed' && bad.textContent === '실패' && bad.title === '종료 코드 2');
  const ok = statusTag('done', 0);
  t.check('정상 완료 태그는 그대로', ok.className === 'status-tag done' && ok.textContent === '완료');
  t.check('종료 코드 인자 없이도 기존 호출 그대로', statusTag('running').textContent === '진행중');
};
