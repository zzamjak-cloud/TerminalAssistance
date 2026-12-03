// 세션 컨텍스트 사용량 조회 — 에이전트가 응답을 마친 시점에 프런트가 경고 배너 여부를 판단하는 근거.
// 읽기 전용이다: 앱은 알리기만 하고 /clear·/new 같은 입력을 PTY 로 보내지 않는다.
use crate::pty::PtyManager;
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use tauri::State;

#[derive(Serialize, Debug, PartialEq)]
pub struct ContextUsage {
    pub agent: &'static str, // "claude" | "codex"
    pub tokens: u64,
    pub window: Option<u64>,
    #[serde(rename = "convId")]
    pub conv_id: String,
}

const TAIL_START: u64 = 256 * 1024;
const TAIL_MAX: u64 = 4 * 1024 * 1024;

/// 파일 꼬리 n 바이트의 줄들. 중간에서 잘린 첫 줄은 버린다 (파일 전체를 읽은 경우는 유지)
fn read_tail_lines(path: &Path, n: u64) -> Option<(Vec<String>, bool)> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(n);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(n).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        lines.next();
    }
    Some((lines.map(str::to_string).collect(), start == 0))
}

/// 꼬리 크기를 4배씩 늘리며 parse 가 값을 찾을 때까지 재시도 (최대 4MB)
fn scan_tail<T>(path: &Path, parse: impl Fn(&[String]) -> Option<T>) -> Option<T> {
    let mut n = TAIL_START;
    loop {
        let (lines, whole) = read_tail_lines(path, n)?;
        if let Some(v) = parse(&lines) {
            return Some(v);
        }
        if whole || n >= TAIL_MAX {
            return None;
        }
        n = (n * 4).min(TAIL_MAX);
    }
}

/// Claude transcript 줄들에서 가장 최근 메인 체인 assistant 응답의 컨텍스트 토큰.
/// 사이드체인(서브에이전트)과 토큰 합이 0인 레코드(API 오류의 <synthetic>)는 건너뛴다
pub fn parse_claude_tokens(lines: &[String]) -> Option<u64> {
    lines.iter().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"].as_str() != Some("assistant") || v["isSidechain"].as_bool() == Some(true) {
            return None;
        }
        let u = &v["message"]["usage"];
        let sum: u64 = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
            .iter()
            .map(|k| u[*k].as_u64().unwrap_or(0))
            .sum();
        (sum > 0).then_some(sum)
    })
}

/// Codex rollout 줄들에서 마지막 token_count 의 (현재 입력 토큰, 컨텍스트 창).
/// cached_input_tokens 는 input_tokens 의 부분집합이라 더하지 않는다
pub fn parse_codex_tokens(lines: &[String]) -> Option<(u64, Option<u64>)> {
    lines.iter().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"].as_str() != Some("event_msg") || v["payload"]["type"].as_str() != Some("token_count") {
            return None;
        }
        let info = &v["payload"]["info"];
        if info.is_null() {
            return None;
        }
        let tokens = info["last_token_usage"]["input_tokens"].as_u64()?;
        Some((tokens, info["model_context_window"].as_u64()))
    })
}

/// ~/.claude/projects/*/<sid>.jsonl — 실행 폴더가 달랐을 수 있어 프로젝트 하위 전체에서 찾는다
pub(crate) fn find_claude_transcript(sid: &str) -> Option<std::path::PathBuf> {
    let root = crate::claude::home_dir()?.join(".claude").join("projects");
    fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join(format!("{}.jsonl", sid)))
        .find(|p| p.is_file())
}

fn claude_usage(t: &crate::resume::ResumeTarget) -> Option<ContextUsage> {
    let sid = crate::hooks::claude_session_of(t.id.clone())?;
    if !crate::resume::is_uuid(&sid) || crate::hooks::state_ts(&t.id)? <= t.created_at_ms {
        return None;
    }
    let path = find_claude_transcript(&sid)?;
    let tokens = scan_tail(&path, parse_claude_tokens)?;
    Some(ContextUsage { agent: "claude", tokens, window: None, conv_id: sid })
}

