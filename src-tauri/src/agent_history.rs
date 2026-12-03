// Claude·Codex 밖의 에이전트 대화 기록 — 업데이트 재시작 뒤 이어하기에 쓸 '이 폴더의 최근 대화 id'를 찾는다.
// 도구가 쓰는 DB 를 읽기 전용으로만 연다 (도구가 실행 중이어도 WAL 덕분에 함께 읽을 수 있다).
use crate::claude::home_dir;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Duration;

const SCAN_LIMIT: usize = 300;

fn open_ro(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    conn.busy_timeout(Duration::from_millis(500)).ok()?;
    Some(conn)
}

fn same_dir(a: &str, b: &str) -> bool {
    let t = |s: &str| s.trim_end_matches(['/', '\\']).to_string();
    t(a) == t(b)
}

/// `file:///경로` URI → 경로. 한글·공백은 %XX 로 인코딩돼 있다. Windows 는 `file:///C:/...`
fn file_uri_path(uri: &str) -> Option<String> {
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

/// opencode — session 표에서 이 폴더의 최상위·보관 안 된 세션을 최신순으로.
/// DB 위치는 OPENCODE_DB 로 바꿀 수 있고, 기본은 XDG 데이터 폴더(~/.local/share/opencode)
pub fn opencode_sessions(cwd: &str) -> Vec<String> {
    let db = match std::env::var_os("OPENCODE_DB") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| home_dir().map(|h| h.join(".local").join("share")));
            let Some(data) = data else { return Vec::new() };
            data.join("opencode").join("opencode.db")
        }
    };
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
}
