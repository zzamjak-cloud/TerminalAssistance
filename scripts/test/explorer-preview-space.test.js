// 탐색기 스페이스바 미디어(PNG 등) 미리보기 회귀 테스트 —
// 이미지 미리보기는 동기적으로 모달을 여므로, 같은 Space keydown 이 document 로 버블링돼
// 열리자마자 닫히지 않아야 하고, 다음 Space 입력에서는 토글로 닫혀야 한다.
const fs = require('fs');
const path = require('path');
const vm = require('vm');

function makeClassList(initial) {
  const set = new Set(initial || []);
  return {
    add(...xs) { for (const x of xs) set.add(x); },
    remove(...xs) { for (const x of xs) set.delete(x); },
    toggle(x, force) {
      if (force === undefined) set.has(x) ? set.delete(x) : set.add(x);
      else force ? set.add(x) : set.delete(x);
    },
    contains(x) { return set.has(x); },
  };
}

function makeEl(tag, id) {
  const listeners = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    id: id || '',
    className: '',
    classList: makeClassList(),
    textContent: '',
    innerHTML: '',
    children: [],
    appendChild(c) { this.children.push(c); return c; },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = listeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx >= 0) arr.splice(idx, 1);
    },
    _fire(type, ev) {
      for (const fn of [...(listeners.get(type) || [])]) fn(ev);
    },
    querySelector(sel) {
      if (!this._q) this._q = new Map();
      if (!this._q.has(sel)) this._q.set(sel, makeEl('div'));
      return this._q.get(sel);
    },
  };
  return el;
}

module.exports = {
  name: '탐색기 이미지 스페이스바 미리보기',
  async run(t) {
    const bd = makeEl('div', 'modal-backdrop');
    bd.classList.add('hidden');
    const modalEl = makeEl('div', 'modal');
    const treeEl = makeEl('div', 'file-tree');
    const btnRefresh = makeEl('button', 'btn-tree-refresh');
    const btnNew = makeEl('button', 'btn-tree-new');

    const doc = makeEl('document');
    doc.getElementById = (id) => ({
      'modal-backdrop': bd,
      'modal': modalEl,
      'file-tree': treeEl,
      'btn-tree-refresh': btnRefresh,
      'btn-tree-new': btnNew,
    }[id] || makeEl('div', id));
    doc.createElement = (tag) => makeEl(tag);

    const App = { state: { sessions: [], projects: [] } };
    const ta = {
      fileSrc: (p) => 'asset://localhost/' + encodeURIComponent(p),
      openPath() {},
    };

    const box = {
      App,
      ta,
      document: doc,
      window: {},
      setInterval: () => 0,
      setTimeout,
      clearTimeout,
      queueMicrotask,
      escapeHtml: (s) => String(s),
    };
    vm.createContext(box);
    for (const rel of ['modals.js', 'preview.js', 'explorer.js']) {
      const code = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'renderer', rel), 'utf8');
      vm.runInContext(code, box);
    }

    App.initExplorer();
    App._tree.root = '/proj';
    App._tree.entries.set('/proj', [{ name: 'shot.png', path: '/proj/shot.png', isDir: false }]);
    App._tree.selected = '/proj/shot.png';

    // 1. Space 키다운 → tree 핸들러 실행 후 버블링 시뮬레이션
    let stopped = false;
    let prevented = false;
    const ev1 = {
      key: ' ',
      code: 'Space',
      target: treeEl,
      preventDefault() { prevented = true; },
      stopPropagation() { stopped = true; },
    };
    treeEl._fire('keydown', ev1);
    if (!stopped) doc._fire('keydown', ev1);

    t.check('PNG 스페이스바 입력 시 이벤트 버블링 차단 및 미리보기 열림', prevented && stopped && !bd.classList.contains('hidden'));
    t.check('모달이 즉시 닫히지 않고 미리보기 상태 유지', App._modalIsPreview === true && typeof App._modalClose === 'function');

    // 2. 혹시 다른 경로에서 stopPropagation 없이 동기 모달을 열어도 같은 틱 버블링으로 닫히지 않는다
    App._modalClose();
    App.showFilePreview('/proj/shot.png');
    doc._fire('keydown', { key: ' ', code: 'Space', target: treeEl, preventDefault() {} });
    t.check('같은 이벤트 틱의 document Space 버블링에 닫히지 않음', !bd.classList.contains('hidden') && App._modalIsPreview === true);

    // 3. 다음 마이크로태스크 이후 두 번째 Space 입력에서는 토글로 닫힌다
    await Promise.resolve();
    doc._fire('keydown', { key: ' ', code: 'Space', target: treeEl, preventDefault() {} });
    t.check('다음 Space 입력 시 미리보기 모달이 토글로 닫힘', bd.classList.contains('hidden') && App._modalIsPreview === false);
  },
};
