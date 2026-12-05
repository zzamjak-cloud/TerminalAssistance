// `ta` CLI · MCP stdio 서버 — 앱 실행 파일이 첫 인자 `ta` 로 불리면 Tauri 를 띄우지 않고 여기서 끝난다.
// 별도 바이너리를 두지 않는 이유: sidecar 는 서명·공증을 따로 해야 한다.
// 탭 환경변수 TA_API·TA_TOKEN 으로 로컬 API(agent_api.rs)를 부른다.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USAGE: &str = "\
ta — Terminal Assistance 탭 조작 / control Terminal Assistance tabs

  ta list                                   탭 목록 / list sessions (JSON)
  ta new [--project ID] [--cmd \"...\"]       새 탭 / open a child session (JSON)
  ta prompt <id> <text...>                  프롬프트 예약 / queue a prompt
  ta read <id> [--lines N]                  화면 끝 N 줄 / last N screen lines
  ta close <id>                             탭 닫기 / close a child session
  ta result <id> [--json]                   에이전트의 마지막 응답 원문 (대화 기록, 없으면 화면 200줄)
                                            last agent answer from its transcript (falls back to screen)
  ta wait <id> [--for ready|done|agent|waiting] [--timeout S]
                                            대기 (기본 done, 1800초) / wait (exit 0 ok, 3 timeout)
                                            ready=입력 받을 준비됨(프롬프트 전에) done=보낸 프롬프트 처리 끝
                                            agent=에이전트 실행됨 waiting=허가 대기(입력 대기 아님)
  ta subagent set <id> [--state running|idle|waiting|done|error] [--name N] [--role R] [--detail D] [--restart] [--restarts N]
                                            현재 탭의 서브 에이전트 상태 기록 / report subagent status
  ta subagent remove <id>                   서브 에이전트 항목 제거 / remove a subagent entry
  ta subagent clear [--done-only]           서브 에이전트 목록 비우기 / clear subagent entries
  ta subagent list                          현재 탭의 서브 에이전트 목록 (JSON) / list subagents
  ta mcp                                    MCP stdio 서버 / MCP stdio server
";

const NO_ENV: &str = "Terminal Assistance 탭 안에서만 동작합니다. 설정 > 에이전트 > 에이전트 조작을 켜고 새 탭을 여세요.\n\
Works only inside a Terminal Assistance tab. Enable Settings > Agents > Agent control and open a new tab.";

pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// 로컬 API 호출 — 테스트에서는 가짜 구현을 끼운다
pub trait Api {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiError>;
}

struct HttpApi {
    base: String,
    token: String,
}

impl Api for HttpApi {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        let req = ureq::request(method, &format!("{}{}", self.base.trim_end_matches('/'), path))
            .set("Authorization", &format!("Bearer {}", self.token))
            // 서버의 wait 가 최대 45초 붙잡는다
            .timeout(Duration::from_secs(70));
        let res = match body {
            Some(b) => req.set("Content-Type", "application/json").send_string(&b.to_string()),
            None => req.call(),
        };
        let parse = |r: ureq::Response| -> Value {
            r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
        };
        match res {
            Ok(r) => Ok(parse(r)),
            Err(ureq::Error::Status(status, r)) => {
                let v = parse(r);
                Err(ApiError {
                    status,
                    code: v.get("error").and_then(|e| e.as_str()).unwrap_or("http_error").to_string(),
                    message: v.get("message").and_then(|e| e.as_str()).unwrap_or("").to_string(),
                })
            }
            Err(e) => Err(ApiError { status: 0, code: "connect_failed".into(), message: e.to_string() }),
        }
    }
}

struct NoEnv;

impl Api for NoEnv {
    fn call(&self, _method: &str, _path: &str, _body: Option<&Value>) -> Result<Value, ApiError> {
        Err(ApiError { status: 0, code: "no_tab".into(), message: NO_ENV.into() })
    }
}