/// 탭이 생긴 뒤 수정된, 실행 경로가 같은 최신 rollout 과 그 대화 id
fn codex_rollout(created_at_ms: u64, cwd: &str) -> Option<(std::path::PathBuf, String)> {
    crate::codex::recent_rollouts(2).into_iter().find_map(|(p, mtime)| {
        if mtime < created_at_ms {
            return None;
        }
        let (id, c) = crate::codex::codex_meta(&p)?;
        crate::codex::same_cwd(&c, cwd).then_some((p, id))
    })
}

// 같은 폴더의 최신 rollout 을 고르는 추측이라 부모·형제 탭의 대화를 집을 수 있다 (표시용이라 둔다)
#[cfg(unix)]
fn codex_usage(t: crate::resume::ResumeTarget) -> Option<ContextUsage> {
    let targets = [t];
    let (_, agent, proc_cwd) = crate::resume::probe_agents(&targets).into_iter().next()?;
    if agent != crate::resume::Agent::Codex {
        return None;
    }
    let (path, conv_id) = codex_rollout(targets[0].created_at_ms, &proc_cwd?)?;
    let (tokens, window) = scan_tail(&path, parse_codex_tokens).unwrap_or((0, None));
    Some(ContextUsage { agent: "codex", tokens, window, conv_id })
}

#[cfg(not(unix))]
fn codex_usage(_t: crate::resume::ResumeTarget) -> Option<ContextUsage> {
    None
}

#[tauri::command]
pub async fn context_usage(ptys: State<'_, PtyManager>, session_id: String) -> Result<Option<ContextUsage>, String> {
    let Some(t) = ptys.target(&session_id) else { return Ok(None) };
    tauri::async_runtime::spawn_blocking(move || claude_usage(&t).or_else(|| codex_usage(t)))
        .await
        .map_err(|e| e.to_string())
}

// ── 마지막 응답 원문 (에이전트 위임 결과 받기) ──

