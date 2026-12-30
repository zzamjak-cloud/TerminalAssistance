// xterm 인스턴스 관리. 세션별 holder 를 display 토글로 전환 —
// 비활성 세션도 xterm 버퍼가 유지되므로 전환 시 리플로우/재렌더 비용이 없다.
// WebGL 렌더러는 화면에 보이는 세션에만 부착한다 — 브라우저의 WebGL 컨텍스트 수 제한(~16)
// 때문에 세션이 많아도 컨텍스트는 보이는 패널 수(단일 1, 분할 최대 6)만 쓰고,
// 화면에 없는 세션은 어차피 렌더링되지 않으므로 손해가 없다.
// 알려진 파일 확장자 목록 — 단독 파일명 링크 판정과 한국어 조사 꼬리 제거에 함께 쓴다.
const FILE_LINK_EXTS = '(?:jsx?|mjs|cjs|tsx?|py|rs|go|java|kt|c|h|cpp|cc|cxx|hpp|cs|swift|rb|php|lua'
  + '|css|scss|less|html?|xml|svg|json|jsonl|yaml|yml|toml|ini|sh|bash|zsh|bat|ps1|sql|pl'
  + '|diff|patch|md|markdown|txt|log|csv|lock|env|gitignore'
  + '|png|jpe?g|gif|bmp|webp|ico|avif|mp4|webm|mov|m4v|mp3|wav|ogg|m4a|aac|flac)';

