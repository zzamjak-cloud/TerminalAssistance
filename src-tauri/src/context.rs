// 세션 컨텍스트·토큰 효율 조회 — 메인 에이전트와 서브 에이전트의 컨텍스트 창 점유·캐시 효율·누적 소비를 수집한다.
// 읽기 전용이다: 앱은 표시·경고만 하고 /clear·/new 같은 입력을 PTY 로 보내지 않는다.
use crate::pty::PtyManager;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tauri::State;

/// 단일 에이전트(메인 또는 서브)의 토큰·캐시 지표
#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct TokenMetrics {
    /// 마지막 호출 기준 컨텍스트 창 점유 토큰 (신규 + 캐시 생성 + 캐시 읽기)
    pub current: u64,
    /// 직전 호출 대비 컨텍스트 변화량 (음수면 컴팩션·축소)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<i64>,
    /// 세션 내 최대 컨텍스트 창 크기
    pub peak: u64,
    /// 누적 신규(비캐시) 입력 토큰
    #[serde(rename = "inputTokens")]
    pub input_tokens: u64,
    /// 누적 캐시 생성(쓰기) 토큰
    #[serde(rename = "cacheCreateTokens")]
    pub cache_create_tokens: u64,
    /// 누적 캐시 재사용(읽기) 토큰
    #[serde(rename = "cacheReadTokens")]
    pub cache_read_tokens: u64,
    /// 누적 출력 토큰 (응답 + 사고 포함)
    #[serde(rename = "outputTokens")]
    pub output_tokens: u64,
    /// 유효 API 호출 횟수
    pub calls: u32,
}

impl TokenMetrics {
    /// 호출 1건의 (신규 입력, 캐시 생성, 캐시 읽기, 출력)을 누적 반영한다
    fn push_call(&mut self, fresh_in: u64, cache_create: u64, cache_read: u64, output: u64) {
        let ctx = fresh_in.saturating_add(cache_create).saturating_add(cache_read);
        if ctx == 0 && output == 0 {
            return;
        }
        if self.calls > 0 && ctx > 0 {
            self.delta = Some(ctx as i64 - self.current as i64);
        }
        if ctx > 0 {
            self.current = ctx;
            if ctx > self.peak {
                self.peak = ctx;
            }
        }
        self.input_tokens = self.input_tokens.saturating_add(fresh_in);
        self.cache_create_tokens = self.cache_create_tokens.saturating_add(cache_create);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.calls = self.calls.saturating_add(1);
    }

    fn has_data(&self) -> bool {
        self.calls > 0 || self.current > 0 || self.input_tokens > 0 || self.cache_read_tokens > 0
    }
}

/// 서브 에이전트 1개의 컨텍스트·토큰 사용량
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SubagentContextUsage {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// 맡은 작업 한 줄 요약 (Claude meta.json 의 description)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub metrics: TokenMetrics,
    #[serde(rename = "updatedAtMs", skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ContextUsage {
    pub agent: &'static str, // "claude" | "codex" | "antigravity" | "gemini" | "opencode"
    pub tokens: u64,         // 하위 호환 (= main.current)
    pub window: Option<u64>,
    #[serde(rename = "convId")]
    pub conv_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub main: TokenMetrics,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<SubagentContextUsage>,
}

const TAIL_START: u64 = 256 * 1024;
const TAIL_MAX: u64 = 4 * 1024 * 1024;
const METRICS_MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SUBAGENTS: usize = 24;

