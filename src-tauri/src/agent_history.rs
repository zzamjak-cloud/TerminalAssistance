// Claude·Codex 밖의 에이전트 대화 기록 — 업데이트 재시작 뒤 이어하기에 쓸 '이 폴더의 최근 대화 id'를 찾는다.
// 도구가 쓰는 DB 를 읽기 전용으로만 연다 (도구가 실행 중이어도 WAL 덕분에 함께 읽을 수 있다).
use crate::claude::home_dir;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Duration;

const SCAN_LIMIT: usize = 300;

pub(crate) fn open_ro(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    conn.busy_timeout(Duration::from_millis(500)).ok()?;
    Some(conn)
}

pub(crate) fn same_dir(a: &str, b: &str) -> bool {
    let t = |s: &str| s.trim_end_matches(['/', '\\']).to_string();
    t(a) == t(b)
}

/// `file:///경로` URI → 경로. 한글·공백은 %XX 로 인코딩돼 있다. Windows 는 `file:///C:/...`
pub(crate) fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        if let Some(v) = hex {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    // /C:/x → C:/x
    let b = path.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        return Some(path[1..].to_string());
    }
    Some(path)
}

/// Antigravity CLI — conversation_summaries 표에서 이 폴더를 작업 공간으로 쓴 최상위 대화를 최신순으로
pub fn antigravity_sessions(cwd: &str) -> Vec<String> {
    let Some(home) = home_dir() else { return Vec::new() };
    antigravity_sessions_in(&home.join(".gemini").join("antigravity-cli").join("conversation_summaries.db"), cwd)
}

fn antigravity_sessions_in(db: &Path, cwd: &str) -> Vec<String> {
    let Some(conn) = open_ro(db) else { return Vec::new() };
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris FROM conversation_summaries \
         WHERE parent_conversation_id = '' ORDER BY last_modified_time DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([SCAN_LIMIT as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) else {
        return Vec::new();
    };
    rows.flatten()
        .filter(|(_, uris)| {
            serde_json::from_str::<Vec<String>>(uris)
                .unwrap_or_default()
                .iter()
                .filter_map(|u| file_uri_path(u))
                .any(|p| same_dir(&p, cwd))
        })
        .map(|(id, _)| id)
        .collect()
}

/// 프로토콜 버퍼 한 메시지의 (필드 번호, 길이 지정 값) 목록. 모르는 와이어 타입이나 깨진 길이면 None
pub(crate) fn pb_fields(buf: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    fn varint(buf: &[u8], i: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *buf.get(*i)?;
            *i += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let key = varint(buf, &mut i)?;
        match key & 7 {
            0 => {
                varint(buf, &mut i)?;
            }
            1 => i = i.checked_add(8).filter(|&e| e <= buf.len())?,
            5 => i = i.checked_add(4).filter(|&e| e <= buf.len())?,
            2 => {
                let len = usize::try_from(varint(buf, &mut i)?).ok()?;
                let end = i.checked_add(len).filter(|&e| e <= buf.len())?;
                out.push((key >> 3, &buf[i..end]));
                i = end;
            }
            _ => return None,
        }
    }
    Some(out)
}

/// 프로토콜 버퍼 한 메시지의 (필드 번호, varint 값) 목록. 길이 지정/고정 필드는 건너뛴다
pub(crate) fn pb_varints(buf: &[u8]) -> Option<Vec<(u64, u64)>> {
    fn varint(buf: &[u8], i: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *buf.get(*i)?;
            *i += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let key = varint(buf, &mut i)?;
        match key & 7 {
            0 => out.push((key >> 3, varint(buf, &mut i)?)),
            1 => i = i.checked_add(8).filter(|&e| e <= buf.len())?,
            5 => i = i.checked_add(4).filter(|&e| e <= buf.len())?,
            2 => {
                let len = usize::try_from(varint(buf, &mut i)?).ok()?;
                i = i.checked_add(len).filter(|&e| e <= buf.len())?;
            }
            _ => return None,
        }
    }
    Some(out)
}

/// 중첩 경로(필드 번호 열)를 따라가 마지막 값을 UTF-8 문자열로. 같은 번호가 여럿이면 첫 번째
fn pb_string(buf: &[u8], path: &[u64]) -> Option<String> {
    let (&head, rest) = path.split_first()?;
    let (_, v) = pb_fields(buf)?.into_iter().find(|(n, _)| *n == head)?;
    if rest.is_empty() {
        return String::from_utf8(v.to_vec()).ok();
    }
    pb_string(v, rest)
}

const AGY_USER_INPUT: i64 = 14;
const AGY_RESPONSE: i64 = 15;
const AGY_MAX_CANDIDATES: usize = 20;

/// agy 대화의 (마지막 사용자 입력, 그 뒤 마지막 비어 있지 않은 응답). 사용자 입력이 없으면 None
pub fn agy_last_answer(steps: &[(i64, i64, Vec<u8>)]) -> Option<(String, Option<String>)> {
    let mut sorted: Vec<&(i64, i64, Vec<u8>)> = steps.iter().collect();
    sorted.sort_by_key(|s| s.0);
    let at = sorted.iter().rposition(|s| s.1 == AGY_USER_INPUT)?;
    let prompt = pb_string(&sorted[at].2, &[19, 2]).or_else(|| pb_string(&sorted[at].2, &[19, 3, 1]))?;
    let answer = sorted[at + 1..]
        .iter()
        .rev()
        .filter(|s| s.1 == AGY_RESPONSE)
        .find_map(|s| pb_string(&s.2, &[20, 1]).or_else(|| pb_string(&s.2, &[20, 8])).filter(|t| !t.trim().is_empty()));
    Some((prompt, answer))
}

fn norm_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `2026-12-03 16:52:17.990586+00:00` → epoch ms (UTC 오프셋만 보정). 모양이 다르면 None
pub(crate) fn parse_ts_ms(s: &str) -> Option<u64> {
    let (date, rest) = s.trim().split_once([' ', 'T'])?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (time, off_min) = match rest.rfind(['+', '-']) {
        Some(i) if i > 0 => {
            let (h, mi) = rest[i + 1..].split_once(':').unwrap_or((&rest[i + 1..], "0"));
            let o = h.parse::<i64>().ok()? * 60 + mi.parse::<i64>().ok()?;
            (&rest[..i], if rest.as_bytes()[i] == b'-' { -o } else { o })
        }
        _ => (rest.trim_end_matches('Z'), 0),
    };
    let mut t = time.split(':');
    let (hh, mm) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec = t.next().unwrap_or("0");
    let (ss, frac) = sec.split_once('.').unwrap_or((sec, "0"));
    let ms = format!("{frac:0<3}")[..3].parse::<i64>().ok()?;
    // 그레고리력 날짜 → 1970-01-01 기준 일수
    let (yy, mp) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    let total = ((days * 24 + hh) * 60 + mm - off_min) * 60 + ss.parse::<i64>().ok()?;
    u64::try_from(total * 1000 + ms).ok()
}

pub(crate) fn agy_dir() -> Option<std::path::PathBuf> {
    Some(home_dir()?.join(".gemini").join("antigravity-cli"))
}

fn agy_steps(db: &Path) -> Option<Vec<(i64, i64, Vec<u8>)>> {
    let conn = open_ro(db)?;
    let mut stmt = conn.prepare("SELECT idx, step_type, step_payload FROM steps WHERE step_type IN (14, 15)").ok()?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?))).ok()?;
    Some(rows.flatten().collect())
}

