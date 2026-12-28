const path = require('path');

const TermLinks = require(path.join(__dirname, '..', '..', 'src', 'renderer', 'term-links.js'));

exports.name = '터미널 표 인식 (셀 복사·표로 복사)';

// 한글만 와이드(2칸)로 펼친 셀 배열 — xterm 버퍼와 같은 모양
const grid = (lines) => (y) => (lines[y] === undefined ? null
  : [...lines[y]].flatMap((c) => (/[가-힣]/.test(c) ? [c, ''] : [c])));
const at = (lines, row, col) => TermLinks.tableAt(grid(lines), row, col);

exports.run = function run(t) {
  const eq = (name, got, want) => t.check(name, JSON.stringify(got) === JSON.stringify(want), JSON.stringify(got));

  // Claude Code 실캡처 구조: 2칸 들여쓰기, 행마다 구분선, 셀은 단어 경계에서 줄바꿈
  const claude = [
    '본문 문장',
    '  ┌────────┬──────────────┬──────────────────────┐',
    '  │  항목  │     경로     │         설명         │',
    '  ├────────┼──────────────┼──────────────────────┤',
    '  │ 하나   │ /tmp/aaaa/bb │ 셀 안에서 줄바꿈이   │',
    '  │ ✅    │ bb/file.txt  │ 일어난 문장          │', // 이모지 폭 차이로 테두리가 한 칸 밀림
    '  ├────────┼──────────────┼──────────────────────┤',
    '  │ two    │              │ plain a - b words    │',
    '  │        │              │ wrapping             │',
    '  └────────┴──────────────┴──────────────────────┘',
    ''
  ];
  const c = at(claude, 4, 32);
  eq('여러 줄 셀·빈 셀·잘린 경로를 합쳐 표로 읽는다', c && c.rows, [
    ['항목', '경로', '설명'],
    ['하나 ✅', '/tmp/aaaa/bbbb/file.txt', '셀 안에서 줄바꿈이 일어난 문장'],
    ['two', '', 'plain a - b words wrapping']
  ]);
  eq('클릭한 셀 전체를 돌려준다', c && c.cell, '셀 안에서 줄바꿈이 일어난 문장');
  eq('셀의 둘째 줄을 눌러도 같은 셀이다', at(claude, 5, 14).cell, '/tmp/aaaa/bbbb/file.txt');
  eq('빈 셀은 빈 문자열', at(claude, 7, 15).cell, '');
  eq('구분선 위에서는 셀 없이 표만', at(claude, 3, 5).cell, '');
  t.check('표 바깥은 null', at(claude, 0, 3) === null && at(claude, 4, 0) === null && at(claude, 4, 60) === null);

  const headerOnly = [
    '┌──────┬───────┐',
    '│ name │ state │',
    '├──────┼───────┤',
    '│ a    │ ok    │',
    '│ b    │       │',
    '│ c    │ fail  │',
    '└──────┴───────┘'
  ];
  const h = at(headerOnly, 5, 9);
  eq('머리글 아래에만 선이 있으면 줄마다 한 행', h && h.rows, [['name', 'state'], ['a', 'ok'], ['b', ''], ['c', 'fail']]);
  eq('그때도 클릭한 셀을 찾는다', h && h.cell, 'fail');

  const oneRow = [
    '┌─────┬────────────┐',
    '│ k   │ value      │',
    '├─────┼────────────┤',
    '│ a   │ long words │',
    '│     │ wrapped    │',
    '└─────┴────────────┘'
  ];
  eq('본문이 한 행뿐이면 줄바꿈을 합친다', at(oneRow, 4, 8).rows, [['k', 'value'], ['a', 'long words wrapped']]);

  const bullet = ['⏺ ' + claude[1].trim(), ...claude.slice(2)];
  t.check('글머리(⏺)로 시작하는 위 테두리도 인식한다', (at(bullet, 1, 5) || {}).cell === '항목' && at(bullet, 0, 0) === null);

  t.check('1열 상자는 표가 아니다', at(['╭─────╮', '│ hi  │', '╰─────╯'], 1, 2) === null);
  t.check('위 테두리가 잘린 표는 null', at(claude.slice(2), 2, 5) === null);
  t.check('아래 테두리가 아직 없는 표는 null', at(claude.slice(0, 8), 4, 5) === null);
};