const TerminalView = {
  views: new Map(), // sessionId → { term, fit, holder, webgl, frozen, queue }
  area: null,
  panes: [], // 분할 패널 컨테이너 (최대 3×2)
  paneContexts: [], // 패널별 상단 컨텍스트·토큰 효율 스트립
  paneSubagents: [], // 패널별 상단 서브 에이전트 상태 영역 (1에이전트 = 1라인)
  paneBodies: [], // 패널별 터미널 영역 (holder 의 부모)
  composers: [], // 패널별 프롬프트 작성기 — 패널마다 독립된 입력/예약 목록

  init() {
    this.area = document.getElementById('term-area');
    this.panes = Array.from({ length: SPLIT_MAX_PANES }, (_, i) => document.getElementById('term-pane-' + i));
    this.buildPaneShells();
    window.addEventListener('resize', () => {
      this.resizeAllComposers();
      this.fitActive();
    });
    requestAnimationFrame(() => this.resizeAllComposers());
  },

  // 각 패널 = 상단 컨텍스트 바 + 서브 에이전트 스택 + 터미널 영역 + 전용 프롬프트 작성기. 분할하면 패널마다 따로 표시·입력한다.
  buildPaneShells() {
    this.paneContexts = [];
    this.paneSubagents = [];
    this.paneBodies = [];
    this.composers = [];
    for (let i = 0; i < SPLIT_MAX_PANES; i++) {
      const pane = this.panes[i];
      const ctxBar = document.createElement('div');
      ctxBar.className = 'pane-context hidden';
      pane.appendChild(ctxBar);
      this.paneContexts.push(ctxBar);
      const subBar = document.createElement('div');
      subBar.className = 'pane-subagents hidden';
      pane.appendChild(subBar);
      this.paneSubagents.push(subBar);
      const body = document.createElement('div');
      body.className = 'pane-body';
      pane.appendChild(body);
      this.paneBodies.push(body);
      this.composers.push(this.buildComposer(i, pane));
    }
  },

  buildComposer(paneIdx, pane) {
    const root = document.createElement('div');
    root.className = 'pane-prompt hidden';
    const list = document.createElement('div');
    list.className = 'pane-prompt-list hidden';
    const compose = document.createElement('div');
    compose.className = 'pane-prompt-compose';
    const input = document.createElement('textarea');
    input.className = 'pane-prompt-input';
    input.rows = 3;
    input.spellcheck = false;
    input.disabled = true;
    input.placeholder = tr('프롬프트 입력 (Enter 줄바꿈 · Cmd/Ctrl+Enter 전송 · Shift+Enter 예약)');
    input.title = tr('Cmd/Ctrl+J — 터미널에 치던 내용을 잘라 이 입력창으로 (다시 누르면 터미널로)');
    input.setAttribute('aria-label', tr('터미널 프롬프트 입력'));
    const actions = document.createElement('div');
    actions.className = 'pane-prompt-actions';
    const mkBtn = (cls, text, title) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = cls;
      b.textContent = text;
      b.title = title;
      b.disabled = true;
      return b;
    };
    const send = mkBtn('pp-send', tr('전송'), tr('이 패널의 세션에 즉시 전송 (Cmd/Ctrl+Enter)'));
    const schedule = mkBtn('pp-schedule', tr('예약'), tr('진행 중이면 완료 후 전송'));
    const fanout = mkBtn('pp-fanout', tr('일괄'), tr('선택한 여러 세션에 즉시 전송'));
    actions.append(send, schedule, fanout);
    compose.append(input, actions);
    root.append(list, compose);
    pane.appendChild(root);

    const c = { paneIdx, root, list, input, send, schedule, fanout };
    const target = () => App.paneSessionId(paneIdx); // 전송 시점의 배정 세션을 그때그때 조회
    // xterm의 키/IME 보정과 완전히 분리해 일반 textarea의 편집 감각을 유지한다.
    input.addEventListener('keydown', (ev) => {
      if (App.handleComposerShortcut(ev)) return;
      ev.stopPropagation();
      if (ev.isComposing || ev.keyCode === 229) return;
      if (this.handleComposerEditKeys(input, ev)) return;
      // Tab/Shift+Tab = 분할 패널 순회 — 다음 패널 입력창으로 커서를 옮긴다
      if (ev.key === 'Tab' && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
        if (App.cyclePaneFocus(ev.shiftKey ? -1 : 1)) ev.preventDefault();
        return;
      }
      if (ev.key === 'Enter' && (ev.metaKey || ev.ctrlKey)) {
        ev.preventDefault();
        App.sendComposerPrompt(target());
        return;
      }
      // Shift+Enter = 예약 발송 (진행 중이면 완료 후 전송) — 예약 버튼과 동일
      if (ev.key === 'Enter' && ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
        ev.preventDefault();
        App.scheduleComposerPrompt(target());
      }
    });
    // 텍스트 붙여넣기는 기본 동작에 맡기고(실행 취소 이력 보존), 텍스트가 없을 때만
    // 네이티브 클립보드에서 이미지를 받아 저장된 PNG 경로를 삽입한다.
    input.addEventListener('paste', (ev) => {
      ev.stopPropagation();
      const text = ev.clipboardData ? ev.clipboardData.getData('text/plain') : '';
      if (text) return;
      ev.preventDefault();
      void App.pasteToComposer(target(), c, '');
    });
    input.addEventListener('keypress', (ev) => ev.stopPropagation());
    input.addEventListener('keyup', (ev) => ev.stopPropagation());
    input.addEventListener('input', () => {
      App.rememberComposerText(target(), input.value);
      this.resizeComposer(c);
    });
    // 입력창을 쓰면 그 패널이 활성 패널 — 전역 프리셋·이미지 첨부 대상이 어긋나지 않게 한다
    input.addEventListener('focus', () => App.focusPane(paneIdx));
    send.addEventListener('click', () => App.sendComposerPrompt(target()));
    schedule.addEventListener('click', () => App.scheduleComposerPrompt(target()));
    fanout.addEventListener('click', () => App.showComposerFanout(target()));
    return c;
  },

  // Windows/Linux 입력창의 커서 이동·삭제를 Mac 과 맞춘다 —
  // Ctrl+←/→ = 줄(문단) 시작/끝 (Mac 의 Cmd+←/→), Alt+←/→ = 단어 그룹 단위 (Mac 의 Opt+←/→),
  // Ctrl+Backspace = 줄 시작까지 삭제 (Mac 의 Cmd+Delete), Alt+Backspace = 단어 삭제 (Mac 의 Opt+Delete).
  // Shift+방향키 조합은 선택 확장.
  // Mac 은 Cmd+←/→ 와 Cmd+Delete 만 가로챈다 — 네이티브 동작은 줄바꿈된 화면상 줄(visual line)
  // 기준이므로, Windows 의 Ctrl 조합과 같이 문단(개행 경계) 기준으로 맞춘다.
  // 나머지(Opt+←/→, Opt+Delete)는 네이티브 동작에 맡긴다.
  // 처리했으면 true 를 반환한다 (호출부가 이후 키 처리를 건너뛰게).
  handleComposerEditKeys(input, ev) {
    const arrow = ev.key === 'ArrowLeft' || ev.key === 'ArrowRight';
    if (!arrow && ev.key !== 'Backspace') return false; // Mac 의 Delete 키도 'Backspace'
    // lineMove = 줄(문단) 단위 조합인가 (Mac: Cmd, 그 외: Ctrl)
    let lineMove;
    if (App.state.platform === 'macos') {
      if (!ev.metaKey || ev.ctrlKey || ev.altKey) return false;
      lineMove = true;
    } else {
      // Ctrl 또는 Alt 중 정확히 하나만 — Ctrl+Alt 동시(AltGr)는 건드리지 않는다
      if (ev.metaKey || ev.ctrlKey === ev.altKey) return false;
      lineMove = ev.ctrlKey;
    }
    const v = input.value;
    // 줄 시작/끝 — 캐럿이 있는 줄의 개행 경계까지
    // (lastIndexOf 는 음수 fromIndex 를 0 으로 취급하므로 캐럿 0 은 따로 처리)
    const lineStart = (p) => (p === 0 ? 0 : v.lastIndexOf('\n', p - 1) + 1);
    const lineEnd = (p) => { const nl = v.indexOf('\n', p); return nl < 0 ? v.length : nl; };
    // 단어 그룹 — 공백을 건너뛴 뒤 같은 종류(단어/기호) 묶음의 경계까지
    const isWord = (ch) => /[\p{L}\p{N}_]/u.test(ch);
    const wordLeft = (p) => {
      let i = p;
      while (i > 0 && /\s/.test(v[i - 1])) i--;
      if (i > 0) {
        const w = isWord(v[i - 1]);
        while (i > 0 && !/\s/.test(v[i - 1]) && isWord(v[i - 1]) === w) i--;
      }
      return i;
    };
    const wordRight = (p) => {
      let i = p;
      while (i < v.length && /\s/.test(v[i])) i++;
      if (i < v.length) {
        const w = isWord(v[i]);
        while (i < v.length && !/\s/.test(v[i]) && isWord(v[i]) === w) i++;
      }
      return i;
    };

    if (ev.key === 'Backspace') {
      if (ev.shiftKey) return false; // Shift 변형은 손대지 않는다
      // 선택이 있으면 선택 삭제(기본 동작)에 맡긴다
      if (input.selectionStart !== input.selectionEnd) return false;
      ev.preventDefault(); // 기본 단어 삭제(Ctrl+Backspace)를 막고 아래 규칙으로 대체
      const pos = input.selectionStart;
      const from = lineMove ? lineStart(pos) : wordLeft(pos);
      if (from >= pos) return true; // 지울 범위 없음 (줄 시작 등)
      // execCommand 경유 삭제는 네이티브 실행 취소(undo) 이력과 input 이벤트를 보존한다
      input.setSelectionRange(from, pos);
      if (!(document.execCommand && document.execCommand('delete'))) {
        input.setRangeText('', from, pos, 'end');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      }
      return true;
    }

    // ── 방향키 이동 ──
    ev.preventDefault();
    const left = ev.key === 'ArrowLeft';
    // 선택이 있으면 이동 중인 쪽(focus) 끝을 기준으로 계산한다
    const backward = input.selectionDirection === 'backward';
    const focusPos = backward ? input.selectionStart : input.selectionEnd;
    const pos = lineMove
      ? (left ? lineStart(focusPos) : lineEnd(focusPos))
      : (left ? wordLeft(focusPos) : wordRight(focusPos));
    if (ev.shiftKey) {
      const anchor = backward ? input.selectionEnd : input.selectionStart;
      if (pos < anchor) input.setSelectionRange(pos, anchor, 'backward');
      else input.setSelectionRange(anchor, pos, 'forward');
    } else {
      input.setSelectionRange(pos, pos);
    }
    return true;
  },

  // 세션이 보이는 패널의 작성기 (보이지 않으면 null)
  composerForSession(sid) {
    const idx = App.paneIndexForSession(sid);
    return idx >= 0 ? this.composers[idx] || null : null;
  },

  // ── 터미널 입력 라인 추적 (Cmd/Ctrl+J 잘라내기용) ──
  // 셸·TUI 의 입력 버퍼는 앱이 읽을 수 없으므로, PTY 로 나가는 사용자 입력을 그대로
  // 누적해 "지금 입력 라인에 무엇을 쳤는가"를 따라간다. 라인 편집을 정확히 재현할 수
  // 없는 입력(방향키·Tab 완성·기타 제어문자)이 오면 추적을 포기한다(invalid) —
  // 잘라내기는 추적이 유효할 때만 하고, 확신이 없으면 커서만 옮긴다.
  TYPED_LINE_LIMIT: 4000, // 이보다 길어지면 추적 포기 (백스페이스 폭탄 방지)

  noteTypedData(id, data) {
    const v = this.views.get(id);
    if (!v || !data) return;
    // 브래킷 붙여넣기는 감싼 시퀀스를 벗기고 본문만 본다 (붙여넣은 텍스트도 입력 라인의 일부)
    const bracketed = /^\x1b\[200~([\s\S]*)\x1b\[201~$/.exec(data);
    const text = bracketed ? bracketed[1] : data;
    if (text === '\r' || text === '\n' || text === '\r\n') {
      // 추적이 깨진 줄(↑ 기록·Tab 완성)은 무엇을 실행했는지 모르므로 '에이전트 아님'으로 알린다
      if (!v.typedValid) this.noteSubmittedLine(id, '');
      else if (v.typedText.trim()) this.noteSubmittedLine(id, v.typedText);
      this.resetTypedLine(id);
      return;
    }
    if (text === '\x7f' || text === '\b') { // 한 글자 지우기
      if (!v.typedValid) return;
      const chars = Array.from(v.typedText);
      chars.pop();
      v.typedText = chars.join('');
      return;
    }
    if (text === '\x15' || text === '\x03') { this.resetTypedLine(id); return; } // Ctrl+U/Ctrl+C = 라인 비움
    if (/[\x00-\x1f\x7f]/.test(text)) { this.invalidateTypedLine(id); return; }
    if (!v.typedValid) return;
    v.typedText += text;
    if (v.typedText.length > this.TYPED_LINE_LIMIT) this.invalidateTypedLine(id);
  },

  // 셸에서 낸 줄을 백엔드에 알린다 — 에이전트 실행 줄이면 기억(업데이트 재시작 후 같은 플래그로 이어 실행),
  // 그 밖의 줄이면 지운다. Enter 를 PTY 로 보내기 전에 불러야 한다: 백엔드는 셸이 전경일 때만 받는데,
  // 늦으면 에이전트가 이미 전경이다.
  // 백엔드 에이전트 목록(src-tauri/src/agents.rs)의 실행 명령과 맞춘다 — 최종 판정은 백엔드가 한다
  AGENT_LINE_RE: /^\s*(claude|codex|gemini|opencode|agy|cursor-agent|copilot)(\s|$)/,
  noteSubmittedLine(id, line) {
    const text = String(line || '');
    const agentLine = this.AGENT_LINE_RE.test(text) ? text.trim() : '';
    Promise.resolve(ta.noteAgentCommand(id, agentLine)).catch(() => {});
    if (agentLine && typeof App !== 'undefined' && App.scheduleContextProbe) {
      App.scheduleContextProbe(id);
    }
  },

  // 라인이 비워졌다(전송·Ctrl+U 등) — 빈 상태에서 다시 정확히 추적할 수 있다
  resetTypedLine(id) {
    const v = this.views.get(id);
    if (!v) return;
    v.typedText = '';
    v.typedValid = true;
  },

  // 라인 상태를 알 수 없게 됐다 — 다음 전송(Enter)까지 잘라내기를 하지 않는다
  invalidateTypedLine(id) {
    const v = this.views.get(id);
    if (!v) return;
    v.typedText = '';
    v.typedValid = false;
  },

  // 입력 라인에 치던 내용을 잘라낸다 — 터미널에서 지우고 그 문자열을 돌려준다.
  // 추적이 유효하고 화면의 커서 줄 끝이 추적 내용과 맞을 때만 실행하며, 아니면 ''.
  cutTypedLine(id) {
    const v = this.views.get(id);
    if (!v) return '';
    v.cutFailReason = '';
    if (!v.typedValid) { v.cutFailReason = 'invalid'; return ''; }
    if (!v.typedText) return ''; // 추적상 입력 라인이 비어 있다 — 알릴 것도 없다
    const text = v.typedText;
    if (!this._typedLineOnScreen(v, text)) {
      v.cutFailReason = 'mismatch';
      // 진단용 — 무엇을 무엇과 비교했는지 남긴다 (F12 → Console 에서 '[ta-cut]' 검색)
      try {
        const b2 = v.term.buffer.active;
        const rows2 = v.term.rows || 24;
        const bottom2 = Math.min(b2.length - 1, b2.baseY + rows2 - 1);
        const seen = [];
        for (let y = bottom2; y >= Math.max(0, bottom2 - rows2 + 1) && seen.length < 8; y--) {
          const ln = b2.getLine(y);
          const t2 = ln ? ln.translateToString(true) : '';
          if (t2.trim()) seen.push(t2);
        }
        console.warn('[ta-cut] 화면 불일치', JSON.stringify({
          typed: text, cursorRow: b2.cursorY, baseY: b2.baseY, len: b2.length, lines: seen
        }));
      } catch (_) {}
      return '';
    }
    // 커서는 항상 입력 끝에 있다 (방향키가 오면 추적을 포기했으므로) → 글자 수만큼 백스페이스
    ta.write(id, '\x7f'.repeat(Array.from(text).length));
    this.resetTypedLine(id);
    return text;
  },

  // 주어진 텍스트가 지금 입력 상자(또는 셸 입력 라인)에 떠 있는가.
  // 예약 큐가 '붙여넣기가 실제로 들어갔는지'를 확인하는 데 쓴다.
  textOnInputLine(id, text) {
    const v = this.views.get(id);
    if (!v || !text) return false;
    return this._typedLineOnScreen(v, String(text));
  },

  // Claude Code 입력상자에 긴 붙여넣기를 접어 둔 표지 '[Pasted text #N]' 가 있는가.
  // 대화 기록 쪽 표지를 잘못 잡으면 큐가 멈추므로, 입력상자 — 화면 아래쪽에서 찾은
  // 가로 테두리(───) 두 줄 사이 — 만 본다. 테두리를 못 찾으면 false (판정 보류).
  pastePlaceholderOnScreen(id) {
    const v = this.views.get(id);
    const b = v && v.term.buffer && v.term.buffer.active;
    if (!b) return false;
    const rows = v.term.rows || 24;
    const bottom = Math.min(b.length - 1, b.baseY + rows - 1);
    const top = Math.max(0, bottom - rows + 1);
    const text = (y) => { const line = b.getLine(y); return line ? line.translateToString(true) : ''; };
    const isRule = (s) => /^\s*─{10,}\s*$/.test(s);
    let lower = -1;
    for (let y = bottom; y >= top; y--) {
      if (!isRule(text(y))) continue;
      if (lower < 0) { lower = y; continue; }
      for (let i = y + 1; i < lower; i++) {
        if (/\[Pasted text #\d+/.test(text(i))) return true;
      }
      return false;
    }
    return false;
  },

  // 사용자가 치다 만 잔여 입력 ('' = 없음). 추적이 유효하고 화면에서도 확인될 때만 인정한다 —
  // 예약 큐는 이게 비어 있을 때만 붙여넣는다 (남의 입력 위에 절대 겹쳐 쓰지 않는다).
  pendingTypedLine(id) {
    const v = this.views.get(id);
    if (!v || !v.typedValid || !v.typedText || !v.typedText.trim()) return '';
    return this._typedLineOnScreen(v, v.typedText) ? v.typedText : '';
  },

  // 마지막 cutTypedLine 이 잘라내지 못한 까닭 ('' = 잘라낼 것이 없었거나 성공)
  cutFailReason(id) {
    const v = this.views.get(id);
    return v ? (v.cutFailReason || '') : '';
  },

  // 커서가 있는 논리 줄(래핑 포함)의 끝이 추적 문자열의 끝과 겹치는지 확인한다.
  // 프롬프트 기호(`>`·`$`)는 앞쪽이라 비교에 걸리지 않고, TUI 입력 상자의 오른쪽
  // 테두리(│)와 여백은 뒤에서 떼어낸다. 겹치지 않으면 이미 전송됐거나 화면이 바뀐 것.
  _typedLineOnScreen(v, text) {
    const b = v.term.buffer && v.term.buffer.active;
    if (!b) return false;
    // 줄 끝 공백은 화면에서 확인할 수 없다(줄 끝 여백과 구분 불가) → 비교는 공백을 뗀 값으로.
    // 지우는 분량은 원본 그대로이므로 공백까지 함께 옮겨진다.
    const probe = text.replace(/\s+$/, '');
    if (!probe) return false; // 공백만 쳤다면 옮길 것이 없다
    const rows = v.term.rows || 24;
    const bottom = Math.min(b.length - 1, b.baseY + rows - 1);
    const top = Math.max(0, bottom - rows + 1);
    const cursorRow = b.baseY + b.cursorY;
    // 셸이라면 입력 라인은 커서 줄이다. 그런데 Ink 계열 TUI(Claude Code·Codex)는 실제
    // 커서를 숨기고 자체 커서를 그리며, 대체 버퍼 위쪽부터 프레임을 그려 화면 아래쪽이
    // 빈 줄로 남는다 → 커서 줄을 먼저 보고, 이어서 화면 전체를 아래에서 위로 훑는다
    // (아래쪽 일치를 먼저 채택 = 대화 기록보다 입력 상자를 우선).
    if (cursorRow >= top && cursorRow <= bottom && this._rowMatchesTyped(b, cursorRow, probe)) return true;
    for (let y = bottom; y >= top; y--) {
      if (y !== cursorRow && this._rowMatchesTyped(b, y, probe)) return true;
    }
    return false;
  },

  _rowMatchesTyped(b, y, text) {
    let start = y;
    for (let k = 0; k < 8; k++) { // 래핑된 앞줄 잇기 (셸에서 긴 입력이 여러 줄로 접힐 때)
      const line = b.getLine(start);
      if (!line || !line.isWrapped || start === 0) break;
      start--;
    }
    let joined = '';
    for (let i = start; i <= y; i++) {
      const line = b.getLine(i);
      if (line) joined += line.translateToString(i === y); // 마지막 줄만 우측 공백 제거
    }
    const tail = joined.replace(/[\s─-╿|]+$/, '');
    if (!tail) return false;
    // ① 줄에 추적 내용 전체가 보이는 경우 — 바로 앞이 프롬프트 경계인지까지 본다.
    //    출력 문자열의 끝 몇 글자가 우연히 맞아 엉뚱한 줄을 지우는 일을 막는다.
    if (tail.endsWith(text)) {
      const before = tail.slice(0, tail.length - text.length);
      return /^\s*$/.test(before) || /[>$#%:❯›│|\]]\s*$/.test(before);
    }
    // ② TUI 입력 상자가 여러 줄로 접어 뒷부분만 보이는 경우 — 보이는 조각이 추적 내용의
    //    끝과 이어지면 인정한다. 조각 앞머리의 상자 테두리·여백만 몇 글자 흘려 맞춰 본다.
    const chars = Array.from(tail);
    for (let skip = 1; skip <= 4 && skip < chars.length; skip++) {
      const frag = chars.slice(skip).join('');
      if (Array.from(frag).length >= 12 && text.endsWith(frag)) return true;
    }
    // ③ TUI 가 입력 상자 안에서 직접 줄을 넘겨 그린 경우 (agy 등 — 버퍼에 이어진 줄 표시가 없다).
    //    위로 몇 줄을 이어 붙여 공백·상자 테두리를 빼고 비교한다 (줄을 넘긴 자리의 공백이 사라지므로).
    const squash = (s) => s.replace(/[\s─-╿|]+/g, '');
    const want = squash(text);
    if (Array.from(want).length < 8) return false;
    let acc = '';
    for (let i = y; i >= Math.max(0, y - 8); i--) {
      const line = b.getLine(i);
      if (!line) break;
      acc = squash(line.translateToString(true)) + acc;
      if (i < y && acc.endsWith(want)) {
        const before = acc.slice(0, acc.length - want.length);
        return before === '' || /[>$#%:❯›\]]$/.test(before);
      }
    }
    return false;
  },

  // 화면 끝에서 최대 maxLines 줄을 텍스트 배열로 읽는다 (0턴 Claude 배너 모델 버전 보조 감지용)
  recentScreenLines(sessionId, maxLines) {
    const v = this.views.get(sessionId);
    const b = v && v.term && v.term.buffer && v.term.buffer.active;
    if (!b) return [];
    const limit = Math.max(1, maxLines || 40);
    const end = b.baseY + b.rows;
    const start = Math.max(0, end - limit);
    const out = [];
    for (let y = start; y < end; y++) {
      const line = b.getLine(y);
      if (line) {
        const text = line.translateToString(true);
        if (text && text.trim()) out.push(text);
      }
    }
    return out;
  },

  // 입력 내용에 따라 높이 자동 조절 — 상한은 그 패널 높이의 절반
  resizeComposer(c) {
    if (!c || !c.input) return;
    const input = c.input;
    // 숨겨진 상태(부팅 직후 등)에선 scrollHeight 가 0 이라 계산하면 쪼그라든 높이가
    // 인라인으로 박제된다 — 인라인 높이를 지워 rows 기본 크기로 되돌리고,
    // 표시된 뒤(syncComposerStates)에 다시 계산한다.
    if (!input.offsetParent) {
      input.style.height = '';
      input.style.overflowY = 'hidden';
      return;
    }
    const previousHeight = input.offsetHeight;
    input.style.height = 'auto';
    const style = getComputedStyle(input);
    const borderHeight = parseFloat(style.borderTopWidth) + parseFloat(style.borderBottomWidth);
    const contentHeight = input.scrollHeight + borderHeight;
    const paneHeight = this.panes[c.paneIdx] ? this.panes[c.paneIdx].clientHeight : 0;
    const maxHeight = Math.max(56, Math.floor((paneHeight || window.innerHeight) * 0.5));
    input.style.height = `${Math.min(contentHeight, maxHeight)}px`;
    input.style.overflowY = contentHeight > maxHeight ? 'auto' : 'hidden';
    if (input.offsetHeight !== previousHeight) this.fitActive();
  },

  resizeAllComposers() {
    for (const c of this.composers) this.resizeComposer(c);
  },

  // 패널별 작성기 활성/잠금 + 그 패널 세션의 작성 중 텍스트 복원
  syncComposerStates(opts) {
    const enabled = App.isPromptInputEnabled();
    let layoutChanged = false;
    for (let i = 0; i < SPLIT_MAX_PANES; i++) {
      const c = this.composers[i];
      if (!c) continue;
      const sid = App.paneSessionId(i);
      const live = !!(sid && this.views.has(sid));
      const wasHidden = c.root.classList.contains('hidden');
      const visible = live && enabled;
      c.root.classList.toggle('hidden', !visible);
      if (wasHidden !== !visible) layoutChanged = true;
      for (const el of [c.input, c.send, c.schedule, c.fanout]) el.disabled = !visible;
      const text = live ? (App._composerTexts.get(sid) || '') : '';
      if (c.input.value !== text) {
        c.input.value = text;
        this.resizeComposer(c);
      } else if (visible && wasHidden) {
        this.resizeComposer(c); // 숨김 중엔 높이 계산이 불가 — 처음 보일 때 기본/실측 높이로 재계산
      }
    }
    App.renderComposerQueue();
    if (layoutChanged) this.fitActive();
    if (opts && opts.noFocus) return;
    const focused = App.isSplit && App.isSplit() ? App.split.focused : 0;
    const fc = this.composers[focused];
    if (fc && !fc.input.disabled) fc.input.focus();
    else this.focusTerminal(App.paneSessionId(focused));
  },

  ansiColor(index) {
    const basic = [
      '#2e3436', '#cc0000', '#4e9a06', '#c4a000', '#3465a4', '#75507b', '#06989a', '#d3d7cf',
      '#555753', '#ef2929', '#8ae234', '#fce94f', '#729fcf', '#ad7fa8', '#34e2e2', '#eeeeec'
    ];
    if (index >= 0 && index < 16) return basic[index];
    if (index >= 16 && index <= 231) {
      const n = index - 16;
      const level = [0, 95, 135, 175, 215, 255];
      const r = level[Math.floor(n / 36)];
      const g = level[Math.floor((n % 36) / 6)];
      const b = level[n % 6];
      return `rgb(${r}, ${g}, ${b})`;
    }
    if (index >= 232 && index <= 255) {
      const gray = 8 + (index - 232) * 10;
      return `rgb(${gray}, ${gray}, ${gray})`;
    }
    return null;
  },

  _rgbColor(value) {
    const n = Number(value) >>> 0;
    return '#' + (n & 0xffffff).toString(16).padStart(6, '0');
  },

  _cellColor(cell, kind, term, bold) {
    const cap = kind === 'fg' ? 'Fg' : 'Bg';
    const theme = (term.options && term.options.theme) || {};
    const themeFallback = Theme.termTheme();
    const fallback = kind === 'fg'
      ? (theme.foreground || themeFallback.foreground)
      : (theme.background || themeFallback.background);
    try {
      if (typeof cell[`is${cap}RGB`] === 'function' && cell[`is${cap}RGB`]()) {
        return this._rgbColor(cell[`get${cap}Color`]());
      }
      if (typeof cell[`is${cap}Palette`] === 'function' && cell[`is${cap}Palette`]()) {
        let index = cell[`get${cap}Color`]();
        if (kind === 'fg' && bold && index < 8 && term.options.drawBoldTextInBrightColors !== false) index += 8;
        return this.ansiColor(index) || fallback;
      }
    } catch (_) {}
    return fallback;
  },

  _cellStyle(cell, term) {
    const bold = !!(cell.isBold && cell.isBold());
    let fg = this._cellColor(cell, 'fg', term, bold);
    let bg = this._cellColor(cell, 'bg', term, false);
    if (cell.isInverse && cell.isInverse()) [fg, bg] = [bg, fg];
    const styles = [`color: ${fg}`, `background-color: ${bg}`];
    if (bold) styles.push('font-weight: 700');
    if (cell.isItalic && cell.isItalic()) styles.push('font-style: italic');
    if (cell.isDim && cell.isDim()) styles.push('opacity: 0.6');
    const decorations = [];
    if (cell.isUnderline && cell.isUnderline()) decorations.push('underline');
    if (cell.isStrikethrough && cell.isStrikethrough()) decorations.push('line-through');
    if (decorations.length) styles.push(`text-decoration: ${decorations.join(' ')}`);
    return styles.join('; ');
  },

  _escapeSelectionHtml(text) {
    return String(text).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  },

  _selectionTokensToHtml(lines) {
    return lines.map((tokens) => {
      let html = '', style = null, text = '';
      const flush = () => {
        if (!text) return;
        const escaped = this._escapeSelectionHtml(text);
        html += style ? `<span style="${style}">${escaped}</span>` : escaped;
        text = '';
      };
      for (const token of tokens) {
        if (token.style !== style) {
          flush();
          style = token.style;
        }
        text += token.text;
      }
      flush();
      return html;
    }).join('\n');
  },

  _selectionCandidate(term, position, coordinateOffset) {
    const buffer = term.buffer && term.buffer.active;
    if (!buffer || !position) return null;
    const sx = Math.max(0, position.start.x + coordinateOffset);
    const sy = Math.max(0, position.start.y + coordinateOffset);
    const ex = Math.max(0, position.end.x + coordinateOffset);
    const ey = Math.max(0, position.end.y + coordinateOffset);
    if (ey < sy) return null;
    const logicalLines = [];
    for (let y = sy; y <= ey; y++) {
      const line = buffer.getLine(y);
      if (!line) return null;
      const from = y === sy ? sx : 0;
      const to = y === ey ? ex : term.cols;
      const tokens = [];
      for (let x = from; x < to; x++) {
        const cell = line.getCell(x);
        if (!cell) continue;
        const width = typeof cell.getWidth === 'function' ? cell.getWidth() : 1;
        if (width === 0) continue; // 와이드문자 후속 셀은 첫 셀에서 이미 포함된다
        const chars = (cell.getChars && cell.getChars()) || ' ';
        tokens.push({ text: chars.replace(/\u00a0/g, ' '), style: this._cellStyle(cell, term) });
      }
      // xterm getSelection()과 같이 각 물리 줄 끝의 빈 셀은 제거한다.
      while (tokens.length && /^[ ]+$/.test(tokens[tokens.length - 1].text)) tokens.pop();
      if (y === sy || !line.isWrapped || !logicalLines.length) logicalLines.push(tokens);
      else logicalLines[logicalLines.length - 1].push(...tokens);
    }
    return {
      text: logicalLines.map((tokens) => tokens.map((token) => token.text).join('')).join('\n'),
      html: this._selectionTokensToHtml(logicalLines)
    };
  },

  serializeSelectionHtml(term, plainText) {
    const plain = String(plainText || '').replace(/\r\n/g, '\n');
    if (!plain || typeof term.getSelectionPosition !== 'function') return '';
    const position = term.getSelectionPosition();
    // 공개 좌표는 1-based이므로 먼저 -1 변환한다. 엔진 차이는 plain 정합성 검사로 폴백한다.
    const candidates = [this._selectionCandidate(term, position, -1), this._selectionCandidate(term, position, 0)];
    const matched = candidates.find((candidate) => candidate && candidate.text === plain);
    const content = matched ? matched.html : this._escapeSelectionHtml(plain);
    return `<pre style="margin: 0; white-space: pre-wrap">${content}</pre>`;
  },

  copySelectionAsHtml(term, ev) {
    if (!ev.clipboardData || typeof term.getSelection !== 'function') return false;
    const plain = term.getSelection();
    if (!plain) return false;
    try {
      const html = this.serializeSelectionHtml(term, plain);
      if (!html) return false;
      ev.clipboardData.setData('text/plain', plain);
      ev.clipboardData.setData('text/html', html);
      ev.preventDefault();
      return true;
    } catch (_) {
      // 기본 xterm plain copy가 계속 동작하도록 실패 시 이벤트를 취소하지 않는다.
      return false;
    }
  },

  // ── 드래그 선택 자동 스크롤 틱 (50ms interval) ──
  // 포인터가 holder 위/아래로 벗어난 거리에 비례해 스크롤하고, xterm 내부 selection
  // service 의 선택 끝을 뷰포트 경계로 확장한다 (xterm _dragScroll 과 같은 규칙).
  _dragSelectionAutoScroll(id, state) {
    const v = this.views.get(id);
    if (!v || !state.active) return;
    const term = v.term;
    let svc = null;
    try { svc = term._core && term._core._selectionService; } catch (_) {}
    // 드래그 "선택" 중일 때만 — 단순 클릭·포커스 이동·스크롤바 드래그에는 개입하지 않는다.
    // _dragScrollIntervalTimer 는 선택 mousedown 에 설정되고 mouseup 에 undefined 로
    // 리셋되므로, 이전 선택이 남은 채 다른 드래그를 할 때의 오동작을 막는 정확한 신호다.
    if (!svc || !svc._model || !svc._model.selectionStart) return;
    if (svc._dragScrollIntervalTimer === undefined) return;
    if (svc._dragScrollAmount) return; // 내장 자동 스크롤이 이미 동작 중 — 이중 스크롤 방지
    const rect = v.holder.getBoundingClientRect();
    let over = 0;
    if (state.y > rect.bottom) over = state.y - rect.bottom;
    else if (state.y < rect.top) over = state.y - rect.top;
    if (!over) return;
    // 벗어난 거리 50px 상한, 틱당 최대 15줄 — xterm 내장과 같은 가감속
    const t = Math.min(Math.max(over, -50), 50) / 50;
    const amount = (t > 0 ? 1 : -1) + Math.round(14 * t);
    const b = term.buffer && term.buffer.active;
    if (!b) return;
    try {
      term.scrollLines(amount);
      svc._model.selectionEnd = amount > 0
        ? [term.cols, Math.min(b.viewportY + term.rows, b.baseY + term.rows - 1)]
        : [0, b.viewportY];
      svc.refresh();
    } catch (_) {}
  },

  // ── 파일 경로 링크 감지 ──
  // ① 구분자를 포함한 경로(상대·절대·Windows 드라이브), ② 알려진 확장자의 단독 파일명
  // (terminal-view.js 처럼 경로 없이 언급된 파일), ③ :줄번호가 붙은 임의 확장자 파일명.
  // 한글 등 유니코드 파일명 허용. URL(://) 은 WebLinksAddon 담당이므로 제외한다.
  FILE_LINK_RE: (() => {
    const seg = '[\\p{L}\\p{N}._$@%+~=-]';
    // 단독 파일명은 알려진 확장자만 — 일반 단어·도메인(example.com 등) 오탐 방지
    const exts = FILE_LINK_EXTS;
    return new RegExp(
      `(?:[A-Za-z]:[\\\\/]|\\\\\\\\|\\.{1,2}[\\\\/]|[\\\\/])?${seg}+(?:[\\\\/]${seg}+)+(?::\\d+(?::\\d+)?)?` +
      `|${seg}+\\.${exts}(?:(?!\\.?[\\p{L}\\p{N}])|(?=\\p{Script=Hangul}))(?::\\d+(?::\\d+)?)?` +
      `|${seg}+\\.[A-Za-z][A-Za-z0-9]{0,9}:\\d+(?::\\d+)?`,
      'giu'
    );
  })(),

  // "…design.md로 스펙을" 처럼 조사가 공백 없이 붙는 경우를 위한 꼬리 제거 패턴.
  // 경로 문자 클래스가 \p{L} 을 허용해 한글까지 경로로 삼켜지므로,
  // 알려진 확장자 바로 뒤에 붙은 한글·한자·가나 덩어리는 파일명이 아니라 조사로 보고 잘라낸다.
  FILE_LINK_TAIL_RE: new RegExp(
    '(\\.' + FILE_LINK_EXTS + ')[\\p{Script=Hangul}\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}]+$',
    'iu'
  ),

  // 터미널 링크(본문 URL·OSC 8 하이퍼링크)를 시스템 기본 브라우저로 연다.
  // http/https 만 허용 — 웹뷰가 임의 스킴 실행기를 여는 경로를 만들지 않는다.
  openExternalUrl(url) {
    let ok = false;
    try { ok = ['http:', 'https:'].includes(new URL(String(url)).protocol); } catch (_) {}
    if (!ok) return;
    ta.openUrl(String(url)).catch((err) => console.warn('링크 열기 실패:', err));
  },

  // 링크 판정 결과 캐시 — 호버마다 백엔드를 부르지 않게 (cwd + 후보 → 해석 결과)
  _linkCache: new Map(),
  LINK_CACHE_TTL: 15000,

  fileLinkProvider(term, sessionId) {
    let seq = 0;
    return {
      provideLinks: (lineNo, cb) => {
        const my = ++seq;
        let done = false;
        const reply = (links) => {
          if (done) return;
          done = true;
          // 기다리는 사이 다른 줄을 물었다면 낡은 결과로 밑줄을 긋지 않는다
          cb(my === seq && links && links.length ? links : undefined);
        };
        let p;
        try { p = this._computeFileLinks(term, sessionId, lineNo); } catch (_) { return reply(null); }
        if (!p || typeof p.then !== 'function') return reply(p);
        p.then(reply, () => reply(null));
        setTimeout(() => reply(null), 3000);
      }
    };
  },

  // 한 셀의 문자. 폭 0(와이드 문자의 뒷칸)은 '' , 빈 셀은 ' ' 로 돌려준다.
  _cellChar(line, x, cell) {
    const c = cell ? line.getCell(x, cell) : line.getCell(x);
    if (!c) return '';
    if ((typeof c.getWidth === 'function' ? c.getWidth() : 1) === 0) return '';
    const s = (c.getChars && c.getChars()) || '';
    return s === '' ? ' ' : s;
  },

  // 내용이 있는 마지막 열 (없으면 -1)
  _lastContentCol(line, cell) {
    for (let x = line.length - 1; x >= 0; x--) {
      const ch = this._cellChar(line, x, cell);
      if (ch && ch.trim()) return x;
    }
    return -1;
  },

  // 내용 뒤에 '쓰인' 공백 셀이 있는가 — Claude TUI 는 단어 경계에서 끊을 때 공백을 남긴다.
  // 지워진 빈 셀(getChars '')은 공백으로 치지 않는다.
  _hasTrailingSpace(line, lastCol, cell) {
    if (lastCol < 0 || lastCol + 1 >= line.length) return false;
    const c = cell ? line.getCell(lastCol + 1, cell) : line.getCell(lastCol + 1);
    return !!(c && c.getChars && c.getChars() === ' ');
  },

  // 터미널 래핑이 아니라 TUI(Claude Code·Codex)가 스스로 끊어 출력한 줄을 잇기 위한 판정.
  // 앞 줄이 화면 폭 가까이까지 차 있고 경로 문자로 끝나며, 다음 줄이 들여쓰기 뒤 경로 문자로
  // 시작하면 이어진 줄로 본다. 잘못 이어도 실재하지 않는 경로는 링크가 되지 않으므로 넉넉히 잇는다.
  // 반환: { skip: 다음 줄에서 건너뛸 셀 수, sep: 이을 때 끼울 문자 } 또는 null
  _softJoin(term, buf, aRow, bRow, cell) {
    const a = buf.getLine(aRow);
    const b = buf.getLine(bRow);
    if (!a || !b || b.isWrapped) return null;
    const lastCol = this._lastContentCol(a, cell);
    if (lastCol < 0) return null;
    let tail = '';
    for (let x = Math.max(0, lastCol - 128); x <= lastCol; x++) tail += this._cellChar(a, x, cell);
    const m = tail.match(/[\p{L}\p{N}._$@%+~=:\\/-]+$/u);
    if (!m || m[0].length < 2 || !/[\p{L}\p{N}]/u.test(m[0])) return null;

    let x = 0;
    let indented = false;
    while (x < b.length) {
      const ch = this._cellChar(b, x, cell);
      if (ch === '') { x++; continue; }
      if (ch === ' ') { indented = true; x++; continue; }
      break;
    }
    if (!indented || x >= b.length) return null;
    if ('│┃┆┊'.indexOf(this._cellChar(b, x, cell)) >= 0) { // 세로 장식선 한 칸은 건너뛴다
      x++;
      while (x < b.length) {
        const ch = this._cellChar(b, x, cell);
        if (ch === '' || ch === ' ') { x++; continue; }
        break;
      }
    }
    if (x >= b.length || !/[\p{L}\p{N}._$@%+~=\\/-]/u.test(this._cellChar(b, x, cell))) return null;
    // 짧게 끝난 줄은 보통 진짜 줄바꿈이다. 다만 다음 줄 첫 단어가 앞 줄 남은 폭에 들어가지 않으면
    // TUI 의 단어 단위 줄바꿈이다 ("~/Library/Application " ↵ "Support/…").
    if (lastCol + 1 < Math.max(20, Math.floor(term.cols * 0.5))) {
      let w = 0;
      for (let k = x; k < b.length; k++) {
        const ch = this._cellChar(b, k, cell);
        if (ch === ' ') break;
        w++;
      }
      if (lastCol + 2 + w <= term.cols - 2) return null;
    }
    const sep = TermLinks.joinSep(m[0], this._hasTrailingSpace(a, lastCol, cell), lastCol, term.cols);
    return { skip: x, sep, sepAt: { y: aRow, x: lastCol + 1 } };
  },

  // row 가 속한 래핑 논리 줄의 [첫 행, 끝 행]
  _wrappedRange(buf, row) {
    let start = row;
    while (start > 0) {
      const line = buf.getLine(start);
      if (!line || !line.isWrapped) break;
      start--;
    }
    let end = row;
    while (end + 1 < buf.length) {
      const line = buf.getLine(end + 1);
      if (!line || !line.isWrapped) break;
      end++;
    }
    return { start, end, skip: 0, join: null };
  },

  // 물리 줄이 아니라 래핑·TUI 줄바꿈을 이은 논리 줄 텍스트와 (코드유닛 → 버퍼 좌표) 표.
  // 와이드 문자(한글)는 셀 2칸을 차지해 문자열 인덱스 ≠ 열 이므로 좌표를 따로 기록한다.
  _logicalText(term, buf, lineNo, cell) {
    const groups = [this._wrappedRange(buf, lineNo - 1)];
    while (groups.length < 5) { // 아래쪽으로 이어붙이기
      const last = groups[groups.length - 1];
      const next = last.end + 1;
      if (next >= buf.length) break;
      const j = this._softJoin(term, buf, last.end, next, cell);
      if (!j) break;
      const g = this._wrappedRange(buf, next);
      g.skip = j.skip;
      g.join = j;
      groups.push(g);
    }
    while (groups.length < 5) { // 위쪽으로 이어붙이기
      const first = groups[0];
      const prev = first.start - 1;
      if (prev < 0) break;
      const j = this._softJoin(term, buf, prev, first.start, cell);
      if (!j) break;
      first.skip = j.skip;
      first.join = j;
      groups.unshift(this._wrappedRange(buf, prev));
    }
    // 비정상적으로 긴 논리 줄은 비용 때문에 건너뛴다
    if (groups[groups.length - 1].end - groups[0].start > 40) return null;
    let text = '';
    const map = []; // text 코드유닛 인덱스 → { y, x } (0-based 버퍼 좌표)
    for (const g of groups) {
      if (g.join && g.join.sep) { text += g.join.sep; map.push(g.join.sepAt); }
      for (let y = g.start; y <= g.end; y++) {
        const line = buf.getLine(y);
        if (!line) break;
        // 이어붙인 줄의 들여쓰기와 줄 끝 여백은 빼야 경로가 끊기지 않는다
        const from = y === g.start ? g.skip : 0;
        const to = y === g.end ? this._lastContentCol(line, cell) : line.length - 1;
        for (let x = from; x <= to; x++) {
          const chars = this._cellChar(line, x, cell);
          if (!chars) continue;
          for (let k = 0; k < chars.length; k++) map.push({ y, x });
          text += chars;
        }
      }
    }
    return { text, map };
  },

  // 화면 주변(±60행)에 GitHub 언급이 있는가 — owner/repo 축약형을 GitHub 링크로 볼지 판단
  _githubContext(buf, row, cell) {
    const from = Math.max(0, row - 60);
    const to = Math.min(buf.length - 1, row + 60);
    for (let y = from; y <= to; y++) {
      const line = buf.getLine(y);
      if (line && /github|깃허브|깃헙/i.test(line.translateToString(true))) return true;
    }
    return false;
  },

  _sessionCwd(sessionId) {
    const session = App.state.sessions.find((x) => x.id === sessionId);
    return (session && session.cwd) || App.claudeCwd() || '';
  },

  // 후보 경로들을 실제 파일·폴더로 해석 (캐시 → 남은 것만 백엔드 일괄 조회)
  async _resolveLinkPaths(cwd, paths) {
    const now = Date.now();
    const result = new Map();
    const missing = [];
    for (const p of paths) {
      const hit = this._linkCache.get(cwd + '\n' + p);
      if (hit && now - hit.t < this.LINK_CACHE_TTL) result.set(p, hit.v);
      else missing.push(p);
    }
    if (missing.length) {
      let resolved = [];
      try { resolved = await ta.resolveLinkCandidates(cwd, missing); } catch (_) {}
      if (this._linkCache.size > 3000) this._linkCache.clear();
      missing.forEach((p, i) => {
        const v = (resolved && resolved[i]) || null;
        this._linkCache.set(cwd + '\n' + p, { v, t: now });
        result.set(p, v);
      });
    }
    return result;
  },

  // 링크 후보 → 실존하는 파일·폴더, 스킴 없는 웹 주소, GitHub owner/repo, TUI 가 끊은 긴 URL.
  // 존재하지 않는 'a/b' 단어에는 밑줄을 긋지 않는다.
  async _computeFileLinks(term, sessionId, lineNo) {
    const buf = term.buffer && term.buffer.active;
    if (!buf) return null;
    const cell = typeof buf.getNullCell === 'function' ? buf.getNullCell() : null;
    const logical = this._logicalText(term, buf, lineNo, cell);
    if (!logical) return null;
    const { text, map } = logical;
    const cands = TermLinks.candidates(text, this.FILE_LINK_RE, this.FILE_LINK_TAIL_RE)
      .filter((c) => map[c.start] && map[c.end]);
    const urls = TermLinks.urls(text, (i) => (map[i] ? map[i].y : -1))
      .filter((u) => map[u.start] && map[u.end]);
    if (!cands.length && !urls.length) return null;

    const cwd = this._sessionCwd(sessionId);
    const resolved = cands.length
      ? await this._resolveLinkPaths(cwd, [...new Set(cands.map((c) => c.path))])
      : new Map();
    let ghCtx = null;
    const items = [];
    for (const c of cands) {
      const r = resolved.get(c.path);
      if (r) { items.push(Object.assign({ target: r }, c)); continue; }
      if (ghCtx === null) ghCtx = this._githubContext(buf, lineNo - 1, cell);
      const url = TermLinks.webUrlFor(c.path, ghCtx);
      if (url) items.push(Object.assign({ url }, c));
    }
    for (const u of urls) items.push(u);
    const lineRow = lineNo - 1;
    return TermLinks.pickNonOverlapping(items)
      // xterm 은 이 줄에 걸친 링크만 쓰지만, 다른 줄 링크를 섞으면 겹침 판정이 흔들린다
      .filter((it) => map[it.start].y <= lineRow && map[it.end].y >= lineRow)
      .map((it) => ({
        range: {
          start: { x: map[it.start].x + 1, y: map[it.start].y + 1 },
          end: { x: map[it.end].x + 1, y: map[it.end].y + 1 }
        },
        text: text.slice(it.start, it.end + 1),
        decorations: { pointerCursor: true, underline: true },
        activate: () => (it.url
          ? this.openExternalUrl(it.url)
          : App.openResolvedLink(it.target, it.line))
      }));
  },

  // opts.frozen: 복구(스크롤백 주입) 완료 전까지 라이브 출력을 큐에 보관
  create(session, fontSize, opts) {
    const holder = document.createElement('div');
    holder.className = 'term-holder';
    this.paneBodies[0].appendChild(holder); // 실제 패널 배치는 syncLayout 이 분할 상태에 맞춰 조정

    const term = new Terminal(Object.assign({
      fontSize: fontSize || 13,
      fontFamily: this.fontFamilyOption(),
      theme: Theme.termTheme(),
      scrollback: 5000,
      cursorBlink: false,
      // OSC 8 하이퍼링크(Codex 등이 쓰는 이스케이프)는 WebLinksAddon 이 아니라 xterm 내장
      // OscLinkProvider 가 처리한다. linkHandler 를 주지 않으면 confirm() + window.open()
      // 폴백으로 떨어져 Tauri 웹뷰에서는 아무것도 열리지 않는다 — 외부 브라우저로 연결한다.
      // file:// · 절대경로 하이퍼링크는 브라우저가 아니라 파일 미리보기로 연다.
      linkHandler: {
        // 기본값(false)이면 xterm 이 http/https 외 OSC 8 링크를 아예 등록하지 않아
        // Antigravity CLI 의 file:// 링크가 클릭 대상조차 되지 않는다. 비 http 스킴은 아래 activate 가 거른다.
        allowNonHttpProtocols: true,
        activate:(_ev, uri) => (/^(?:file:|[\\/~]|[A-Za-z]:[\\/])/.test(String(uri))
          ? App.openFileLinkPreview(session.id, String(uri))
          : this.openExternalUrl(uri))
      }
    }, this.readabilityOptions()));
    const fit = new FitAddon.FitAddon();
    term.loadAddon(fit);
    // 파일 링크 provider 를 WebLinksAddon 보다 먼저 등록한다 — xterm 은 앞선 provider 의 링크를 우선하므로,
    // TUI 가 여러 줄로 끊은 URL 의 첫 줄에서 WebLinksAddon 의 잘린 URL 이 이기지 않게 한다.
    let fileLinkDisposable = null;
    try {
      fileLinkDisposable = term.registerLinkProvider(this.fileLinkProvider(term, session.id));
    } catch (_) {}
    term.loadAddon(new WebLinksAddon.WebLinksAddon((_, url) => this.openExternalUrl(url)));
    term.open(holder);
    const richCopyHandler = (ev) => this.copySelectionAsHtml(term, ev);
    holder.addEventListener('copy', richCopyHandler, true);
    let pointerDownInTerminal = false;
    let pointerMovedInTerminal = false;
    const markSelectionStart = () => {
      pointerDownInTerminal = true;
      pointerMovedInTerminal = false;
    };
    const markSelectionMove = () => {
      if (pointerDownInTerminal) pointerMovedInTerminal = true;
    };
    const rememberSelectionChange = () => this.rememberSelectionSoon(session.id, { markAttempt: true });
    const rememberFinishedSelection = () => {
      this.rememberSelectionSoon(session.id, { markAttempt: pointerMovedInTerminal });
      pointerDownInTerminal = false;
      pointerMovedInTerminal = false;
    };
    holder.addEventListener('pointerdown', markSelectionStart, true);
    holder.addEventListener('mousedown', markSelectionStart, true);
    holder.addEventListener('pointermove', markSelectionMove, true);
    holder.addEventListener('mousemove', markSelectionMove, true);
    holder.addEventListener('pointerup', rememberFinishedSelection, true);
    holder.addEventListener('mouseup', rememberFinishedSelection, true);
    window.addEventListener('pointerup', rememberFinishedSelection, true);
    window.addEventListener('mouseup', rememberFinishedSelection, true);

    // ── 드래그 선택 자동 스크롤 ──
    // 선택 드래그 중 포인터가 터미널 위/아래 경계를 벗어나면 벗어난 거리에 비례해
    // 스크롤하며 선택 끝을 함께 확장한다. xterm 내장 자동 스크롤이 동작하는 환경에서는
    // (_dragScrollAmount 가 이미 설정됨) 이중 스크롤을 피하기 위해 개입하지 않는다.
    // window 리스너는 캡처 단계 필수 — xterm 의 document mousemove 핸들러가
    // stopImmediatePropagation 을 호출해 버블 단계 리스너에는 이벤트가 오지 않는다.
    const autoScroll = { active: false, y: 0, timer: null };
    const dragScrollMove = (ev) => { autoScroll.y = ev.clientY; };
    const dragScrollStop = () => {
      autoScroll.active = false;
      if (autoScroll.timer) { clearInterval(autoScroll.timer); autoScroll.timer = null; }
      window.removeEventListener('mousemove', dragScrollMove, true);
    };
    const dragScrollStart = (ev) => {
      if (ev.button !== 0) return;
      dragScrollStop();
      autoScroll.active = true;
      autoScroll.y = ev.clientY;
      window.addEventListener('mousemove', dragScrollMove, true);
      autoScroll.timer = setInterval(() => this._dragSelectionAutoScroll(session.id, autoScroll), 50);
    };
    holder.addEventListener('mousedown', dragScrollStart, true);
    window.addEventListener('mouseup', dragScrollStop, true);

    // ── 마우스 중간(휠) 클릭 팬 스크롤 (토글 방식) ──
    // 중간 클릭 = 시작, 다시 중간 클릭 = 종료. 버튼을 놓아도 유지된다 — 시작/종료가
    // 오직 중간 클릭 토글이어야 "멈추려는 클릭"이 새 팬 시작으로 오인되지 않는다.
    // 활성 중에는 누른 지점(기준점) 대비 포인터의 위/아래 거리에 비례해 스크롤한다.
    // 다른 버튼 클릭이나 (반동 유예 후) 휠 조작도 종료 신호다.
    const panScroll = { active: false, originY: 0, y: 0, timer: null, startedAt: 0 };
    const panMove = (ev) => { panScroll.y = ev.clientY; };
    const panStop = () => {
      if (!panScroll.active) return;
      panScroll.active = false;
      if (panScroll.timer) { clearInterval(panScroll.timer); panScroll.timer = null; }
      window.removeEventListener('mousemove', panMove, true);
      holder.classList.remove('pan-scrolling');
    };
    const panTick = () => {
      const delta = panScroll.y - panScroll.originY;
      if (Math.abs(delta) <= 8) return; // 기준점 근처 데드존 — 정지
      const lines = Math.max(-40, Math.min(40, Math.round(delta / 15)));
      if (lines) { try { term.scrollLines(lines); } catch (_) {} }
    };
    const panStart = (ev) => {
      if (ev.button !== 1) return;
      ev.preventDefault();
      ev.stopPropagation(); // xterm 의 중간클릭 처리(TUI 마우스 전달 등) 차단 — 팬 스크롤 전용
      if (panScroll.active) { panStop(); return; } // 토글 종료
      panScroll.active = true;
      panScroll.startedAt = Date.now();
      panScroll.originY = ev.clientY;
      panScroll.y = ev.clientY;
      window.addEventListener('mousemove', panMove, true);
      panScroll.timer = setInterval(panTick, 50);
      holder.classList.add('pan-scrolling');
    };
    // 다른 버튼 클릭은 팬 종료 (중간 버튼 토글은 panStart 가 처리)
    const panWindowDown = (ev) => { if (ev.button !== 1 && panScroll.active) panStop(); };
    // 휠 클릭 직후의 미세한 휠 굴림(클릭 반동)에 즉시 종료되면 팬이 죽은 것처럼 보인다
    // — 시작 후 400ms 는 휠 이벤트를 무시하고, 그 뒤의 휠 조작만 종료 신호로 본다.
    const panWheel = () => {
      if (panScroll.active && Date.now() - panScroll.startedAt > 400) panStop();
    };
    holder.addEventListener('mousedown', panStart, true);
    window.addEventListener('mousedown', panWindowDown, true);
    window.addEventListener('wheel', panWheel, { capture: true, passive: true });

    // ── 일반 버퍼의 휠 스크롤은 앱이 직접 처리한다 ──
    // xterm 은 휠을 뷰포트 DOM 의 scrollTop 에 더하고 다음 프레임의 scroll 이벤트로 버퍼를
    // 옮기는데, 새 줄이 도착할 때마다 scrollTop 을 버퍼 위치로 되돌리는 동기화(_innerRefresh)
    // 가 "다음 scroll 이벤트 하나를 무시" 플래그를 세운다. 브라우저는 한 프레임의 scrollTop
    // 변경을 scroll 이벤트 하나로 합치므로, 출력이 흐르는 동안(특히 스크롤백 5000줄이 가득
    // 차 줄마다 ydisp 가 바뀔 때) 사용자의 휠 입력이 이 플래그에 먹혀 사라진다 — 위로 굴려도
    // 제자리이거나 한 칸씩 끊기던 증상. → scrollLines 로 버퍼를 직접 옮겨 그 경로를 우회한다.
    // 줄 수 변환은 xterm 자신의 getLinesScrolled 를 빌려 감도·deltaMode·부분 누적을 그대로
    // 따른다. 대체 버퍼(alt) TUI 의 휠은 그대로 xterm(→ TUI 마우스 리포트)에 맡긴다.
    const wheelHandler = (ev) => {
      const lines = this.wheelLinesFor(term, ev);
      if (lines === null) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (lines) { try { term.scrollLines(lines); } catch (_) {} }
    };
    holder.addEventListener('wheel', wheelHandler, { capture: true, passive: false });

    // ── Shift+클릭 확장 선택 ──
    // 시작 지점 클릭(앵커 기억) → 스크롤 → Shift+클릭으로 그 지점까지 한 번에 선택.
    // xterm 내장 incremental click 에 맡길 수 없는 이유: TUI 가 마우스 트래킹을 켜면
    // (_enabled=false) 일반 클릭은 앵커를 남기지 않고, shift+클릭은 "강제 새 선택"으로
    // 처리되며 stopPropagation 까지 걸린다. → 캡처 단계에서 클릭 좌표를 직접 기억하고
    // shift+클릭 시 선택 모델을 앱이 구성한다 (xterm 의 mousedown 처리는 차단).
    const shiftClick = { anchor: null };
    const shiftClickHandler = (ev) => {
      if (ev.button !== 0) return;
      let svc = null;
      try { svc = term._core && term._core._selectionService; } catch (_) {}
      if (!svc || !svc._model) return;
      let coords = null;
      try { coords = svc._getMouseBufferCoords(ev) || null; } catch (_) {}
      if (!ev.shiftKey) {
        shiftClick.anchor = coords; // 일반 클릭 = 앵커 갱신 (화면 표시는 없지만 기억한다)
        // 일반 클릭은 기존 선택을 해제한다 (표준 동작). TUI 마우스 트래킹 중에는 xterm 의
        // 클릭 처리(_handleSingleClick)가 실행되지 않고, 마우스 리포트를 사용자 입력에서
        // 제외하면서 리포트 경유 해제도 사라졌으므로 앱이 직접 재현해야 한다.
        // term.clearSelection() 만 호출 — 최근 선택 캐시(계획 저장·메뉴용)는 보존한다.
        if (typeof term.hasSelection === 'function' && term.hasSelection()) {
          try { term.clearSelection(); } catch (_) {}
        }
        return;
      }
      // 드래그 선택이 남긴 시작점이 있으면 그것을, 없으면 직전 클릭 앵커를 사용
      const anchor = svc._model.selectionStart || shiftClick.anchor;
      if (!anchor || !coords) return;
      ev.preventDefault();
      ev.stopPropagation(); // xterm 의 mousedown(새 선택 시작·TUI 마우스 전달)이 덮지 않게
      try {
        svc._model.isSelectAllActive = false;
        svc._model.selectionStartLength = 0;
        svc._activeSelectionMode = 0;
        svc._model.selectionStart = anchor;
        svc._model.selectionEnd = coords;
        svc.refresh(true);
      } catch (_) {}
      // preventDefault 로 막힌 포커스 이동을 직접 수행 — 일반 클릭과 같은 활성 선택 색으로
      // 렌더되고, 곧바로 Ctrl+C 복사도 동작한다.
      try { term.focus(); } catch (_) {}
      this.rememberSelectionSoon(session.id, { markAttempt: true });
    };
    holder.addEventListener('mousedown', shiftClickHandler, true);

    // 선택이 있는 상태의 우클릭은 컨텍스트 메뉴 전용 — xterm(TUI 마우스 리포트)으로
    // 보내지 않는다. contextmenu 이벤트는 별개로 발생하므로 메뉴는 정상 표시된다.
    const rightDownHandler = (ev) => {
      if (ev.button !== 2) return;
      const target = ev.target;
      if (!target || !holder.contains(target)) return;
      if (typeof term.hasSelection === 'function' && term.hasSelection()) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
      }
    };
    window.addEventListener('pointerdown', rightDownHandler, true);
    window.addEventListener('mousedown', rightDownHandler, true);

    // ── 우클릭 컨텍스트 메뉴 (복사 · 메모에 등록하기) ──
    const contextMenuHandler = (ev) => {
      ev.preventDefault();
      this.rememberSelection(session.id, {});
      App.showTerminalContextMenu(ev, session.id);
    };
    holder.addEventListener('contextmenu', contextMenuHandler);

    // ── 파일 경로 링크: 클릭하면 미리보기 팝업 (URL 은 WebLinksAddon 이 처리) ──
    const linkDisposable = fileLinkDisposable;

    // ── 한글 등 IME 조합 입력 보정 (xterm 5.5.0) ──
    // xterm 은 조합 커밋 텍스트를 "compositionend 후 setTimeout 에 textarea 를 substring"
    // 하는 방식으로 보내는데, 이 방식은 두 웹뷰 엔진의 이벤트 순서에서 모두 깨진다.
    //  - WebView2(Windows): 커밋 input(insertText)가 keyup 이후에 지연 도착 → _keyDownSeen
    //    가드를 통과해 조합 경로와 이중 전송 (v0.5.0 의 중복 증상)
    //  - WKWebView(macOS): input 이 keydown(229)보다 먼저 오는 역순(xterm#5887 코멘트 트레이스).
    //    조합 직후 문자(공백 등)의 insertText 가 조합 전송 타이머보다 먼저 전송돼 순서가
    //    뒤집히고, 빠른 타이핑 시 _keyDownSeen 가드가 IME 직접 커밋 문자를 삼킨다.
    // 전략: compositionend 의 ev.data(커밋 정본)를 즉시 전송하고 xterm 의 지연 전송을 취소.
    // 이후 도착하는 같은 텍스트의 지연 insertText(WebView2)는 중복으로 차단하고,
    // macOS 는 _keyDownSeen 가드를 우회해 insertText 를 직접 전송한다.
    const core = term._core;

    // ── 마우스 리포트는 "사용자 입력"으로 치지 않는다 ──
    // xterm 은 사용자 입력마다 선택을 지운다(onUserInput → clearSelection). 그런데 TUI 가
    // 마우스 트래킹을 켜면 마우스 이동/버튼 리포트도 사용자 입력으로 집계돼, 드래그·
    // Shift+클릭으로 만든 선택이 마우스만 움직이거나 우클릭해도 즉시 사라진다.
    // 리포트(X10 \x1b[M…, SGR \x1b[<…)는 wasUserInput=false 로 통과시킨다 — TUI 전달은
    // 그대로 유지되고, 선택 해제와 "입력 시 바닥으로 스크롤"만 건너뛴다.
    if (core && core.coreService && typeof core.coreService.triggerDataEvent === 'function') {
      const coreSvc = core.coreService;
      const origTrigger = coreSvc.triggerDataEvent.bind(coreSvc);
      coreSvc.triggerDataEvent = (data, wasUserInput) => {
        const isMouseReport = typeof data === 'string' && /^\x1b\[(?:M|<)/.test(data);
        // 입력 라인 추적은 "사용자 입력"만 먹인다 — 포커스 보고(\x1b[I/O)·커서 위치 응답·
        // 장치 조회 응답은 wasUserInput=false 로 오고, 마우스 리포트는 위에서 걸러진다.
        // (이 보고들을 사용자 입력으로 오인하면 마우스만 움직여도 추적이 깨졌다)
        if (wasUserInput && !isMouseReport) this.noteTypedData(session.id, data);
        return origTrigger(data, wasUserInput && !isMouseReport);
      };
    }

    let imeCommit = null; // { text, at } — 직전 조합 커밋 (중복/합성 keypress 판별용)
    // ── textarea 미러 보정 (macOS 전용, 아래 IME 블록에서 실제 동작 부여) ──
    // differ 는 textarea 를 터미널 입력 라인의 미러로 쓴다. 그런데 xterm 이 처리하고
    // 취소하는 백스페이스류는 터미널에서만 지워지고 textarea 에는 글자가 남아 미러가
    // 어긋나고, 이후 IME 의 음절 교체 diff 가 "이미 지운 글자"를 또 지우는 연쇄 삭제가
    // 됐다 (백스페이스 후 재입력 시 이전 텍스트가 계속 사라지던 버그의 원인).
    let mirrorTrimChar = () => {};
    let mirrorTrimWord = () => {};
    let mirrorClear = () => {};
    let mirrorInvalidate = () => {};
    let mirrorMarkDeleteHandled = () => {};
    if (core && typeof core._inputEvent === 'function' && term.textarea) {
      const origInputEvent = core._inputEvent.bind(core);
      const isMac = App.state.platform === 'macos';
      const taEl = term.textarea;

      // ── macOS WKWebView 한글: 조합 이벤트가 전혀 없다 (실측 트레이스) ──
      // 새 음절은 insertText, 조합 진행은 insertReplacementText(직전 글자 교체)로만 도착하고
      // isComposing 은 항상 false 다. xterm 은 insertReplacementText 를 무시하므로 첫 자음만
      // 전송되고 교체분(모음 결합)이 전부 유실된다 → "테스트" 가 "ㅌ스트" 가 되던 원인.
      // 해법: beforeinput(변경 전 값)과 input(변경 후 값)을 diff 해 삭제분은 DEL(\x7f),
      // 삽입분은 그대로 pty 로 보낸다 — IME 의 음절 교체를 터미널 라인 편집으로 재현한다.
      // (일본어·중국어처럼 조합 이벤트를 쓰는 IME 는 아래 조합 경로가 그대로 처리)
      let preVal = null;   // beforeinput 시점의 textarea 값
      let sawInput = false; // 이번 키스트로크에서 input 이 발생했는지 (IME 백스페이스 폴백용)
      if (isMac) {
        let pendingKeyDeleteMirror = null; // keydown 에서 이미 처리한 삭제 뒤 textarea 목표값
        let imeBackspaceFallbackTimer = null;
        // WKWebView 는 IME 삭제 input 과 keydown(229, Backspace) 순서를 뒤집어 보낼 수 있다.
        // 이미 diff 경로에서 삭제를 보낸 input 은 serial 로 기록해 폴백 DEL 중복을 막는다.
        let deleteInputSerial = 0;
        let handledDeleteInputSerial = 0;
        let lastDeleteInputAt = 0;
        let lastImeFallbackDeleteAt = 0;
        let fallbackDeleteMirror = null;
        const MIRROR_TAIL_LIMIT = 16; // IME 교체 기준으로만 쓰므로 긴 터미널 라인을 보관하지 않는다
        const trimMirrorTail = (value) => {
          const chars = Array.from(value);
          return chars.length > MIRROR_TAIL_LIMIT ? chars.slice(-MIRROR_TAIL_LIMIT).join('') : value;
        };
        const setMirrorValue = (value) => {
          taEl.value = trimMirrorTail(value);
          try { taEl.setSelectionRange(taEl.value.length, taEl.value.length); } catch (_) {}
        };
        const clearImeBackspaceFallback = () => {
          if (imeBackspaceFallbackTimer !== null) {
            clearTimeout(imeBackspaceFallbackTimer);
            imeBackspaceFallbackTimer = null;
          }
        };
        mirrorInvalidate = () => {
          clearImeBackspaceFallback();
          preVal = null;
          pendingKeyDeleteMirror = null;
          fallbackDeleteMirror = null;
          setMirrorValue('');
        };
        mirrorMarkDeleteHandled = () => { pendingKeyDeleteMirror = taEl.value; };
        taEl.addEventListener('beforeinput', (ev) => {
          const inputType = ev.inputType || '';
          if (inputType.startsWith('deleteContent')) {
            sawInput = true; // delete input 이 곧 처리될 예정이면 폴백 DEL 을 막는다
          }
          const ch = core._compositionHelper;
          if (ev.isComposing || (ch && ch._isComposing)) { preVal = null; return; }
          preVal = taEl.value;
        });
        taEl.addEventListener('input', (ev) => {
          sawInput = true;
          const inputType = ev.inputType || '';
          const hadPendingImeBackspaceFallback = imeBackspaceFallbackTimer !== null;
          let countedDeleteInput = false;
          const markDeleteInput = () => {
            if (countedDeleteInput) return;
            countedDeleteInput = true;
            deleteInputSerial += 1;
            lastDeleteInputAt = Date.now();
            if (hadPendingImeBackspaceFallback) handledDeleteInputSerial = deleteInputSerial;
          };
          if (inputType.startsWith('deleteContent')) markDeleteInput();
          clearImeBackspaceFallback();
          const ch = core._compositionHelper;
          if (ev.isComposing || (ch && ch._isComposing)) { preVal = null; return; }
          if (fallbackDeleteMirror !== null && inputType.startsWith('deleteContent') &&
              Date.now() - lastImeFallbackDeleteAt < 300) {
            preVal = null;
            setMirrorValue(fallbackDeleteMirror);
            fallbackDeleteMirror = null;
            return;
          }
          if (fallbackDeleteMirror !== null && Date.now() - lastImeFallbackDeleteAt >= 300) {
            fallbackDeleteMirror = null;
          }
          if (pendingKeyDeleteMirror !== null &&
              (inputType.startsWith('deleteContent') || inputType === 'insertReplacementText')) {
            preVal = null;
            setMirrorValue(pendingKeyDeleteMirror);
            pendingKeyDeleteMirror = null;
            return;
          }
          if (preVal === null) return;
          const pre = preVal, cur = taEl.value;
          preVal = null;
          if (pre === cur || core._keyPressHandled) { setMirrorValue(cur); return; }
          // 공통 접두/접미를 제외한 변경 구간 계산
          let p = 0;
          const max = Math.min(pre.length, cur.length);
          while (p < max && pre[p] === cur[p]) p++;
          let s = 0;
          while (s < max - p && pre[pre.length - 1 - s] === cur[cur.length - 1 - s]) s++;
          const deletedText = pre.slice(p, pre.length - s);
          const deleted = Array.from(deletedText).length;
          const inserted = cur.slice(p, cur.length - s);
          if (deleted > 0) markDeleteInput();
          if (pendingKeyDeleteMirror !== null && deleted > 0) {
            setMirrorValue(pendingKeyDeleteMirror);
            pendingKeyDeleteMirror = null;
            return;
          }
          if (pendingKeyDeleteMirror !== null) pendingKeyDeleteMirror = null;
          const isInsertInput = inputType.startsWith('insert') || !!inserted;
          const isDeleteInput = inputType.startsWith('deleteContent');
          let deleteCount = deleted;
          let nextMirror = cur;
          if (deleted > 1 && isInsertInput) {
            // hidden textarea 가 전체 선택/중간 선택 상태로 오염되면 다음 insert 가
            // 긴 replace 로 보인다. 터미널에는 새 글자만 보내고 미러는 끝 삽입 기준으로 복구한다.
            deleteCount = 0;
            nextMirror = pre + inserted;
          } else if (deleted > 1 && isDeleteInput) {
            // 일반/IME Backspace 는 한 번에 한 글자만 지워야 한다. 여러 글자 삭제는
            // textarea selection 오염으로 보고 과삭제를 차단한다.
            deleteCount = 1;
            const keptDeleted = Array.from(deletedText);
            keptDeleted.pop();
            nextMirror = pre.slice(0, p) + keptDeleted.join('') + pre.slice(pre.length - s);
          }
          const out = '\x7f'.repeat(deleteCount) + inserted;
          if (out) core.coreService.triggerDataEvent(out, true);
          // Codex TUI처럼 화면을 자주 다시 그리는 앱에서는 textarea selection 이
          // 전체 선택/중간 위치로 남는 경우가 있다. 다음 IME 교체가 기존 줄 전체
          // 삭제로 해석되지 않도록 미러 커서를 항상 끝에 둔다.
          setMirrorValue(nextMirror);
        });
        // 미러 보정 구현 (서로게이트 쌍 안전하게 문자 단위로)
        mirrorTrimChar = () => {
          const chars = Array.from(taEl.value);
          if (chars.length) { chars.pop(); setMirrorValue(chars.join('')); }
        };
        mirrorTrimWord = () => setMirrorValue(taEl.value.replace(/\S+\s*$/, ''));
        mirrorClear = () => setMirrorValue('');

        taEl.addEventListener('keydown', (ev) => {
          // 일반 백스페이스(keyCode 8): xterm 이 \x7f 전송 후 이벤트를 취소해
          // textarea 에는 글자가 남는다 → 미러에서도 한 글자 지워 desync 를 막는다
          if (ev.key === 'Backspace' && ev.keyCode !== 229 && !ev.metaKey && !ev.altKey && !ev.ctrlKey) {
            ev.preventDefault(); // 기본 textarea 삭제/input 이 뒤늦게 한 번 더 들어오는 경로 차단
            mirrorTrimChar();
            mirrorMarkDeleteHandled();
            return;
          }
          // IME 가 소비한 백스페이스(keyCode 229): 자모 분해는 위 diff 가 처리하지만,
          // IME 텍스트 경계를 넘어 지울 때는 textarea 변화 없이 keydown 만 온다 → DEL 폴백
          if (ev.keyCode !== 229 || ev.key !== 'Backspace') return;
          clearImeBackspaceFallback();
          // 조합 중 백스페이스는 IME 가 조합 텍스트(아직 PTY 로 안 나간 글자)에서 자모를 지운다.
          // 여기서 DEL 을 보내면 이미 확정된 앞 글자까지 지워진다 (조합 이벤트를 쓰는 macOS 웹뷰).
          const chK = core._compositionHelper;
          if (ev.isComposing || (chK && chK._isComposing)) return;
          if (deleteInputSerial !== handledDeleteInputSerial) {
            const deleteInputAge = Date.now() - lastDeleteInputAt;
            handledDeleteInputSerial = deleteInputSerial;
            if (deleteInputAge < 500) return;
          }
          sawInput = false;
          const fallbackBaseDeleteSerial = deleteInputSerial;
          imeBackspaceFallbackTimer = setTimeout(() => {
            imeBackspaceFallbackTimer = null;
            const chT = core._compositionHelper;
            const composingNow = !!(chT && chT._isComposing);
            if (!sawInput && !composingNow && deleteInputSerial === fallbackBaseDeleteSerial) {
              core.coreService.triggerDataEvent('\x7f', true);
              mirrorTrimChar(); // 전송한 삭제를 미러에도 반영 — 남겨두면 diff 이중 삭제
              fallbackDeleteMirror = taEl.value;
              lastImeFallbackDeleteAt = Date.now();
            }
          }, 120);
        });
        // xterm 의 keydown(229) 기반 textarea diff 전송기는 위 differ 와 이중 전송
        // (빠른 타이핑 시 replace() 오동작으로 전체 라인 재전송 위험도 있음) → 무력화
        const ch0 = core._compositionHelper;
        if (ch0) ch0._handleAnyTextareaChanges = () => {};
      }

      term.textarea.addEventListener('compositionstart', () => { imeCommit = null; });
      term.textarea.addEventListener('compositionend', (ev) => {
        const ch = core._compositionHelper;
        const data = ev.data || '';
        // xterm 의 compositionend 리스너(open 시 등록)가 먼저 실행돼 지연 전송을 예약해 둔
        // 상태다. 키다운 경로(finalize(false))가 이미 보냈다면 플래그가 false — 손대지 않는다.
        // 취소된 조합(data 없음)도 xterm 기본 동작에 맡긴다.
        if (!ch || !ch._isSendingComposition || !data) return;
        ch._isSendingComposition = false; // substring 지연 전송 취소
        imeCommit = { text: data, at: Date.now() };
        core.coreService.triggerDataEvent(data, true);
      });

      core._inputEvent = (ev) => {
        const ch = core._compositionHelper;
        // mac 은 위 differ 가 텍스트 입력을 전담 — xterm 의 insertText 경로는 이중 전송
        if (isMac) return false;
        // WebView2 가 keyup 뒤에 지연 발생시키는 커밋 insertText — 위에서 이미 보낸 중복
        if (ev.inputType === 'insertText' && ev.data && imeCommit &&
            ev.data === imeCommit.text && Date.now() - imeCommit.at < 500) {
          imeCommit = null;
          return false;
        }
        // 조합 진행 중의 미리보기 input 은 차단 (원본도 무시함 — 동작 동일)
        if (ev.isComposing || (ch && ch._isComposing)) return false;
        return origInputEvent(ev);
      };
    }

    term.onData((d) => {
      ta.write(session.id, d);
      App.ackIfDone(session.id); // 입력 = 사용자가 결과를 확인함
    });

    term.attachCustomKeyEventHandler((ev) => {
      // WKWebView 는 조합을 커밋시킨 물리 키에 대해 커밋 문자의 charCode 를 담은
      // 합성 keypress 를 발생시킨다(xterm#5894) → 그대로 두면 커밋 문자가 한 번 더 전송됨
      if (ev.type === 'keypress' && ev.charCode && imeCommit &&
          String.fromCharCode(ev.charCode) === imeCommit.text &&
          Date.now() - imeCommit.at < 500) {
        imeCommit = null; // 일회성 — 직후 실제로 같은 문자를 입력하는 경우를 막지 않게
        return false;
      }
      // IME 조합(한글 등) 중에는 어떤 키도 가로채지 않는다 — 조합 파괴 방지
      if (ev.isComposing || ev.keyCode === 229) return true;
      if (ev.type !== 'keydown') return true;
      const mod = ev.metaKey || ev.ctrlKey;
      if (App.handleAppShortcut(ev, { fromTerminal: true })) return false;
      // Cmd/Ctrl+↑/↓: 이전/다음 프롬프트로 이동 (셸 통합 표식이 있고 전체 화면 앱이 아닐 때만)
      if (mod && !ev.altKey && !ev.shiftKey && (ev.key === 'ArrowUp' || ev.key === 'ArrowDown')
          && this.jumpToPrompt(session.id, ev.key === 'ArrowUp' ? -1 : 1)) {
        ev.preventDefault();
        return false;
      }
      // ── 맥북(Home/End 키 없음) 텍스트 이동 — macOS 에디터 관행을 터미널 시퀀스로 재현 ──
      // Cmd+←/→ = 줄 시작/끝(Home/End 키와 동일 시퀀스), Option+←/→ = 단어 이동(ESC b/f),
      // Cmd+⌫ = 줄 시작까지 삭제(^U), Option+⌫ = 단어 삭제(^W)
      if (App.state.platform === 'macos' && !ev.shiftKey && !ev.ctrlKey) {
        const horiz = ev.key === 'ArrowLeft' || ev.key === 'ArrowRight';
        if (ev.metaKey && !ev.altKey && horiz) {
          ev.preventDefault(); // 웹뷰의 히스토리 뒤로/앞으로 내비게이션 차단
          mirrorInvalidate();
          this.invalidateTypedLine(session.id); // 커서가 입력 끝을 벗어난다 → 잘라내기 추적 포기
          const appMode = term.modes && term.modes.applicationCursorKeysMode;
          ta.write(session.id, ev.key === 'ArrowLeft'
            ? (appMode ? '\x1bOH' : '\x1b[H')
            : (appMode ? '\x1bOF' : '\x1b[F'));
          return false;
        }
        if (ev.altKey && !ev.metaKey && horiz) {
          ev.preventDefault(); // textarea 의 단어 단위 캐럿 이동 차단 — IME 삽입 위치 desync 방지
          mirrorInvalidate();
          this.invalidateTypedLine(session.id); // 단어 단위 이동 — 커서 위치를 알 수 없다
          ta.write(session.id, ev.key === 'ArrowLeft' ? '\x1bb' : '\x1bf');
          return false;
        }
        if (ev.key === 'Backspace' && (ev.metaKey !== ev.altKey)) {
          // preventDefault 필수: 기본 동작이 textarea 의 단어/줄을 지우면 input diff 가
          // 같은 삭제를 한 번 더 전송해 이중 삭제가 된다
          ev.preventDefault();
          mirrorClear(); // 단어/줄 삭제 뒤에는 터미널 커서 상태를 정확히 알 수 없으므로 새 기준으로 시작
          mirrorMarkDeleteHandled();
          // Cmd+⌫(^U) 는 라인 전체를 비우지만 Option+⌫(^W) 는 단어만 지워 남은 길이를 모른다
          if (ev.metaKey) this.resetTypedLine(session.id);
          else this.invalidateTypedLine(session.id);
          ta.write(session.id, ev.metaKey ? '\x15' : '\x17');
          return false;
        }
      }
      if (App.state.platform === 'macos') {
        const navKeys = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'];
        if (ev.ctrlKey || navKeys.includes(ev.key) || ev.key === 'Enter' || ev.key === 'Tab' || ev.key === 'Delete') {
          mirrorInvalidate();
        }
      }
      // Ctrl+C: 선택이 있으면 복사만 하고 선택을 유지한다 — ^C 인터럽트는 선택이 없을 때만.
      // (기존에는 항상 ^C 가 PTY 로 전송돼 TUI 재렌더로 선택이 즉시 사라졌다)
      // execCommand('copy') 는 holder 의 copy 핸들러를 태워 색상 보존(rich) 복사가 된다.
      // macOS 는 Cmd+C 가 복사이므로 Ctrl+C 를 인터럽트로 유지한다.
      if (App.state.platform !== 'macos' && ev.ctrlKey && !ev.altKey && !ev.metaKey && !ev.shiftKey
          && ev.key.toLowerCase() === 'c'
          && typeof term.hasSelection === 'function' && term.hasSelection()) {
        ev.preventDefault();
        try { document.execCommand('copy'); } catch (_) {}
        return false;
      }
      // Cmd/Ctrl+Shift+C: TUI 가 끊어 놓은 긴 명령어를 한 줄로 복사
      if (mod && ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === 'c'
          && typeof term.hasSelection === 'function' && term.hasSelection()) {
        ev.preventDefault();
        void this.copySelectionOneLine(session.id);
        return false;
      }
      // Cmd/Ctrl+V: 클립보드에 이미지가 있으면 경로 첨부로 대체, 아니면 텍스트 붙여넣기
      if (mod && !ev.altKey && !ev.shiftKey && ev.key.toLowerCase() === 'v') {
        ev.preventDefault();
        App.pasteToSession(session.id);
        return false;
      }
      // Cmd/Ctrl+1~9: 세션 전환 (터미널 포커스 중에도 동작)
      if (mod && ev.key >= '1' && ev.key <= '9') {
        ev.preventDefault();
        App.activateByIndex(Number(ev.key) - 1);
        return false;
      }
      // Cmd/Ctrl+T: 현재 프로젝트에 새 세션
      if (mod && ev.key.toLowerCase() === 't') {
        ev.preventDefault();
        App.newSessionInActiveProject();
        return false;
      }
      // ── 나머지 터미널 제어 조합(Ctrl+문자) 차단 ──
      // 이 앱의 주 사용자는 터미널 단축키를 모른다 — Ctrl+D(셸 종료), Ctrl+Z(중지),
      // Ctrl+S(출력 정지), Ctrl+R(역검색) 등이 실수로 눌려 혼란을 만들지 않게
      // PTY 로 보내지 않는다. 예외: Ctrl+C 는 실행 중인 작업 중단용으로 필수라 유지.
      // (preventDefault 로 웹뷰 기본 동작(Ctrl+R 리로드, Ctrl+S 저장 등)도 함께 막는다.
      //  Ctrl+Alt 동시는 AltGr 문자 입력일 수 있어 건드리지 않는다)
      if (ev.ctrlKey && !ev.altKey && !ev.metaKey) {
        const k = ev.key.toLowerCase();
        if (/^[a-z]$/.test(k) && k !== 'c') {
          ev.preventDefault();
          return false;
        }
      }
      return true;
    });

    // 셸 통합(OSC 133;A = 프롬프트 시작)마다 그 줄에 마커를 남겨 이전/다음 프롬프트 이동에 쓴다.
    // 마커는 스크롤백에서 밀려나면 스스로 폐기되므로 쓸 때 걸러낸다
    const promptMarkers = [];
    let oscDisposable = null;
    try {
      oscDisposable = term.parser.registerOscHandler(133, (data) => {
        if (data === 'A' || data.startsWith('A;')) {
          const m = term.registerMarker(0);
          if (m) {
            promptMarkers.push(m);
            if (promptMarkers.length > 1000) {
              promptMarkers.splice(0, promptMarkers.length, ...promptMarkers.filter((x) => !x.isDisposed));
            }
          }
        }
        return true;
      });
    } catch (_) { /* 마커를 못 써도 터미널은 정상 동작 */ }

    const view = {
      term, fit, holder,
      promptMarkers,
      oscDisposable,
      webgl: null,
      webglFailures: 0,   // 컨텍스트 소실 연속 횟수 — 상한을 넘으면 DOM 렌더러로 고정
      webglLossAt: 0,     // 마지막 컨텍스트 소실 시각 (연속 판정용)
      frozen: !!(opts && opts.frozen),
      queue: [],     // frozen 동안 도착한 ta:data 페이로드
      queueBytes: 0, // 큐 누적 바이트 (상한 관리용)
      lastCols: 0,   // PTY 에 마지막으로 보낸 치수 — 변했을 때만 리사이즈 IPC
      lastRows: 0,
      typedText: '',    // 현재 입력 라인에 쳐 넣은 것으로 추적된 텍스트 (Cmd/Ctrl+J 잘라내기용)
      typedValid: true, // 그 추적을 신뢰할 수 있는가 (방향키·Tab 등이 오면 false)
      cutFailReason: '', // 마지막 잘라내기가 실패한 까닭 ('invalid' | 'mismatch')
      resetInputMirror: mirrorInvalidate,
      scrollQueued: false,
      scrollForce: false,
      scrollDisposable: null,
      lastSelection: '',
      lastSelectionAt: 0,
      lastSelectionAttemptAt: 0,
      selectionDisposable: null,
      selectionStartHandler: markSelectionStart,
      selectionMoveHandler: markSelectionMove,
      selectionHandler: rememberFinishedSelection,
      selectionFinishHandler: rememberFinishedSelection,
      richCopyHandler,
      autoScrollState: autoScroll,
      dragScrollStartHandler: dragScrollStart,
      dragScrollStopHandler: dragScrollStop,
      panStartHandler: panStart,
      panWindowDownHandler: panWindowDown,
      panWheelHandler: panWheel,
      panStop,
      wheelHandler,
      shiftClickHandler,
      rightDownHandler,
      contextMenuHandler,
      linkDisposable
    };
    this.views.set(session.id, view);
    if (typeof term.onSelectionChange === 'function') {
      view.selectionDisposable = term.onSelectionChange(rememberSelectionChange);
    }
    return term;
  },

  // 프롬프트 줄 목록(오름차순)에서 현재 화면 맨 위(viewportY) 기준 이전(-1)/다음(1) 프롬프트의 줄.
  // 이전이 없으면 null, 다음이 없으면 'bottom' (맨 아래로)
  promptJumpLine(lines, viewportY, dir) {
    const sorted = [...new Set(lines)].sort((a, b) => a - b);
    if (dir < 0) {
      const prev = sorted.filter((l) => l < viewportY);
      return prev.length ? prev[prev.length - 1] : null;
    }
    const next = sorted.find((l) => l > viewportY);
    return next === undefined ? 'bottom' : next;
  },

  // Cmd/Ctrl+↑/↓: 이전/다음 프롬프트로 스크롤. 처리했으면 true.
  // 프롬프트 표식이 없거나 전체 화면 앱(대체 버퍼) 중이면 false — 키를 앱에 그대로 넘긴다
  jumpToPrompt(id, dir) {
    const v = this.views.get(id);
    if (!v || !v.promptMarkers || v.term.buffer.active.type !== 'normal') return false;
    const alive = v.promptMarkers.filter((m) => !m.isDisposed && m.line >= 0);
    if (alive.length !== v.promptMarkers.length) v.promptMarkers.splice(0, v.promptMarkers.length, ...alive);
    if (!alive.length) return false;
    const target = this.promptJumpLine(alive.map((m) => m.line), v.term.buffer.active.viewportY, dir);
    if (target === 'bottom') this.scrollToBottom(id, true);
    else if (target !== null) v.term.scrollToLine(target);
    return true;
  },

  // 복구(frozen) 중 세션당 라이브 큐 상한 — 복구가 길어져도 메모리 스파이크를 막는다
  FROZEN_QUEUE_CAP: 1024 * 1024,

  // ── 출력 수신 (flow control 포함) ──
  // 백엔드 ta:data 페이로드를 처리한다. frozen(복구 중)이면 큐에 보관.
  // xterm 이 청크를 소비 완료하면 ack 를 보내 백엔드 emit 을 재개시킨다.
  feed(p) {
    const v = this.views.get(p.sessionId);
    if (!v) return;
    if (v.frozen) {
      v.queue.push(p);
      v.queueBytes += p.bytes || 0;
      // 상한 초과 시 가장 오래된 조각부터 버린다. 버린 구간은 백엔드 스크롤백 스냅샷에
      // 이미 포함돼 있으므로 화면 손실이 없다 (스냅샷 조회 시 outstanding 도 리셋됨).
      while (v.queueBytes > this.FROZEN_QUEUE_CAP && v.queue.length > 1) {
        const drop = v.queue.shift();
        v.queueBytes -= drop.bytes || 0;
      }
      return;
    }
    v.term.write(p.data, () => {
      if (this.isActive(p.sessionId)) this.scrollToBottom(p.sessionId);
      ta.ackData(p.sessionId, p.bytes);
    });
  },

  // 복구: 백엔드 스크롤백 스냅샷 주입 후, 스냅샷 이후(off 기준) 도착분만 이어붙인다.
  // TUI 출력은 커서 이동으로 가득해 기록 때와 다른 크기로 재생하면 글자가 흩어진다 —
  // snap.sizes 의 구간마다 xterm 을 그때 크기로 맞춰 재생하고, 끝난 뒤 패널 크기로 되돌린다.
  // 재생이 끝날 때까지 frozen 을 유지해 라이브 출력과 리핏이 끼어들지 않게 한다.
  restore(id, snap) {
    const v = this.views.get(id);
    if (!v) return;
    const data = (snap && snap.data) || '';
    const parts = [];
    let pos = 0;
    for (const [len, cols, rows] of (snap && snap.sizes) || []) {
      parts.push({ data: data.slice(pos, pos + len), cols, rows });
      pos += len;
    }
    if (pos < data.length) parts.push({ data: data.slice(pos) });
    const next = () => {
      if (this.views.get(id) !== v) return; // 재생 중 닫힌 세션
      const part = parts.shift();
      if (!part) {
        this._finishRestore(id, v, snap);
        return;
      }
      if (part.cols) {
        try { v.term.resize(part.cols, part.rows); } catch (_) {}
      }
      if (part.data) v.term.write(part.data, next);
      else next();
    };
    next();
  },

  _finishRestore(id, v, snap) {
    v.frozen = false;
    // 라이브 출력은 PTY 의 현재 크기로 나오므로 큐를 쓰기 전에 맞춘다
    if (this.isActive(id)) this._fitView(id, v);
    for (const p of v.queue) {
      if (!snap || p.off >= snap.off) {
        v.term.write(p.data, () => {
          if (this.isActive(id)) this.scrollToBottom(id);
          ta.ackData(id, p.bytes);
        });
      }
      // off < snap.off 인 이벤트는 스냅샷에 이미 포함된 중복 → 버림 (ack 도 하지 않음)
    }
    v.queue = [];
    v.queueBytes = 0;
    if (this.isActive(id)) this.scrollToBottom(id, true);
  },

  // WebGL 렌더러 부착/해제 — 실패(WebGL 미지원) 시 DOM 렌더러로 자동 폴백
  _attachWebgl(v) {
    if (v.webgl || typeof WebglAddon === 'undefined') return;
    if (v.webglFailures >= this.WEBGL_MAX_FAILURES) {
      // 짧은 시간에 연달아 실패했으면 DOM 렌더러로 내려간다. 다만 영구 강등은 아니다 —
      // 마지막 소실로부터 충분히 지난 뒤의 부착 시도(세션 전환·분할 변경)는 다시 받아 준다.
      if (Date.now() - (v.webglLossAt || 0) < this.WEBGL_FAILURE_RESET_MS) return;
      v.webglFailures = 0;
    }
    try {
      const gl = new WebglAddon.WebglAddon();
      gl.onContextLoss(() => {
        try { gl.dispose(); } catch (_) {}
        if (v.webgl !== gl) return;
        v.webgl = null;
        // 몇 시간 멀쩡히 돌다 한 번 잃은 것은 '연속' 실패가 아니다 — 카운터를 되돌린다.
        // (누적으로 세면 오래 켜 둔 창이 결국 DOM 렌더러로 영구 강등된다)
        const now = Date.now();
        if (now - (v.webglLossAt || 0) > this.WEBGL_FAILURE_RESET_MS) v.webglFailures = 0;
        v.webglLossAt = now;
        v.webglFailures += 1;
        // 컨텍스트 소실은 GPU 프로세스 재시작·메모리 회수 같은 일시적 원인이 대부분이다.
        // 영구히 DOM 렌더러로 강등하면 그 뒤 출력이 느려지고 화면도 한 번 흔들린다 —
        // 아직 보이는 패널이면 다음 프레임에 다시 붙인다 (연속 실패는 위 상한이 끊는다).
        requestAnimationFrame(() => {
          if (!v.holder.classList.contains('active')) return;
          this._attachWebgl(v);
        });
      });
      v.term.loadAddon(gl);
      v.webgl = gl;
      this._watchAtlasMerge(v, gl);
    } catch (_) {
      v.webgl = null;
      v.webglFailures = (v.webglFailures || 0) + 1;
    }
  },

  _detachWebgl(v) {
    if (v.webgl) {
      try { v.webgl.dispose(); } catch (_) {}
      v.webgl = null;
    }
  },

  // ── WebGL 텍스처 아틀라스 페이지 병합 뒤 재그리기 ──
  // 글리프(문자 × 전경·배경색 × 굵기)마다 아틀라스에 칸을 잡는다. 한글·이모지·박스문자가
  // 섞인 출력을 오래 흘리면 페이지가 늘고, 개수가 max(4, maxAtlasPages)(보통 16) 에 닿으면
  // xterm 이 페이지 4장을 하나로 병합하며 글리프의 texturePage 를 다시 매긴다.
  //
  // 병합은 어떤 뷰의 렌더 프레임 '도중'(getRasterizedGlyph 안)에 일어나므로, 그 프레임에서
  // 이미 정점 버퍼에 올라간 좌표는 병합 전 페이지를 가리킨 채 그려진다 → 글자가 뭉개진다.
  // xterm 은 이때 아틀라스에 _requestClearModel 플래그를 세우고(다시 내리지 않는다) 다음
  // renderRows 에서 모델을 전부 다시 만들므로, 출력이 흐르는 뷰는 다음 write 로 곧 낫는다.
  // 그러나 출력이 멈춘 뷰에는 다음 renderRows 가 오지 않아 뭉개진 채 남는다(스플리터를
  // 끌면 리사이즈가 renderRows 를 일으켜 낫던 것이 이 증상이다).
  //
  // → 병합을 감지하면(WebglAddon.onAddTextureAtlasCanvas: 새 페이지·병합 페이지 추가 시
  //   발화) 살아 있는 모든 뷰에 뷰포트 전체 refresh 를 요청한다. 플래그 덕분에 refresh 만으로
  //   모델이 다시 만들어지므로 충분하다. 아틀라스 자체는 절대 선제적으로 비우지 않는다 —
  //   아틀라스는 설정이 같은 터미널끼리 공유되고(acquireTextureAtlas), clearTextureAtlas 는
  //   모델 초기화를 호출한 뷰에만 하기 때문에, 다른 뷰는 지워진 좌표를 가리켜 빈 화면이 된다.
  //   (0.18.6~0.18.7 이 이 경로를 밟아 유휴 패널이 통째로 사라졌다.)
  WEBGL_MAX_FAILURES: 3,
  WEBGL_FAILURE_RESET_MS: 5 * 60 * 1000,

  _atlas(v) {
    try {
      return (v.webgl && v.webgl._renderer && v.webgl._renderer._charAtlas) || null;
    } catch (_) {
      return null;
    }
  },

  // 뷰포트 행 전체를 dirty 로 표시해 다시 그리게 한다.
  // 숨은 뷰는 xterm 이 요청을 보류하고(_isPaused) 다시 보일 때 전체 재그리기로 갚는다.
  _refreshViewport(v) {
    try { v.term.refresh(0, Math.max(0, (v.term.rows || 1) - 1)); } catch (_) {}
  },

  // 살아 있는 모든 뷰에 전체 재그리기를 요청한다 (병합 뒤 · 수동 복구 뒤).
  refreshAll() {
    for (const v of this.views.values()) this._refreshViewport(v);
  },

  // 아틀라스 페이지 수가 줄었거나 같은데 캔버스가 추가됐다 = 병합. 새 페이지가 단순히
  // 늘어난 경우는 좌표가 그대로라 재그리기가 필요 없지만, 병합 직후 새 페이지 추가가 같은
  // 호출에서 연달아 일어나므로 '이전보다 페이지가 2장 이상 늘지 않았다' 를 병합 신호로 본다.
  // 페이지 수를 못 읽는 환경이면 보수적으로 매번 재그리기를 요청한다 (refresh 는 싸다).
  _watchAtlasMerge(v, gl) {
    if (!gl || typeof gl.onAddTextureAtlasCanvas !== 'function') return;
    let lastPages = this._atlasPageCount(v);
    try {
      gl.onAddTextureAtlasCanvas(() => {
        const pages = this._atlasPageCount(v);
        const merged = pages === 0 || pages <= lastPages;
        lastPages = pages;
        if (merged) this._afterAtlasMerge();
      });
    } catch (_) {}
  },

  _atlasPageCount(v) {
    const atlas = this._atlas(v);
    const pages = atlas && atlas.pages;
    return pages ? pages.length : 0;
  },

  // 병합은 프레임 도중 일어나므로 같은 프레임에서 refresh 를 요청해도 rAF 로 합쳐져
  // 다음 프레임에 그려진다 — 병합 후 상태로 모델을 다시 만들게 된다.
  _afterAtlasMerge() {
    this.atlasMerges = (this.atlasMerges || 0) + 1;
    this.refreshAll();
  },

  // 렌더링이 이미 깨진 뒤의 수동 복구 (Mod+Shift+R).
  // 아틀라스를 공유하는 뷰 '각각'에 clearTextureAtlas 를 같은 틱에 호출한다. 첫 호출이 공유
  // 아틀라스를 비우고, 이후 호출은 xterm 의 clearTexture 가 (이미 빈 아틀라스라) 조기 반환해
  // 그 뷰의 모델 초기화 + 전체 재그리기만 한다 → 모든 뷰가 새 좌표로 다시 래스터화된다.
  // 숨은 뷰는 WebGL 이 떼어져 있으므로(syncLayout) 보이는 뷰만 대상이고, DOM 렌더러 뷰는
  // 아틀라스가 없어 refresh 만 요청한다.
  redrawVisible() {
    for (const v of this.views.values()) {
      if (!v.holder.classList.contains('active')) continue;
      if (v.webgl) {
        try { v.term.clearTextureAtlas(); } catch (_) {}
      } else {
        this._refreshViewport(v);
      }
    }
  },

  activate(id, opts) {
    this.syncLayout(opts);
  },

  // 분할 상태(App.split)에 맞춰 holder 의 패널 배치·표시·WebGL 부착을 재조정한다.
  // 단일 모드 = 활성 세션 1개만 표시, 분할 모드 = 각 패널에 배정된 세션 표시.
  // WebGL 은 화면에 보이는 세션 전부에 부착 (최대 6개 — 컨텍스트 한도 ~16 대비 여유).
  syncLayout(opts) {
    const assign = new Map(); // sessionId → paneIdx
    if (App.isSplit && App.isSplit()) {
      App.splitVisiblePanes().forEach((sid, i) => {
        if (sid && !assign.has(sid)) assign.set(sid, i);
      });
    } else if (App.state.activeId) {
      assign.set(App.state.activeId, 0);
    }
    const newlyVisible = new Set();
    for (const [sid, v] of this.views) {
      const target = this.paneBodies[assign.has(sid) ? assign.get(sid) : 0];
      if (target && v.holder.parentElement !== target) {
        // reparent 된 캔버스는 WebGL 컨텍스트가 빈 화면으로 남을 수 있어 떼었다 다시 붙인다
        this._detachWebgl(v);
        target.appendChild(v.holder);
      }
      const show = assign.has(sid);
      if (show && !v.holder.classList.contains('active')) newlyVisible.add(sid);
      v.holder.classList.toggle('active', show);
      if (!show) this._detachWebgl(v); // 화면에 없는 세션은 WebGL 컨텍스트 반납
    }
    // display 전환 직후엔 크기가 0 → 다음 프레임에 fit (WebGL 부착도 가시 상태에서)
    requestAnimationFrame(() => {
      for (const sid of assign.keys()) {
        const v = this.views.get(sid);
        if (!v) continue;
        this._fitView(sid, v);
        this._attachWebgl(v);
        // 치수가 안 바뀌면 fit 이 리사이즈를 안 하고, 그러면 새로 보이게 된 패널을 다시 그릴
        // 계기가 없다 (xterm 은 dirty 행만 그린다) — 출력이 멈춘 세션이 빈 화면으로 남지 않게
        // 배치가 바뀔 때마다 뷰포트 전체를 한 번 다시 그린다.
        this._refreshViewport(v);
        // 새로 보이게 된 세션만 바닥으로 강제 스크롤 — 이미 보이던 패널의 스크롤백 열람 위치는
        // 포커스 이동(패널 클릭·드래그 선택 시작)만으로 잃지 않아야 한다.
        // opts.toBottom: 허가 대기 배지 클릭처럼 명시적 점프 의도만 예외.
        this.scrollToBottom(sid, newlyVisible.has(sid) ||
          !!(opts && opts.toBottom && sid === App.state.activeId));
      }
      this.syncComposerStates(opts);
    });
  },

  isActive(id) {
    const v = this.views.get(id);
    return !!(v && v.holder.classList.contains('active'));
  },

  // 뷰포트가 스크롤백 바닥에 붙어 있는지. xterm 은 휠·스크롤바로 인한 스크롤을
  // suppressScrollEvent 로 처리해 onScroll 을 발화시키지 않으므로(vendor/xterm.js _handleScroll),
  // 이벤트로 추종 여부를 추적하면 사용자가 위로 올려도 계속 바닥으로 끌려간다 → 버퍼 좌표를 직접 본다.
  _atBottom(v) {
    const b = v.term.buffer && v.term.buffer.active;
    if (!b) return true;
    return b.viewportY >= b.baseY;
  },

  // 휠 이벤트를 앱이 직접 처리할 때 옮길 줄 수. null 이면 xterm 에 맡긴다.
  //  - 대체 버퍼(alt, 전체 화면 TUI): xterm 이 마우스 리포트/화살표로 변환 — 건드리지 않는다
  //  - Shift+휠(가로)·deltaY 0: xterm 도 무시하는 입력 — 건드리지 않는다
  //  - 일반 버퍼에서 TUI 가 마우스 트래킹을 켠 상태: 바닥에서 아래로 굴리는 것만 TUI 로
  //    보내고(기존 동작 보존), 위로 굴리거나 이미 스크롤백을 보는 중이면 앱이 스크롤한다
  //  - 그 밖의 일반 버퍼: 항상 앱이 스크롤한다 (출력 중 휠 유실 방지)
  wheelLinesFor(term, ev) {
    let b = null;
    try { b = term.buffer && term.buffer.active; } catch (_) { return null; }
    if (!b || b.type !== 'normal') return null;
    if (ev.shiftKey || !ev.deltaY) return null;
    const core = term._core || {};
    const mouseSvc = core.coreMouseService;
    if (mouseSvc && mouseSvc.areMouseEventsActive && !(b.viewportY < b.baseY || ev.deltaY < 0)) return null;
    let lines = null;
    const vp = core.viewport;
    if (vp && typeof vp.getLinesScrolled === 'function') {
      try { lines = vp.getLinesScrolled(ev); } catch (_) { lines = null; }
    }
    if (lines === null || !Number.isFinite(lines)) {
      lines = Math.sign(ev.deltaY) * Math.max(1, Math.round(Math.abs(ev.deltaY) / 40));
    }
    return lines;
  },

  scrollToBottom(id, force) {
    const v = this.views.get(id);
    if (!v || typeof v.term.scrollToBottom !== 'function') return;
    if (!force && !this._atBottom(v)) return;
    if (v.scrollQueued) {
      if (force) v.scrollForce = true;
      return;
    }
    v.scrollQueued = true;
    v.scrollForce = !!force;
    requestAnimationFrame(() => {
      v.scrollQueued = false;
      const forced = v.scrollForce;
      v.scrollForce = false;
      if (!forced && !this._atBottom(v)) return;
      try { v.term.scrollToBottom(); } catch (_) {}
      requestAnimationFrame(() => {
        if (!this._atBottom(v)) return;
        try { v.term.scrollToBottom(); } catch (_) {}
      });
    });
  },

  // 치수가 실제로 변했을 때만 PTY 리사이즈 IPC 전송
  // (같은 크기 요청도 ConPTY 는 실제 작업을 수행하므로 무조건 호출하면 드래그가 무거워진다)
  _syncPtySize(id, v) {
    // 스플리터 극단 축소 등으로 0에 가까운 치수가 나오면 PTY 에 보내지 않는다
    if (v.term.cols < 2 || v.term.rows < 1) return;
    if (v.term.cols !== v.lastCols || v.term.rows !== v.lastRows) {
      v.lastCols = v.term.cols;
      v.lastRows = v.term.rows;
      ta.resize(id, v.term.cols, v.term.rows);
    }
  },

  // 패널 크기에 맞춰 xterm 을 맞추고 PTY 에 알린다.
  // 폰이 제어권을 쥐고 있으면 PTY 는 폰 크기다 — xterm 은 그 크기에 고정하고(남으면 여백,
  // 넘치면 holder 스크롤), 패널에 맞는 크기는 '데스크톱 희망 크기'로만 백엔드에 보낸다
  // (백엔드가 기록해 두었다가 제어권 반환 시 복원한다).
  _fitView(id, v) {
    if (v.frozen) return; // 복구 재생 중 — 끝나면 _finishRestore 가 맞춘다
    if (!v.remoteSize) {
      try { v.fit.fit(); } catch (_) {}
      this._syncPtySize(id, v);
      return;
    }
    let dims = null;
    try { dims = v.fit.proposeDimensions(); } catch (_) {}
    if (dims && dims.cols >= 2 && dims.rows >= 1 && (dims.cols !== v.lastCols || dims.rows !== v.lastRows)) {
      v.lastCols = dims.cols;
      v.lastRows = dims.rows;
      ta.resize(id, dims.cols, dims.rows);
    }
    const { cols, rows } = v.remoteSize;
    if (v.term.cols !== cols || v.term.rows !== rows) {
      try { v.term.resize(cols, rows); } catch (_) {}
    }
  },

  // ta:remote-control — 폰이 제어권을 가져가면 배너 + 되찾기, 반환되면 원래 맞춤으로 돌아간다
  setRemoteControl(p) {
    const v = p && this.views.get(p.id);
    if (!v) return;
    const held = !!p.holder && p.cols > 0 && p.rows > 0;
    v.remoteSize = held ? { cols: p.cols, rows: p.rows } : null;
    v.holder.classList.toggle('remote-held', held);
    if (held) {
      if (!v.remoteBanner) {
        const bar = document.createElement('div');
        bar.className = 'remote-control-banner';
        const text = document.createElement('span');
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.textContent = tr('되찾기');
        btn.onclick = (e) => {
          e.stopPropagation();
          btn.disabled = true;
          ta.remoteReleaseControl(p.id)
            .catch((err) => App.showToast(tr('제어권 되찾기 실패: {err}', { err })))
            .finally(() => { btn.disabled = false; });
        };
        bar.append(text, btn);
        v.holder.appendChild(bar);
        v.remoteBanner = { root: bar, text };
      }
      v.remoteBanner.text.textContent = remoteControlBannerText(p);
    } else if (v.remoteBanner) {
      v.remoteBanner.root.remove();
      v.remoteBanner = null;
    }
    if (v.holder.classList.contains('active')) this._fitView(p.id, v);
  },

  // 부팅·세션 들이기 — 이미 폰이 쥐고 있던 제어권을 SessionInfo 로 되살린다 (리로드 대응)
  applySessionControl(s) {
    if (!s || !s.controlHolder) return;
    this.setRemoteControl({
      id: s.id, holder: s.controlHolder, deviceName: s.controlDeviceName, cols: s.cols, rows: s.rows
    });
  },

  // 패널 드래그·창 리사이즈 등 고빈도 호출을 rAF 로 코얼레싱.
  // 분할 모드에서는 화면에 보이는 모든 세션을 리핏한다.
  _fitQueued: false,
  fitActive() {
    if (this._fitQueued) return;
    this._fitQueued = true;
    requestAnimationFrame(() => {
      this._fitQueued = false;
      for (const [sid, v] of this.views) {
        if (!v.holder.classList.contains('active')) continue;
        this._fitView(sid, v);
        this.scrollToBottom(sid);
      }
    });
  },

  write(id, data, onDone) {
    const v = this.views.get(id);
    if (!v) return;
    v.term.write(data, () => {
      if (this.isActive(id)) this.scrollToBottom(id);
      if (onDone) onDone();
    });
  },

  screenText(id, maxRows = 12) {
    const v = this.views.get(id);
    const b = v && v.term.buffer && v.term.buffer.active;
    if (!v || !b) return '';
    const rows = Math.max(1, Math.min(maxRows, v.term.rows || maxRows));
    const start = Math.max(0, b.viewportY + (v.term.rows || rows) - rows);
    const end = Math.min(b.length - 1, b.viewportY + (v.term.rows || rows) - 1);
    const out = [];
    for (let y = start; y <= end; y++) {
      const line = b.getLine(y);
      if (line) out.push(line.translateToString(true));
    }
    return out.join('\n');
  },

  rememberSelection(id, opts) {
    const v = this.views.get(id);
    if (!v || typeof v.term.getSelection !== 'function') return '';
    if (opts && opts.markAttempt) v.lastSelectionAttemptAt = Date.now();
    const text = v.term.getSelection();
    if (text) {
      v.lastSelection = text;
      v.lastSelectionAt = Date.now();
    }
    return text;
  },

  rememberSelectionSoon(id, opts) {
    const remember = () => this.rememberSelection(id, opts);
    remember();
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(remember);
    setTimeout(remember, 0);
  },

  hasRecentSelectionActivity(id, maxAgeMs) {
    const v = this.views.get(id);
    if (!v) return false;
    const since = Math.max(v.lastSelectionAt || 0, v.lastSelectionAttemptAt || 0);
    return since > 0 && Date.now() - since < maxAgeMs;
  },

  getSelection(id, opts) {
    const v = this.views.get(id);
    if (!v || typeof v.term.getSelection !== 'function') return '';
    const text = v.term.getSelection();
    if (text) {
      v.lastSelection = text;
      v.lastSelectionAt = Date.now();
      return text;
    }
    if (opts && opts.allowCached && v.lastSelection && Date.now() - v.lastSelectionAt < 30000) {
      return v.lastSelection;
    }
    return '';
  },

  // 선택 영역의 물리 행 정보 — TUI 가 끊어 놓은 명령을 잇는 데 쓴다.
  // 공개 좌표계가 엔진마다 0/1-based 로 달라 두 후보 중 getSelection() 과 맞는 쪽을 쓴다.
  _selectionRows(term) {
    const buf = term.buffer && term.buffer.active;
    const pos = typeof term.getSelectionPosition === 'function' ? term.getSelectionPosition() : null;
    if (!buf || !pos) return null;
    const plain = String(term.getSelection() || '').replace(/\s+/g, '');
    const cell = typeof buf.getNullCell === 'function' ? buf.getNullCell() : null;
    for (const off of [0, -1]) {
      const sx = Math.max(0, pos.start.x + off), sy = Math.max(0, pos.start.y + off);
      const ex = Math.max(0, pos.end.x + off), ey = Math.max(0, pos.end.y + off);
      if (ey < sy) continue;
      const rows = [];
      let ok = true;
      for (let y = sy; y <= ey; y++) {
        const line = buf.getLine(y);
        if (!line) { ok = false; break; }
        const from = y === sy ? sx : 0;
        const to = y === ey ? Math.min(ex, line.length) : line.length;
        let raw = '';
        for (let x = from; x < to; x++) raw += this._cellChar(line, x, cell);
        const lastCol = this._lastContentCol(line, cell);
        rows.push({
          raw,
          body: raw.replace(/\s+$/, ''),
          wrapped: y !== sy && !!line.isWrapped,
          trailingSpace: this._hasTrailingSpace(line, lastCol, cell),
          lastCol
        });
      }
      if (ok && rows.map((r) => r.raw).join('').replace(/\s+/g, '') === plain) return rows;
    }
    return null;
  },

  // TUI 줄바꿈·들여쓰기를 걷어낸 한 줄 텍스트 (긴 명령어 복사용)
  oneLineSelection(id) {
    const v = this.views.get(id);
    if (!v) return '';
    const rows = this._selectionRows(v.term);
    if (rows) return TermLinks.joinCommandRows(rows, v.term.cols);
    // 버퍼 좌표를 못 맞추면(선택이 이미 사라짐 등) 텍스트만으로 근사한다
    const text = this.getSelection(id, { allowCached: true });
    if (!text) return '';
    const lines = text.split(/\r?\n/);
    return TermLinks.joinCommandRows(lines.map((l) => ({
      raw: l, body: l.replace(/\s+$/, ''), wrapped: false, trailingSpace: /\s$/.test(l), lastCol: 0
    })), Infinity);
  },

  async copySelectionOneLine(id) {
    const text = this.oneLineSelection(id);
    if (!text) return false;
    try {
      await navigator.clipboard.writeText(text);
      App.showToast(tr('한 줄로 복사했습니다'), 1500);
      return true;
    } catch (_) {
      return false;
    }
  },

  // 마우스 위치의 표 (없으면 null) — 메뉴를 여는 시점에 뽑아 둔다. 그 뒤 출력으로 화면이 밀려도 안전하다
  tableAtPoint(id, ev) {
    const v = this.views.get(id);
    const screen = v && v.holder.querySelector('.xterm-screen');
    if (!screen) return null;
    const { term } = v;
    const buf = term.buffer.active;
    const rect = screen.getBoundingClientRect();
    const col = Math.floor((ev.clientX - rect.left) / (rect.width / term.cols));
    const row = Math.floor((ev.clientY - rect.top) / (rect.height / term.rows));
    if (!(col >= 0 && col < term.cols && row >= 0 && row < term.rows)) return null;
    const cell = buf.getNullCell();
    return TermLinks.tableAt((y) => {
      const line = buf.getLine(y);
      return line ? Array.from({ length: line.length }, (_, x) => this._cellChar(line, x, cell)) : null;
    }, buf.viewportY + row, col);
  },

  async copyTableCell(table) {
    try {
      await navigator.clipboard.writeText(table.cell);
      App.showToast(tr('셀을 복사했습니다'), 1500);
    } catch (_) {
      App.showToast(tr('복사하지 못했습니다'), 2500);
    }
  },

  // 스프레드시트·노션에 표로 붙도록 HTML 표와 TSV 를 함께 넣는다
  async copyTable(table) {
    const tsv = table.rows.map((r) => r.join('\t')).join('\n');
    // 색을 지정하지 않으면 WebKit 이 앱의 밝은 글자색을 넣어, 흰 문서에 붙였을 때 보이지 않는다
    const html = '<table style="color: #000">' + table.rows.map((r, i) => {
      const tag = i === 0 && table.header ? 'th' : 'td';
      return '<tr>' + r.map((c) => `<${tag}>${this._escapeSelectionHtml(c)}</${tag}>`).join('') + '</tr>';
    }).join('') + '</table>';
    try {
      try {
        await navigator.clipboard.write([new ClipboardItem({
          'text/plain': new Blob([tsv], { type: 'text/plain' }),
          'text/html': new Blob([html], { type: 'text/html' })
        })]);
      } catch (_) {
        await navigator.clipboard.writeText(tsv);
      }
      App.showToast(tr('표를 복사했습니다'), 1500);
    } catch (_) {
      App.showToast(tr('복사하지 못했습니다'), 2500);
    }
  },

  clearSelection(id) {
    const v = this.views.get(id);
    if (!v) return;
    if (typeof v.term.clearSelection === 'function') v.term.clearSelection();
    v.lastSelection = '';
    v.lastSelectionAt = 0;
    v.lastSelectionAttemptAt = 0;
  },

  // 터미널 본문(xterm 헬퍼 textarea)에 키보드 포커스를 준다.
  // 프리셋 칩·메뉴는 버튼이라 클릭만으로 포커스를 가져가므로, 명령을 흘려보낸 뒤
  // 여기서 되돌려야 /model 같은 대화형 선택을 곧바로 방향키로 조작할 수 있다.
  focusTerminal(id) {
    const v = this.views.get(id);
    if (!v) return;
    // 패널 배치·display 토글은 syncLayout 이 다음 프레임에 끝내므로 그 뒤에 포커스를 준다
    requestAnimationFrame(() => {
      if (!v.holder.classList.contains('active')) return;
      try { v.term.focus(); } catch (_) {}
    });
  },

  // xterm 의 paste 경로 사용 (bracketed paste 처리 포함) → onData → pty
  paste(id, text) {
    const v = this.views.get(id);
    if (v) {
      v.term.paste(text);
      v.resetInputMirror();
    }
  },

  setFontSize(n) {
    for (const v of this.views.values()) v.term.options.fontSize = n;
    this.fitActive();
  },

  // 기본 글꼴 체인 — 사용자 지정 글꼴이 글리프를 못 그릴 때의 폴백으로도 쓰인다
  DEFAULT_FONT: 'Menlo, Consolas, "D2Coding", "Cascadia Mono", monospace',

  // 설정의 fontFamily → xterm fontFamily 문자열. 빈 값이면 기본 체인 그대로.
  fontFamilyOption() {
    const st = (typeof App !== 'undefined' && App.state && App.state.settings) || {};
    const f = String(st.fontFamily || '').replace(/["']/g, '').trim();
    return f ? `"${f}", ${this.DEFAULT_FONT}` : this.DEFAULT_FONT;
  },

  // 셀 치수가 바뀌므로 적용 후 리핏 → PTY 리사이즈까지 이어진다
  setFontFamily() {
    const f = this.fontFamilyOption();
    for (const v of this.views.values()) {
      try { v.term.options.fontFamily = f; } catch (_) {}
    }
    this.fitActive();
  },

  // 가독성 설정 → xterm 옵션. 저장값이 없으면 xterm 기본과 같은 무보정 값.
  // minimumContrastRatio 는 Claude/Codex 가 많이 쓰는 dim·회색 출력이 배경에 묻히는 것을
  // 배경 대비 기준으로 자동 보정한다 (1 = 끔).
  readabilityOptions() {
    const st = (typeof App !== 'undefined' && App.state && App.state.settings) || {};
    const num = (v, def, lo, hi) => {
      const n = Number(v);
      return Number.isFinite(n) ? Math.max(lo, Math.min(hi, n)) : def;
    };
    return {
      lineHeight: num(st.lineHeight, 1, 1, 2),
      letterSpacing: num(st.letterSpacing, 0, 0, 4),
      minimumContrastRatio: num(st.minContrast, 1, 1, 21)
    };
  },

  // 셀 치수가 바뀌므로(줄 간격·자간) 적용 후 반드시 리핏 → PTY 리사이즈까지 이어진다
  applyReadability() {
    const opts = this.readabilityOptions();
    for (const v of this.views.values()) {
      for (const [k, val] of Object.entries(opts)) {
        try { v.term.options[k] = val; } catch (_) {}
      }
    }
    this.fitActive();
  },

  // 테마 변경 시 살아있는 모든 터미널의 배경/전경/ANSI 팔레트를 갈아끼운다.
  applyTheme() {
    const theme = Theme.termTheme();
    for (const v of this.views.values()) {
      try { v.term.options.theme = theme; } catch (_) {}
    }
  },

  dispose(id) {
    const v = this.views.get(id);
    if (v) {
      if (v.scrollDisposable) {
        try { v.scrollDisposable.dispose(); } catch (_) {}
      }
      if (v.selectionDisposable) {
        try { v.selectionDisposable.dispose(); } catch (_) {}
      }
      if (v.selectionHandler) {
        v.holder.removeEventListener('pointerdown', v.selectionStartHandler, true);
        v.holder.removeEventListener('mousedown', v.selectionStartHandler, true);
        v.holder.removeEventListener('pointermove', v.selectionMoveHandler, true);
        v.holder.removeEventListener('mousemove', v.selectionMoveHandler, true);
        v.holder.removeEventListener('pointerup', v.selectionHandler, true);
        v.holder.removeEventListener('mouseup', v.selectionHandler, true);
        window.removeEventListener('pointerup', v.selectionFinishHandler, true);
        window.removeEventListener('mouseup', v.selectionFinishHandler, true);
      }
      if (v.richCopyHandler) v.holder.removeEventListener('copy', v.richCopyHandler, true);
      if (v.dragScrollStopHandler) {
        v.dragScrollStopHandler(); // 진행 중이던 자동 스크롤 interval·mousemove 리스너 정리
        window.removeEventListener('mouseup', v.dragScrollStopHandler, true);
      }
      if (v.dragScrollStartHandler) v.holder.removeEventListener('mousedown', v.dragScrollStartHandler, true);
      if (v.panStop) {
        v.panStop(); // 진행 중이던 팬 스크롤 interval·mousemove 리스너 정리
        v.holder.removeEventListener('mousedown', v.panStartHandler, true);
        window.removeEventListener('mousedown', v.panWindowDownHandler, true);
        window.removeEventListener('wheel', v.panWheelHandler, { capture: true });
      }
      if (v.wheelHandler) v.holder.removeEventListener('wheel', v.wheelHandler, { capture: true });
      if (v.shiftClickHandler) v.holder.removeEventListener('mousedown', v.shiftClickHandler, true);
      if (v.rightDownHandler) {
        window.removeEventListener('pointerdown', v.rightDownHandler, true);
        window.removeEventListener('mousedown', v.rightDownHandler, true);
      }
      if (v.contextMenuHandler) v.holder.removeEventListener('contextmenu', v.contextMenuHandler);
      if (v.linkDisposable) {
        try { v.linkDisposable.dispose(); } catch (_) {}
      }
      if (v.oscDisposable) {
        try { v.oscDisposable.dispose(); } catch (_) {}
      }
      for (const m of v.promptMarkers || []) {
        try { m.dispose(); } catch (_) {}
      }
      this._detachWebgl(v);
      v.term.dispose();
      v.holder.remove();
      this.views.delete(id);
      this.syncComposerStates({ noFocus: true });
    }
  }
};

// 원격 제어 배너 문구 — 기기 이름이 없으면 일반 명칭으로
function remoteControlBannerText(p) {
  const name = (p && p.deviceName) || tr('모바일 기기');
  return tr('📱 {name} 이 제어 중 ({cols}×{rows})', { name, cols: p.cols, rows: p.rows });
}
