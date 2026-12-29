// 서브 에이전트 정체 감시 — 일을 맡긴 서브가 멈췄거나, 끝났는데 메인이 이어받지 않으면 메인에 프롬프트를 보내 깨운다.
// 화면(웹뷰)이 아니라 여기서 감시·전송한다: 창이 가려지거나 숨으면 웹뷰 타이머가 멈출 수 있어 밤샘 실행을 지키지 못한다.
// 입력은 메인이 턴을 끝내고 쉬는 것이 확실할 때만 보낸다 — 허가·선택 창에 Enter 가 들어가면 임의 승인이 된다.
#![cfg_attr(not(unix), allow(dead_code))] // Windows 는 전경 프로세스를 몰라 Claude Code 만 감시한다
use crate::context::{find_claude_transcript, read_tail_lines};
use crate::i18n::{tr, trf};
use crate::pty::PtyManager;
use crate::resume::{Agent as Tool, ResumeTarget};
use crate::store::Store;
use crate::util::plock;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager};

const TICK: Duration = Duration::from_secs(60);
const IDLE_MS: u64 = 15 * 60 * 1000;
/// 감시 시작 전에 멈춘 서브도 이 시간 안의 것이면 본다 (메인이 이번 실행에서 움직였을 때만)
const LOOKBACK_MS: u64 = 3 * 3600 * 1000;
const REPEAT_MS: u64 = 3600 * 1000;
/// 같은 정체(서브 기록이 그대로)로 깨우는 최대 횟수
const MAX_WAKES: u32 = 3;
const TAIL_BYTES: u64 = 256 * 1024;
/// Claude Code 는 붙여넣기를 그리는 데 최대 1.4초가 걸리고, 그 전에 온 Enter 를 삼킨다
const PASTE_SETTLE: Duration = Duration::from_millis(2000);
const CONFIRM_TRIES: u32 = 20;
const CONFIRM_POLL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Waiting, // 「기다린다」고 말하고 멈춤
    Tool,    // 도구 호출 중 멈춤
    Orphan,  // 끝났는데 메인이 이어받지 않음
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Last {
    None,
    Text(String),
    Tool,
}