/// 이 대화가 마지막으로 받은 입력이 `prompt` 와 같으면 그 응답을 돌려준다 (id 는 파일 경로에 쓰이므로 문자 검증)
fn agy_conversation_answer(dir: &Path, id: &str, prompt: &str) -> Option<Option<String>> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let steps = agy_steps(&dir.join("conversations").join(format!("{id}.db")))?;
    let (last, answer) = agy_last_answer(&steps)?;
    (norm_ws(&last) == norm_ws(prompt)).then_some(answer)
}

/// 탭이 마지막으로 API 에서 보낸 프롬프트로 agy 대화를 특정해 응답을 읽는다. agy 는 대화 DB 를 열어 두지 않아
/// 프로세스로는 못 찾으므로 프롬프트 글로 맞춘다. 후보가 정확히 하나일 때만 믿고, 아니면 None (화면 폴백)
pub fn antigravity_answer(
    cwd: &str,
    tab_created_ms: u64,
    last_prompt: &str,
    pinned: Option<&str>,
) -> Option<(String, Option<String>)> {
    let dir = agy_dir()?;
    if let Some(id) = pinned {
        if let Some(answer) = agy_conversation_answer(&dir, id, last_prompt) {
            return Some((id.to_string(), answer));
        }
    }
    let conn = open_ro(&dir.join("conversation_summaries.db"))?;
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, workspace_uris, last_modified_time FROM conversation_summaries \
             WHERE parent_conversation_id = '' ORDER BY last_modified_time DESC LIMIT ?1",
        )
        .ok()?;
    let rows = stmt
        .query_map([SCAN_LIMIT as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .ok()?;
    let mut hits = Vec::new();
    let mut seen = 0;
    for (id, uris, modified) in rows.flatten() {
        let here = serde_json::from_str::<Vec<String>>(&uris)
            .unwrap_or_default()
            .iter()
            .filter_map(|u| file_uri_path(u))
            .any(|p| same_dir(&p, cwd));
        // 시각을 못 읽으면 거르지 않는다
        if !here || parse_ts_ms(&modified).is_some_and(|ms| ms < tab_created_ms) {
            continue;
        }
        seen += 1;
        if seen > AGY_MAX_CANDIDATES {
            break;
        }
        if let Some(answer) = agy_conversation_answer(&dir, &id, last_prompt) {
            hits.push((id, answer));
        }
    }
    (hits.len() == 1).then(|| hits.remove(0))
}

pub(crate) fn opencode_db_path() -> Option<std::path::PathBuf> {
    match std::env::var_os("OPENCODE_DB") {
        Some(p) => Some(std::path::PathBuf::from(p)),
        None => {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| home_dir().map(|h| h.join(".local").join("share")))?;
            Some(data.join("opencode").join("opencode.db"))
        }
    }
}