/// 파일 꼬리 n 바이트의 줄들. 중간에서 잘린 첫 줄은 버린다 (파일 전체를 읽은 경우는 유지)
pub(crate) fn read_tail_lines(path: &Path, n: u64) -> Option<(Vec<String>, bool)> {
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

fn file_mtime_ms(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// 모델 이름과 관측된 최대 컨텍스트 크기로 Claude 컨텍스트 창 추정
pub fn infer_claude_window(model: Option<&str>, peak: u64) -> Option<u64> {
    if peak > 200_000 {
        return Some(1_000_000);
    }
    let m = model?.to_ascii_lowercase();
    if m.contains("[1m]")
        || m.contains("fable")
        || m.contains("opus-5")
        || m.contains("sonnet-5")
        || m.contains("opus-4-6")
        || m.contains("sonnet-4-6")
    {
        return Some(1_000_000);
    }
    if m.starts_with("claude-") {
        return Some(200_000);
    }
    None
}

/// 모델 이름으로 범용 컨텍스트 창 추정 (Gemini·opencode 등)
pub fn infer_generic_window(model: Option<&str>, peak: u64) -> Option<u64> {
    if let Some(w) = infer_claude_window(model, peak) {
        return Some(w);
    }
    let m = model?.to_ascii_lowercase();
    if m.contains("gemini") {
        return Some(1_000_000);
    }
    if m.contains("gpt-5") || m.contains("o3") || m.contains("o4") || m.contains("codex") {
        return Some(if peak > 200_000 { 400_000 } else { 200_000 });
    }
    if m.contains("gpt-4") {
        return Some(128_000);
    }
    None
}

/// Claude transcript 줄들에서 가장 최근 메인 체인 assistant 응답의 컨텍스트 토큰.
/// 사이드체인(서브에이전트)과 토큰 합이 0인 레코드(API 오류의 <synthetic>)는 건너뛴다
#[cfg(test)]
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

/// Claude transcript 에서 중복(같은 message.id 의 여러 블록)을 제거하고 토큰 지표와 모델을 집계한다.
/// include_sidechain=false 면 메인 체인만, true 면 사이드체인 파일 전체를 집계한다.
pub fn parse_claude_metrics(lines: &[String], include_sidechain: bool) -> Option<(TokenMetrics, Option<String>)> {
    // message.id 단위로 마지막 usage 를 유지하면서 등장 순서를 보존한다
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, (u64, u64, u64, u64, Option<String>)> = HashMap::new();
    let mut anon_seq: u64 = 0;

    for l in lines {
        if !l.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["type"].as_str() != Some("assistant") {
            continue;
        }
        let is_side = v["isSidechain"].as_bool() == Some(true);
        if !include_sidechain && is_side {
            continue;
        }
        let msg = &v["message"];
        let u = &msg["usage"];
        if !u.is_object() {
            continue;
        }
        let inp = u["input_tokens"].as_u64().unwrap_or(0);
        let c_create = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        let c_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
        let out = u["output_tokens"].as_u64().unwrap_or(0);
        if inp + c_create + c_read == 0 {
            continue;
        }
        let model = msg["model"]
            .as_str()
            .filter(|m| !m.is_empty() && !m.starts_with('<'))
            .map(str::to_string);
        let key = match msg["id"].as_str().filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => {
                anon_seq += 1;
                format!("__anon_{anon_seq}")
            }
        };
        if !by_id.contains_key(&key) {
            order.push(key.clone());
        }
        by_id.insert(key, (inp, c_create, c_read, out, model));
    }

    if order.is_empty() {
        return None;
    }
    let mut metrics = TokenMetrics::default();
    let mut last_model: Option<String> = None;
    for key in order {
        if let Some((inp, c_create, c_read, out, model)) = by_id.remove(&key) {
            metrics.push_call(inp, c_create, c_read, out);
            if model.is_some() {
                last_model = model;
            }
        }
    }
    metrics.has_data().then_some((metrics, last_model))
}

/// 구버전 Claude transcript 내부의 인라인 사이드체인(isSidechain:true + agentId)을 서브 에이전트별로 집계
fn parse_claude_inline_sidechains(lines: &[String]) -> Vec<SubagentContextUsage> {
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for l in lines {
        if !l.contains("\"isSidechain\"") || !l.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["type"].as_str() != Some("assistant") || v["isSidechain"].as_bool() != Some(true) {
            continue;
        }
        let Some(aid) = v["agentId"].as_str().filter(|s| !s.is_empty()) else { continue };
        grouped.entry(aid.to_string()).or_default().push(l.clone());
    }
    let mut out = Vec::new();
    for (aid, sub_lines) in grouped {
        if let Some((metrics, model)) = parse_claude_metrics(&sub_lines, true) {
            let window = infer_claude_window(model.as_deref(), metrics.peak);
            out.push(SubagentContextUsage {
                name: aid.clone(),
                id: aid,
                role: None,
                model,
                window,
                status: None,
                task: None,
                metrics,
                updated_at_ms: None,
            });
        }
    }
    out
}

fn short_label(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

/// Claude `<sid>/subagents/agent-*.jsonl` + `.meta.json` 에서 서브 에이전트 토큰 지표 수집
fn read_claude_subagent_files(main_transcript: &Path, sid: &str) -> Vec<SubagentContextUsage> {
    let Some(parent) = main_transcript.parent() else { return Vec::new() };
    let sub_dir = parent.join(sid).join("subagents");
    let Ok(entries) = fs::read_dir(&sub_dir) else { return Vec::new() };

    let mut files: Vec<(PathBuf, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                return None;
            }
            let stem = p.file_stem()?.to_str()?;
            if !stem.starts_with("agent-") {
                return None;
            }
            Some((p.clone(), file_mtime_ms(&p).unwrap_or(0)))
        })
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(MAX_SUBAGENTS);

    let mut out = Vec::new();
    for (path, mtime) in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let agent_id = stem.strip_prefix("agent-").unwrap_or(stem).to_string();
        let Some((lines, _)) = read_tail_lines(&path, METRICS_MAX_BYTES) else { continue };
        let Some((metrics, model)) = parse_claude_metrics(&lines, true) else { continue };

        // 같은 이름의 .meta.json 이 있으면 agentType·description 을 라벨로 쓴다
        let meta_path = path.with_file_name(format!("{stem}.meta.json"));
        let meta: Option<Value> = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let role = meta
            .as_ref()
            .and_then(|m| m["agentType"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let desc = meta
            .as_ref()
            .and_then(|m| m["description"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| short_label(s, 36));
        let task = meta
            .as_ref()
            .and_then(|m| m["description"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().chars().take(500).collect::<String>());
        // 첫 응답 전에는 로그에 모델이 없으므로 meta.json 의 지정 모델로 보충한다
        let model = model.or_else(|| {
            meta.as_ref()
                .and_then(|m| m["model"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let role_short = role.as_deref().map(|r| r.rsplit(':').next().unwrap_or(r).to_string());
        let name = desc
            .or(role_short)
            .unwrap_or_else(|| short_label(&agent_id, 16));
        let window = infer_claude_window(model.as_deref(), metrics.peak);
        out.push(SubagentContextUsage {
            id: agent_id,
            name,
            role,
            model,
            window,
            status: None,
            task,
            metrics,
            updated_at_ms: (mtime > 0).then_some(mtime),
        });
    }
    out
}

/// Codex rollout 줄들에서 마지막 token_count 의 (현재 입력 토큰, 컨텍스트 창).
/// cached_input_tokens 는 input_tokens 의 부분집합이라 더하지 않는다
#[cfg(test)]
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

/// Codex rollout 에서 전체 토큰 지표·컨텍스트 창·모델명을 추출한다
pub fn parse_codex_metrics(lines: &[String]) -> Option<(TokenMetrics, Option<u64>, Option<String>)> {
    let mut metrics = TokenMetrics::default();
    let mut window: Option<u64> = None;
    let mut model: Option<String> = None;
    let mut last_total_sig: Option<(u64, u64)> = None;
    let mut final_totals: Option<(u64, u64, u64)> = None;

    for l in lines {
        if l.contains("\"turn_context\"") {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                if v["type"].as_str() == Some("turn_context") {
                    if let Some(m) = v["payload"]["model"].as_str().filter(|s| !s.is_empty()) {
                        model = Some(m.to_string());
                    }
                }
            }
            continue;
        }
        if !l.contains("\"token_count\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["type"].as_str() != Some("event_msg") || v["payload"]["type"].as_str() != Some("token_count") {
            continue;
        }
        let info = &v["payload"]["info"];
        if info.is_null() {
            continue;
        }
        if let Some(w) = info["model_context_window"].as_u64() {
            window = Some(w);
        }
        let lu = &info["last_token_usage"];
        let tu = &info["total_token_usage"];
        // 같은 total_token_usage 를 중복으로 기록하는 이벤트는 호출 1회로만 센다
        let tot_in = tu["input_tokens"].as_u64().unwrap_or(0);
        let tot_out = tu["output_tokens"].as_u64().unwrap_or(0);
        let sig = (tot_in, tot_out);
        if tot_in + tot_out > 0 {
            let tot_cached = tu["cached_input_tokens"].as_u64().unwrap_or(0);
            final_totals = Some((tot_in.saturating_sub(tot_cached), tot_cached, tot_out));
            if last_total_sig == Some(sig) {
                continue;
            }
            last_total_sig = Some(sig);
        }
        if let Some(last_in) = lu["input_tokens"].as_u64() {
            let last_cached = lu["cached_input_tokens"].as_u64().unwrap_or(0);
            let last_fresh = last_in.saturating_sub(last_cached);
            let last_out = lu["output_tokens"].as_u64().unwrap_or(0);
            metrics.push_call(last_fresh, 0, last_cached, last_out);
        }
    }

    // total_token_usage 가 있으면 누적치를 공식 합계로 맞춘다 (파일 꼬리만 읽었을 때도 정확)
    if let Some((fresh, cached, out)) = final_totals {
        metrics.input_tokens = fresh;
        metrics.cache_read_tokens = cached;
        metrics.output_tokens = out;
    }

    metrics.has_data().then_some((metrics, window, model))
}

/// Codex state_5.sqlite 에서 부모 스레드(conv_id)가 띄운 서브 에이전트 스레드들의 컨텍스트를 읽는다
fn read_codex_subagents_in(state_db: &Path, parent_id: &str) -> Vec<SubagentContextUsage> {
    let Some(conn) = crate::agent_history::open_ro(state_db) else { return Vec::new() };
    // thread_spawn_edges 와 threads 를 조인해 자식 스레드 목록을 가져온다
    let sql = "SELECT t.id, t.rollout_path, COALESCE(t.agent_nickname, ''), COALESCE(t.agent_role, ''), \
                      COALESCE(t.model, ''), COALESCE(t.tokens_used, 0), COALESCE(e.status, ''), \
                      COALESCE(t.updated_at_ms, t.updated_at * 1000) \
               FROM thread_spawn_edges e \
               JOIN threads t ON t.id = e.child_thread_id \
               WHERE e.parent_thread_id = ?1 \
               ORDER BY COALESCE(t.updated_at_ms, t.updated_at * 1000) DESC \
               LIMIT ?2";
    let mut rows_vec: Vec<(String, String, String, String, String, i64, String, i64)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(rows) = stmt.query_map(rusqlite::params![parent_id, MAX_SUBAGENTS as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        }) {
            rows_vec = rows.flatten().collect();
        }
    }
    // 구버전 DB 에 thread_spawn_edges 가 비어 있으면 threads.source JSON 에서도 폴백 검색
    if rows_vec.is_empty() {
        let like = format!("%\"parent_thread_id\":\"{parent_id}\"%");
        let sql2 = "SELECT id, rollout_path, COALESCE(agent_nickname, ''), COALESCE(agent_role, ''), \
                           COALESCE(model, ''), COALESCE(tokens_used, 0), '', \
                           COALESCE(updated_at_ms, updated_at * 1000) \
                    FROM threads WHERE source LIKE ?1 \
                    ORDER BY COALESCE(updated_at_ms, updated_at * 1000) DESC \
                    LIMIT ?2";
        if let Ok(mut stmt) = conn.prepare(sql2) {
            if let Ok(rows) = stmt.query_map(rusqlite::params![like, MAX_SUBAGENTS as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            }) {
                rows_vec = rows.flatten().collect();
            }
        }
    }

    let mut out = Vec::new();
    for (id, rollout, nick, role, db_model, tokens_used, status, updated_ms) in rows_vec {
        let parsed = (!rollout.is_empty())
            .then(|| read_tail_lines(Path::new(&rollout), METRICS_MAX_BYTES))
            .flatten()
            .and_then(|(lines, _)| parse_codex_metrics(&lines));
        let (metrics, window, model) = match parsed {
            Some((m, w, mdl)) => (m, w, mdl.or_else(|| (!db_model.is_empty()).then_some(db_model))),
            None if tokens_used > 0 => {
                let mut m = TokenMetrics::default();
                let u = tokens_used as u64;
                m.current = u;
                m.peak = u;
                m.input_tokens = u;
                m.calls = 1;
                (m, None, (!db_model.is_empty()).then_some(db_model))
            }
            None => continue,
        };
        let role_opt = (!role.is_empty()).then_some(role);
        let name = if !nick.is_empty() {
            nick
        } else if let Some(ref r) = role_opt {
            r.clone()
        } else {
            short_label(&id, 12)
        };
        let status_opt = match status.to_ascii_lowercase().as_str() {
            "" => None,
            "running" | "in_progress" | "active" => Some("running".to_string()),
            "completed" | "done" | "closed" => Some("done".to_string()),
            "failed" | "error" => Some("error".to_string()),
            other => Some(other.to_string()),
        };
        out.push(SubagentContextUsage {
            id,
            name,
            role: role_opt,
            model,
            window,
            status: status_opt,
            task: None,
            metrics,
            updated_at_ms: u64::try_from(updated_ms).ok().filter(|&v| v > 0),
        });
    }
    out
}

fn read_codex_subagents(parent_id: &str) -> Vec<SubagentContextUsage> {
    let Some(home) = crate::claude::home_dir() else { return Vec::new() };
    let db = home.join(".codex").join("state_5.sqlite");
    read_codex_subagents_in(&db, parent_id)
}

/// Antigravity(agy) step.metadata protobuf 에서 필드 9(토큰 사용량) 추출:
/// (model_enum_id, uncached_input, cache_read, output_tokens)
pub fn parse_agy_step_usage(metadata: &[u8]) -> Option<(Option<u64>, u64, u64, u64)> {
    let fields = crate::agent_history::pb_fields(metadata)?;
    let (_, usage_blob) = fields.into_iter().find(|(n, _)| *n == 9)?;
    let vars = crate::agent_history::pb_varints(usage_blob)?;
    let mut model_id: Option<u64> = None;
    let mut uncached_in: u64 = 0;
    let mut output: u64 = 0;
    let mut cache_read: u64 = 0;
    for (fn_num, val) in vars {
        match fn_num {
            1 => model_id = Some(val),
            2 => uncached_in = val,
            3 => output = val,
            5 => cache_read = val,
            _ => {}
        }
    }
    (uncached_in + cache_read + output > 0).then_some((model_id, uncached_in, cache_read, output))
}

/// Antigravity 대화 DB(`conversations/<id>.db`)에서 토큰 지표 집계
pub fn parse_agy_conv_db(db_path: &Path) -> Option<(TokenMetrics, Option<u64>, Option<String>)> {
    let conn = crate::agent_history::open_ro(db_path)?;
    let mut stmt = conn
        .prepare("SELECT metadata FROM steps WHERE metadata IS NOT NULL ORDER BY idx ASC")
        .ok()?;
    let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).ok()?;
    let mut metrics = TokenMetrics::default();
    let mut last_model_id: Option<u64> = None;
    for blob in rows.flatten() {
        if let Some((mid, uncached, cached, out)) = parse_agy_step_usage(&blob) {
            metrics.push_call(uncached, 0, cached, out);
            if mid.is_some() {
                last_model_id = mid;
            }
        }
    }
    if !metrics.has_data() {
        return None;
    }
    // Antigravity(Gemini 계열) 모델은 실측 300K+ 입력을 수용하는 1M 컨텍스트 창
    let window = Some(1_000_000);
    let model = last_model_id.map(|id| format!("agy-{id}"));
    Some((metrics, window, model))
}

/// Antigravity 대화 요약 DB + 대화 DB 에서 이 폴더의 최신 대화와 그 서브 에이전트들의 컨텍스트 수집
pub fn antigravity_usage_in(agy_dir: &Path, cwd: &str, created_at_ms: u64) -> Option<ContextUsage> {
    let sdb = agy_dir.join("conversation_summaries.db");
    let conn = crate::agent_history::open_ro(&sdb)?;
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, workspace_uris, last_modified_time FROM conversation_summaries \
             WHERE parent_conversation_id = '' ORDER BY last_modified_time DESC LIMIT 100",
        )
        .ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .ok()?;
    let conv_id = rows.flatten().find_map(|(id, uris, modified)| {
        let here = serde_json::from_str::<Vec<String>>(&uris)
            .unwrap_or_default()
            .iter()
            .filter_map(|u| crate::agent_history::file_uri_path(u))
            .any(|p| crate::agent_history::same_dir(&p, cwd));
        if !here {
            return None;
        }
        // 탭 생성 이전에 끝난 오래된 대화는 집지 않는다 (약간의 시계 오차 5초 허용)
        if let Some(ms) = crate::agent_history::parse_ts_ms(&modified) {
            if ms + 5_000 < created_at_ms {
                return None;
            }
        }
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(id)
    })?;

    let conv_db = agy_dir.join("conversations").join(format!("{conv_id}.db"));
    let (main, window, model) = parse_agy_conv_db(&conv_db)?;

    // parent_conversation_id = conv_id 인 서브 에이전트 대화 조회
    let mut subagents = Vec::new();
    if let Ok(mut s_stmt) = conn.prepare(
        "SELECT conversation_id, COALESCE(agent_name, ''), COALESCE(status, ''), COALESCE(last_modified_time, '') \
         FROM conversation_summaries WHERE parent_conversation_id = ?1 \
         ORDER BY last_modified_time DESC LIMIT ?2",
    ) {
        if let Ok(s_rows) = s_stmt.query_map(rusqlite::params![&conv_id, MAX_SUBAGENTS as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        }) {
            for (sid, aname, status, modified) in s_rows.flatten() {
                if sid.is_empty() || !sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    continue;
                }
                let sub_db = agy_dir.join("conversations").join(format!("{sid}.db"));
                let Some((sub_m, sub_win, sub_model)) = parse_agy_conv_db(&sub_db) else { continue };
                let norm_status = if status.contains("RUNNING") {
                    Some("running".to_string())
                } else if status.contains("WAITING") {
                    Some("waiting".to_string())
                } else if status.contains("IDLE") {
                    Some("idle".to_string())
                } else if status.contains("ERROR") || status.contains("FAILED") {
                    Some("error".to_string())
                } else {
                    None
                };
                let name = if aname.is_empty() { short_label(&sid, 12) } else { aname.clone() };
                let role = (!aname.is_empty()).then_some(aname);
                subagents.push(SubagentContextUsage {
                    id: sid,
                    name,
                    role,
                    model: sub_model,
                    window: sub_win,
                    status: norm_status,
                    task: None,
                    metrics: sub_m,
                    updated_at_ms: crate::agent_history::parse_ts_ms(&modified),
                });
            }
        }
    }

    Some(ContextUsage {
        agent: "antigravity",
        tokens: main.current,
        window,
        conv_id,
        model,
        main,
        subagents,
    })
}

/// Gemini CLI 채팅 JSON(`~/.gemini/tmp/*/chats/*.json`)에서 토큰 지표 추출.
/// 실측: `cached` 는 `input` 의 부분집합 (`input + output + thoughts == total`).
pub fn parse_gemini_chat_json(text: &str) -> Option<(String, TokenMetrics, Option<u64>, Option<String>)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let sid = v["sessionId"].as_str().unwrap_or("").to_string();
    let msgs = v["messages"].as_array()?;
    let mut metrics = TokenMetrics::default();
    let mut model: Option<String> = None;
    for m in msgs {
        let t = &m["tokens"];
        if !t.is_object() {
            continue;
        }
        let inp = t["input"].as_u64().unwrap_or(0);
        let cached = t["cached"].as_u64().unwrap_or(0);
        let fresh = inp.saturating_sub(cached);
        let out = t["output"].as_u64().unwrap_or(0).saturating_add(t["thoughts"].as_u64().unwrap_or(0));
        metrics.push_call(fresh, 0, cached, out);
        if let Some(mdl) = m["model"].as_str().filter(|s| !s.is_empty()) {
            model = Some(mdl.to_string());
        }
    }
    if !metrics.has_data() {
        return None;
    }
    let window = infer_generic_window(model.as_deref(), metrics.peak).or(Some(1_000_000));
    Some((sid, metrics, window, model))
}

fn find_gemini_chat(sid: Option<&str>, created_at_ms: u64) -> Option<PathBuf> {
    let root = crate::claude::home_dir()?.join(".gemini").join("tmp");
    let mut candidates: Vec<(PathBuf, u64)> = Vec::new();
    for entry in fs::read_dir(root).ok()?.flatten() {
        let chats = entry.path().join("chats");
        let Ok(files) = fs::read_dir(&chats) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let mtime = file_mtime_ms(&p).unwrap_or(0);
            if sid.is_none() && mtime + 5_000 < created_at_ms {
                continue;
            }
            candidates.push((p, mtime));
        }
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    if let Some(target_sid) = sid {
        for (p, _) in candidates.iter().take(20) {
            if let Ok(text) = fs::read_to_string(p) {
                if text.contains(target_sid) {
                    return Some(p.clone());
                }
            }
        }
        return None;
    }
    candidates.into_iter().next().map(|(p, _)| p)
}

fn gemini_usage(t: &crate::resume::ResumeTarget, hook_sid: Option<&str>) -> Option<ContextUsage> {
    let path = find_gemini_chat(hook_sid, t.created_at_ms)?;
    let text = fs::read_to_string(&path).ok()?;
    let (sid, main, window, model) = parse_gemini_chat_json(&text)?;
    let conv_id = if !sid.is_empty() {
        sid
    } else {
        hook_sid.unwrap_or("gemini").to_string()
    };
    Some(ContextUsage {
        agent: "gemini",
        tokens: main.current,
        window,
        conv_id,
        model,
        main,
        subagents: Vec::new(),
    })
}

/// opencode DB(`opencode.db`)에서 단일 세션의 message.data 토큰 집계
fn parse_opencode_session_messages(conn: &rusqlite::Connection, session_id: &str) -> Option<(TokenMetrics, Option<u64>, Option<String>)> {
    let mut stmt = conn
        .prepare("SELECT data FROM message WHERE session_id = ?1 ORDER BY time_created ASC")
        .ok()?;
    let rows = stmt.query_map([session_id], |r| r.get::<_, String>(0)).ok()?;
    let mut metrics = TokenMetrics::default();
    let mut model: Option<String> = None;
    for raw in rows.flatten() {
        let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
        let tok = &v["tokens"];
        if !tok.is_object() {
            continue;
        }
        let fresh = tok["input"].as_u64().unwrap_or(0);
        let c_read = tok["cache"]["read"].as_u64().unwrap_or(0);
        let c_write = tok["cache"]["write"].as_u64().unwrap_or(0);
        let out = tok["output"].as_u64().unwrap_or(0).saturating_add(tok["reasoning"].as_u64().unwrap_or(0));
        metrics.push_call(fresh, c_write, c_read, out);
        if let Some(m) = v["modelID"].as_str().filter(|s| !s.is_empty()) {
            model = Some(m.to_string());
        }
    }
    if !metrics.has_data() {
        return None;
    }
    let window = infer_generic_window(model.as_deref(), metrics.peak);
    Some((metrics, window, model))
}

pub fn opencode_usage_in(db_path: &Path, cwd: &str, hook_sid: Option<&str>, created_at_ms: u64) -> Option<ContextUsage> {
    let conn = crate::agent_history::open_ro(db_path)?;
    let conv_id = match hook_sid.filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, directory, time_updated FROM session \
                     WHERE parent_id IS NULL AND time_archived IS NULL \
                     ORDER BY time_updated DESC LIMIT 100",
                )
                .ok()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
                .ok()?;
            let found = rows.flatten().find_map(|(id, dir, updated)| {
                if !crate::agent_history::same_dir(&dir, cwd) {
                    return None;
                }
                if updated > 0 && (updated as u64) + 5_000 < created_at_ms {
                    return None;
                }
                Some(id)
            })?;
            found
        }
    };
    let (main, window, model) = parse_opencode_session_messages(&conn, &conv_id)?;

    // parent_id = conv_id 인 서브 세션 집계
    let mut subagents = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, time_updated FROM session WHERE parent_id = ?1 ORDER BY time_updated DESC LIMIT ?2",
    ) {
        if let Ok(rows) = stmt.query_map(rusqlite::params![&conv_id, MAX_SUBAGENTS as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
        }) {
            for (sid, title, updated) in rows.flatten() {
                let Some((sub_m, sub_win, sub_model)) = parse_opencode_session_messages(&conn, &sid) else { continue };
                let name = if title.trim().is_empty() { short_label(&sid, 14) } else { short_label(&title, 36) };
                subagents.push(SubagentContextUsage {
                    id: sid,
                    name,
                    role: None,
                    model: sub_model,
                    window: sub_win,
                    status: None,
                    task: None,
                    metrics: sub_m,
                    updated_at_ms: u64::try_from(updated).ok().filter(|&v| v > 0),
                });
            }
        }
    }

    Some(ContextUsage {
        agent: "opencode",
        tokens: main.current,
        window,
        conv_id,
        model,
        main,
        subagents,
    })
}

