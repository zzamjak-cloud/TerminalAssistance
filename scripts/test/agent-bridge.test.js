// 에이전트 브리지의 버퍼 꼬리 추출(tailBufferLines)과 요청 응답 보장 검증
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const SRC = path.join(__dirname, '..', '..', 'src', 'renderer', 'agent-bridge.js');

function load(replies) {
  const sandbox = {
    ta: { onAgentReq() {}, agentApiReply: async (...a) => { replies.push(a); }, agentPromptDelivered: async () => {} },
    App: { state: { sessions: [], drafts: {} } },
    TerminalView: { views: new Map() },
    setTimeout, console, Promise,
  };
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(SRC, 'utf8') + ';globalThis.__t = tailBufferLines; globalThis.__b = AgentBridge;', sandbox);
  return sandbox;
}

exports.name = '에이전트 브리지';

exports.run = async function (t) {
  const replies = [];
  const sb = load(replies);
  const rows = ['a', 'b  ', '', 'c', '', ''];
  const at = (y) => (y < rows.length ? rows[y] : null);
  t.check('아래 빈 줄 제외 + 줄 수 제한', sb.__t(at, rows.length, 2) === '\nc');
  t.check('요청이 버퍼보다 크면 전체', sb.__t(at, rows.length, 99) === 'a\nb\n\nc');
  t.check('빈 버퍼는 빈 문자열', sb.__t(() => '', 5, 3) === '');

  await sb.__b.handle({ reqId: 'r1', kind: 'output', sessionId: 'x', lines: 5 });
  t.check('뷰 없으면 ok:false no_view 로 답한다', replies[0][0] === 'r1' && replies[0][1] === false && replies[0][3] === 'no_view');
  await sb.__b.handle({ reqId: 'r2', kind: 'prompt', sessionId: 'x', text: 'hi', ticket: 't' });
  t.check('알 수 없는 세션 프롬프트는 not_ready', replies[1][1] === false && replies[1][3] === 'not_ready');
  await sb.__b.handle({ reqId: 'r3', kind: 'zzz', sessionId: 'x' });
  t.check('알 수 없는 kind 도 한 번 답한다', replies.length === 3 && replies[2][1] === false);
};
