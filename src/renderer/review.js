// 변경 검토 — 워크트리로 병렬 실행한 에이전트의 변경을 앱 안에서 diff 로 훑고
// 커밋 · push · PR 작성 페이지 열기까지 한다.
//
// parseUnifiedDiff 는 DOM 없이 단독으로 테스트한다
// (scripts/test/review.test.js 가 이 파일을 그대로 로드해 호출한다).

// 통합 diff 텍스트 → 줄 모델.
// 줄 type: meta(파일 헤더·rename·Binary 안내) / hunk(@@) / add / del / ctx / note(\ No newline)
// add·del·ctx 는 oldNo/newNo 를 가진다 (해당 쪽에 없으면 null).
// 헝크 헤더가 알려준 줄 수만큼만 본문으로 읽는다 — 삭제된 줄 `-- x` 가 `---` 파일 헤더로 오인되지 않게.
function parseUnifiedDiff(text) {
  const lines = [];
  let renameFrom = null;
  let renameTo = null;
  let oldNo = 0;
  let newNo = 0;
  let oldLeft = 0;
  let newLeft = 0;
  const src = String(text || '').split('\n');
  if (src.length && src[src.length - 1] === '') src.pop(); // 끝 개행이 만든 빈 조각

  for (const raw of src) {
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    const inHunk = oldLeft > 0 || newLeft > 0;
    // `\ No newline` 은 헝크 줄 수를 다 채운 마지막 줄 뒤에도 온다
    const prev = lines.length ? lines[lines.length - 1].type : '';
    if (line.startsWith('\\') && /^(add|del|ctx|note)$/.test(prev)) { lines.push({ type: 'note', text: line, oldNo: null, newNo: null }); continue; }
    if (inHunk) {
      const c = line[0];
      if (c === '+') { lines.push({ type: 'add', text: line.slice(1), oldNo: null, newNo: newNo++ }); newLeft--; continue; }
      if (c === '-') { lines.push({ type: 'del', text: line.slice(1), oldNo: oldNo++, newNo: null }); oldLeft--; continue; }
      // 공백 문맥 줄 (일부 도구는 빈 문맥 줄의 공백을 지운다)
      if (c === ' ' || line === '') {
        lines.push({ type: 'ctx', text: line.slice(1), oldNo: oldNo++, newNo: newNo++ });
        oldLeft--; newLeft--;
        continue;
      }
      oldLeft = 0; newLeft = 0; // 형식이 어긋나면 본문을 끝낸 것으로 본다
    }
    const m = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (m) {
      oldNo = Number(m[1]);
      newNo = Number(m[3]);
      oldLeft = m[2] === undefined ? 1 : Number(m[2]);
      newLeft = m[4] === undefined ? 1 : Number(m[4]);
      lines.push({ type: 'hunk', text: line, oldNo: null, newNo: null });
      continue;
    }
    if (line.startsWith('rename from ')) renameFrom = line.slice(12);
    else if (line.startsWith('rename to ')) renameTo = line.slice(10);
    else if (line.startsWith('diff --git ')) { renameFrom = null; renameTo = null; }
    lines.push({ type: 'meta', text: line, oldNo: null, newNo: null });
  }
  return { lines, renameFrom, renameTo };
}

// 상태 글자 → 표시 클래스
function reviewStatusClass(status) {
  return { A: 'add', '?': 'add', D: 'del', R: 'ren' }[status] || 'mod';
}

// 검토 아이콘 — 워크트리 아이콘과 같은 외곽선 스타일(1.35px, 둥근 끝)의 인라인 SVG
function reviewIconSvg(size) {
  return `<svg width="${size}" height="${size}" viewBox="0 0 16 16" fill="none" `
    + 'stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round">'
    + '<rect x="2.5" y="2" width="11" height="12" rx="1.5"/>'
    + '<line x1="5.5" y1="6" x2="10.5" y2="6"/><line x1="8" y1="3.8" x2="8" y2="8.2"/>'
    + '<line x1="5.5" y1="11" x2="10.5" y2="11"/></svg>';
}