/// ~/.claude/projects/*/<sid>.jsonl — 실행 폴더가 달랐을 수 있어 프로젝트 하위 전체에서 찾는다
pub(crate) fn find_claude_transcript(sid: &str) -> Option<PathBuf> {
    let root = crate::claude::home_dir()?.join(".claude").join("projects");
    fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join(format!("{}.jsonl", sid)))
        .find(|p| p.is_file())
}

fn claude_usage_from_path(path: &Path, sid: String) -> Option<ContextUsage> {
    let (lines, _) = read_tail_lines(path, METRICS_MAX_BYTES)?;
    let (main, model) = parse_claude_metrics(&lines, false)?;
    let window = infer_claude_window(model.as_deref(), main.peak);

    let mut subagents = read_claude_subagent_files(path, &sid);
    // 파일로 분리되지 않은 구버전 인라인 사이드체인도 보완 병합
    let seen: std::collections::HashSet<String> = subagents.iter().map(|s| s.id.clone()).collect();
    for inline in parse_claude_inline_sidechains(&lines) {
        if !seen.contains(&inline.id) {
            subagents.push(inline);
        }
    }

    Some(ContextUsage {
        agent: "claude",
        tokens: main.current,
        window,
        conv_id: sid,
        model,
        main,
        subagents,
    })
}