#[cfg(windows)]
fn attach_console() {
    // 릴리즈 빌드는 GUI 서브시스템이라 부모 콘솔에 붙어야 출력이 보인다 (실기기 미확인)
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// 진입점. 반환값 = 종료 코드
pub fn run(args: Vec<String>) -> i32 {
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    // MCP 는 파이프 입출력을 그대로 상속하므로 콘솔에 붙이지 않는다
    #[cfg(windows)]
    if cmd != "mcp" {
        attach_console();
    }
    if matches!(cmd, "help" | "-h" | "--help") {
        print!("{USAGE}");
        return 0;
    }
    // `ta subagent` 는 파일 기반 훅 저장소를 직접 쓰므로 TA_API 없이 TA_SESSION_ID 만 있어도 동작한다
    if cmd == "subagent" {
        return match crate::hooks::home().and_then(|h| cmd_subagent_in(&h, &args[1..])) {
            Ok(out) => {
                if !out.is_empty() {
                    println!("{out}");
                }
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        };
    }
    let (Ok(base), Ok(token)) = (std::env::var("TA_API"), std::env::var("TA_TOKEN")) else {
        // MCP 는 user 범위로 등록돼 탭 밖에서도 뜬다 — 서버를 죽이지 않고 도구 오류로 안내한다
        if cmd == "mcp" {
            run_mcp(Arc::new(NoEnv), std::io::stdin().lock(), Arc::new(Mutex::new(std::io::stdout())));
            return 0;
        }
        eprintln!("{NO_ENV}");
        return 2;
    };
    let api = HttpApi { base, token };
    let rest = &args[1..];
    let result = match cmd {
        "list" => cmd_list(&api),
        "new" => cmd_new(&api, rest),
        "prompt" => cmd_prompt(&api, rest),
        "read" => cmd_read(&api, rest),
        "result" => cmd_result(&api, rest),
        "close" => need_id(rest).and_then(|id| api.call("POST", &format!("/v1/sessions/{id}/close"), None).map(|_| ())),
        "wait" => return cmd_wait(&api, rest),
        "mcp" => {
            run_mcp(Arc::new(api), std::io::stdin().lock(), Arc::new(Mutex::new(std::io::stdout())));
            return 0;
        }
        _ => {
            eprint!("{USAGE}");
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `--name value` 를 뽑고 나머지 위치 인자를 돌려준다
fn split_flags(args: &[String], names: &[&str]) -> Result<(Vec<(String, String)>, Vec<String>), String> {
    let mut flags = Vec::new();
    let mut pos = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if names.contains(&a.as_str()) {
            let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
            flags.push((a.clone(), v.clone()));
        } else {
            pos.push(a.clone());
        }
    }
    Ok((flags, pos))
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn need_id(pos: &[String]) -> Result<&str, ApiError> {
    match pos.first() {
        Some(id) if valid_id(id) => Ok(id),
        _ => Err(ApiError { status: 0, code: "bad_args".into(), message: "missing or invalid session id".into() }),
    }
}

fn bad_args(m: impl Into<String>) -> ApiError {
    ApiError { status: 0, code: "bad_args".into(), message: m.into() }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

fn cmd_list(api: &dyn Api) -> Result<(), ApiError> {
    println!("{}", pretty(&api.call("GET", "/v1/sessions", None)?));
    Ok(())
}

/// 커스텀 감시 훅 등에서 현재 탭의 서브 에이전트 상태를 보고·정리한다.
/// 반환 문자열이 비어 있지 않으면 호출측이 stdout 에 출력한다.
fn cmd_subagent_in(home: &std::path::PathBuf, args: &[String]) -> Result<String, String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    let resolve_session = |flags: &[(String, String)]| -> Result<String, String> {
        let sid = flag(flags, "--session")
            .map(str::to_string)
            .or_else(|| std::env::var("TA_SESSION_ID").ok())
            .unwrap_or_default();
        if !crate::hooks::valid_safe_id(&sid) {
            return Err("missing or invalid TA_SESSION_ID (pass --session <id> or run inside a Terminal Assistance tab)".into());
        }
        Ok(sid)
    };
    match sub {
        "set" => {
            let bump_restart = rest.iter().any(|a| a == "--restart");
            let filtered: Vec<String> = rest.iter().filter(|a| *a != "--restart").cloned().collect();
            let (flags, pos) = split_flags(&filtered, &["--state", "--name", "--role", "--detail", "--restarts", "--source", "--session"])?;
            let id = pos.first().map(String::as_str).unwrap_or("");
            if !crate::hooks::valid_safe_id(id) {
                return Err("missing or invalid subagent id".into());
            }
            let sid = resolve_session(&flags)?;
            let state = flag(&flags, "--state").unwrap_or("running");
            let source = flag(&flags, "--source").unwrap_or("custom");
            let restarts_override = flag(&flags, "--restarts")
                .map(|v| v.parse::<u32>().map_err(|_| "--restarts must be a non-negative integer".to_string()))
                .transpose()?;
            let info = crate::hooks::write_subagent_in(
                home,
                &sid,
                id,
                state,
                flag(&flags, "--name"),
                flag(&flags, "--role"),
                flag(&flags, "--detail"),
                restarts_override,
                bump_restart,
                source,
            )?;
            Ok(pretty(&json!(info)))
        }
        "remove" => {
            let (flags, pos) = split_flags(rest, &["--session"])?;
            let id = pos.first().map(String::as_str).unwrap_or("");
            if !crate::hooks::valid_safe_id(id) {
                return Err("missing or invalid subagent id".into());
            }
            let sid = resolve_session(&flags)?;
            crate::hooks::remove_subagent_in(home, &sid, id)?;
            Ok(String::new())
        }
        "clear" => {
            let done_only = rest.iter().any(|a| a == "--done-only");
            let filtered: Vec<String> = rest.iter().filter(|a| *a != "--done-only").cloned().collect();
            let (flags, _) = split_flags(&filtered, &["--session"])?;
            let sid = resolve_session(&flags)?;
            crate::hooks::clear_subagents_in(home, &sid, done_only)?;
            Ok(String::new())
        }
        "list" => {
            let (flags, _) = split_flags(rest, &["--session"])?;
            let sid = resolve_session(&flags)?;
            let mut sig = None;
            let root = crate::hooks::hooks_dir(home).join("subagents");
            let map = crate::hooks::read_subagents_in(&root, &mut sig).unwrap_or_default();
            let list = map.get(&sid).cloned().unwrap_or_default();
            Ok(pretty(&json!(list)))
        }
        _ => Err("usage: ta subagent <set|remove|clear|list> ...".into()),
    }
}

fn cmd_new(api: &dyn Api, args: &[String]) -> Result<(), ApiError> {
    let (flags, _) = split_flags(args, &["--project", "--cmd"]).map_err(bad_args)?;
    let mut body = json!({});
    if let Some(p) = flag(&flags, "--project") {
        body["projectId"] = json!(p);
    }
    if let Some(c) = flag(&flags, "--cmd") {
        body["command"] = json!(c);
    }
    println!("{}", pretty(&api.call("POST", "/v1/sessions", Some(&body))?));
    Ok(())
}

fn cmd_prompt(api: &dyn Api, args: &[String]) -> Result<(), ApiError> {
    let id = need_id(args)?;
    let text = args[1..].join(" ");
    if text.is_empty() {
        return Err(bad_args("missing prompt text"));
    }
    let v = api.call("POST", &format!("/v1/sessions/{id}/prompt"), Some(&json!({ "text": text })))?;
    let ticket = v.get("ticket").and_then(|t| t.as_str()).unwrap_or("");
    let queued = v.get("queued").and_then(|q| q.as_bool()).unwrap_or(false);
    println!("{} (ticket {ticket})", if queued { "queued" } else { "sent" });
    Ok(())
}

fn cmd_read(api: &dyn Api, args: &[String]) -> Result<(), ApiError> {
    let (flags, pos) = split_flags(args, &["--lines"]).map_err(bad_args)?;
    let id = need_id(&pos)?;
    let lines = flag(&flags, "--lines").map(|l| l.parse::<u32>().map_err(|_| bad_args("--lines must be a number"))).transpose()?;
    let path = match lines {
        Some(n) => format!("/v1/sessions/{id}/output?lines={n}"),
        None => format!("/v1/sessions/{id}/output"),
    };
    let v = api.call("GET", &path, None)?;
    println!("{}", v.get("text").and_then(|t| t.as_str()).unwrap_or(""));
    Ok(())
}

fn cmd_result(api: &dyn Api, args: &[String]) -> Result<(), ApiError> {
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
    let id = need_id(&pos)?;
    let v = api.call("GET", &format!("/v1/sessions/{id}/result"), None)?;
    if json_out {
        println!("{}", pretty(&v));
    } else {
        println!("{}", v.get("text").and_then(|t| t.as_str()).unwrap_or(""));
    }
    Ok(())
}

/// 서버 한 번 호출은 45초까지 — 전체 시간이 찰 때까지 다시 부른다
fn cmd_wait(api: &dyn Api, args: &[String]) -> i32 {
    let parsed = split_flags(args, &["--for", "--timeout"]).map_err(bad_args).and_then(|(flags, pos)| {
        let id = need_id(&pos)?.to_string();
        let want = flag(&flags, "--for").unwrap_or("done").to_string();
        if !matches!(want.as_str(), "ready" | "done" | "agent" | "waiting") {
            return Err(bad_args("--for must be ready, done, agent or waiting"));
        }
        let total = flag(&flags, "--timeout")
            .map(|t| t.parse::<u64>().map_err(|_| bad_args("--timeout must be seconds")))
            .transpose()?
            .unwrap_or(1800);
        Ok((id, want, total))
    });
    let (id, want, total) = match parsed {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(total);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs().clamp(1, 45);
        match api.call("GET", &format!("/v1/sessions/{id}/wait?for={want}&timeout={left}"), None) {
            Ok(v) if v.get("status").and_then(|s| s.as_str()) == Some("ok") => {
                println!("{}", v.get("state").and_then(|s| s.as_str()).unwrap_or("ok"));
                return 0;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
        if Instant::now() >= deadline {
            eprintln!("timeout");
            return 3;
        }
    }
}

// ── MCP (newline-delimited JSON-RPC 2.0) ──

/// MCP initialize 의 instructions — 위임 흐름과 지켜야 할 점을 에이전트에게 알린다
const INSTRUCTIONS: &str = "\
Terminal Assistance 탭 조작 — 다른 에이전트에게 일을 맡기는 흐름 / Delegating work to another agent in a new tab:
1. new_session(command, 예: \"codex\") → 2. wait(for=\"ready\") → 3. send_prompt(text) → \
4. wait(for=\"done\") — 결과가 pending 이면 다시 호출 / call again while pending → \
5. read_result 로 마지막 응답 원문을 받는다 (안 되면 read_output) / read the final answer with read_result (fall back to read_output).
- 자식 탭의 에이전트는 허가가 필요하면 사람에게 묻는다. 허가 우회 플래그는 거부된다. \
Child agents ask a human for permissions; permission-bypass flags are refused.
- 조작은 이 탭이 띄운 탭과 그 하위만 가능하다. You can only control tabs you spawned (and their children).
- 여러 에이전트가 같은 폴더의 같은 파일을 동시에 고치면 충돌한다 — worktree 를 쓰거나 리뷰·조사 같은 읽기 작업을 맡겨라. \
Avoid several agents editing the same files in the same folder at once; use worktrees or delegate read-only work (review, investigation).
- 어느 탭(id·제목)에 맡겼는지 항상 사용자에게 알려라. Always tell the user which tab you delegated to.
- 결과를 받은 뒤 더 쓸 일이 없는 탭은 close_session 으로 닫아 정리할 수 있다(사용자가 지켜보길 원하면 남겨 둔다). Close tabs you no longer need with close_session (keep them if the user wants to watch).";

const SCOPE_NOTE: &str = "조작은 이 탭이 new_session 으로 띄운 탭과 그 하위만 가능 / Only sessions opened by this session (and their children) can be controlled.";

fn tools() -> Value {
    let id_prop = json!({ "type": "string", "description": "대상 탭 id / target session id" });
    json!([
        {
            "name": "list_sessions",
            "description": format!("Terminal Assistance 탭 목록 (mine=조작 가능, self=이 탭). List all tabs; mine = controllable, self = this tab. {SCOPE_NOTE}"),
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "new_session",
            "description": format!("새 자식 탭을 연다 (기본: 같은 프로젝트). command 를 주면 셸에서 실행 (예: \"codex\"). 실행 후 wait for=agent 로 에이전트가 뜰 때까지 기다린다. Open a child tab (default: same project); optional command runs in its shell (e.g. \"codex\"), then call wait with for=agent. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectId": { "type": ["string", "null"], "description": "프로젝트 id, null = 홈 / project id, null = home folder" },
                    "command": { "type": "string", "description": "셸에서 실행할 명령 / shell command to run" }
                }
            }
        },
        {
            "name": "send_prompt",
            "description": format!("자식 탭의 에이전트에 프롬프트를 예약 전송 (전경에 에이전트가 있어야 함, 작업 중이면 끝난 뒤 전달). 보낸 뒤 wait for=done. Queue a prompt to the agent in a child tab (an agent must be in the foreground; delivered when it is idle). Then call wait with for=done. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": { "sessionId": id_prop, "text": { "type": "string", "description": "프롬프트 / prompt text" } },
                "required": ["sessionId", "text"]
            }
        },
        {
            "name": "read_output",
            "description": format!("자식 탭 화면의 끝 N 줄 (기본 100, 최대 2000). 응답 원문은 read_result 가 낫다. Last N lines of the child tab's screen (default 100, max 2000); prefer read_result for the agent's final answer. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": { "sessionId": id_prop, "lines": { "type": "integer", "minimum": 1, "maximum": 2000 } },
                "required": ["sessionId"]
            }
        },
        {
            "name": "read_result",
            "description": format!("자식 탭 에이전트의 마지막 응답 원문 (Claude·Codex 는 대화 기록에서, 그 밖에는 화면 끝 200줄). wait for=done 뒤에 쓴다. 응답 {{agent, source: transcript|screen, text, conversationId?}}. Final answer of the child tab's agent, read from its transcript (Claude, Codex) or the last 200 screen lines otherwise; use after wait for=done. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": { "sessionId": id_prop },
                "required": ["sessionId"]
            }
        },
        {
            "name": "close_session",
            "description": format!("자식 탭을 닫는다 (실행 중인 프로그램도 끝난다). 그 탭이 띄운 탭은 남아 이 탭 아래로 올라온다. Close a child tab (its program is terminated); tabs it opened stay and move up under this session. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": { "sessionId": id_prop },
                "required": ["sessionId"]
            }
        },
        {
            "name": "wait",
            "description": format!("자식 탭이 상태에 이를 때까지 최대 timeoutSec(≤45)초 대기. ready=에이전트가 떠서 입력을 기다림(send_prompt 전에 사용), done=보낸 프롬프트 처리 끝, agent=에이전트 프로세스 실행됨, waiting=사람의 허가를 기다림(입력 대기가 아님). 결과가 pending 이면 wait 를 다시 호출하라. Wait up to timeoutSec (≤45) for the child tab: ready = agent is up and idle at its input (use before send_prompt), done = sent prompts finished, agent = agent process running, waiting = awaiting a human permission decision (not input-ready). If the result is pending, call wait again. {SCOPE_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": id_prop,
                    "for": { "type": "string", "enum": ["ready", "done", "agent", "waiting"] },
                    "timeoutSec": { "type": "integer", "minimum": 1, "maximum": 45 }
                },
                "required": ["sessionId", "for"]
            }
        }
    ])
}

fn text_result(text: String, is_error: bool) -> Value {
    let mut r = json!({ "content": [{ "type": "text", "text": text }] });
    if is_error {
        r["isError"] = json!(true);
    }
    r
}

fn arg_id(args: &Value) -> Result<String, String> {
    match args.get("sessionId").and_then(|v| v.as_str()) {
        Some(id) if valid_id(id) => Ok(id.to_string()),
        _ => Err("sessionId is required".into()),
    }
}

/// 도구 실행. Err = 알 수 없는 도구 (JSON-RPC 오류)
fn call_tool(api: &dyn Api, name: &str, args: &Value) -> Result<Value, ()> {
    let res: Result<Result<String, ApiError>, String> = match name {
        "list_sessions" => Ok(api.call("GET", "/v1/sessions", None).map(|v| pretty(&v))),
        "new_session" => {
            let mut body = json!({});
            if let Some(p) = args.get("projectId") {
                body["projectId"] = p.clone();
            }
            if let Some(c) = args.get("command") {
                body["command"] = c.clone();
            }
            Ok(api.call("POST", "/v1/sessions", Some(&body)).map(|v| pretty(&v)))
        }
        "send_prompt" => arg_id(args).and_then(|id| {
            let text = args.get("text").and_then(|t| t.as_str()).ok_or_else(|| "text is required".to_string())?;
            Ok(api
                .call("POST", &format!("/v1/sessions/{id}/prompt"), Some(&json!({ "text": text })))
                .map(|v| pretty(&v)))
        }),
        "read_output" => arg_id(args).map(|id| {
            let path = match args.get("lines").and_then(|l| l.as_u64()) {
                Some(n) => format!("/v1/sessions/{id}/output?lines={n}"),
                None => format!("/v1/sessions/{id}/output"),
            };
            api.call("GET", &path, None)
                .map(|v| v.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string())
        }),
        "close_session" => arg_id(args).map(|id| api.call("POST", &format!("/v1/sessions/{id}/close"), None).map(|v| pretty(&v))),
        "read_result" => arg_id(args).map(|id| api.call("GET", &format!("/v1/sessions/{id}/result"), None).map(|v| pretty(&v))),
        "wait" => arg_id(args).and_then(|id| {
            let want = args.get("for").and_then(|f| f.as_str()).unwrap_or("done");
            if !matches!(want, "ready" | "agent" | "done" | "waiting") {
                return Err("for must be ready, agent, done or waiting".to_string());
            }
            let secs = args.get("timeoutSec").and_then(|t| t.as_u64()).unwrap_or(45).clamp(1, 45);
            Ok(api.call("GET", &format!("/v1/sessions/{id}/wait?for={want}&timeout={secs}"), None).map(|v| {
                let mut v = v;
                if v.get("status").and_then(|s| s.as_str()) == Some("pending") {
                    v["hint"] = json!("not yet — call wait again");
                }
                pretty(&v)
            }))
        }),
        _ => return Err(()),
    };
    Ok(match res {
        Ok(Ok(text)) => text_result(text, false),
        Ok(Err(e)) => text_result(format!("{} ({}): {}", e.code, e.status, e.message), true),
        Err(m) => text_result(m, true),
    })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// 메시지 하나 처리. 알림(id 없음)이면 None — 응답을 쓰지 않는다
pub fn handle_message(api: &dyn Api, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|m| m.as_str());
    let id = msg.get("id").cloned();
    let Some(id) = id else { return None };
    let Some(method) = method else {
        return Some(rpc_error(id, -32600, "Invalid Request"));
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "terminal-assistance", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call_tool(api, name, &args) {
                Ok(r) => r,
                Err(()) => return Some(rpc_error(id, -32602, &format!("Unknown tool: {name}"))),
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

type Out = Arc<Mutex<dyn Write + Send>>;

/// 응답 한 줄을 통째로 쓴다 — 여러 스레드의 응답이 한 줄 안에서 섞이지 않게
fn write_line(out: &Out, v: &Value) {
    let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(o, "{v}").and_then(|_| o.flush());
}

/// 표준 출력에는 JSON-RPC 만 쓴다 (로그는 stderr).
/// 요청마다 스레드 — 45초 wait 가 도는 동안에도 다른 도구 호출·ping 이 막히지 않게
fn run_mcp(api: Arc<dyn Api + Send + Sync>, input: impl BufRead, out: Out) {
    let mut workers = Vec::new();
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(msg) => {
                let (api, out) = (Arc::clone(&api), Arc::clone(&out));
                workers.push(std::thread::spawn(move || {
                    if let Some(r) = handle_message(api.as_ref(), &msg) {
                        write_line(&out, &r);
                    }
                }));
                workers.retain(|w| !w.is_finished());
            }
            Err(_) => write_line(&out, &rpc_error(Value::Null, -32700, "Parse error")),
        }
    }
    // 입력이 닫혀도 진행 중인 응답은 마저 쓴다
    for w in workers {
        let _ = w.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        calls: Mutex<Vec<String>>,
        reply: Result<Value, (u16, &'static str)>,
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Api for Fake {
        fn call(&self, method: &str, path: &str, _body: Option<&Value>) -> Result<Value, ApiError> {
            self.calls.lock().unwrap().push(format!("{method} {path}"));
            self.reply.clone().map_err(|(status, code)| ApiError { status, code: code.into(), message: "m".into() })
        }
    }

    fn fake(reply: Result<Value, (u16, &'static str)>) -> Fake {
        Fake { calls: Mutex::new(Vec::new()), reply }
    }

    #[test]
    fn initialize_는_요청_버전을_따른다() {
        let api = fake(Ok(json!({})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "terminal-assistance");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":2,"method":"initialize"})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn initialize_에_위임_안내가_있다() {
        let api = fake(Ok(json!({})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).unwrap();
        let ins = r["result"]["instructions"].as_str().unwrap();
        for key in ["new_session", "wait(for=\"ready\")", "send_prompt", "wait(for=\"done\")", "read_result", "read_output", "worktree", "bypass", "which tab"] {
            assert!(ins.contains(key), "{key}");
        }
    }

    #[test]
    fn close_session_도구() {
        let api = fake(Ok(json!({"closed":"ab12"})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"close_session","arguments":{"sessionId":"ab12"}}})).unwrap();
        assert!(r["result"]["isError"].as_bool() != Some(true));
        assert_eq!(api.calls(), ["POST /v1/sessions/ab12/close"]);
    }

    #[test]
    fn read_result_도구와_cli() {
        let api = fake(Ok(json!({"agent":"codex","source":"transcript","text":"끝","conversationId":"c"})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"read_result","arguments":{"sessionId":"ab12"}}})).unwrap();
        assert_eq!(api.calls(), ["GET /v1/sessions/ab12/result"]);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("\"source\": \"transcript\""));
        assert!(cmd_result(&api, &["ab12".into(), "--json".into()]).is_ok());
        assert!(cmd_result(&api, &["--json".into()]).is_err());
    }

    #[test]
    fn tools_list_는_일곱_도구() {
        let api = fake(Ok(json!({})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":"a","method":"tools/list"})).unwrap();
        let names: Vec<&str> = r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_sessions", "new_session", "send_prompt", "read_output", "read_result", "close_session", "wait"]);
        let wait = &r["result"]["tools"][6];
        assert!(wait["description"].as_str().unwrap().contains("call wait again"));
        assert_eq!(wait["inputSchema"]["properties"]["timeoutSec"]["maximum"], 45);
    }

    #[test]
    fn 모르는_메서드는_32601() {
        let api = fake(Ok(json!({})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":3,"method":"resources/list"})).unwrap();
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn 알림에는_응답하지_않는다() {
        let api = fake(Ok(json!({})));
        assert!(handle_message(&api, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        run_mcp(Arc::new(api), "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n".as_bytes(), out.clone());
        assert!(out.lock().unwrap().is_empty());
    }

    #[test]
    fn 줄_단위로_응답한다() {
        let api = fake(Ok(json!({})));
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\nnot json\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
        run_mcp(Arc::new(api), input.as_bytes(), out.clone());
        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        // 요청은 스레드마다 처리돼 순서는 정해지지 않는다 — 줄마다 온전한 JSON 인지와 id 로 확인
        let replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies.len(), 3);
        let by_id = |id: Value| replies.iter().find(|r| r["id"] == id).unwrap().clone();
        assert_eq!(by_id(json!(1))["result"], json!({}));
        assert_eq!(by_id(Value::Null)["error"]["code"], -32700);
        assert!(by_id(json!(2))["result"]["tools"].is_array());
    }

    #[test]
    fn 도구_호출_경로와_오류() {
        let api = fake(Ok(json!({"status":"pending","state":"running"})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"wait","arguments":{"sessionId":"ab12","for":"done","timeoutSec":99}}})).unwrap();
        assert_eq!(api.calls()[0], "GET /v1/sessions/ab12/wait?for=done&timeout=45");
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("call wait again"));
        assert!(r["result"].get("isError").is_none());

        let api = fake(Err((403, "not_yours")));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"send_prompt","arguments":{"sessionId":"ab12","text":"hi"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("not_yours"));

        // 경로 주입이 될 수 있는 id 는 서버에 보내지 않는다
        let api = fake(Ok(json!({})));
        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"read_output","arguments":{"sessionId":"../x"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(api.calls().is_empty());

        let r = handle_message(&api, &json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"nope"}})).unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn subagent_cli_수명주기() {
        let home = std::env::temp_dir().join(format!("ta-cli-sub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        let out = cmd_subagent_in(&home, &s(&["set", "w1", "--session", "s9", "--state", "running", "--name", "Worker 1", "--detail", "스캔"])).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((v["id"].as_str(), v["name"].as_str(), v["state"].as_str()), (Some("w1"), Some("Worker 1"), Some("running")));

        let out2 = cmd_subagent_in(&home, &s(&["set", "w1", "--session", "s9", "--state", "done"])).unwrap();
        let v2: Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["name"], "Worker 1");
        assert_eq!(v2["startedAt"], v["startedAt"]);
        assert_eq!(v2["restarts"], 0);

        // 종료된 w1 을 다시 running 으로 전환하면 restarts 가 자동 증가하고 --restart 도 동작
        let out3 = cmd_subagent_in(&home, &s(&["set", "w1", "--session", "s9", "--state", "running", "--detail", "재시작"])).unwrap();
        let v3: Value = serde_json::from_str(&out3).unwrap();
        assert_eq!(v3["restarts"], 1);
        let out4 = cmd_subagent_in(&home, &s(&["set", "w1", "--session", "s9", "--state", "running", "--restart"])).unwrap();
        let v4: Value = serde_json::from_str(&out4).unwrap();
        assert_eq!(v4["restarts"], 2);
        cmd_subagent_in(&home, &s(&["set", "w1", "--session", "s9", "--state", "done"])).unwrap();

        cmd_subagent_in(&home, &s(&["set", "w2", "--session", "s9", "--state", "idle", "--name", "Worker 2"])).unwrap();
        let listed: Value = serde_json::from_str(&cmd_subagent_in(&home, &s(&["list", "--session", "s9"])).unwrap()).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 2);

        cmd_subagent_in(&home, &s(&["clear", "--done-only", "--session", "s9"])).unwrap();
        let listed2: Value = serde_json::from_str(&cmd_subagent_in(&home, &s(&["list", "--session", "s9"])).unwrap()).unwrap();
        assert_eq!(listed2.as_array().unwrap().len(), 1);
        assert_eq!(listed2[0]["id"], "w2");

        cmd_subagent_in(&home, &s(&["remove", "w2", "--session", "s9"])).unwrap();
        let listed3: Value = serde_json::from_str(&cmd_subagent_in(&home, &s(&["list", "--session", "s9"])).unwrap()).unwrap();
        assert!(listed3.as_array().unwrap().is_empty());

        assert!(cmd_subagent_in(&home, &s(&["set", "../evil", "--session", "s9"])).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }
}
