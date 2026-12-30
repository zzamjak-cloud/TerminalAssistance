// 화면 복원 재생 — 기록 당시 크기로 재생해 좁은 분할 패널에서도 글자가 흩어지지 않는지 실제 xterm 으로 검증.
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const ROOT = path.join(__dirname, '..', '..', 'src', 'renderer');

function loadXterm() {
  const box = {
    module: { exports: {} }, setTimeout, clearTimeout, queueMicrotask, performance, console, navigator: { userAgent: '', platform: '' },
    document: { createElement: () => ({ getContext: () => null, style: {} }) }
  };
  box.exports = box.module.exports;
  box.self = box.window = box;
  vm.runInNewContext(fs.readFileSync(path.join(ROOT, 'vendor', 'xterm.js'), 'utf8'), box);
  return box.module.exports.Terminal;
}

function loadTerminalView(acks) {
  return vm.runInNewContext(fs.readFileSync(path.join(ROOT, 'terminal-view.js'), 'utf8') + ';TerminalView', {
    document: { getElementById: () => null, createElement: () => ({}) },
    window: { addEventListener() {} },
    requestAnimationFrame: (fn) => fn(),
    ta: { write() {}, resize() {}, ackData: (id, n) => acks.push(n) },
    App: { state: { platform: 'darwin' }, isSplit: () => false },
    SPLIT_MAX_PANES: 6,
    console
  });
}

const write = (term, data) => new Promise((r) => term.write(data, r));
const lines = (term) => {
  const b = term.buffer.active;
  const out = [];
  for (let y = 0; y < b.length; y++) out.push(b.getLine(y).translateToString(true));
  return out.join('\n').trimEnd();
};

exports.name = '화면 복원 재생 — 기록 당시 크기';

exports.run = async function run(t) {
  const Terminal = loadXterm();
  const make = (cols, rows) => new Terminal({ cols, rows, scrollback: 5000, allowProposedApi: true });

  // 절대 열 이동·위로 이동으로 그리는 TUI 출력. 넓을 때 그린 뒤 좁혀서 이어 그린다
  const wide = Array.from({ length: 30 }, (_, i) => `줄${i} 감시기는\x1b[61G알릴 것이 없으면\x1b[90G끝\r\n`).join('')
    + '\x1b[20A\x1b[70G고침\x1b[20B\r';
  const narrow = '좁은 화면\x1b[40G오른쪽\r\n둘째\x1b[1A\x1b[20G가운데\x1b[1B\r\n';
  const live = make(100, 24);
  await write(live, wide);
  live.resize(50, 20);
  await write(live, narrow);
  const snap = { data: wide + narrow, off: 1000, seed: 0, sizes: [[wide.length, 100, 24], [narrow.length, 50, 20]] };

  const acks = [];
  const TV = loadTerminalView(acks);
  const term = make(80, 24);
  const v = {
    term, frozen: true, queue: [{ data: 'dup', off: 900, bytes: 3 }, { data: '새 출력', off: 1000, bytes: 10 }], queueBytes: 13,
    lastCols: 0, lastRows: 0, remoteSize: null, holder: { classList: { contains: () => true } },
    fit: { calls: 0, fit() { this.calls++; term.resize(66, 24); } }
  };
  TV.views.set('s', v);
  TV.restore('s', snap);
  TV.fitActive(); // 부팅 직후 activateSession 이 재생 도중 리핏을 부른다
  t.check('재생 중에는 리핏하지 않고 frozen 을 유지한다', v.frozen && v.fit.calls === 0);
  while (v.frozen) await new Promise((r) => setTimeout(r, 1));
  await write(term, '');
  live.resize(66, 24);
  await write(live, '새 출력');
  t.check('끝나면 패널 크기로 맞춘다', v.fit.calls === 1 && term.cols === 66);
  t.check('원래 터미널과 같은 화면이 된다 (중복 큐는 버리고 새 출력은 잇는다)', lines(term) === lines(live), lines(term));
  t.check('이어 쓴 출력만 ack 한다', acks.join() === '10');

  const naive = make(66, 24);
  await write(naive, snap.data + '새 출력');
  t.check('좁은 폭에서 바로 재생하면 깨진다 (회귀 기준)', lines(naive) !== lines(live));

  const failed = Object.assign({}, v, { frozen: true, queue: [{ data: 'x', off: 5, bytes: 1 }] });
  TV.views.set('f', failed);
  TV.restore('f', null);
  t.check('스냅샷 조회에 실패해도 라이브 출력은 살아난다', !failed.frozen && failed.queue.length === 0);
};