// ── 여기서부터는 UI (App 메서드) ──
Object.assign(App, {
  showReviewModal(project) {
    const cwd = project.path;
    const st = { data: null, sel: null, checked: new Set(), checkedInit: false, prUrl: null, busy: false, seq: 0 };

    App.modal(`
      <h3>${tr('변경 검토 — {name}', { name: escapeHtml(project.name) })}</h3>
      <div class="rv-head">
        <span id="rv-info" class="rv-info"></span>
        <button id="rv-refresh" title="${tr('변경 목록 새로고침')}">⟳</button>
      </div>
      <div class="rv-body">
        <div class="rv-files" id="rv-files"></div>
        <div class="rv-diff-wrap">
          <div class="rv-diff-note" id="rv-note"></div>
          <div class="rv-diff" id="rv-diff"></div>
        </div>
      </div>
      <textarea id="rv-msg" class="rv-msg" rows="2" placeholder="${tr('커밋 메시지')}"></textarea>
      <div class="modal-actions rv-actions">
        <span class="rv-state" id="rv-state"></span>
        <button id="rv-pr" class="hidden">${tr('PR 만들기')}</button>
        <button id="rv-push">${tr('Push')}</button>
        <button id="rv-commit" class="primary">${tr('커밋')}</button>
        <button id="rv-close">${tr('닫기')}</button>
      </div>`,
      (m, close) => {
        const $ = (id) => m.querySelector('#' + id);
        const infoEl = $('rv-info');
        const filesEl = $('rv-files');
        const diffEl = $('rv-diff');
        const noteEl = $('rv-note');
        const msgEl = $('rv-msg');
        const stateEl = $('rv-state');
        const commitBtn = $('rv-commit');
        const pushBtn = $('rv-push');
        const prBtn = $('rv-pr');

        const setState = (text, warn) => {
          stateEl.textContent = text || '';
          stateEl.className = 'rv-state' + (warn ? ' warn' : '');
        };
        const syncButtons = () => {
          const d = st.data;
          commitBtn.disabled = st.busy || !d || !st.checked.size || !msgEl.value.trim();
          pushBtn.disabled = st.busy || !d || d.branch === 'HEAD';
          prBtn.classList.toggle('hidden', !st.prUrl);
        };

        function fileRow(f, scope) {
          const row = document.createElement('div');
          const active = st.sel && st.sel.scope === scope && st.sel.path === f.path;
          row.className = 'rv-file' + (active ? ' active' : '');
          if (scope === 'working') {
            const cb = document.createElement('input');
            cb.type = 'checkbox';
            cb.checked = st.checked.has(f.path);
            cb.onclick = (e) => e.stopPropagation();
            cb.onchange = () => {
              if (cb.checked) st.checked.add(f.path); else st.checked.delete(f.path);
              syncButtons();
            };
            row.appendChild(cb);
          }
          const badge = document.createElement('span');
          badge.className = 'rv-badge ' + reviewStatusClass(f.status);
          badge.textContent = f.status;
          row.appendChild(badge);
          const name = document.createElement('span');
          name.className = 'rv-name';
          name.textContent = f.path;
          name.title = f.origPath ? `${f.origPath} → ${f.path}` : f.path;
          row.appendChild(name);
          const stat = document.createElement('span');
          stat.className = 'rv-stat';
          const a = document.createElement('span');
          a.className = 'rv-plus';
          a.textContent = `+${f.added}`;
          const d = document.createElement('span');
          d.className = 'rv-minus';
          d.textContent = `\u2212${f.deleted}`;
          stat.append(a, ' ', d);
          row.appendChild(stat);
          row.onclick = () => { st.sel = { scope, path: f.path }; renderFiles(); loadDiff(); };
          return row;
        }

        function section(title, files, scope) {
          const head = document.createElement('div');
          head.className = 'rv-section';
          head.textContent = `${title} (${files.length})`;
          filesEl.appendChild(head);
          if (!files.length) {
            const empty = document.createElement('div');
            empty.className = 'rv-empty-sec';
            empty.textContent = tr('변경 없음');
            filesEl.appendChild(empty);
          }
          for (const f of files) filesEl.appendChild(fileRow(f, scope));
        }

        function renderFiles() {
          const d = st.data;
          filesEl.textContent = '';
          if (!d) return;
          section(tr('작업 중 변경'), d.working, 'working');
          section(tr('브랜치 커밋분 (기준 대비)'), d.committed, 'branch');
        }

        function renderInfo() {
          const d = st.data;
          if (!d) { infoEl.textContent = ''; return; }
          const parts = [tr('브랜치 {b}', { b: d.branch === 'HEAD' ? tr('(분리된 HEAD)') : d.branch })];
          parts.push(d.base ? tr('기준 {b}', { b: d.base }) : tr('기준 브랜치 없음'));
          parts.push(tr('push 안 한 커밋 {n}개', { n: d.ahead }));
          infoEl.textContent = parts.join(' · ');
        }

        function renderDiff(res) {
          diffEl.textContent = '';
          noteEl.textContent = '';
          noteEl.className = 'rv-diff-note';
          if (!res) return;
          const notes = [];
          if (res.binary) notes.push(tr('바이너리 파일 — 내용을 표시하지 않습니다'));
          if (res.truncated) notes.push(tr('diff 가 너무 커서 앞부분만 표시합니다'));
          const parsed = parseUnifiedDiff(res.diff);
          if (parsed.renameFrom && parsed.renameTo) notes.push(tr('이름 변경: {from} → {to}', { from: parsed.renameFrom, to: parsed.renameTo }));
          noteEl.textContent = notes.join(' · ');
          noteEl.classList.toggle('on', notes.length > 0);
          const frag = document.createDocumentFragment();
          for (const l of parsed.lines) {
            if (l.type === 'meta' && !res.binary && !/^(rename|similarity|new file|deleted file|old mode|new mode)/.test(l.text)) continue;
            const row = document.createElement('div');
            row.className = 'rv-line ' + l.type;
            const o = document.createElement('span');
            o.className = 'rv-no';
            o.textContent = l.oldNo == null ? '' : String(l.oldNo);
            const n = document.createElement('span');
            n.className = 'rv-no';
            n.textContent = l.newNo == null ? '' : String(l.newNo);
            const t = document.createElement('span');
            t.className = 'rv-text';
            t.textContent = (l.type === 'add' ? '+' : l.type === 'del' ? '-' : l.type === 'ctx' ? ' ' : '') + l.text;
            row.append(o, n, t);
            frag.appendChild(row);
          }
          diffEl.appendChild(frag);
        }

        async function loadDiff() {
          if (!st.sel) { renderDiff(null); return; }
          const mine = ++st.seq; // 파일을 빠르게 바꿔 누를 때 늦게 온 응답이 덮어쓰지 않게
          diffEl.textContent = '';
          noteEl.textContent = '';
          try {
            const res = await ta.reviewDiff(cwd, st.sel.path, st.sel.scope);
            if (mine === st.seq) renderDiff(res);
          } catch (e) {
            if (mine === st.seq) { renderDiff(null); noteEl.textContent = String(e); noteEl.className = 'rv-diff-note on warn'; }
          }
        }

        async function load() {
          setState(tr('불러오는 중…'));
          let d;
          try { d = await ta.reviewStatus(cwd); }
          catch (e) { st.data = null; renderInfo(); renderFiles(); renderDiff(null); setState(String(e), true); syncButtons(); return; }
          st.data = d;
          // 처음엔 전체 선택, 이후엔 사용자의 선택을 유지하되 사라진 파일은 뺀다
          const paths = new Set(d.working.map((f) => f.path));
          if (!st.checkedInit) { st.checked = new Set(paths); st.checkedInit = true; }
          else st.checked = new Set([...st.checked].filter((p) => paths.has(p)));
          const all = d.working.map((f) => ['working', f]).concat(d.committed.map((f) => ['branch', f]));
          const keep = st.sel && all.some(([s, f]) => s === st.sel.scope && f.path === st.sel.path);
          if (!keep) st.sel = all.length ? { scope: all[0][0], path: all[0][1].path } : null;
          renderInfo();
          renderFiles();
          if (!all.length) {
            renderDiff(null);
            noteEl.textContent = tr('검토할 변경이 없습니다');
            noteEl.className = 'rv-diff-note on';
          } else {
            await loadDiff();
          }
          setState('');
          syncButtons();
        }

        $('rv-refresh').onclick = load;
        $('rv-close').onclick = close;
        msgEl.oninput = syncButtons;
        prBtn.onclick = () => { if (st.prUrl) TerminalView.openExternalUrl(st.prUrl); };

        commitBtn.onclick = async () => {
          const d = st.data;
          const paths = [];
          for (const f of d.working) {
            if (!st.checked.has(f.path)) continue;
            paths.push(f.path);
            if (f.origPath) paths.push(f.origPath);
          }
          st.busy = true; syncButtons();
          setState(tr('커밋 중…'));
          try {
            await ta.reviewCommit(cwd, msgEl.value, paths);
            msgEl.value = '';
            st.prUrl = null;
            App.showToast(tr('커밋했습니다'));
          } catch (e) {
            setState(tr('⚠ 커밋 실패 — {e}', { e }), true);
            st.busy = false; syncButtons();
            return;
          }
          st.busy = false;
          await load();
        };

        pushBtn.onclick = async () => {
          st.busy = true; syncButtons();
          setState(tr('push 중…'));
          try {
            const res = await ta.reviewPush(cwd);
            st.prUrl = (res && res.prUrl) || null;
            App.showToast(st.prUrl ? tr('push 했습니다 — PR 을 만들 수 있습니다') : tr('push 했습니다'));
          } catch (e) {
            setState(tr('⚠ push 실패 — {e}', { e }), true);
            st.busy = false; syncButtons();
            return;
          }
          st.busy = false;
          await load();
        };

        load();
      },
      { full: true });
  }
});