fn as_strs(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

/// content[] 의 text 항목들을 잇는다. tool_use·thinking 등은 건너뛴다
fn text_items(content: &Value, kinds: &[&str]) -> String {
    let Some(items) = content.as_array() else { return String::new() };
    let parts: Vec<&str> = items
        .iter()
        .filter(|i| i["type"].as_str().is_some_and(|t| kinds.contains(&t)))
        .filter_map(|i| i["text"].as_str())
        .filter(|t| !t.trim().is_empty())
        .collect();
    parts.join("\n\n")
}

/// 사람이 입력한 프롬프트인가 — tool_result 만 담긴 user 기록과 isMeta(명령 안내 등)는 턴 경계가 아니다
fn is_claude_prompt(v: &Value) -> bool {
    if v["isMeta"].as_bool() == Some(true) {
        return false;
    }
    let c = &v["message"]["content"];
    c.is_string() || c.as_array().is_some_and(|a| a.iter().any(|i| i["type"].as_str() == Some("text")))
}

/// Claude transcript 에서 최신 턴의 마지막 답변 텍스트.
/// Claude Code 는 응답 하나를 content 블록마다 다른 줄(같은 message.id)로 쓰므로 같은 id 의 텍스트를 모은다.
/// 마지막 assistant 가 도구 호출뿐이면 그 앞의 텍스트 응답으로 거슬러 가되, 사람 프롬프트를 넘지는 않는다
pub fn last_claude_answer(lines: &[&str]) -> Option<String> {
    let mut msg_id: Option<String> = None;
    let mut parts: Vec<String> = Vec::new();
    for l in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        match v["type"].as_str() {
            Some("assistant") => {
                let id = v["message"]["id"].as_str().map(str::to_string);
                if !parts.is_empty() && (id.is_none() || id != msg_id) {
                    break;
                }
                let text = text_items(&v["message"]["content"], &["text"]);
                if !text.is_empty() {
                    if parts.is_empty() {
                        msg_id = id;
                    }
                    parts.push(text);
                }
            }
            Some("user") if !parts.is_empty() => break,
            Some("user") if is_claude_prompt(&v) => return None,
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    Some(parts.join("\n\n"))
}

fn non_empty(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// Codex rollout 에서 최신 턴의 마지막 agent 메시지. event_msg 형식(agent_message·task_complete 의
/// last_agent_message·item_completed 의 AgentMessage)을 우선하고, 없으면 response_item 의 assistant 메시지.
/// 사람 입력(user_message·UserMessage·role user)을 만나면 멈춘다 — 이전 턴의 답을 돌려주지 않게
#[cfg_attr(not(unix), allow(dead_code))] // Windows 는 전경 프로세스를 몰라 Codex 기록을 읽지 않는다
pub fn last_codex_answer(lines: &[&str]) -> Option<String> {
    let mut fallback: Option<String> = None;
    for l in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        let p = &v["payload"];
        match (v["type"].as_str(), p["type"].as_str()) {
            (Some("event_msg"), Some("agent_message")) => {
                if let Some(m) = non_empty(&p["message"]) {
                    return Some(m);
                }
            }
            (Some("event_msg"), Some("task_complete")) => {
                if let Some(m) = non_empty(&p["last_agent_message"]) {
                    return Some(m);
                }
            }
            (Some("event_msg"), Some("item_completed")) => match p["item"]["type"].as_str() {
                Some("AgentMessage") => {
                    let t = text_items(&p["item"]["content"], &["Text", "text", "output_text"]);
                    if !t.is_empty() {
                        return Some(t);
                    }
                }
                Some("UserMessage") => break,
                _ => {}
            },
            (Some("event_msg"), Some("user_message")) => break,
            (Some("response_item"), Some("message")) => match p["role"].as_str() {
                Some("assistant") if fallback.is_none() => {
                    let t = text_items(&p["content"], &["output_text", "text"]);
                    if !t.is_empty() {
                        fallback = Some(t);
                    }
                }
                Some("user") => break,
                _ => {}
            },
            _ => {}
        }
    }
    fallback
}

/// lsof `-Fpn` 출력에서 Codex rollout 파일 경로 (`*/sessions/**/rollout-*.jsonl`). pids 순서(에이전트 먼저)를 따른다
#[cfg_attr(not(unix), allow(dead_code))] // Windows 는 전경 프로세스를 몰라 Codex 기록을 읽지 않는다
pub fn open_rollout_paths(lsof_text: &str, pids: &[u32]) -> Vec<String> {
    let found = crate::resume::parse_lsof_pn(lsof_text);
    let is_rollout = |n: &str| {
        let name = n.rsplit('/').next().unwrap_or("");
        n.contains("/sessions/") && name.starts_with("rollout-") && name.ends_with(".jsonl")
    };
    let mut out: Vec<String> = Vec::new();
    for pid in pids {
        for (p, n) in &found {
            if p == pid && is_rollout(n) && !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    out
}

/// 탭 → 그 탭의 codex 프로세스가 열어 둔 것을 확인한 rollout. 쓰기 사이에 파일을 닫아도 계속 쓰려고 기억한다.
/// lsof 로 확인한 경로만 넣는다 — 같은 폴더의 최신 rollout 추측은 부모·형제 탭의 대화를 잘못 집을 수 있다
fn pinned_rollouts() -> &'static std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>>> =
        std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

pub(crate) fn forget_rollout(tab: &str) {
    crate::util::plock(pinned_rollouts()).remove(tab);
}

#[cfg(unix)]
fn pinned_rollout(tab: &str, pids: &[u32]) -> Option<std::path::PathBuf> {
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let open = crate::resume::run_tool(crate::resume::LSOF, &["-w", "-n", "-P", "-p", &list, "-Fpn"])
        .map(|t| open_rollout_paths(&t, pids))
        .unwrap_or_default();
    let mut cache = crate::util::plock(pinned_rollouts());
    if let Some(p) = open.into_iter().next() {
        let p = std::path::PathBuf::from(p);
        cache.insert(tab.to_string(), p.clone());
        return Some(p);
    }
    match cache.get(tab) {
        Some(p) if p.is_file() => Some(p.clone()),
        Some(_) => {
            cache.remove(tab);
            None
        }
        None => None,
    }
}

fn claude_answer(t: &crate::resume::ResumeTarget) -> Option<(String, Option<String>)> {
    // 같은 id 로 복원된 탭의 이전 실행 기록은 쓰지 않는다
    let (agent, sid) = crate::hooks::agent_session_of(&t.id)
        .filter(|_| crate::hooks::state_ts(&t.id).is_some_and(|ts| ts > t.created_at_ms))?;
    if agent != "claude" || !crate::resume::is_uuid(&sid) {
        return None;
    }
    let text = scan_tail(&find_claude_transcript(&sid)?, |ls| last_claude_answer(&as_strs(ls)))?;
    Some((text, Some(sid)))
}

/// 탭 에이전트의 마지막 응답. (판별된 에이전트, (응답 원문, 대화 id)) — 기록을 못 읽으면 응답은 None (블로킹)
#[cfg(unix)]
pub(crate) fn last_answer(
    t: crate::resume::ResumeTarget,
    last_prompt: Option<String>,
    pinned_conv: Option<String>,
) -> (Option<String>, Option<(String, Option<String>)>) {
    use crate::resume::Agent;
    // 지금 전경의 에이전트가 기준 — 훅 상태 파일은 에이전트가 바뀌거나 끝난 뒤에도 남는다
    let Some((agent, pids)) = crate::resume::probe_agent_pids(&t) else { return (None, None) };
    let answer = match agent {
        Agent::Claude => claude_answer(&t),
        Agent::Codex => pinned_rollout(&t.id, &pids).and_then(|p| {
            let text = scan_tail(&p, |ls| last_codex_answer(&as_strs(ls)))?;
            Some((text, crate::codex::codex_meta(&p).map(|(id, _)| id)))
        }),
        // agy 는 대화 DB 를 열어 두지 않아 API 로 보낸 마지막 프롬프트로 대화를 특정한다
        Agent::Antigravity => last_prompt.and_then(|p| {
            let (conv, answer) = crate::agent_history::antigravity_answer(&t.cwd, t.created_at_ms, &p, pinned_conv.as_deref())?;
            Some((answer?, Some(conv)))
        }),
        _ => None,
    };
    (Some(agent.key().to_string()), answer)
}

/// Windows 는 전경 프로세스를 알 수 없어 훅 기록(Claude)만 쓴다
#[cfg(not(unix))]
pub(crate) fn last_answer(
    t: crate::resume::ResumeTarget,
    _last_prompt: Option<String>,
    _pinned_conv: Option<String>,
) -> (Option<String>, Option<(String, Option<String>)>) {
    let agent = crate::hooks::agent_session_of(&t.id).map(|(a, _)| a);
    (agent, claude_answer(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn claude_picks_latest_main_chain_with_usage() {
        let lines = s(&[
            r#"{"type":"assistant","message":{"usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":300}}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":999999}}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#,
            r#"{"type":"user","message":{}}"#,
            "not json",
        ]);
        assert_eq!(parse_claude_tokens(&lines), Some(330));
        assert_eq!(parse_claude_tokens(&s(&[r#"{"type":"user"}"#])), None);
    }

    #[test]
    fn codex_uses_last_token_count_and_skips_null_info() {
        let lines = s(&[
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":49119,"cached_input_tokens":47872},"model_context_window":258400}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#,
        ]);
        assert_eq!(parse_codex_tokens(&lines), Some((49119, Some(258400))));
        assert_eq!(parse_codex_tokens(&lines[1..]), None);
    }

    #[test]
    fn scan_tail_drops_partial_first_line_and_grows() {
        let dir = std::env::temp_dir().join(format!("ta-ctx-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        let mut body = String::from(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":777}}}"#,
        );
        body.push('\n');
        // 꼬리 256KB 안에는 usage 가 없도록 채운다 → 재시도로 앞쪽에서 찾아야 한다
        for _ in 0..4000 {
            body.push_str(r#"{"type":"user","message":{"content":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}}"#);
            body.push('\n');
        }
        fs::write(&p, &body).unwrap();
        assert_eq!(scan_tail(&p, parse_claude_tokens), Some(777));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_답변은_같은_메시지의_텍스트만_모은다() {
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"이전 질문"}}"#,
            r#"{"type":"assistant","message":{"id":"m0","content":[{"type":"text","text":"이전 답"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"질문"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"확인해 볼게요"},{"type":"tool_use","name":"Read"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"..."}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"thinking","thinking":"속마음"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"첫 문단"},{"type":"text","text":"둘째 문단"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"id":"s","content":[{"type":"text","text":"서브에이전트"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","name":"Bash"}]}}"#,
            "{broken",
        ];
        assert_eq!(last_claude_answer(&lines).as_deref(), Some("첫 문단\n\n둘째 문단"));
    }

    #[test]
    fn claude_마지막이_도구_호출뿐이면_앞의_답으로() {
        let lines = [
            r#"{"type":"user","message":{"content":"질문"}}"#,
            r#"{"type":"assistant","message":{"id":"a","content":[{"type":"text","text":"중간 설명"}]}}"#,
            r#"{"type":"assistant","message":{"id":"b","content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
        ];
        assert_eq!(last_claude_answer(&lines).as_deref(), Some("중간 설명"));
    }

    #[test]
    fn claude_사람_프롬프트를_넘지_않는다() {
        let lines = [
            r#"{"type":"assistant","message":{"id":"a","content":[{"type":"text","text":"지난 턴 답"}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"<local-command-caveat>"}}"#,
            r#"{"type":"user","message":{"content":"새 질문"}}"#,
            r#"{"type":"assistant","message":{"id":"b","content":[{"type":"tool_use","name":"Bash"}]}}"#,
        ];
        assert_eq!(last_claude_answer(&lines), None);
        assert_eq!(last_claude_answer(&["not json", ""]), None);
    }

    #[test]
    fn codex_event_형식을_우선한다() {
        let lines = [
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"이전"}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"이전 답"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"질문"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"최종 답"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"최종 답(아이템)"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            "garbage",
        ];
        assert_eq!(last_codex_answer(&lines).as_deref(), Some("최종 답"));
    }

    #[test]
    fn codex_대체_형식과_턴_경계() {
        // event_msg 가 없으면 response_item assistant
        let lines = [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"질문"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"가"},{"type":"output_text","text":"나"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell"}}"#,
        ];
        assert_eq!(last_codex_answer(&lines).as_deref(), Some("가\n\n나"));
        // 새 형식: task_complete.last_agent_message, item_completed AgentMessage
        let lines = [
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"Text","text":"질문"}]}}}"#,
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"Text","text":"아이템 답"}]}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":null}}"#,
        ];
        assert_eq!(last_codex_answer(&lines).as_deref(), Some("아이템 답"));
        let lines = [r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"끝"}}"#];
        assert_eq!(last_codex_answer(&lines).as_deref(), Some("끝"));
        // 실패한 턴(실제 기록 모양): 사람 입력 뒤에 답이 없다 → 이전 턴 답을 돌려주지 않는다
        let lines = [
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"이전 답"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"질문"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[]}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":null,"error":{"message":"x"}}}"#,
        ];
        assert_eq!(last_codex_answer(&lines), None);
    }

    #[test]
    fn lsof_출력에서_rollout_만_고른다() {
        let text = "p100\nn/Users/u/.codex/sessions/2026/12/04/rollout-2026-12-04T01-07-43-abc.jsonl\nn/Users/u/.codex/log/codex-tui.log\n\
p200\nn/Users/u/.codex/sessions/2026/12/03/rollout-x.jsonl\nn/Users/u/.codex/sessions/2026/12/04/rollout-2026-12-04T01-07-43-abc.jsonl\n\
nn/tmp/rollout-y.jsonl\nn/Users/u/.codex/sessions/2026/12/04/notes.jsonl\np300\nn/Users/u/.codex/sessions/2026/12/04/rollout-other.jsonl\n";
        // 탭 그룹 밖(300)의 파일은 넣지 않고, 에이전트 pid(200) 것이 먼저
        assert_eq!(
            open_rollout_paths(text, &[200, 100]),
            [
                "/Users/u/.codex/sessions/2026/12/03/rollout-x.jsonl",
                "/Users/u/.codex/sessions/2026/12/04/rollout-2026-12-04T01-07-43-abc.jsonl",
            ]
        );
        assert!(open_rollout_paths("p1\nn/x/sessions/a.jsonl\n", &[1]).is_empty());
    }

    // 실제 기록 파일 판독 확인용 (수동): TA_CTX_FILE=<jsonl> cargo test real_file -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_file() {
        let p = std::path::PathBuf::from(std::env::var("TA_CTX_FILE").expect("TA_CTX_FILE"));
        println!("claude={:?} codex={:?}", scan_tail(&p, parse_claude_tokens), scan_tail(&p, parse_codex_tokens));
        let ans = |f: fn(&[&str]) -> Option<String>| scan_tail(&p, |ls| f(&as_strs(ls))).map(|t| t.chars().count());
        println!("answer chars: claude={:?} codex={:?}", ans(last_claude_answer), ans(last_codex_answer));
    }
}