fn claude_usage(t: &crate::resume::ResumeTarget) -> Option<ContextUsage> {
    let sid = crate::hooks::claude_session_of(t.id.clone())?;
    if !crate::resume::is_uuid(&sid) || crate::hooks::state_ts(&t.id)? <= t.created_at_ms {
        return None;
    }
    let path = find_claude_transcript(&sid)?;
    claude_usage_from_path(&path, sid)
}

/// 탭이 생긴 뒤 수정된, 실행 경로가 같은 최신 rollout 과 그 대화 id
fn codex_rollout(created_at_ms: u64, cwd: &str) -> Option<(PathBuf, String)> {
    crate::codex::recent_rollouts(2).into_iter().find_map(|(p, mtime)| {
        if mtime < created_at_ms {
            return None;
        }
        let (id, c) = crate::codex::codex_meta(&p)?;
        crate::codex::same_cwd(&c, cwd).then_some((p, id))
    })
}

fn codex_usage_from_path(path: &Path, conv_id: String) -> Option<ContextUsage> {
    let (lines, _) = read_tail_lines(path, METRICS_MAX_BYTES)?;
    let (main, window, model) = parse_codex_metrics(&lines)?;
    let subagents = read_codex_subagents(&conv_id);
    Some(ContextUsage {
        agent: "codex",
        tokens: main.current,
        window,
        conv_id,
        model,
        main,
        subagents,
    })
}