/// opencode — session 표에서 이 폴더의 최상위·보관 안 된 세션을 최신순으로.
/// DB 위치는 OPENCODE_DB 로 바꿀 수 있고, 기본은 XDG 데이터 폴더(~/.local/share/opencode)
pub fn opencode_sessions(cwd: &str) -> Vec<String> {
    let Some(db) = opencode_db_path() else { return Vec::new() };
    opencode_sessions_in(&db, cwd)
}

fn opencode_sessions_in(db: &Path, cwd: &str) -> Vec<String> {
    let Some(conn) = open_ro(db) else { return Vec::new() };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, directory FROM session WHERE parent_id IS NULL AND time_archived IS NULL          ORDER BY time_updated DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([SCAN_LIMIT as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) else {
        return Vec::new();
    };
    rows.flatten().filter(|(_, dir)| same_dir(dir, cwd)).map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_file_uris() {
        assert_eq!(file_uri_path("file:///Users/u/my%20proj/%ED%95%9C").as_deref(), Some("/Users/u/my proj/한"));
        assert_eq!(file_uri_path("file:///C:/work/x").as_deref(), Some("C:/work/x"));
        assert_eq!(file_uri_path("file:///a/100%").as_deref(), Some("/a/100%"));
        assert_eq!(file_uri_path("file:///a/%zz").as_deref(), Some("/a/%zz"));
        assert_eq!(file_uri_path("/no/scheme"), None);
    }

    #[test]
    fn antigravity_rows_by_workspace() {
        let dir = std::env::temp_dir().join(format!("ta-agy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("s.db");
        let _ = std::fs::remove_file(&db);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, workspace_uris TEXT, \
             parent_conversation_id TEXT, last_modified_time TEXT);
             INSERT INTO conversation_summaries VALUES
              ('a', '[\"file:///p/%ED%95%9C\"]', '', '2026-11-01 00:00:00+00:00'),
              ('b', '[\"file:///p/%ED%95%9C/\"]', '', '2026-11-03 00:00:00+00:00'),
              ('sub', '[\"file:///p/%ED%95%9C\"]', 'b', '2026-11-04 00:00:00+00:00'),
              ('other', '[\"file:///q\"]', '', '2026-11-05 00:00:00+00:00'),
              ('bad', 'not json', '', '2026-11-06 00:00:00+00:00');",
        )
        .unwrap();
        drop(c);
        assert_eq!(antigravity_sessions_in(&db, "/p/한"), vec!["b".to_string(), "a".to_string()]);
        assert!(antigravity_sessions_in(&dir.join("none.db"), "/p").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pb_len(n: u64, body: &[u8]) -> Vec<u8> {
        let key = n << 3 | 2;
        let mut v = if key < 128 { vec![key as u8] } else { vec![(key & 0x7f) as u8 | 0x80, (key >> 7) as u8] };
        v.push(body.len() as u8);
        v.extend_from_slice(body);
        v
    }

    fn step(idx: i64, ty: i64, payload: Vec<u8>) -> (i64, i64, Vec<u8>) {
        (idx, ty, payload)
    }

    fn user(idx: i64, text: &str) -> (i64, i64, Vec<u8>) {
        step(idx, 14, pb_len(19, &pb_len(2, text.as_bytes())))
    }

    fn reply(idx: i64, text: &str) -> (i64, i64, Vec<u8>) {
        step(idx, 15, pb_len(20, &pb_len(1, text.as_bytes())))
    }

    #[test]
    fn agy_마지막_입력과_그_뒤_마지막_응답() {
        let steps = vec![reply(1, "이전 답"), user(2, "첫 질문"), reply(3, "중간"), user(5, "PING"), reply(7, "PONG 테스트 성공"), reply(8, ""), step(9, 17, vec![1, 2])];
        assert_eq!(agy_last_answer(&steps), Some(("PING".into(), Some("PONG 테스트 성공".into()))));
        // 정렬은 idx 기준
        let mut rev = steps.clone();
        rev.reverse();
        assert_eq!(agy_last_answer(&rev), agy_last_answer(&steps));
    }

    #[test]
    fn agy_응답_전과_깨진_기록() {
        assert_eq!(agy_last_answer(&[user(1, "q")]), Some(("q".into(), None)));
        assert_eq!(agy_last_answer(&[reply(1, "a")]), None);
        assert_eq!(agy_last_answer(&[]), None);
        assert_eq!(agy_last_answer(&[step(1, 14, vec![0xff, 0xff])]), None);
        // 길이가 남은 바이트보다 긴 필드
        assert_eq!(agy_last_answer(&[user(1, "q"), step(2, 15, vec![0xa2, 0x01, 50, b'x'])]), Some(("q".into(), None)));
        // 20.1 이 없으면 20.8
        let alt = step(2, 15, pb_len(20, &pb_len(8, b"fallback")));
        assert_eq!(agy_last_answer(&[user(1, "q"), alt]), Some(("q".into(), Some("fallback".into()))));
    }

    #[test]
    fn agy_시각_해석() {
        assert_eq!(parse_ts_ms("1970-01-01 00:00:01.5+00:00"), Some(1500));
        assert_eq!(parse_ts_ms("2026-12-03 16:52:17.990586+00:00"), Some(1_796_316_737_990));
        assert_eq!(parse_ts_ms("2026-12-03 17:52:17+01:00"), Some(1_796_316_737_000));
        assert_eq!(parse_ts_ms("garbage"), None);
    }

    #[test]
    fn agy_대화_id_검증과_공백_정규화() {
        let dir = std::env::temp_dir().join(format!("ta-agyc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conversations")).unwrap();
        let db = dir.join("conversations").join("c-1.db");
        let _ = std::fs::remove_file(&db);
        let c = Connection::open(&db).unwrap();
        c.execute_batch("CREATE TABLE steps (idx INTEGER, step_type INTEGER, status INTEGER, step_payload BLOB);").unwrap();
        for (i, t, p) in [user(1, "a  b\nc"), reply(2, "ok")] {
            c.execute("INSERT INTO steps VALUES (?1, ?2, 0, ?3)", rusqlite::params![i, t, p]).unwrap();
        }
        drop(c);
        assert_eq!(agy_conversation_answer(&dir, "c-1", " a b c "), Some(Some("ok".into())));
        assert_eq!(agy_conversation_answer(&dir, "c-1", "other"), None);
        assert_eq!(agy_conversation_answer(&dir, "../c-1", "a b c"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_rows_by_directory() {
        let dir = std::env::temp_dir().join(format!("ta-oc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("o.db");
        let _ = std::fs::remove_file(&db);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,              time_updated INTEGER NOT NULL, time_archived INTEGER);
             INSERT INTO session VALUES
              ('ses_a', NULL, '/p', 1, NULL),
              ('ses_b', NULL, '/p/', 3, NULL),
              ('ses_child', 'ses_b', '/p', 4, NULL),
              ('ses_old', NULL, '/p', 5, 9),
              ('ses_q', NULL, '/q', 6, NULL);",
        )
        .unwrap();
        drop(c);
        assert_eq!(opencode_sessions_in(&db, "/p"), vec!["ses_b".to_string(), "ses_a".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod live {
    // 실제 기록으로 확인할 때: TA_AGY_CWD=<폴더> cargo test live_agy -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_agy() {
        let cwd = std::env::var("TA_AGY_CWD").unwrap_or_default();
        let ids = super::antigravity_sessions(&cwd);
        println!("{cwd}: {} 개 {:?}", ids.len(), ids.iter().map(|s| &s[..8.min(s.len())]).collect::<Vec<_>>());
    }
    // TA_AGY_CONV=<대화 id> cargo test live_agy_conv -- --ignored --nocapture  (내용은 찍지 않고 길이만)
    #[test]
    #[ignore]
    fn live_agy_conv() {
        let id = std::env::var("TA_AGY_CONV").unwrap_or_default();
        let dir = super::agy_dir().unwrap();
        let steps = super::agy_steps(&dir.join("conversations").join(format!("{id}.db"))).unwrap_or_default();
        let types: Vec<i64> = steps.iter().map(|s| s.1).collect();
        println!("steps(14/15만) {}개 types={:?}", steps.len(), types);
        match super::agy_last_answer(&steps) {
            Some((p, a)) => println!("prompt {}B, answer {:?}B", p.len(), a.map(|t| t.len())),
            None => println!("사용자 입력 없음"),
        }
    }
}
