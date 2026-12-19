// 변경 검토의 diff 파서 검증 — DOM 없이 review.js 를 vm 샌드박스에 그대로 로드해 실제 구현을 돌린다.
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const SRC = path.join(__dirname, '..', '..', 'src', 'renderer', 'review.js');
const context = { App: {}, ta: {}, console };
vm.createContext(context);
vm.runInContext(
  fs.readFileSync(SRC, 'utf8') + ';globalThis.__rv = { parseUnifiedDiff, reviewStatusClass };',
  context
);
const { parseUnifiedDiff, reviewStatusClass } = context.__rv;

const types = (r) => r.lines.map((l) => l.type).join(',');

exports.name = '변경 검토 (diff 파서)';
exports.run = function (t) {
  // ── 헝크 헤더 줄 번호 ──
  const d1 = [
    'diff --git a/x.js b/x.js', 'index 1..2 100644', '--- a/x.js', '+++ b/x.js',
    '@@ -10,4 +20,5 @@ function f() {',
    ' keep1', '-old', '+new1', '+new2', ' keep2', ''
  ].join('\n');
  const r1 = parseUnifiedDiff(d1);
  t.check('헤더는 meta, 이후 hunk·본문', types(r1) === 'meta,meta,meta,meta,hunk,ctx,del,add,add,ctx');
  const body = r1.lines.slice(5);
  t.check('문맥 줄은 양쪽 번호가 함께 증가', body[0].oldNo === 10 && body[0].newNo === 20);
  t.check('삭제 줄은 옛 번호만', body[1].oldNo === 11 && body[1].newNo === null);
  t.check('추가 줄은 새 번호만', body[2].oldNo === null && body[2].newNo === 21 && body[3].newNo === 22);
  t.check('이어지는 문맥 줄 번호', body[4].oldNo === 12 && body[4].newNo === 23);
  t.check('본문 텍스트에서 접두사가 빠진다', body[1].text === 'old' && body[2].text === 'new1');

  // 줄 수 생략(`@@ -3 +3 @@`)은 1줄
  const r2 = parseUnifiedDiff('@@ -3 +3 @@\n-a\n+b\n');
  t.check('줄 수 생략 헝크', types(r2) === 'hunk,del,add' && r2.lines[1].oldNo === 3 && r2.lines[2].newNo === 3);

  // 여러 헝크 — 번호가 헝크마다 다시 시작
  const r3 = parseUnifiedDiff('@@ -1,1 +1,1 @@\n-a\n+b\n@@ -50,1 +60,1 @@\n-c\n+d\n');
  t.check('두 번째 헝크 번호 재설정', r3.lines[4].oldNo === 50 && r3.lines[5].newNo === 60);

  // ── \ No newline ──
  const r4 = parseUnifiedDiff('@@ -1,1 +1,1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n');
  t.check('No newline 줄은 note 이고 번호가 없다',
    types(r4) === 'hunk,del,note,add,note' && r4.lines[2].oldNo === null && r4.lines[2].newNo === null);
  t.check('No newline 뒤에도 번호가 이어진다', r4.lines[3].newNo === 1);

  // ── 이름 변경 ──
  const r5 = parseUnifiedDiff([
    'diff --git a/old name.js b/new name.js', 'similarity index 90%',
    'rename from old name.js', 'rename to new name.js',
    'index 1..2 100644', '--- a/old name.js', '+++ b/new name.js',
    '@@ -1,1 +1,1 @@', '-x', '+y'
  ].join('\n'));
  t.check('rename 헤더에서 옛·새 경로를 읽는다', r5.renameFrom === 'old name.js' && r5.renameTo === 'new name.js');
  t.check('순수 이름 변경(헝크 없음)도 meta 만 남긴다',
    types(parseUnifiedDiff('diff --git a/a b/b\nsimilarity index 100%\nrename from a\nrename to b\n')) === 'meta,meta,meta,meta');

  // ── 본문 안의 `---`/`+++` 모양 줄을 파일 헤더로 오인하지 않는다 ──
  const r6 = parseUnifiedDiff('@@ -1,2 +1,2 @@\n--- removed dashes\n+++ added pluses\n ctx\n');
  t.check('삭제된 `-- x` 는 del 이다', r6.lines[1].type === 'del' && r6.lines[1].text === '-- removed dashes');
  t.check('추가된 `++ x` 는 add 이다', r6.lines[2].type === 'add' && r6.lines[2].text === '++ added pluses');

  // ── 기타 ──
  t.check('빈 문맥 줄(공백이 지워진 경우)도 문맥으로 읽는다',
    types(parseUnifiedDiff('@@ -1,3 +1,3 @@\n a\n\n-b\n+c\n')) === 'hunk,ctx,ctx,del,add');
  t.check('CRLF 를 걷어낸다', parseUnifiedDiff('@@ -1 +1 @@\r\n+a\r\n').lines[1].text === 'a');
  t.check('빈 입력은 빈 모델', parseUnifiedDiff('').lines.length === 0 && parseUnifiedDiff(null).lines.length === 0);
  t.check('Binary 안내는 meta', types(parseUnifiedDiff('Binary files a/x and b/x differ\n')) === 'meta');
  t.check('HTML 모양 텍스트도 그대로 보존',
    parseUnifiedDiff('@@ -0,0 +1 @@\n+<img src=x onerror=alert(1)>\n').lines[1].text === '<img src=x onerror=alert(1)>');

  t.check('상태 글자 → 클래스',
    reviewStatusClass('A') === 'add' && reviewStatusClass('?') === 'add' && reviewStatusClass('D') === 'del'
    && reviewStatusClass('R') === 'ren' && reviewStatusClass('M') === 'mod');
};