struct Agent {
    path: PathBuf,
    name: String,
    mtime: u64,
    /// 마지막 대화 기록 시각
    said_at: u64,
    last: Last,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Main {
    /// 마지막 대화 기록 시각 (도착한 알림 포함)
    last_at: u64,
    /// 메인이 마지막으로 응답한 시각
    replied_at: u64,
    /// 마지막 응답이 도구 호출이 아니라 글로 끝났는가
    ended: bool,
}

/// 탭의 메인 대화와 서브들
struct View {
    /// 메인 대화 기록 파일
    path: PathBuf,
    main: Main,
    agents: Vec<Agent>,
    /// 허가를 기다리는 중
    waiting: bool,
    /// 턴이 끝난 것이 기록 말고도 확인됐다
    done: bool,
}

#[derive(Clone, Copy)]
struct Seen {
    mtime: u64,
    at: u64,
    /// 이 정체로 깨운 횟수
    wakes: u32,
    /// 횟수를 다 써 마지막 알림까지 보냈다 — 기록이 바뀔 때까지 보지 않는다
    spent: bool,
}

fn message_of(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    matches!(v["type"].as_str(), Some("user" | "assistant")).then_some(v)
}

fn say_of(v: &Value) -> Last {
    let c = &v["message"]["content"];
    if let Some(s) = c.as_str() {
        return Last::Text(s.trim().to_string());
    }
    let Some(items) = c.as_array() else { return Last::None };
    let text = items
        .iter()
        .filter(|i| i["type"] == "text")
        .filter_map(|i| i["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if !text.trim().is_empty() {
        Last::Text(text.trim().to_string())
    } else if let Some(report) = items.iter().find(|i| i["type"] == "tool_use" && i["name"] == "SubagentHandback") {
        // 서브는 이 도구로 최종 보고를 내고 끝난다 — 도구 안에서 멈춘 것이 아니다
        Last::Text(report["input"]["message"].as_str().unwrap_or("").trim().to_string())
    } else if items.iter().any(|i| i["type"] == "tool_use") {
        Last::Tool
    } else {
        Last::None
    }
}

/// 마지막 assistant 기록이 한 말 (생각만 담긴 기록은 건너뛴다)
fn last_say(lines: &[String]) -> Last {
    lines
        .iter()
        .rev()
        .filter_map(|l| message_of(l))
        .filter(|v| v["type"] == "assistant")
        .map(|v| say_of(&v))
        .find(|s| *s != Last::None)
        .unwrap_or(Last::None)
}

fn ts_of(v: &Value) -> Option<u64> {
    crate::agent_history::parse_ts_ms(v["timestamp"].as_str()?)
}

/// 파일 수정 시각은 제목·모드 같은 대화가 아닌 기록으로도 바뀌므로 대화 기록의 시각을 쓴다.
/// 턴이 끝난 뒤에도 서브의 완료 알림이 user 기록으로 덧붙으므로, 끝났는지는 마지막 응답으로 본다
fn main_state(lines: &[String]) -> Option<Main> {
    let mut rows = lines.iter().rev().filter_map(|l| message_of(l)).filter(|v| v["isSidechain"] != true).peekable();
    let last_at = ts_of(rows.peek()?)?;
    let reply = rows.find(|v| v["type"] == "assistant")?;
    Some(Main { last_at, replied_at: ts_of(&reply)?, ended: matches!(say_of(&reply), Last::Text(_)) })
}

fn says_waiting(text: &str) -> bool {
    const DONE: [&str; 6] = ["보고했습니다", "보고합니다", "완료했습니다", "마쳤습니다", "커밋하지 않", "fails=0"];
    const WAIT: [&str; 12] = [
        "기다리", "기다립", "대기 중", "대기하", "pending", "in progress", "still running", "끝나면", "돌리는 중", "도는 중",
        "실행 중", "진행 중",
    ];
    let lower = text.to_lowercase();
    if DONE.iter().any(|d| lower.contains(d)) {
        return false;
    }
    let n = lower.chars().count();
    let tail: String = lower.chars().skip(n.saturating_sub(300)).collect();
    WAIT.iter().any(|w| tail.contains(w))
        || tail
            .match_indices("wait")
            .any(|(i, _)| !tail[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_'))
}

/// 정체한 서브 판정. 이미 알린 정체는 기록이 바뀌거나 REPEAT_MS 가 지나야 다시 본다
fn judge(agents: &[Agent], main: &Main, now: u64, idle: u64, seen: &HashMap<PathBuf, Seen>) -> Vec<(usize, Kind)> {
    let live: Vec<usize> = (0..agents.len())
        .filter(|&i| {
            !seen
                .get(&agents[i].path)
                .is_some_and(|s| s.mtime == agents[i].mtime && (s.spent || now.saturating_sub(s.at) < REPEAT_MS))
        })
        .collect();
    let quiet = |i: usize| now.saturating_sub(agents[i].mtime);
    let mut found: Vec<(usize, Kind)> = live
        .iter()
        .filter_map(|&i| match &agents[i].last {
            Last::Tool if quiet(i) >= idle * 2 => Some((i, Kind::Tool)),
            Last::Text(t) if quiet(i) >= idle && says_waiting(t) => Some((i, Kind::Waiting)),
            _ => None,
        })
        .collect();
    if found.is_empty() {
        if let Some(&i) = live.iter().max_by_key(|&&i| agents[i].mtime) {
            let unread = agents[i].said_at > main.replied_at;
            if unread && quiet(i) >= idle * 2 && now.saturating_sub(main.last_at) >= idle * 2 {
                found.push((i, Kind::Orphan));
            }
        }
    }
    found
}

fn mtime_ms(p: &Path) -> Option<u64> {
    let t = fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

fn read_agents(main: &Path, since: u64) -> Vec<Agent> {
    let Ok(entries) = fs::read_dir(main.with_extension("").join("subagents")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("agent-") || !name.ends_with(".jsonl") {
                return None;
            }
            let mtime = mtime_ms(&path).filter(|&t| t >= since)?;
            let (lines, _) = read_tail_lines(&path, TAIL_BYTES)?;
            let said_at = lines.iter().rev().filter_map(|l| message_of(l)).find_map(|v| ts_of(&v)).unwrap_or(mtime);
            Some(Agent { name: agent_name(&path), last: last_say(&lines), said_at, path, mtime })
        })
        .collect()
}

/// 프롬프트에 넣을 이름 — 한 줄, 제어문자 없음(붙여넣기 종료 시퀀스가 섞이면 뒤가 키 입력이 된다)
fn agent_name(path: &Path) -> String {
    let meta: Value = fs::read_to_string(path.with_extension("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("agent").trim_start_matches("agent-");
    let label = ["name", "description"].iter().find_map(|k| meta[*k].as_str().filter(|s| !s.trim().is_empty()));
    let raw = label.map_or_else(|| id.to_string(), |l| format!("{} [{id}]", l.chars().take(60).collect::<String>()));
    one_line(&raw)
}

fn one_line(raw: &str) -> String {
    raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn describe(agents: &[Agent], found: &[(usize, Kind)], now: u64) -> String {
    let mut parts: Vec<String> = found
        .iter()
        .take(6)
        .map(|&(i, k)| {
            let min = now.saturating_sub(agents[i].mtime) / 60_000;
            let why = match k {
                Kind::Waiting => tr("기다린다고 하고 멈춤"),
                Kind::Tool => tr("도구 호출 중 멈춤"),
                Kind::Orphan => tr("끝났는데 이어받지 않음"),
            };
            trf("{name}: {min}분째 조용함, {why}", &[("name", &agents[i].name), ("min", &min), ("why", &why)])
        })
        .collect();
    if found.len() > 6 {
        parts.push(format!("+{}", found.len() - 6));
    }
    parts.join(" / ")
}

fn paste(ptys: &PtyManager, tab: &str, text: &str) {
    ptys.write(tab, &format!("\x1b[200~{text}\x1b[201~"));
    std::thread::sleep(PASTE_SETTLE);
}

fn confirm(received: impl Fn() -> bool) -> bool {
    (0..CONFIRM_TRIES).any(|_| {
        std::thread::sleep(CONFIRM_POLL);
        received()
    })
}

/// 붙여넣기 + Enter 로 보내고 UserPromptSubmit 훅 기록으로 전송을 확인한다.
/// Stop 훅 없이 끝난 턴(API 오류·사용량 한도)에는 선택 메뉴가 떠 있을 수 있어 화면에 나타난 글에만 Enter 를 누른다
fn send_claude(ptys: &PtyManager, tab: &str, text: &str, mark: &str) -> bool {
    let state = || crate::hooks::state_of(tab);
    let received = || crate::hooks::received_prompt(tab, text);
    if state().as_deref() != Some("done") {
        return send_echoed(ptys, tab, text, mark, received);
    }
    paste(ptys, tab, text);
    // Enter 직전에 다시 본다 — 그사이 허가 창이 떴으면 누르지 않는다
    for _ in 0..2 {
        if state().as_deref() != Some("done") {
            break;
        }
        ptys.write(tab, "\r");
        if confirm(received) {
            return true;
        }
    }
    received()
}

/// 메인이 쉬는 것을 훅으로 확인하지 못할 때. 서브의 허가 창은 기록에 남지 않은 채 메인 화면에 뜨고 Enter 로 승인된다 —
/// 그 창은 붙여넣기를 무시하므로, 이번 글의 표식이 화면에 나타났을 때만 Enter 를 누른다
fn send_echoed(ptys: &PtyManager, tab: &str, text: &str, mark: &str, received: impl Fn() -> bool) -> bool {
    let (from, _) = ptys.output_since(tab, u64::MAX);
    paste(ptys, tab, text);
    if !shows(&ptys.output_since(tab, from).1, mark) {
        ptys.clear_input_dirty(tab);
        return false;
    }
    ptys.write(tab, "\r");
    confirm(received)
}

fn shows(out: &[u8], mark: &str) -> bool {
    plain_text(out).contains(mark)
}

/// 터미널 출력에서 제어 시퀀스와 공백을 뺀 글
fn plain_text(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(out);
    let mut it = text.chars().peekable();
    let mut plain = String::new();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            if !c.is_whitespace() && !c.is_control() {
                plain.push(c);
            }
            continue;
        }
        match it.next() {
            Some('[') => while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            Some(']') => {
                while let Some(c) = it.next() {
                    if c == '\x07' || (c == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    plain
}

/// 전경에서 도는 에이전트와 그 프로세스들 — 아니면 셸에 프롬프트가 입력된다
#[cfg(unix)]
fn foreground(t: &ResumeTarget) -> Option<(Tool, Vec<u32>)> {
    if t.fg_pgid.is_none() || t.fg_pgid == t.shell_pid.map(|p| p as i32) {
        return None;
    }
    crate::resume::probe_agent_pids(t)
}

#[cfg(not(unix))]
fn foreground(t: &ResumeTarget) -> Option<(Tool, Vec<u32>)> {
    crate::resume::probe_agents(std::slice::from_ref(t)).into_iter().next().map(|(_, a, _)| (a, Vec::new()))
}

fn claude_view(tab: &str, started: u64) -> Option<View> {
    let sid = crate::hooks::claude_session_of(tab.to_string()).filter(|s| crate::resume::is_uuid(s))?;
    let path = find_claude_transcript(&sid)?;
    let main = main_state(&read_tail_lines(&path, TAIL_BYTES)?.0)?;
    let since = if main.last_at >= started { started.saturating_sub(LOOKBACK_MS) } else { started };
    let agents = read_agents(&path, since);
    let state = crate::hooks::state_of(tab);
    Some(View { path, main, agents, waiting: state.as_deref() == Some("waiting"), done: state.as_deref() == Some("done") })
}

fn parse_lines(lines: &[String]) -> Vec<Value> {
    lines.iter().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn codex_kind(v: &Value) -> &str {
    v["payload"]["type"].as_str().unwrap_or("")
}

/// 마지막 턴이 끝났으면 그 응답(중단이면 빈 글), 아니면 작업 중
fn codex_last(rows: &[Value]) -> Last {
    let edge = rows.iter().rev().find(|v| matches!(codex_kind(v), "task_started" | "task_complete" | "turn_aborted"));
    match edge.map(|v| (codex_kind(v), v)) {
        Some(("task_complete", v)) => Last::Text(v["payload"]["last_agent_message"].as_str().unwrap_or("").trim().to_string()),
        Some(("turn_aborted", _)) => Last::Text(String::new()),
        _ if rows.is_empty() => Last::None,
        _ => Last::Tool,
    }
}

/// 턴이 끝났거나 wait_agent 로 서브를 기다리는 중이면 입력으로 깨울 수 있다 (기다림은 새 입력에 바로 풀린다).
/// 사용자가 중단한 턴은 끝난 것으로 보지 않는다
fn codex_main(rows: &[Value]) -> Option<Main> {
    let last_at = rows.iter().rev().find_map(ts_of)?;
    let reply = rows.iter().rev().find(|v| {
        let assistant = codex_kind(v) == "message" && v["payload"]["role"] == "assistant";
        assistant || matches!(codex_kind(v), "function_call" | "custom_tool_call" | "local_shell_call" | "reasoning" | "task_complete")
    })?;
    let edge = rows.iter().rposition(|v| matches!(codex_kind(v), "task_started" | "task_complete" | "turn_aborted"));
    let finished = edge.is_some_and(|i| codex_kind(&rows[i]) == "task_complete");
    let aborted = edge.is_some_and(|i| codex_kind(&rows[i]) == "turn_aborted");
    let waits = codex_kind(reply) == "function_call"
        && reply["payload"]["name"] == "wait_agent"
        && !rows.iter().any(|v| codex_kind(v) == "function_call_output" && v["payload"]["call_id"] == reply["payload"]["call_id"]);
    Some(Main { last_at, replied_at: ts_of(reply)?, ended: finished || (waits && !aborted) })
}

fn codex_agents(db: &Path, parent: &str, since: u64) -> Option<Vec<Agent>> {
    let conn = crate::agent_history::open_ro(db)?;
    let mut stmt = conn
        .prepare(
            "SELECT t.rollout_path, COALESCE(t.agent_nickname, ''), COALESCE(t.agent_path, t.id) \
             FROM thread_spawn_edges e JOIN threads t ON t.id = e.child_thread_id \
             WHERE e.parent_thread_id = ?1 AND e.status != 'closed' ORDER BY t.updated_at_ms DESC LIMIT 50",
        )
        .ok()?;
    let rows = stmt
        .query_map([parent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .ok()?;
    let agents = rows.flatten().filter_map(|(path, nick, task)| {
        let path = PathBuf::from(path);
        let mtime = mtime_ms(&path).filter(|&t| t >= since)?;
        let rows = parse_lines(&read_tail_lines(&path, TAIL_BYTES)?.0);
        let said_at = rows.iter().rev().find_map(ts_of).unwrap_or(mtime);
        Some(Agent { name: one_line(format!("{nick} [{task}]").trim()), last: codex_last(&rows), said_at, path, mtime })
    });
    Some(agents.collect())
}

/// 탭 → (codex pid, 화면으로 확인한 메인 대화 기록)
type CodexPins = HashMap<String, (u32, PathBuf)>;

fn letters(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().filter(|c| c.is_alphanumeric())
}

/// 대화의 마지막 사용자 입력과 최근 응답들이 화면(`screen` = 글자·숫자만)에 나온 비율과 그 대화의 마지막 메시지 시각.
/// 긴 턴에서는 사용자 입력이 화면에서 밀려나므로 응답 둘 이상이 맞아도 인정한다.
/// 맞은 글이 너무 짧아 다른 대화와 구분되지 않으면 None
fn codex_on_screen(rows: &[Value], screen: &str) -> Option<(usize, u64)> {
    const MIN_LETTERS: usize = 12;
    let said = |role: &'static str| {
        rows.iter().rev().filter(move |v| codex_kind(v) == "message" && v["payload"]["role"] == role).filter_map(move |v| {
            let text = v["payload"]["content"].as_array()?.iter().filter_map(|c| c["text"].as_str()).collect::<String>();
            let injected = role == "user" && (text.starts_with('<') || text.starts_with("# AGENTS.md"));
            let head: String = letters(&text).take(24).collect();
            (!injected && !head.is_empty()).then_some((ts_of(v)?, head))
        })
    };
    let user = said("user").next();
    let replies: Vec<(u64, String)> = said("assistant").take(4).collect();
    let shown = |h: &String| screen.contains(h.as_str());
    let user_shown = user.as_ref().is_some_and(|(_, h)| shown(h));
    let hits: Vec<&String> = replies.iter().chain(&user).map(|(_, h)| h).filter(|h| shown(h)).collect();
    let total = replies.len() + usize::from(user.is_some());
    let enough = hits.iter().map(|h| h.chars().count()).sum::<usize>() >= MIN_LETTERS
        && hits.len() * 2 >= total
        && (user_shown || hits.len() >= 2);
    let at = replies.iter().chain(&user).map(|(t, _)| *t).max()?;
    enough.then_some((hits.len() * 100 / total, at))
}

/// 공유 데몬에 붙은 TUI 는 기록 파일을 열지 않고 대화 id 도 남기지 않는다 — 탭 화면과 대화 내용을 대조해 찾는다.
/// 긴 작업의 화면 갱신이 스크롤백을 밀어내므로 찾은 대화를 기억해 둔다
#[cfg(unix)]
fn codex_by_screen(t: &ResumeTarget, pid: u32, ptys: &PtyManager, pins: &mut CodexPins) -> Option<PathBuf> {
    let db = codex_db()?;
    let screen: String = letters(&plain_text(&ptys.output_since(&t.id, 0).1)).collect();
    let hit = codex_threads(&db, t.created_at_ms)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| Some((codex_on_screen(&parse_lines(&read_tail_lines(&p, TAIL_BYTES)?.0), &screen)?, p)))
        .max_by_key(|(score, _)| *score);
    if let Some((_, path)) = hit {
        pins.insert(t.id.clone(), (pid, path));
    }
    pinned(pins, &t.id, pid)
}

/// 기억해 둔 대화. 다른 탭도 같은 대화로 연결됐으면 어느 쪽인지 알 수 없어 쓰지 않는다
fn pinned(pins: &CodexPins, tab: &str, pid: u32) -> Option<PathBuf> {
    let (_, path) = pins.get(tab).filter(|(p, _)| *p == pid)?;
    (!pins.iter().any(|(id, (_, other))| id != tab && other == path)).then(|| path.clone())
}

#[cfg(unix)]
fn codex_db() -> Option<PathBuf> {
    Some(crate::claude::home_dir()?.join(".codex").join("state_5.sqlite"))
}

/// `since` 뒤에 움직인 메인 대화들의 기록 파일
fn codex_threads(db: &Path, since: u64) -> Option<Vec<PathBuf>> {
    let conn = crate::agent_history::open_ro(db)?;
    let mut stmt = conn
        .prepare(
            "SELECT rollout_path FROM threads WHERE updated_at_ms >= ?1 \
             AND id NOT IN (SELECT child_thread_id FROM thread_spawn_edges) ORDER BY updated_at_ms DESC LIMIT 30",
        )
        .ok()?;
    let rows = stmt.query_map([since as i64], |r| r.get::<_, String>(0)).ok()?;
    Some(rows.flatten().map(PathBuf::from).collect())
}

#[cfg(unix)]
fn codex_view(t: &ResumeTarget, pids: &[u32], ptys: &PtyManager, pins: &mut CodexPins) -> Option<View> {
    // 서브의 기록도 같은 프로세스가 열어 두므로 메인 대화만 고른다
    let path = crate::context::open_rollouts(pids)
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| crate::codex::codex_meta(p).is_some())
        .max_by_key(|p| mtime_ms(p))
        .or_else(|| codex_by_screen(t, *pids.first()?, ptys, pins))?;
    let (id, _) = crate::codex::codex_meta(&path)?;
    let main = codex_main(&parse_lines(&read_tail_lines(&path, TAIL_BYTES)?.0))?;
    let agents = codex_agents(&codex_db()?, &id, t.created_at_ms)?;
    Some(View { path, main, agents, waiting: false, done: true })
}

/// (마지막 응답, 그 시각, 마지막 기록 시각)
fn agy_last(rows: &[Value]) -> Option<(Last, u64, u64)> {
    let reply = rows.iter().rev().find(|v| v["type"] == "PLANNER_RESPONSE")?;
    let last = if reply["tool_calls"].as_array().is_some_and(|a| !a.is_empty()) {
        Last::Tool
    } else {
        Last::Text(reply["content"].as_str().unwrap_or("").trim().to_string())
    };
    Some((last, agy_ts(reply)?, rows.iter().rev().find_map(agy_ts)?))
}

fn agy_ts(v: &Value) -> Option<u64> {
    crate::agent_history::parse_ts_ms(v["created_at"].as_str()?)
}

/// 서브는 send_message 로 보고한 뒤 맺음말을 더 남긴다 — 메인이 답한 뒤의 맺음말을 새 보고로 보지 않게 보고 시각을 쓴다
fn agy_said_at(rows: &[Value], fallback: u64) -> u64 {
    rows.iter()
        .rev()
        .take_while(|v| v["source"] == "MODEL")
        .find(|v| v["tool_calls"].as_array().is_some_and(|a| a.iter().any(|c| c["name"] == "send_message")))
        .and_then(agy_ts)
        .unwrap_or(fallback)
}

fn agy_transcript(dir: &Path, id: &str) -> PathBuf {
    dir.join("brain").join(id).join(".system_generated").join("logs").join("transcript.jsonl")
}

fn agy_view_in(dir: &Path, id: &str, since: u64) -> Option<View> {
    let path = agy_transcript(dir, id);
    let (last, replied_at, last_at) = agy_last(&parse_lines(&read_tail_lines(&path, TAIL_BYTES)?.0))?;
    let conn = crate::agent_history::open_ro(&dir.join("conversation_summaries.db"))?;
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, title, agent_name, has_waiting_steps FROM conversation_summaries \
             WHERE conversation_id = ?1 OR (parent_conversation_id = ?1 AND killed = 0) ORDER BY last_modified_time DESC LIMIT 50",
        )
        .ok()?;
    let rows: Vec<(String, String, String, bool)> =
        stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).ok()?.flatten().collect();
    // 서브의 허가 요청도 메인 화면에 뜬다
    let waiting = rows.iter().any(|r| r.3);
    let agents = rows
        .iter()
        .filter(|r| r.0 != id && crate::resume::is_uuid(&r.0))
        .filter_map(|(cid, title, name, _)| {
            let path = agy_transcript(dir, cid);
            let mtime = mtime_ms(&path).filter(|&t| t >= since)?;
            let rows = parse_lines(&read_tail_lines(&path, TAIL_BYTES)?.0);
            let (last, at, _) = agy_last(&rows)?;
            let label = if title.trim().is_empty() { name } else { title };
            let label: String = label.chars().take(60).collect();
            Some(Agent { name: one_line(&format!("{label} [{cid}]")), said_at: agy_said_at(&rows, at), last, path, mtime })
        })
        .collect();
    let main = Main { last_at, replied_at, ended: matches!(last, Last::Text(_)) };
    Some(View { path, main, agents, waiting, done: true })
}

/// agy 는 열어 둔 대화마다 presence/<대화 id>.lock 을 쥐고 있다
#[cfg(unix)]
fn agy_view(t: &ResumeTarget, pids: &[u32]) -> Option<View> {
    let dir = crate::agent_history::agy_dir()?;
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let text = crate::resume::run_tool(crate::resume::LSOF, &["-w", "-n", "-P", "-p", &list, "-Fpn"])?;
    let id = agy_locks(&text).into_iter().max_by_key(|id| mtime_ms(&agy_transcript(&dir, id)))?;
    agy_view_in(&dir, &id, t.created_at_ms)
}

fn agy_locks(lsof_text: &str) -> Vec<String> {
    crate::resume::parse_lsof_pn(lsof_text)
        .into_iter()
        .filter_map(|(_, n)| Some(n.split_once("/antigravity-cli/presence/")?.1.strip_suffix(".lock")?.to_string()))
        .filter(|id| crate::resume::is_uuid(id))
        .collect()
}

fn check_tab(
    app: &AppHandle,
    tab: &crate::pty::SessionInfo,
    started: u64,
    idle: u64,
    seen: &mut HashMap<PathBuf, Seen>,
    _pins: &mut CodexPins,
) {
    let ptys = app.state::<PtyManager>();
    let Some(target) = ptys.target(&tab.id) else { return };
    let front = foreground(&target);
    if !matches!(front, Some((Tool::Codex, _))) {
        _pins.remove(&tab.id);
    }
    let Some((tool, _pids)) = front else { return };
    let view = match tool {
        Tool::Claude => claude_view(&tab.id, started),
        #[cfg(unix)]
        Tool::Codex => codex_view(&target, &_pids, &ptys, _pins),
        #[cfg(unix)]
        Tool::Antigravity => agy_view(&target, &_pids),
        _ => None,
    };
    let Some(View { path, main, agents, waiting, done }) = view else { return };
    let waiting = waiting || (tool != Tool::Claude && tab.status == crate::pty::Status::Waiting);
    let now = crate::pty::now_ms();
    let found = judge(&agents, &main, now, idle, seen);
    if found.is_empty() {
        return;
    }
    // 메인이 아직 일하는 중이면 턴이 끝날 때까지 미룬다. 도구 안에서 오래 막혔으면 입력으로는 못 풀어 알리기만 한다.
    // 글로 끝난 뒤 오래 조용하면 Stop 훅이 없어도(API 오류로 끝난 턴) 끝난 것으로 본다
    let long_quiet = now.saturating_sub(main.last_at) >= idle * 2;
    let idle_main = main.ended && (done || long_quiet);
    if !waiting && !idle_main && !long_quiet {
        return;
    }
    let wakes = |i: usize| seen.get(&agents[i].path).filter(|s| s.mtime == agents[i].mtime).map_or(0, |s| s.wakes);
    let used: Vec<u32> = found.iter().map(|&(i, _)| wakes(i)).collect();
    let exhausted = used.iter().all(|&n| n >= MAX_WAKES);
    let blocked = waiting || !idle_main || ptys.input_dirty(&target.id);
    for (&(i, _), &n) in found.iter().zip(&used) {
        let wakes = if blocked || n >= MAX_WAKES { n } else { n + 1 };
        seen.insert(agents[i].path.clone(), Seen { mtime: agents[i].mtime, at: now, wakes, spent: n >= MAX_WAKES });
    }
    let what = describe(&agents, &found, now);
    let title = if exhausted {
        tr("서브 에이전트 정체 — 여러 번 깨웠지만 그대로입니다")
    } else if waiting {
        tr("서브 에이전트 정체 — 메인이 허가를 기다립니다")
    } else if !idle_main {
        tr("서브 에이전트 정체 — 메인이 작업 중에 멈춰 깨울 수 없습니다")
    } else if blocked {
        tr("서브 에이전트 정체 — 입력창에 쓰던 글이 있어 깨우지 않았습니다")
    } else {
        let mark = format!("#{:05}", now / 1000 % 100_000);
        let prompt = trf(
            "[서브 에이전트 감시 {mark}] 정체 감지 — {what}. 메시지를 보내 상태를 묻거나 남은 일을 이어 맡기고, 끝난 에이전트의 결과는 확인해 다음 작업을 진행해 주세요. 남은 일이 없으면 그대로 마치면 됩니다.",
            &[("mark", &mark), ("what", &what)],
        );
        let sent = match tool {
            Tool::Claude => send_claude(&ptys, &target.id, &prompt, &mark),
            _ => send_echoed(&ptys, &target.id, &prompt, &mark, || {
                read_tail_lines(&path, TAIL_BYTES).is_some_and(|(l, _)| l.iter().any(|l| l.contains(&mark)))
            }),
        };
        if sent {
            tr("서브 에이전트 정체 — 메인을 깨웠습니다")
        } else {
            tr("서브 에이전트 정체 — 깨우기 프롬프트가 전송되지 않았을 수 있습니다 (허가 창 확인 필요)")
        }
    };
    let _ = crate::show_clickable_notification(app, format!("{title} · {}", tab.title), what, Some(tab.id.clone()));
}

/// 앱 시작 시 1회 기동. 설정이 꺼져 있으면 아무것도 읽지 않는다
pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let started = crate::pty::now_ms();
        // 실앱 검증용 단축 — 배포 빌드에서는 무시한다
        let fast = cfg!(debug_assertions)
            .then(|| std::env::var("TA_SUBWATCH_IDLE_SEC").ok()?.parse::<u64>().ok())
            .flatten();
        let idle = fast.map_or(IDLE_MS, |s| s * 1000);
        let tick = fast.map_or(TICK, |_| Duration::from_secs(3));
        let mut seen = HashMap::new();
        let mut pins = CodexPins::new();
        loop {
            std::thread::sleep(tick);
            if !plock(&app.state::<Mutex<Store>>()).data.settings.subagent_auto_wake {
                continue;
            }
            let tabs = app.state::<PtyManager>().list();
            pins.retain(|id, _| tabs.iter().any(|t| t.id == *id && t.status != crate::pty::Status::Exited));
            for tab in tabs {
                if tab.status != crate::pty::Status::Exited {
                    check_tab(&app, &tab, started, idle, &mut seen, &mut pins);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = 60_000;
    const NOW: u64 = 1_000 * M;

    fn agent(id: &str, quiet_min: u64, last: Last) -> Agent {
        Agent { path: PathBuf::from(id), name: id.into(), mtime: NOW - quiet_min * M, said_at: NOW - quiet_min * M, last }
    }
    fn text(s: &str) -> Last {
        Last::Text(s.into())
    }
    fn run(a: &[Agent], main_quiet_min: u64, seen: &HashMap<PathBuf, Seen>) -> Vec<(usize, Kind)> {
        let at = NOW - main_quiet_min * M;
        judge(a, &Main { last_at: at, replied_at: at, ended: true }, NOW, IDLE_MS, seen)
    }

    #[test]
    fn 대기_문구_판정은_기존_스크립트와_같다() {
        for s in ["빌드가 끝나면 이어서 하겠습니다", "I'll wait for it", "테스트 실행 중입니다", "Still running", "waiting"] {
            assert!(says_waiting(s), "{s}");
        }
        for s in ["빌드를 고쳤습니다", "await 를 추가했다", "대기 중이던 작업까지 모두 완료했습니다", "fails=0, pending 없음"] {
            assert!(!says_waiting(s), "{s}");
        }
        assert!(!says_waiting(&format!("기다리는 중 {}", "가".repeat(400))), "끝 300자만 본다");
    }

    #[test]
    fn 정체_세_가지와_기준_시간() {
        let none = HashMap::new();
        assert!(run(&[agent("a", 14, text("기다리는 중"))], 1, &none).is_empty());
        assert_eq!(run(&[agent("a", 15, text("기다리는 중"))], 1, &none), [(0, Kind::Waiting)]);
        assert!(run(&[agent("a", 29, Last::Tool)], 1, &none).is_empty());
        assert_eq!(run(&[agent("a", 30, Last::Tool)], 1, &none), [(0, Kind::Tool)]);
        assert_eq!(run(&[agent("a", 40, text("결과입니다"))], 41, &none), [(0, Kind::Orphan)]);
        assert!(run(&[agent("a", 29, text("결과입니다"))], 41, &none).is_empty());
    }

    #[test]
    fn 메인이_보고를_받고_끝낸_세션은_깨우지_않는다() {
        let a = [agent("a", 60, text("결과입니다"))];
        assert!(run(&a, 55, &HashMap::new()).is_empty());
        // 보고 2초 만에 답한 것도 받은 것이다
        let quick = Main { last_at: a[0].said_at + 2_000, replied_at: a[0].said_at + 2_000, ended: true };
        assert!(judge(&a, &quick, NOW, IDLE_MS, &HashMap::new()).is_empty());
        // 완료 알림만 도착하고 메인이 답하지 않았으면 이어받지 못한 것이다
        let silent = Main { last_at: a[0].said_at + 2_000, replied_at: a[0].said_at - M, ended: true };
        assert_eq!(judge(&a, &silent, NOW, IDLE_MS, &HashMap::new()), [(0, Kind::Orphan)]);
    }

    #[test]
    fn 같은_정체는_한_시간_뒤나_기록이_바뀌면_다시_본다() {
        let a = [agent("a", 90, Last::Tool)];
        let seen = |ago: u64, mtime: u64| HashMap::from([(PathBuf::from("a"), Seen { mtime, at: NOW - ago * M, wakes: 1, spent: false })]);
        assert!(run(&a, 1, &seen(59, a[0].mtime)).is_empty());
        assert_eq!(run(&a, 1, &seen(60, a[0].mtime)).len(), 1);
        assert_eq!(run(&a, 1, &seen(5, a[0].mtime - 1)).len(), 1);
    }

    #[test]
    fn 횟수를_다_쓴_서브가_다른_서브의_감시를_막지_않는다() {
        let spent = |a: &Agent| HashMap::from([(a.path.clone(), Seen { mtime: a.mtime, at: NOW - 300 * M, wakes: MAX_WAKES, spent: true })]);
        let a = [agent("a", 400, Last::Tool), agent("b", 20, text("기다리는 중"))];
        assert_eq!(run(&a, 1, &spent(&a[0])), [(1, Kind::Waiting)]);
        let a = [agent("a", 400, Last::Tool), agent("b", 40, text("결과입니다"))];
        assert_eq!(run(&a, 41, &spent(&a[0])), [(1, Kind::Orphan)]);
    }

    #[test]
    fn 기록에서_마지막_말과_메인_상태를_읽는다() {
        let l = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let tool = r#"{"type":"assistant","timestamp":"2026-12-29T06:00:00.000Z","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#;
        let result = r#"{"type":"user","timestamp":"2026-12-29T06:00:05.000Z","message":{"content":[{"type":"tool_result"}]}}"#;
        let think = r#"{"type":"assistant","timestamp":"2026-12-29T06:00:06.000Z","message":{"content":[{"type":"thinking","thinking":"x"}]}}"#;
        let say = r#"{"type":"assistant","timestamp":"2026-12-29T06:00:10.000Z","message":{"content":[{"type":"text","text":"끝"}]}}"#;
        let meta = r#"{"type":"mode","mode":"normal"}"#;
        assert_eq!(last_say(&l(&[say, tool, result, think])), Last::Tool);
        assert_eq!(last_say(&l(&[tool, result, say, meta])), text("끝"));
        let handback = r#"{"type":"assistant","timestamp":"2026-12-29T06:00:20.000Z","message":{"content":[{"type":"tool_use","name":"SubagentHandback","input":{"message":"보고"}}]}}"#;
        assert_eq!(last_say(&l(&[tool, result, handback, result])), text("보고"), "보고로 끝난 서브는 도구 멈춤이 아니다");
        let done = main_state(&l(&[tool, result, say, meta])).unwrap();
        assert!(done.ended && done.last_at == done.replied_at);
        let note = r#"{"type":"user","timestamp":"2026-12-29T06:00:12.000Z","message":{"content":"<task-notification>"}}"#;
        let noted = main_state(&l(&[tool, result, say, note])).unwrap();
        assert_eq!(noted, Main { last_at: done.last_at + 2_000, ..done }, "완료 알림이 덧붙어도 끝난 턴이다");
        assert!(!main_state(&l(&[say, tool])).unwrap().ended, "도구·선택 창이 열린 턴은 끝난 것이 아니다");
        assert!(!main_state(&l(&[tool, result])).unwrap().ended);
    }

    #[test]
    fn 이름의_제어문자는_지운다() {
        let dir = std::env::temp_dir().join(format!("ta-subwatch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("agent-x1.meta.json"), r#"{"description":"a\u001b[201~\rb"}"#).unwrap();
        assert_eq!(agent_name(&dir.join("agent-x1.jsonl")), "a [201~ b [x1]");
        let _ = fs::remove_dir_all(&dir);
    }

    fn rows(s: &[&str]) -> Vec<Value> {
        s.iter().map(|x| serde_json::from_str(x).unwrap()).collect()
    }

    #[test]
    fn codex_기록에서_턴_상태를_읽는다() {
        let start = r#"{"timestamp":"2026-12-29T06:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}"#;
        let exec = r#"{"timestamp":"2026-12-29T06:00:01.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"a"}}"#;
        let wait = r#"{"timestamp":"2026-12-29T06:00:02.000Z","type":"response_item","payload":{"type":"function_call","name":"wait_agent","call_id":"w"}}"#;
        let tokens = r#"{"timestamp":"2026-12-29T06:00:03.000Z","type":"event_msg","payload":{"type":"token_count"}}"#;
        let woke = r#"{"timestamp":"2026-12-29T06:00:04.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"w"}}"#;
        let end = r#"{"timestamp":"2026-12-29T06:00:05.000Z","type":"event_msg","payload":{"type":"task_complete","last_agent_message":"끝"}}"#;
        let abort = r#"{"timestamp":"2026-12-29T06:00:06.000Z","type":"event_msg","payload":{"type":"turn_aborted"}}"#;
        assert_eq!(codex_last(&rows(&[start, exec])), Last::Tool);
        assert_eq!(codex_last(&rows(&[start, exec, end, tokens])), text("끝"));
        assert_eq!(codex_last(&rows(&[end, start])), Last::Tool, "새 턴이 시작됐다");
        let ended = |r: &[&str]| codex_main(&rows(r)).unwrap().ended;
        assert!(!ended(&[start, exec]), "도구(허가 창일 수 있음) 안에서는 입력하지 않는다");
        assert!(ended(&[start, wait, tokens]), "wait_agent 는 입력으로 풀린다");
        assert!(!ended(&[start, wait, woke]));
        assert!(ended(&[start, exec, end]));
        assert!(!ended(&[start, wait, abort]), "사용자가 중단했다");
        let m = codex_main(&rows(&[start, wait, tokens])).unwrap();
        assert_eq!(m.last_at - m.replied_at, 1_000);
    }

    #[test]
    fn codex_서브는_닫힌_것과_오래된_것을_뺀다() {
        let dir = std::env::temp_dir().join(format!("ta-subwatch-cx-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let roll = dir.join("rollout-a.jsonl");
        fs::write(&roll, r#"{"timestamp":"2026-12-29T06:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}"#).unwrap();
        let db = dir.join("s.sqlite");
        let _ = fs::remove_file(&db);
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(&format!(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT, agent_nickname TEXT, agent_path TEXT, updated_at_ms INTEGER);
             CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT, status TEXT);
             INSERT INTO threads VALUES ('a', '{0}', 'Arendt', '/root/x', 1), ('b', '{0}', 'Bohr', '/root/y', 2);
             INSERT INTO thread_spawn_edges VALUES ('p', 'a', 'open'), ('p', 'b', 'closed');",
            roll.display()
        ))
        .unwrap();
        let got = codex_agents(&db, "p", 0).unwrap();
        assert_eq!(got.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Arendt [/root/x]"]);
        assert_eq!(got[0].last, Last::Tool);
        assert!(codex_agents(&db, "p", u64::MAX).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_기록과_잠금을_읽는다() {
        let tool = r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-29T06:00:00Z","tool_calls":[{"name":"run_command"}]}"#;
        let msg = r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-29T06:00:10Z","tool_calls":[{"name":"send_message"}]}"#;
        let done = r#"{"source":"MODEL","type":"GENERIC","created_at":"2026-12-29T06:00:11Z","content":"sent"}"#;
        let say = r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-29T06:00:15Z","content":"전송했습니다."}"#;
        let sys = r#"{"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-12-29T06:00:20Z","content":"x"}"#;
        assert_eq!(agy_last(&rows(&[say, tool])).unwrap().0, Last::Tool);
        let all = rows(&[tool, msg, done, say]);
        let (last, at, _) = agy_last(&all).unwrap();
        assert_eq!(last, text("전송했습니다."));
        assert_eq!(at - agy_said_at(&all, at), 5_000, "보고한 시각을 쓴다");
        let (last, at, end) = agy_last(&rows(&[say, sys])).unwrap();
        assert!(last == text("전송했습니다.") && end - at == 5_000);
        let id = "7935d111-fbeb-4332-8557-54112c5dc4a6";
        let lsof = format!("p1\nn/U/.gemini/antigravity-cli/presence\nn/U/.gemini/antigravity-cli/presence/{id}.lock\nn/U/.gemini/antigravity-cli/conversations/x.db\n");
        assert_eq!(agy_locks(&lsof), [id]);
    }

    #[test]
    fn 화면에_나타난_표식만_인정한다() {
        assert!(shows("\x1b[2;3H\x1b[1m[서브 에이전트 감시 #0\x1b[0m\x1b[5C42 17]".as_bytes(), "#04217"));
        assert!(!shows("\x1b]0;제목 #04217\x07Press enter to confirm".as_bytes(), "#04217"), "창 제목은 화면이 아니다");
        assert!(!shows("감시 #04216".as_bytes(), "#04217"));
    }

    #[test]
    fn codex_대화를_화면으로_구분한다() {
        let m = |t: &str, role: &str, body: &str| {
            format!(r#"{{"timestamp":"2026-12-29T06:00:{t}.000Z","type":"response_item","payload":{{"type":"message","role":"{role}","content":[{{"text":"{body}"}}]}}}}"#)
        };
        let conv = |v: &[String]| rows(&v.iter().map(String::as_str).collect::<Vec<_>>());
        let a = conv(&[m("00", "user", "# AGENTS.md instructions"), m("01", "user", "진행해줘"), m("02", "assistant", "로그인 화면의 `버튼` 정렬을 고치겠습니다.")]);
        let b = conv(&[m("03", "user", "진행해줘"), m("04", "assistant", "결제 모듈 테스트를 먼저 돌려 보겠습니다.")]);
        let c = conv(&[m("05", "user", "진행해줘")]);
        let screen: String = letters(&plain_text("\x1b[1m› 진행해줘\x1b[0m\r\n• 로그인 화면의 버튼\r\n  정렬을 고치겠습니다.".as_bytes())).collect();
        let (sa, sb) = (codex_on_screen(&a, &screen), codex_on_screen(&b, &screen));
        assert_eq!(sa.unwrap().0, 100);
        assert!(sb.is_none(), "같은 짧은 입력만으로는 고르지 않는다");
        assert!(codex_on_screen(&c, &screen).is_none());
        assert!(codex_on_screen(&a, "다른화면").is_none());
        // 긴 턴: 사용자 입력은 밀려나고 뒤쪽 응답만 화면에 남았다
        let mut long = vec![m("06", "user", "진행해줘")];
        long.extend((10..20).map(|i| m(&i.to_string(), "assistant", &format!("{i}번째 단계의 검증을 시작합니다"))));
        let long = conv(&long);
        assert!(codex_on_screen(&long, "18번째단계의검증을시작합니다19번째단계의검증을시작합니다17번째단계의검증을시작합니다").is_some());
        assert!(codex_on_screen(&long, "진행해줘19번째단계의검증을시작합니다").is_none());
    }

    #[test]
    fn 두_탭이_같은_대화로_연결되면_쓰지_않는다() {
        let mut pins = CodexPins::from([("a".to_string(), (1, PathBuf::from("x"))), ("b".to_string(), (2, PathBuf::from("x")))]);
        assert!(pinned(&pins, "a", 1).is_none() && pinned(&pins, "b", 2).is_none());
        pins.insert("b".into(), (2, PathBuf::from("y")));
        assert_eq!(pinned(&pins, "a", 1), Some(PathBuf::from("x")));
        assert!(pinned(&pins, "a", 9).is_none(), "codex 를 다시 띄웠다");
    }
}