// 전경 프로세스의 실제 열린 rollout(lsof)을 우선하고, 없으면 같은 폴더의 최신 rollout 으로 폴백
#[cfg(unix)]
fn codex_usage_with_pids(t: &crate::resume::ResumeTarget, pids: &[u32], proc_cwd: Option<&str>) -> Option<ContextUsage> {
    if let Some(p) = pinned_rollout(&t.id, pids) {
        let conv_id = crate::codex::codex_meta(&p).map(|(id, _)| id).unwrap_or_default();
        if let Some(u) = codex_usage_from_path(&p, conv_id) {
            return Some(u);
        }
    }
    let cwd = proc_cwd.unwrap_or(&t.cwd);
    let (path, conv_id) = codex_rollout(t.created_at_ms, cwd)?;
    codex_usage_from_path(&path, conv_id)
}

/// 실행 명령 줄에서 `--model` / `-m` 플래그 값을 추출한다.
#[cfg(unix)]
fn extract_cmd_model_flag(agent_cmd: Option<&str>) -> Option<String> {
    let cmd = agent_cmd?;
    let toks = crate::resume::tokenize(cmd);
    let mut i = 1;
    let mut found: Option<String> = None;
    while i < toks.len() {
        let t = toks[i].as_str();
        if t == "--model" || t == "-m" {
            if let Some(v) = toks.get(i + 1).filter(|s| !s.is_empty() && !s.starts_with('-')) {
                found = Some(v.clone());
            }
            i += 2;
        } else if let Some(v) = t.strip_prefix("--model=").or_else(|| t.strip_prefix("-m=")) {
            if !v.is_empty() {
                found = Some(v.to_string());
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    found
}

/// TOML 최상위 섹션(첫 `[section]` 이전)에서 문자열 키 값 추출 (예: Codex config.toml 의 `model = "gpt-5.4"`)
#[cfg(unix)]
fn parse_toml_top_string(text: &str, key: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != key {
            continue;
        }
        let v = v.trim();
        let val = if let Some(rest) = v.strip_prefix('"') {
            rest.split('"').next().unwrap_or("")
        } else if let Some(rest) = v.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or("")
        } else {
            v.split('#').next().unwrap_or("").trim()
        };
        if !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

#[cfg(unix)]
fn read_json_file(path: &Path) -> Option<Value> {
    fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok())
}

/// 실행 명령 줄의 `--model` / `-m` 값 또는 Antigravity settings.json 에서 사람이 읽을 모델명을 찾는다.
/// 대화 DB 의 protobuf 필드 9 는 숫자 enum(`agy-1532`)만 담겨 있어 표시용 이름으로 보완한다.
#[cfg(unix)]
fn resolve_agy_model_name(agent_cmd: Option<&str>, agy_dir: &Path) -> Option<String> {
    if let Some(m) = extract_cmd_model_flag(agent_cmd) {
        return Some(m);
    }
    let v = read_json_file(&agy_dir.join("settings.json"))?;
    for key in ["model", "defaultModel", "default_model", "selectedModel", "selected_model"] {
        if let Some(m) = v.get(key).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(m.to_string());
        }
    }
    None
}

/// 0턴(첫 응답 전) 에이전트의 초기 모델명 조회 — 실행 플래그 → 로컬 설정 파일 순 (읽기 전용)
#[cfg(unix)]
fn initial_agent_model(agent: crate::resume::Agent, agent_cmd: Option<&str>, cwd: &str) -> Option<String> {
    use crate::resume::Agent;
    if let Some(m) = extract_cmd_model_flag(agent_cmd) {
        return Some(m);
    }
    let home = crate::claude::home_dir();
    match agent {
        Agent::Claude => {
            let mut paths = vec![
                PathBuf::from(cwd).join(".claude").join("settings.local.json"),
                PathBuf::from(cwd).join(".claude").join("settings.json"),
            ];
            if let Some(h) = home {
                paths.push(h.join(".claude").join("settings.local.json"));
                paths.push(h.join(".claude").join("settings.json"));
            }
            for p in paths {
                if let Some(v) = read_json_file(&p) {
                    if let Some(m) = v.get("model").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                        return Some(m.to_string());
                    }
                }
            }
            None
        }
        Agent::Codex => {
            let text = fs::read_to_string(home?.join(".codex").join("config.toml")).ok()?;
            parse_toml_top_string(&text, "model")
        }
        Agent::Antigravity => {
            let dir = crate::agent_history::agy_dir()?;
            resolve_agy_model_name(None, &dir)
        }
        Agent::Gemini => {
            let mut paths = vec![PathBuf::from(cwd).join(".gemini").join("settings.json")];
            if let Some(h) = home {
                paths.push(h.join(".gemini").join("settings.json"));
            }
            for p in paths {
                if let Some(v) = read_json_file(&p) {
                    if let Some(m) = v
                        .pointer("/model/name")
                        .or_else(|| v.get("model"))
                        .and_then(|x| x.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(m.to_string());
                    }
                }
            }
            None
        }
        Agent::Opencode => {
            let mut paths = vec![
                PathBuf::from(cwd).join("opencode.json"),
                PathBuf::from(cwd).join(".opencode").join("opencode.json"),
            ];
            if let Some(h) = home {
                paths.push(h.join(".config").join("opencode").join("opencode.json"));
                paths.push(h.join(".config").join("opencode").join("config.json"));
            }
            for p in paths {
                if let Some(v) = read_json_file(&p) {
                    if let Some(m) = v.get("model").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                        return Some(m.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// 전경 에이전트가 실행 중이지만 아직 첫 응답 전(0턴)일 때 상단 헤더 모델명 표시용 스냅샷
#[cfg(unix)]
fn zero_turn_usage(agent: crate::resume::Agent, t: &crate::resume::ResumeTarget, cwd: &str) -> Option<ContextUsage> {
    use crate::resume::Agent;
    if !matches!(agent, Agent::Claude | Agent::Codex | Agent::Antigravity | Agent::Gemini | Agent::Opencode) {
        return None;
    }
    let model = initial_agent_model(agent, t.agent_cmd.as_deref(), cwd);
    let window = infer_generic_window(model.as_deref(), 0);
    Some(ContextUsage {
        agent: agent.key(),
        tokens: 0,
        window,
        conv_id: String::new(),
        model,
        main: TokenMetrics::default(),
        subagents: Vec::new(),
    })
}

#[cfg(unix)]
fn is_opaque_agy_model(m: Option<&str>) -> bool {
    m.is_none_or(|s| {
        s.strip_prefix("agy-")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
    })
}

#[cfg(unix)]
fn resolve_context_usage(t: crate::resume::ResumeTarget) -> Option<ContextUsage> {
    use crate::resume::Agent;
    let hook = crate::hooks::agent_session_of(&t.id)
        .filter(|_| crate::hooks::state_ts(&t.id).is_some_and(|ts| ts > t.created_at_ms));

    // 전경 에이전트 프로세스를 우선 판별 — 같은 탭에서 에이전트를 바꿔 실행해도 낡은 훅에 속지 않는다
    if let Some((agent, pids)) = crate::resume::probe_agent_pids(&t) {
        let proc_cwd = matches!(agent, Agent::Codex | Agent::Antigravity)
            .then(|| {
                crate::resume::probe_agents(std::slice::from_ref(&t))
                    .into_iter()
                    .next()
                    .and_then(|(_, _, c)| c)
            })
            .flatten();
        let eff_cwd = proc_cwd.as_deref().unwrap_or(&t.cwd);
        let live = match agent {
            Agent::Claude => claude_usage(&t),
            Agent::Codex => codex_usage_with_pids(&t, &pids, proc_cwd.as_deref()),
            Agent::Antigravity => crate::agent_history::agy_dir().and_then(|dir| {
                let mut usage = antigravity_usage_in(&dir, eff_cwd, t.created_at_ms)?;
                if is_opaque_agy_model(usage.model.as_deref()) {
                    if let Some(name) = resolve_agy_model_name(t.agent_cmd.as_deref(), &dir) {
                        usage.model = Some(name);
                    }
                }
                Some(usage)
            }),
            Agent::Gemini => {
                let sid = hook.as_ref().filter(|(a, _)| a == "gemini").map(|(_, s)| s.as_str());
                gemini_usage(&t, sid)
            }
            Agent::Opencode => {
                let sid = hook.as_ref().filter(|(a, _)| a == "opencode").map(|(_, s)| s.as_str());
                crate::agent_history::opencode_db_path()
                    .and_then(|db| opencode_usage_in(&db, &t.cwd, sid, t.created_at_ms))
            }
            _ => None,
        };
        return live.or_else(|| zero_turn_usage(agent, &t, eff_cwd));
    }

    // 전경에 에이전트가 없으면 훅 기록(방금 끝났거나 잠시 셸로 빠진 경우)만 확인
    if let Some((agent, sid)) = hook {
        return match agent.as_str() {
            "claude" => claude_usage(&t),
            "gemini" => gemini_usage(&t, Some(&sid)),
            "opencode" => crate::agent_history::opencode_db_path()
                .and_then(|db| opencode_usage_in(&db, &t.cwd, Some(&sid), t.created_at_ms)),
            _ => None,
        };
    }
    None
}

#[cfg(not(unix))]
fn resolve_context_usage(t: crate::resume::ResumeTarget) -> Option<ContextUsage> {
    let hook = crate::hooks::agent_session_of(&t.id)
        .filter(|_| crate::hooks::state_ts(&t.id).is_some_and(|ts| ts > t.created_at_ms));
    if let Some((agent, sid)) = hook {
        match agent.as_str() {
            "claude" => return claude_usage(&t),
            "gemini" => return gemini_usage(&t, Some(&sid)),
            "opencode" => {
                return crate::agent_history::opencode_db_path()
                    .and_then(|db| opencode_usage_in(&db, &t.cwd, Some(&sid), t.created_at_ms));
            }
            _ => {}
        }
    }
    claude_usage(&t)
}

#[tauri::command]
pub async fn context_usage(ptys: State<'_, PtyManager>, session_id: String) -> Result<Option<ContextUsage>, String> {
    let Some(t) = ptys.target(&session_id) else { return Ok(None) };
    tauri::async_runtime::spawn_blocking(move || resolve_context_usage(t))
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
pub(crate) fn open_rollouts(pids: &[u32]) -> Vec<String> {
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    crate::resume::run_tool(crate::resume::LSOF, &["-w", "-n", "-P", "-p", &list, "-Fpn"])
        .map(|t| open_rollout_paths(&t, pids))
        .unwrap_or_default()
}

#[cfg(unix)]
fn pinned_rollout(tab: &str, pids: &[u32]) -> Option<std::path::PathBuf> {
    let open = open_rollouts(pids);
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

    #[test]
    fn claude_메트릭은_같은_message_id_중복을_제거하고_서브에이전트_파일을_읽는다() {
        let dir = std::env::temp_dir().join(format!("ta-ctx-claude-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sid = "11111111-2222-3333-4444-555555555555";
        let sub_dir = dir.join(sid).join("subagents");
        fs::create_dir_all(&sub_dir).unwrap();
        let main_path = dir.join(format!("{sid}.jsonl"));
        let main_body = [
            // 첫 호출: 같은 message.id 가 두 줄(스트리밍 블록 중복) → 마지막 줄 1건만 집계
            r#"{"type":"assistant","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":100,"cache_creation_input_tokens":400,"cache_read_input_tokens":500,"output_tokens":50}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":100,"cache_creation_input_tokens":400,"cache_read_input_tokens":500,"output_tokens":120}}}"#,
            // 둘째 호출: 컨텍스트가 1000 → 2500 (+1500)
            r#"{"type":"assistant","message":{"id":"m2","model":"claude-opus-4-6","usage":{"input_tokens":50,"cache_creation_input_tokens":450,"cache_read_input_tokens":2000,"output_tokens":200}}}"#,
            // 사이드체인은 메인 집계에서 제외
            r#"{"type":"assistant","isSidechain":true,"agentId":"inline-1","message":{"id":"s1","model":"claude-sonnet-4-6","usage":{"input_tokens":300,"cache_read_input_tokens":700,"output_tokens":40}}}"#,
        ]
        .join("\n");
        fs::write(&main_path, main_body).unwrap();

        fs::write(
            sub_dir.join("agent-ag1.jsonl"),
            r#"{"type":"assistant","isSidechain":true,"agentId":"ag1","message":{"id":"sub1","model":"claude-sonnet-4-6","usage":{"input_tokens":200,"cache_creation_input_tokens":100,"cache_read_input_tokens":1700,"output_tokens":90}}}"#,
        )
        .unwrap();
        fs::write(
            sub_dir.join("agent-ag1.meta.json"),
            r#"{"agentType":"oh-my-claudecode:explore","description":"코드 구조 탐색"}"#,
        )
        .unwrap();

        let u = claude_usage_from_path(&main_path, sid.to_string()).unwrap();
        assert_eq!(u.agent, "claude");
        assert_eq!(u.tokens, 2500);
        assert_eq!(u.window, Some(1_000_000));
        assert_eq!(u.main.calls, 2);
        assert_eq!(u.main.delta, Some(1500));
        assert_eq!(u.main.input_tokens, 150);
        assert_eq!(u.main.cache_create_tokens, 850);
        assert_eq!(u.main.cache_read_tokens, 2500);
        assert_eq!(u.main.output_tokens, 320);
        assert_eq!(u.subagents.len(), 2);
        let ag1 = u.subagents.iter().find(|x| x.id == "ag1").unwrap();
        assert_eq!(ag1.name, "코드 구조 탐색");
        assert_eq!(ag1.role.as_deref(), Some("oh-my-claudecode:explore"));
        assert_eq!(ag1.task.as_deref(), Some("코드 구조 탐색"));
        assert_eq!(ag1.metrics.current, 2000);
        assert_eq!(ag1.metrics.cache_read_tokens, 1700);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_메트릭과_서브에이전트_sqlite_조회() {
        let dir = std::env::temp_dir().join(format!("ta-ctx-codex-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let sub_rollout = dir.join("sub.jsonl");
        let sub_lines = [
            r#"{"type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":300},"total_token_usage":{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":300},"model_context_window":258400}}}"#,
            // 중복 total_token_usage 는 호출로 이중 카운트하지 않는다
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":300},"total_token_usage":{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":300},"model_context_window":258400}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":15000,"cached_input_tokens":12000,"output_tokens":400},"total_token_usage":{"input_tokens":25000,"cached_input_tokens":20000,"output_tokens":700},"model_context_window":258400}}}"#,
        ]
        .join("\n");
        fs::write(&sub_rollout, &sub_lines).unwrap();

        let db = dir.join("state_5.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, agent_nickname TEXT, agent_role TEXT, model TEXT, tokens_used INTEGER, source TEXT, updated_at INTEGER, updated_at_ms INTEGER);
             CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT PRIMARY KEY, status TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES ('c1', ?1, 'Gauss', 'explorer', 'gpt-5.3-codex', 25700, '{}', 100, 100000)",
            [sub_rollout.to_string_lossy().as_ref()],
        )
        .unwrap();
        conn.execute("INSERT INTO thread_spawn_edges VALUES ('p1', 'c1', 'completed')", []).unwrap();
        drop(conn);

        let subs = read_codex_subagents_in(&db, "p1");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].name, "Gauss");
        assert_eq!(subs[0].role.as_deref(), Some("explorer"));
        assert_eq!(subs[0].status.as_deref(), Some("done"));
        assert_eq!(subs[0].window, Some(258400));
        assert_eq!(subs[0].metrics.current, 15000);
        assert_eq!(subs[0].metrics.delta, Some(5000));
        assert_eq!(subs[0].metrics.calls, 2);
        assert_eq!(subs[0].metrics.input_tokens, 5000);
        assert_eq!(subs[0].metrics.cache_read_tokens, 20000);
        assert_eq!(subs[0].metrics.output_tokens, 700);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_프로토버퍼_토큰과_서브에이전트_조회() {
        fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
        }
        fn field_varint(n: u64, v: u64, out: &mut Vec<u8>) {
            enc_varint(n << 3, out);
            enc_varint(v, out);
        }
        fn field_bytes(n: u64, body: &[u8], out: &mut Vec<u8>) {
            enc_varint((n << 3) | 2, out);
            enc_varint(body.len() as u64, out);
            out.extend_from_slice(body);
        }
        fn mk_meta(model: u64, fresh: u64, out_tok: u64, cached: u64) -> Vec<u8> {
            let mut u = Vec::new();
            field_varint(1, model, &mut u);
            field_varint(2, fresh, &mut u);
            field_varint(3, out_tok, &mut u);
            if cached > 0 {
                field_varint(5, cached, &mut u);
            }
            let mut meta = Vec::new();
            field_bytes(9, &u, &mut meta);
            meta
        }

        let dir = std::env::temp_dir().join(format!("ta-ctx-agy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("conversations")).unwrap();

        let sdb = rusqlite::Connection::open(dir.join("conversation_summaries.db")).unwrap();
        sdb.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, workspace_uris TEXT, parent_conversation_id TEXT, agent_name TEXT, status TEXT, last_modified_time TEXT);
             INSERT INTO conversation_summaries VALUES
               ('main-1', '[\"file:///p/work\"]', '', '', 'CASCADE_RUN_STATUS_IDLE', '2026-12-06 00:10:00+00:00'),
               ('sub-1', '[\"file:///p/work\"]', 'main-1', 'research', 'CASCADE_RUN_STATUS_RUNNING', '2026-12-06 00:11:00+00:00');",
        )
        .unwrap();
        drop(sdb);

        let mdb = rusqlite::Connection::open(dir.join("conversations/main-1.db")).unwrap();
        mdb.execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);").unwrap();
        mdb.execute("INSERT INTO steps VALUES (1, ?1)", [mk_meta(1532, 20000, 500, 0)]).unwrap();
        mdb.execute("INSERT INTO steps VALUES (2, ?1)", [mk_meta(1532, 5000, 700, 20000)]).unwrap();
        drop(mdb);

        let cdb = rusqlite::Connection::open(dir.join("conversations/sub-1.db")).unwrap();
        cdb.execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);").unwrap();
        cdb.execute("INSERT INTO steps VALUES (1, ?1)", [mk_meta(1530, 3000, 200, 9000)]).unwrap();
        drop(cdb);

        let u = antigravity_usage_in(&dir, "/p/work", 1_700_000_000_000).unwrap();
        assert_eq!(u.agent, "antigravity");
        assert_eq!(u.tokens, 25000);
        assert_eq!(u.window, Some(1_000_000));
        assert_eq!(u.main.calls, 2);
        assert_eq!(u.main.delta, Some(5000));
        assert_eq!(u.main.input_tokens, 25000);
        assert_eq!(u.main.cache_read_tokens, 20000);
        assert_eq!(u.main.output_tokens, 1200);
        assert_eq!(u.subagents.len(), 1);
        assert_eq!(u.subagents[0].name, "research");
        assert_eq!(u.subagents[0].status.as_deref(), Some("running"));
        assert_eq!(u.subagents[0].metrics.current, 12000);
        assert_eq!(u.subagents[0].metrics.cache_read_tokens, 9000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_및_opencode_토큰_파싱() {
        let g = r#"{"sessionId":"g-1","messages":[{"model":"gemini-3-flash-preview","tokens":{"input":30000,"cached":25000,"output":1000,"thoughts":500,"total":31500}}]}"#;
        let (sid, gm, gw, gmodel) = parse_gemini_chat_json(g).unwrap();
        assert_eq!(sid, "g-1");
        assert_eq!(gw, Some(1_000_000));
        assert_eq!(gmodel.as_deref(), Some("gemini-3-flash-preview"));
        assert_eq!(gm.current, 30000);
        assert_eq!(gm.input_tokens, 5000);
        assert_eq!(gm.cache_read_tokens, 25000);
        assert_eq!(gm.output_tokens, 1500);

        let dir = std::env::temp_dir().join(format!("ta-ctx-oc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_updated INTEGER, time_archived INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO session VALUES ('s-main', NULL, '/p/oc', 'Main', 200000, NULL);
             INSERT INTO session VALUES ('s-sub', 's-main', '/p/oc', 'Explore sub', 200001, NULL);
             INSERT INTO message VALUES ('m1', 's-main', 1, '{\"role\":\"assistant\",\"modelID\":\"claude-sonnet-4-6\",\"tokens\":{\"input\":400,\"output\":200,\"reasoning\":50,\"cache\":{\"read\":10000,\"write\":600}}}');
             INSERT INTO message VALUES ('m2', 's-sub', 2, '{\"role\":\"assistant\",\"modelID\":\"claude-sonnet-4-6\",\"tokens\":{\"input\":300,\"output\":100,\"cache\":{\"read\":5000,\"write\":200}}}');",
        )
        .unwrap();
        drop(conn);

        let u = opencode_usage_in(&db, "/p/oc", None, 100000).unwrap();
        assert_eq!(u.agent, "opencode");
        assert_eq!(u.tokens, 11000);
        assert_eq!(u.main.cache_read_tokens, 10000);
        assert_eq!(u.main.cache_create_tokens, 600);
        assert_eq!(u.main.output_tokens, 250);
        assert_eq!(u.subagents.len(), 1);
        assert_eq!(u.subagents[0].name, "Explore sub");
        assert_eq!(u.subagents[0].metrics.current, 5500);
        let _ = fs::remove_dir_all(&dir);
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
