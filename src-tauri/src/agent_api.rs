// 에이전트 조작 로컬 API — 탭 안의 에이전트가 `ta` CLI·MCP 로 탭을 만들고 프롬프트를 넘긴다.
// 설정 '에이전트 조작'(기본 꺼짐)이 켜져 있을 때만 127.0.0.1 임의 포트에서 돈다. 폰 원격 서버와는 별개.
// 원시 키 입력·승인/거부 키를 보내는 길은 두지 않는다 — 프롬프트는 화면의 예약 큐를 거친다.
use crate::pty::{PtyEvent, PtyManager, Status};
use crate::store::Store;
use crate::util::plock;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{oneshot, watch};

const MAX_CHILDREN: usize = 8; // 탭 하나가 동시에 살려 둘 수 있는 자식 탭
const MAX_DEPTH: u32 = 3; // 사용자 탭 = 0
const MAX_COMMAND_CHARS: usize = 4000;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_RESULT_BYTES: usize = 256 * 1024;
const RESULT_SCREEN_LINES: u32 = 200;
const MAX_WAIT_SECS: u64 = 45; // MCP 도구 시간 제한(60초) 안쪽
const RUN_TIMEOUT: Duration = Duration::from_secs(15);
const UI_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(300);
const AGENT_PROBE_GAP: Duration = Duration::from_millis(900); // ps 를 매 폴링마다 띄우지 않게
// 허가 직후 Waiting→Idle, 화면 확인(ack)의 Done→Idle 같은 순간적 Idle 을 완료로 치지 않는 최소 지속 시간
const IDLE_SETTLE_MS: u64 = 3000;

struct Server {
    port: u16,
    secret: [u8; 32],
    shutdown: watch::Sender<bool>,
}

/// 부모-자식 관계와 완료 판정 재료. 세션이 끝나면 forget 으로 지운다
#[derive(Default)]
struct Inner {
    parent: HashMap<String, String>, // 자식 → 부모
    depth: HashMap<String, u32>,
    status: HashMap<String, Status>, // 마지막으로 본 상태
    track: HashMap<String, DoneTrack>,
    pending: HashMap<String, HashSet<String>>, // 세션 → 아직 전달·취소 안 된 ticket
    ticket_session: HashMap<String, String>,
    last_prompt: HashMap<String, String>, // 세션 → API 로 마지막에 보낸 프롬프트 (agy 대화를 글로 특정)
    agy_conv: HashMap<String, String>,    // 세션 → 특정해 둔 agy 대화 id
}

/// wait for=done 판정 재료. 상태 이벤트·프롬프트 접수·전달을 차례로 먹인다
#[derive(Default, Clone, Debug)]
struct DoneTrack {
    prompted: bool,          // API 로 프롬프트를 받은 적이 있는가
    ran: bool,               // 마지막 접수 이후 Running 을 본 적이 있는가
    idle_since: Option<u64>, // 지금 이어지는 Idle 의 시작 시각
}

impl DoneTrack {
    fn on_status(&mut self, status: Status, now: u64) {
        if status == Status::Running {
            self.ran = true;
        }
        if status == Status::Idle {
            self.idle_since.get_or_insert(now);
        } else {
            self.idle_since = None;
        }
    }

    /// 접수 시점에 리셋한다 — 전달 전의 낡은 Done(이전 작업의 완료)을 이번 완료로 보지 않게
    fn on_accept(&mut self) {
        self.prompted = true;
        self.ran = false;
        self.idle_since = None;
    }

    /// 전달 직후 Idle 시계를 다시 잰다 — 전달된 프롬프트가 출력을 내기 전의 Idle 을 완료로 치지 않게
    fn on_delivered(&mut self) {
        self.idle_since = None;
    }

    fn done(&self, pending: usize, status: Status, now: u64) -> bool {
        if pending > 0 {
            return false;
        }
        if !self.prompted {
            return matches!(status, Status::Done | Status::Idle);
        }
        (self.ran && status == Status::Done)
            || (status == Status::Idle && self.idle_since.is_some_and(|t| now.saturating_sub(t) >= IDLE_SETTLE_MS))
    }
}

// 서버 정보는 별도 락 — env_for 가 세션 생성 락 안에서 불리므로 Inner 락과 엮이지 않게
static SERVER: Mutex<Option<Server>> = Mutex::new(None);
// 자식 수 검사 → 생성 → 부모 기록을 한 덩어리로 (동시 요청이 상한을 넘지 않게)
static CREATE: Mutex<()> = Mutex::new(());
static APP: OnceLock<AppHandle> = OnceLock::new();
static TRACKER: OnceLock<()> = OnceLock::new();

type UiReply = Result<Value, String>;

fn inner() -> &'static Mutex<Inner> {
    static I: OnceLock<Mutex<Inner>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(Inner::default()))
}

fn reqs() -> &'static Mutex<HashMap<String, oneshot::Sender<UiReply>>> {
    static R: OnceLock<Mutex<HashMap<String, oneshot::Sender<UiReply>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    let _ = getrandom::getrandom(&mut b);
    hex(&b)
}

// ── 순수 판정 (단위 테스트 대상) ──

fn token_for(secret: &[u8; 32], sid: &str) -> String {
    let mut h = Sha256::new();
    h.update(secret);
    h.update(b":");
    h.update(sid.as_bytes());
    hex(&h.finalize())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `<sid>.<hex>` 를 검증해 sid 를 돌려준다
fn verify_token<'a>(secret: &[u8; 32], token: &'a str) -> Option<&'a str> {
    let (sid, mac) = token.rsplit_once('.')?;
    if sid.is_empty() {
        return None;
    }
    ct_eq(token_for(secret, sid).as_bytes(), mac.as_bytes()).then_some(sid)
}

fn host_ok(host: Option<&str>, port: u16) -> bool {
    host.is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
}

/// target 이 caller 의 (자기 자신이 아닌) 후손인가
fn is_descendant(parent: &HashMap<String, String>, caller: &str, target: &str) -> bool {
    let mut cur = target;
    // 관계가 꼬여도 무한 루프에 빠지지 않게 상한을 둔다
    for _ in 0..64 {
        match parent.get(cur) {
            Some(p) if p == caller => return true,
            Some(p) => cur = p,
            None => return false,
        }
    }
    false
}

fn query_param<'a>(q: Option<&'a str>, key: &str) -> Option<&'a str> {
    q?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then_some(v)
    })
}

// ── 설치 경로·래퍼 ──

fn bin_dir() -> Result<PathBuf, String> {
    Ok(crate::hooks::home()?.join(".terminal-assistance").join("bin"))
}

fn wrapper_path(dir: &FsPath) -> PathBuf {
    dir.join(if cfg!(windows) { "ta.cmd" } else { "ta" })
}

/// 앱 실행 파일을 `ta` 인자로 부르는 래퍼. 업데이트로 실행 파일 경로가 바뀔 수 있어 기동마다 맞춘다
fn write_wrapper() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy();
    let path = wrapper_path(&bin_dir()?);
    // ta.cmd 의 %* 는 cmd.exe 규칙으로 인자를 넘긴다 — `"`·`%`·`^` 가 든 인자는 그대로 전달되지 않을 수 있다
    let text = if cfg!(windows) {
        format!("@\"{exe}\" ta %*\r\n")
    } else {
        format!("#!/bin/sh\nexec {} ta \"$@\"\n", crate::resume::sh_quote(&exe))
    };
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        crate::hooks::atomic_write(&path, &text)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

// ── 수명 ──

/// 프롬프트 본문 — 줄바꿈·탭 외 제어 문자 금지. ESC 등은 붙여넣기 괄호(`\x1b[201~`)를 닫고 원시 키를 넣을 수 있다
fn valid_prompt_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_PROMPT_BYTES
        && !text.chars().any(|c| {
            let u = c as u32;
            (u < 0x20 && c != '\n' && c != '\t') || (0x7f..=0x9f).contains(&u)
        })
}

/// 새 탭 실행 명령 — 한 줄짜리만 (줄바꿈·제어 문자가 있으면 명령 여러 개나 원시 키가 된다)
fn valid_command(cmd: &str) -> bool {
    cmd.chars().count() <= MAX_COMMAND_CHARS && !cmd.chars().any(char::is_control)
}

/// 허가 우회 실행 플래그가 들어 있는가. 심층 방어일 뿐 샌드박스가 아니다 —
/// MCP 호출 자체는 사용자가 승인하고, 셸 별칭·스크립트로 우회할 수 있다는 것을 안다.
/// 플래그는 그 에이전트의 실행 명령 뒤에 올 때만 본다 — `-y`·`-f` 같은 흔한 짧은 플래그가
/// `npm init -y`·`rm -f` 까지 막지 않게
fn has_bypass_flag(cmd: &str) -> bool {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let unquote = |t: &str| t.trim_matches(|c| c == '\'' || c == '"').to_string();
    let base = |t: &str| {
        let t = unquote(t);
        t.rsplit(['/', '\\']).next().unwrap_or("").trim_end_matches(".exe").to_string()
    };
    let hit = |flag: &str, start: usize| {
        tokens.iter().enumerate().skip(start).any(|(i, t)| {
            let t = t.trim_matches(|c| c == '\'' || c == '"');
            let (k, v) = match t.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (t, tokens.get(i + 1).map(|n| n.trim_matches(|c| c == '\'' || c == '"'))),
            };
            match flag.split_once('=') {
                Some((fk, fv)) => k == fk && v == Some(fv),
                None => k == flag,
            }
        })
    };
    crate::agents::AGENTS.iter().any(|a| {
        tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| a.process_names.contains(&base(t).as_str()))
            .any(|(at, _)| a.bypass_flags.iter().any(|f| hit(f, at + 1)))
    })
}

/// 탭(PTY) 환경변수. 서버가 꺼져 있으면 빈 목록 — 켜기 전에 연 탭은 API 를 쓰지 못한다
pub fn env_for(session_id: &str) -> Vec<(String, String)> {
    let guard = plock(&SERVER);
    let Some(s) = guard.as_ref() else { return Vec::new() };
    let mut v = vec![
        ("TA_API".to_string(), format!("http://127.0.0.1:{}", s.port)),
        ("TA_TOKEN".to_string(), format!("{session_id}.{}", token_for(&s.secret, session_id))),
    ];
    if let Ok(dir) = bin_dir() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let cur = std::env::var("PATH").unwrap_or_default();
        v.push(("PATH".to_string(), format!("{}{sep}{cur}", dir.to_string_lossy())));
    }
    v
}

/// 앱 시작 시 — 설정이 켜져 있으면 서버 기동
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let enabled = plock(&app.state::<Mutex<Store>>()).data.settings.agent_control;
    if enabled {
        set_enabled(app, true);
    }
}

/// 설정 토글 반영
pub fn set_enabled(app: &AppHandle, enabled: bool) {
    let _ = APP.set(app.clone());
    if enabled {
        if let Err(e) = start(app) {
            eprintln!("에이전트 API 기동 실패: {e}");
        }
    } else if let Some(s) = plock(&SERVER).take() {
        let _ = s.shutdown.send(true);
    }
}

fn start(app: &AppHandle) -> Result<(), String> {
    let mut guard = plock(&SERVER);
    if guard.is_some() {
        return Ok(());
    }
    // 동기 바인드 — 직후 복원되는 탭의 env_for 가 포트를 바로 알 수 있게
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let mut secret = [0u8; 32];
    getrandom::getrandom(&mut secret).map_err(|e| e.to_string())?;
    if let Err(e) = write_wrapper() {
        eprintln!("ta 래퍼 작성 실패: {e}");
    }
    spawn_tracker(app);
    let (stx, mut srx) = watch::channel(false);
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
        let _ = axum::serve(listener, router())
            .with_graceful_shutdown(async move {
                let _ = srx.wait_for(|v| *v).await;
            })
            .await;
    });
    *guard = Some(Server { port, secret, shutdown: stx });
    Ok(())
}

/// 세션 상태 변화 시각을 기록한다 (앱 수명 동안 한 번만 기동)
fn spawn_tracker(app: &AppHandle) {
    if TRACKER.set(()).is_err() {
        return;
    }
    let ptys = app.state::<PtyManager>();
    let mut rx = ptys.subscribe_events();
    {
        let mut st = plock(inner());
        for s in ptys.list() {
            st.track.entry(s.id.clone()).or_default().on_status(s.status, now_ms());
            st.status.entry(s.id).or_insert(s.status);
        }
    }
    tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok(PtyEvent::Status { id, status, .. }) => note_status(&id, status),
                Ok(PtyEvent::Exited { id }) => forget(&id),
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
}

fn note_status(id: &str, status: Status) {
    let mut st = plock(inner());
    st.status.insert(id.to_string(), status);
    st.track.entry(id.to_string()).or_default().on_status(status, now_ms());
}

fn forget(id: &str) {
    crate::context::forget_rollout(id);
    if forget_inner(id) {
        emit_tree();
    }
}

/// 돌려주는 값 = 부모-자식 관계가 바뀌었는가
fn forget_inner(id: &str) -> bool {
    let mut st = plock(inner());
    st.status.remove(id);
    st.depth.remove(id);
    st.track.remove(id);
    st.last_prompt.remove(id);
    st.agy_conv.remove(id);
    if let Some(tickets) = st.pending.remove(id) {
        for t in tickets {
            st.ticket_session.remove(&t);
        }
    }
    // 중간 탭이 닫혀도 조상이 손자 탭을 계속 조작할 수 있게 자식들을 한 단계 위로 붙인다
    let up = st.parent.remove(id);
    let kids: Vec<String> = st.parent.iter().filter(|(_, p)| *p == id).map(|(c, _)| c.clone()).collect();
    let changed = up.is_some() || !kids.is_empty();
    for k in kids {
        match &up {
            Some(p) => {
                st.parent.insert(k, p.clone());
            }
            None => {
                st.parent.remove(&k);
            }
        }
    }
    changed
}

/// 살아 있는 탭끼리의 자식 → 부모 관계 (화면 사이드바 들여쓰기용)
fn live_tree(parent: &HashMap<String, String>, live: &HashSet<String>) -> HashMap<String, String> {
    parent
        .iter()
        .filter(|(c, p)| live.contains(*c) && live.contains(*p))
        .map(|(c, p)| (c.clone(), p.clone()))
        .collect()
}

fn current_tree(app: &AppHandle) -> HashMap<String, String> {
    // PtyManager 잠금을 inner 잠금 밖에서 먼저 잡는다
    let live = app.state::<PtyManager>().live_ids();
    live_tree(&plock(inner()).parent, &live)
}

fn emit_tree() {
    if let Some(app) = APP.get() {
        let _ = app.emit("ta:agent-tree", current_tree(app));
    }
}

// ── HTTP ──

struct ApiErr(StatusCode, &'static str, String);

impl ApiErr {
    fn new(status: StatusCode, code: &'static str, msg: impl Into<String>) -> Self {
        ApiErr(status, code, msg.into())
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1, "message": self.2 }))).into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiErr>;

fn app() -> Result<&'static AppHandle, ApiErr> {
    APP.get().ok_or_else(|| ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "not_ready", "app not ready"))
}

fn router() -> Router {
    Router::new()
        .route("/v1/sessions", get(list_sessions).post(create_session))
        .route("/v1/sessions/{id}/prompt", post(send_prompt))
        .route("/v1/sessions/{id}/output", get(read_output))
        .route("/v1/sessions/{id}/result", get(read_result))
        .route("/v1/sessions/{id}/wait", get(wait_session))
        .route("/v1/sessions/{id}/close", post(close_session))
}

/// 호출 탭 id. 브라우저(Origin)·DNS rebinding(Host) 요청과 닫힌 탭의 토큰은 거부한다
fn authorize(headers: &HeaderMap) -> Result<String, ApiErr> {
    let forbidden = |m: &str| ApiErr::new(StatusCode::FORBIDDEN, "forbidden", m);
    if headers.contains_key("origin") {
        return Err(forbidden("browser requests are not allowed"));
    }
    let (port, secret) = match plock(&SERVER).as_ref() {
        Some(s) => (s.port, s.secret),
        None => return Err(ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "disabled", "agent control is off")),
    };
    if !host_ok(headers.get("host").and_then(|h| h.to_str().ok()), port) {
        return Err(forbidden("bad host"));
    }
    let unauthorized = || ApiErr::new(StatusCode::UNAUTHORIZED, "unauthorized", "invalid token");
    let bearer = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(unauthorized)?;
    let sid = verify_token(&secret, bearer.trim()).ok_or_else(unauthorized)?;
    if !app()?.state::<PtyManager>().live_ids().contains(sid) {
        return Err(unauthorized());
    }
    Ok(sid.to_string())
}

/// prompt·output·wait 대상 검사 — 호출 탭이 띄운 탭과 그 하위만
fn check_target(caller: &str, target: &str) -> Result<(), ApiErr> {
    if caller == target {
        return Err(ApiErr::new(StatusCode::FORBIDDEN, "self", "cannot target the calling session"));
    }
    if !app()?.state::<PtyManager>().live_ids().contains(target) {
        return Err(ApiErr::new(StatusCode::NOT_FOUND, "not_found", "no such session"));
    }
    if !is_descendant(&plock(inner()).parent, caller, target) {
        return Err(ApiErr::new(StatusCode::FORBIDDEN, "not_yours", "only sessions opened by this session (or their children) can be controlled"));
    }
    Ok(())
}

/// 화면에 요청을 보내고 agent_api_reply 를 기다린다
async fn ask_ui(kind: &str, session_id: &str, extra: Value, timeout: Duration) -> Result<Value, ApiErr> {
    let app = app()?;
    let req_id = random_hex(16);
    let (tx, rx) = oneshot::channel();
    plock(reqs()).insert(req_id.clone(), tx);
    // 핸들러 future 가 버려져도(연결 끊김) 대기 항목이 남지 않게
    let _guard = ReqGuard(req_id.clone());
    // 화면은 이 시각이 지난 요청을 처리하지 않는다 — 시간 초과로 503 을 돌려준 뒤 뒤늦게 실행되지 않게
    let deadline_ms = now_ms() + timeout.as_millis() as u64;
    let mut payload = json!({ "reqId": req_id, "kind": kind, "sessionId": session_id, "deadlineMs": deadline_ms });
    if let (Some(p), Value::Object(e)) = (payload.as_object_mut(), extra) {
        p.extend(e);
    }
    let unavailable = || ApiErr::new(StatusCode::SERVICE_UNAVAILABLE, "ui_unavailable", "the app window did not respond");
    if app.emit("ta:agent-req", payload).is_err() {
        return Err(unavailable());
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(msg))) => Err(ApiErr::new(StatusCode::BAD_GATEWAY, "ui_error", msg)),
        _ => Err(unavailable()),
    }
}

struct ReqGuard(String);

impl Drop for ReqGuard {
    fn drop(&mut self) {
        plock(reqs()).remove(&self.0);
    }
}

/// /prompt 가 접수한 ticket — 화면이 받기 전에 실패·시간 초과·future 폐기되면 대기 목록에서 뺀다
struct TicketGuard {
    session: String,
    ticket: String,
    armed: bool,
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        if self.armed {
            drop_ticket(&self.ticket);
        }
    }
}

/// 대기 목록에서 ticket 을 뺀다. 돌려주는 값 = 그 ticket 의 세션
fn drop_ticket(ticket: &str) -> Option<String> {
    let mut st = plock(inner());
    let sid = st.ticket_session.remove(ticket)?;
    if let Some(p) = st.pending.get_mut(&sid) {
        p.remove(ticket);
    }
    Some(sid)
}

/// 대상 탭 전경에 에이전트가 있는가 (블로킹 — ps 를 띄울 수 있다)
fn agent_in_foreground(app: &AppHandle, id: &str) -> bool {
    let ptys = app.state::<PtyManager>();
    let Some(t) = ptys.target(id) else { return false };
    // 셸이 전경이면 훅 상태 파일이 남아 있어도(강제 종료 등) 에이전트로 보지 않는다
    #[cfg(unix)]
    if t.fg_pgid.is_none() || t.fg_pgid == t.shell_pid.map(|p| p as i32) {
        return false;
    }
    ptys.hook_seen(id) || !crate::resume::probe_agents(&[t]).is_empty()
}

async fn agent_in_foreground_async(id: &str) -> Result<bool, ApiErr> {
    let app = app()?.clone();
    let id = id.to_string();
    Ok(tauri::async_runtime::spawn_blocking(move || agent_in_foreground(&app, &id)).await.unwrap_or(false))
}

async fn list_sessions(headers: HeaderMap) -> ApiResult {
    let caller = authorize(&headers)?;
    let infos = app()?.state::<PtyManager>().list();
    let st = plock(inner());
    let out: Vec<Value> = infos
        .into_iter()
        .filter(|s| s.status != Status::Exited)
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "projectId": s.project_id,
                "cwd": s.cwd,
                "status": s.status,
                "parent": st.parent.get(&s.id),
                "mine": is_descendant(&st.parent, &caller, &s.id),
                "self": s.id == caller,
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

fn parse_body(body: &Bytes) -> Result<Value, ApiErr> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(json!({}));
    }
    serde_json::from_slice(body).map_err(|e| ApiErr::new(StatusCode::BAD_REQUEST, "bad_json", e.to_string()))
}

async fn create_session(headers: HeaderMap, body: Bytes) -> ApiResult {
    let caller = authorize(&headers)?;
    let body = parse_body(&body)?;
    let bad = |m: &str| ApiErr::new(StatusCode::BAD_REQUEST, "bad_request", m);
    let app = app()?.clone();
    let project_id = match body.get("projectId") {
        None => app.state::<PtyManager>().list().into_iter().find(|s| s.id == caller).and_then(|s| s.project_id),
        Some(Value::Null) => None,
        Some(Value::String(p)) => Some(p.clone()),
        Some(_) => return Err(bad("projectId must be a string or null")),
    };
    if let Some(pid) = &project_id {
        if !plock(&app.state::<Mutex<Store>>()).data.projects.iter().any(|p| &p.id == pid) {
            return Err(ApiErr::new(StatusCode::NOT_FOUND, "bad_project", "no such project"));
        }
    }
    let command = match body.get("command") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) if c.trim().is_empty() => None,
        Some(Value::String(c)) => {
            if !valid_command(c) {
                return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bad_command", "command must be a single line of at most 4000 characters without control characters"));
            }
            if has_bypass_flag(c) {
                return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bypass_not_allowed", "permission-bypass flags are not allowed in agent-spawned sessions; the agent there must ask a human for permissions"));
            }
            Some(c.clone())
        }
        Some(_) => return Err(bad("command must be a string")),
    };
    let creator = caller.clone();
    let info = tauri::async_runtime::spawn_blocking(move || -> Result<crate::pty::SessionInfo, ApiErr> {
        let _g = plock(&CREATE);
        let ptys = app.state::<PtyManager>();
        let live = ptys.live_ids();
        let depth = {
            let st = plock(inner());
            let kids = st.parent.iter().filter(|(c, p)| *p == &creator && live.contains(*c)).count();
            if kids >= MAX_CHILDREN {
                return Err(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "limit", format!("at most {MAX_CHILDREN} live child sessions")));
            }
            let depth = st.depth.get(&creator).copied().unwrap_or(0) + 1;
            if depth > MAX_DEPTH {
                return Err(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "limit", format!("max nesting depth is {MAX_DEPTH}")));
            }
            depth
        };
        if live.len() >= crate::remote::MAX_SESSIONS {
            return Err(ApiErr::new(StatusCode::TOO_MANY_REQUESTS, "limit", format!("at most {} sessions", crate::remote::MAX_SESSIONS)));
        }
        let store = app.state::<Mutex<Store>>();
        let info = crate::create_session_inner(&app, &store, &ptys, project_id, Some(crate::remote::MAX_SESSIONS))
            .map_err(|e| ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "create_failed", e))?;
        let mut st = plock(inner());
        st.parent.insert(info.id.clone(), creator);
        st.depth.insert(info.id.clone(), depth);
        st.status.insert(info.id.clone(), info.status);
        st.track.entry(info.id.clone()).or_default().on_status(info.status, now_ms());
        Ok(info)
    })
    .await
    .map_err(|e| ApiErr::new(StatusCode::INTERNAL_SERVER_ERROR, "create_failed", e.to_string()))??;
    emit_tree();
    let mut out = serde_json::to_value(&info).unwrap_or_else(|_| json!({ "id": info.id }));
    out["parent"] = json!(caller);
    // 명령이 없어도 화면에 알린다 — 부모 탭 옆 분할 패널에 띄우는 것은 화면이 한다.
    // 명령 실패는 탭 생성 실패가 아니다 — 탭 정보와 함께 사유를 돌려준다
    let has_cmd = command.is_some();
    match ask_ui("run", &info.id, json!({ "command": command, "parentId": caller }), RUN_TIMEOUT).await {
        Ok(_) if has_cmd => out["commandSent"] = json!(true),
        Ok(_) => {}
        Err(e) if has_cmd => {
            out["commandSent"] = json!(false);
            out["commandError"] = json!(format!("{}: {}", e.1, e.2));
        }
        Err(_) => {}
    }
    Ok(Json(out))
}

async fn send_prompt(Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> ApiResult {
    let caller = authorize(&headers)?;
    check_target(&caller, &id)?;
    let body = parse_body(&body)?;
    let text = body.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
    if !valid_prompt_text(&text) {
        return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bad_text", "text must be 1..=65536 bytes without control characters other than newline and tab"));
    }
    // 셸이 전경이면 프롬프트가 셸 명령으로 실행되는 사고가 난다
    if !agent_in_foreground_async(&id).await? {
        return Err(ApiErr::new(StatusCode::CONFLICT, "no_agent", "no agent is running in the foreground of that session"));
    }
    let ticket = random_hex(12);
    {
        let mut st = plock(inner());
        st.pending.entry(id.clone()).or_default().insert(ticket.clone());
        st.ticket_session.insert(ticket.clone(), id.clone());
        st.track.entry(id.clone()).or_default().on_accept();
        st.last_prompt.insert(id.clone(), text.clone());
    }
    let mut guard = TicketGuard { session: id.clone(), ticket: ticket.clone(), armed: true };
    let v = ask_ui("prompt", &guard.session, json!({ "text": text, "ticket": ticket }), UI_TIMEOUT).await?;
    guard.armed = false;
    let queued = v.get("queued").and_then(|q| q.as_bool()).unwrap_or(false);
    Ok(Json(json!({ "ticket": ticket, "queued": queued })))
}

async fn read_output(Path(id): Path<String>, headers: HeaderMap, RawQuery(q): RawQuery) -> ApiResult {
    let caller = authorize(&headers)?;
    check_target(&caller, &id)?;
    let lines = query_param(q.as_deref(), "lines").and_then(|v| v.parse::<u32>().ok()).unwrap_or(100).clamp(1, 2000);
    let v = ask_ui("output", &id, json!({ "lines": lines }), UI_TIMEOUT).await?;
    Ok(Json(json!({ "text": ui_text(&v) })))
}

/// 자식 탭을 닫는다 — 화면이 닫아야 분할 패널·예약 큐까지 함께 정리된다.
/// 닫힌 탭의 자식들은 기존 규칙대로 위 탭(이 호출자 쪽)으로 올라간다.
async fn close_session(Path(id): Path<String>, headers: HeaderMap) -> ApiResult {
    let caller = authorize(&headers)?;
    check_target(&caller, &id)?;
    ask_ui("close", &id, json!({}), UI_TIMEOUT).await?;
    Ok(Json(json!({ "closed": id })))
}

fn ui_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => v.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string(),
    }
}

/// 끝부분 max 바이트만 남긴다 (글자 경계 유지, 잘렸으면 앞에 "…")
fn cap_tail(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

/// 앞 half + "\n…\n" + 끝 half 바이트 (글자 경계 유지). 응답 원문은 결론이 앞에도 뒤에도 올 수 있다
fn cap_head_tail(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let half = max / 2;
    let mut head = half;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - half;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n…\n{}", &s[..head], &s[tail..])
}

/// 대상 탭 에이전트의 마지막 응답 원문 — 대화 기록에서 읽고, 못 읽으면 화면 끝 200줄
async fn read_result(Path(id): Path<String>, headers: HeaderMap) -> ApiResult {
    let caller = authorize(&headers)?;
    check_target(&caller, &id)?;
    let app = app()?.clone();
    let tid = id.clone();
    let (prompt, pinned) = {
        let st = plock(inner());
        (st.last_prompt.get(&id).cloned(), st.agy_conv.get(&id).cloned())
    };
    let (agent, answer) = tauri::async_runtime::spawn_blocking(move || {
        app.state::<PtyManager>().target(&tid).map(|t| crate::context::last_answer(t, prompt, pinned))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or((None, None));
    if let Some((text, conv)) = answer {
        if agent.as_deref() == Some("antigravity") {
            if let Some(c) = &conv {
                plock(inner()).agy_conv.insert(id.clone(), c.clone());
            }
        }
        return Ok(Json(json!({
            "agent": agent,
            "source": "transcript",
            "text": cap_head_tail(text, MAX_RESULT_BYTES),
            "conversationId": conv,
        })));
    }
    let v = ask_ui("output", &id, json!({ "lines": RESULT_SCREEN_LINES }), UI_TIMEOUT).await?;
    Ok(Json(json!({ "agent": agent, "source": "screen", "text": cap_tail(ui_text(&v), MAX_RESULT_BYTES) })))
}

async fn wait_session(Path(id): Path<String>, headers: HeaderMap, RawQuery(q): RawQuery) -> ApiResult {
    let caller = authorize(&headers)?;
    check_target(&caller, &id)?;
    let want = query_param(q.as_deref(), "for").unwrap_or("done").to_string();
    if !matches!(want.as_str(), "agent" | "ready" | "done" | "waiting") {
        return Err(ApiErr::new(StatusCode::BAD_REQUEST, "bad_request", "for must be ready, agent, done or waiting"));
    }
    let secs = query_param(q.as_deref(), "timeout")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(MAX_WAIT_SECS)
        .clamp(1, MAX_WAIT_SECS);
    let deadline = Instant::now() + Duration::from_secs(secs);
    let app = app()?.clone();
    let mut next_probe = Instant::now();
    loop {
        let live = app.state::<PtyManager>().list().into_iter().find(|s| s.id == id).map(|s| s.status);
        let status = match live {
            Some(s) if s != Status::Exited => s,
            _ => return Err(ApiErr::new(StatusCode::GONE, "exited", "the session has ended")),
        };
        // 이벤트를 놓쳤으면(지연 등) 실제 상태로 맞춘다
        note_status(&id, status);
        let met = match want.as_str() {
            "waiting" => status == Status::Waiting,
            "done" => {
                let st = plock(inner());
                let pending = st.pending.get(&id).map_or(0, |p| p.len());
                st.track.get(&id).cloned().unwrap_or_default().done(pending, status, now_ms())
            }
            // ready = 에이전트가 떠서 입력을 기다리는 중 (시작 출력이 끝남). 프롬프트 보내기 전에 쓴다
            _ if want == "ready" && !matches!(status, Status::Idle | Status::Done) => false,
            _ => {
                if Instant::now() >= next_probe {
                    next_probe = Instant::now() + AGENT_PROBE_GAP;
                    agent_in_foreground_async(&id).await?
                } else {
                    false
                }
            }
        };
        if met {
            return Ok(Json(json!({ "status": "ok", "state": status })));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(Json(json!({ "status": "pending", "state": status })));
        }
        tokio::time::sleep(POLL.min(deadline - now)).await;
    }
}

// ── 화면 ↔ 백엔드 커맨드 ──

/// 살아 있는 탭의 자식 → 부모. 바뀔 때마다 `ta:agent-tree` 이벤트로도 같은 모양을 보낸다
#[tauri::command]
pub fn agent_tree(app: AppHandle) -> HashMap<String, String> {
    current_tree(&app)
}

#[tauri::command]
pub fn agent_api_reply(req_id: String, ok: bool, value: Option<Value>, error: Option<String>) {
    if let Some(tx) = plock(reqs()).remove(&req_id) {
        let reply = if ok { Ok(value.unwrap_or(Value::Null)) } else { Err(error.unwrap_or_else(|| "failed".into())) };
        let _ = tx.send(reply);
    }
}

/// 화면 예약 큐가 프롬프트 전달을 마쳤다
#[tauri::command]
pub fn agent_prompt_delivered(ticket: String) {
    if let Some(sid) = drop_ticket(&ticket) {
        if let Some(t) = plock(inner()).track.get_mut(&sid) {
            t.on_delivered();
        }
    }
}

/// 예약된 에이전트 프롬프트가 전달 없이 지워졌다 — 대기만 풀고 완료 판정 재료는 건드리지 않는다
#[tauri::command]
pub fn agent_prompt_cancelled(ticket: String) {
    drop_ticket(&ticket);
}

fn codex_config_path() -> Result<PathBuf, String> {
    Ok(crate::hooks::home()?.join(".codex").join("config.toml"))
}

const MCP_NAME: &str = "terminal-assistance";

fn codex_registered_at(path: &FsPath) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.parse::<toml_edit::DocumentMut>().ok())
        .is_some_and(|d| d.get("mcp_servers").and_then(|m| m.get(MCP_NAME)).is_some())
}

/// ~/.codex/config.toml 의 [mcp_servers.terminal-assistance] 만 추가·제거한다 (나머지 설정 보존)
fn codex_register_at(path: &FsPath, command: &str, enable: bool) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) if !enable => return Ok(()),
        Err(_) => String::new(),
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| crate::i18n::trf("config.toml 파싱 실패 (설치 중단): {e}", &[("e", &e)]))?;
    let bak = path.with_extension("toml.bak-ta");
    // 첫 백업만 남긴다 — 다시 등록해도 사용자의 원본이 덮이지 않게
    if path.exists() && !bak.exists() {
        let _ = std::fs::copy(path, &bak);
    }
    // `mcp_servers = { ... }` 인라인 표면 일반 표로 바꿔 항목을 더하고 뺀다
    if let Some(item) = doc.get_mut("mcp_servers") {
        if item.is_inline_table() {
            let taken = std::mem::take(item);
            *item = taken.into_table().map(toml_edit::Item::Table).unwrap_or_else(|i| i);
        }
    }
    if enable {
        let servers = doc.entry("mcp_servers").or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        let servers = servers
            .as_table_mut()
            .ok_or_else(|| "config.toml: mcp_servers is not a table".to_string())?;
        let mut t = toml_edit::Table::new();
        t["command"] = toml_edit::value(command);
        let mut args = toml_edit::Array::new();
        args.push("mcp");
        t["args"] = toml_edit::value(args);
        // Codex 는 허용 목록의 환경변수만 MCP 서버에 넘긴다 — 없으면 ta 가 호출 탭을 모른다
        let mut envs = toml_edit::Array::new();
        for e in ["TA_API", "TA_TOKEN", "TA_SESSION_ID"] {
            envs.push(e);
        }
        t["env_vars"] = toml_edit::value(envs);
        t["tool_timeout_sec"] = toml_edit::value(60);
        servers.insert(MCP_NAME, toml_edit::Item::Table(t));
    } else if let Some(servers) = doc.get_mut("mcp_servers").and_then(|m| m.as_table_mut()) {
        servers.remove(MCP_NAME);
    }
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    crate::hooks::atomic_write(&path.to_path_buf(), &doc.to_string())?;
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(path, p);
    }
    Ok(())
}

#[tauri::command]
pub fn agent_api_status(app: AppHandle) -> Value {
    let enabled = plock(&app.state::<Mutex<Store>>()).data.settings.agent_control;
    let running = plock(&SERVER).is_some();
    let dir = bin_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let ta = bin_dir().map(|d| wrapper_path(&d).to_string_lossy().into_owned()).unwrap_or_default();
    let codex = codex_config_path().map(|p| codex_registered_at(&p)).unwrap_or(false);
    json!({
        "enabled": enabled,
        "running": running,
        "binDir": dir,
        "claudeCommand": format!("claude mcp add --scope user --transport stdio {MCP_NAME} -- \"{ta}\" mcp"),
        "codexRegistered": codex,
    })
}

#[tauri::command]
pub fn agent_mcp_register_codex(enable: bool) -> Result<(), String> {
    let ta = wrapper_path(&bin_dir()?);
    codex_register_at(&codex_config_path()?, &ta.to_string_lossy(), enable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(c, p)| (c.to_string(), p.to_string())).collect()
    }

    #[test]
    fn 후손만_조작_가능() {
        let t = tree(&[("b", "a"), ("c", "b"), ("x", "y")]);
        assert!(is_descendant(&t, "a", "b"));
        assert!(is_descendant(&t, "a", "c")); // 손자
        assert!(!is_descendant(&t, "b", "a")); // 조상은 아니다
        assert!(!is_descendant(&t, "a", "a")); // 자기 자신은 후손이 아니다
        assert!(!is_descendant(&t, "a", "x")); // 다른 가지
        assert!(!is_descendant(&t, "a", "user-tab")); // 사용자가 연 탭
    }

    #[test]
    fn 순환_관계에도_멈춘다() {
        let t = tree(&[("a", "b"), ("b", "a")]);
        assert!(!is_descendant(&t, "z", "a"));
    }

    enum Ev {
        St(Status, u64),
        Accept,
        Delivered,
    }

    /// 이벤트 순서를 먹인 뒤 (대기 ticket 수, 현재 상태, 현재 시각)에서 완료인가
    fn replay(evs: &[Ev], pending: usize, status: Status, now: u64) -> bool {
        let mut t = DoneTrack::default();
        for e in evs {
            match e {
                Ev::St(s, at) => t.on_status(*s, *at),
                Ev::Accept => t.on_accept(),
                Ev::Delivered => t.on_delivered(),
            }
        }
        t.done(pending, status, now)
    }

    #[test]
    fn 완료_판정_프롬프트_없음() {
        // API 로 보낸 적이 없으면 지금 쉬는 상태를 인정
        assert!(replay(&[Ev::St(Status::Done, 10)], 0, Status::Done, 20));
        assert!(replay(&[Ev::St(Status::Idle, 10)], 0, Status::Idle, 11));
        assert!(!replay(&[Ev::St(Status::Running, 10)], 0, Status::Running, 20));
        assert!(!replay(&[Ev::St(Status::Waiting, 10)], 0, Status::Waiting, 20));
    }

    #[test]
    fn 완료_판정_낡은_done_은_무시() {
        use Status::*;
        // 전달 전: 대기 ticket 이 있으면 완료 아님
        assert!(!replay(&[Ev::St(Done, 10), Ev::Accept], 1, Done, 20));
        // 전달됐지만 상태는 접수 전의 Done 그대로 — Running 을 거치지 않았으니 완료 아님
        assert!(!replay(&[Ev::St(Done, 10), Ev::Accept, Ev::Delivered], 0, Done, 20));
        // 접수 후 Running → Done 이면 완료
        assert!(replay(&[Ev::St(Done, 10), Ev::Accept, Ev::Delivered, Ev::St(Running, 30), Ev::St(Done, 90)], 0, Done, 100));
        // 다음 프롬프트 접수가 이전 실행 기록을 지운다
        assert!(!replay(&[Ev::Accept, Ev::St(Running, 30), Ev::St(Done, 90), Ev::Accept, Ev::Delivered], 0, Done, 100));
    }

    #[test]
    fn 완료_판정_순간적인_idle_은_무시() {
        use Status::*;
        let base = [Ev::Accept, Ev::Delivered, Ev::St(Running, 100), Ev::St(Waiting, 200)];
        // 허가 직후 Waiting→Idle: 3초가 안 됐으면 완료 아님
        let mut evs: Vec<Ev> = base.into_iter().collect();
        evs.push(Ev::St(Idle, 1000));
        assert!(!replay(&evs, 0, Idle, 1000 + IDLE_SETTLE_MS - 1));
        // 그 뒤 다시 Running 이 오면 Idle 시계가 리셋된다
        evs.push(Ev::St(Running, 1500));
        evs.push(Ev::St(Idle, 4000));
        assert!(!replay(&evs, 0, Idle, 4000 + IDLE_SETTLE_MS - 1));
        // Idle 이 3초 이어지면 완료
        assert!(replay(&evs, 0, Idle, 4000 + IDLE_SETTLE_MS));
        // ack 의 Done→Idle 재표시: 접수 전 Done 이 Idle 로 바뀌어도 전달 전엔 대기 ticket 때문에 아님
        assert!(!replay(&[Ev::St(Done, 10), Ev::Accept, Ev::St(Idle, 20)], 1, Idle, 20 + IDLE_SETTLE_MS * 2));
        // 전달이 Idle 시계를 다시 재므로 전달 직후의 Idle 은 완료 아님
        assert!(!replay(&[Ev::St(Idle, 10), Ev::Accept, Ev::Delivered, Ev::St(Idle, 5000)], 0, Idle, 5000 + IDLE_SETTLE_MS - 1));
    }

    #[test]
    fn 프롬프트_제어문자_거부() {
        assert!(valid_prompt_text("고쳐 줘\n두 번째 줄\t탭"));
        assert!(!valid_prompt_text(""));
        assert!(!valid_prompt_text("a\x1b[201~rm -rf"));
        assert!(!valid_prompt_text("a\rb"));
        assert!(!valid_prompt_text("a\x7fb"));
        assert!(!valid_prompt_text("a\u{9b}b"));
        assert!(!valid_prompt_text(&"x".repeat(MAX_PROMPT_BYTES + 1)));
    }

    #[test]
    fn 명령_제어문자_거부() {
        assert!(valid_command("codex --model o3"));
        assert!(!valid_command("codex\nrm -rf ~"));
        assert!(!valid_command("codex\r"));
        assert!(!valid_command("a\x1bb"));
        assert!(!valid_command(&"x".repeat(MAX_COMMAND_CHARS + 1)));
    }

    #[test]
    fn 허가_우회_플래그_차단() {
        for c in [
            "claude --dangerously-skip-permissions",
            "claude --permission-mode bypassPermissions",
            "claude --permission-mode=bypassPermissions",
            "codex --yolo",
            "codex --full-auto",
            "gemini -y",
            "gemini --approval-mode=auto_edit",
            "agy --mode auto",
            "copilot --allow-all-tools",
            "cursor-agent -f",
            "FOO=1 codex '--yolo'",
        ] {
            assert!(has_bypass_flag(c), "{c}");
        }
        assert!(has_bypass_flag("bash -c \"/usr/local/bin/codex --yolo\""));
        for c in [
            "claude",
            "claude --permission-mode plan",
            "codex --model o3",
            "gemini --approval-mode default",
            "agy --mode plan",
            "ls -la",
            "npm init -y",
            "rm -f x && claude",
            "--yolo codex",
        ] {
            assert!(!has_bypass_flag(c), "{c}");
        }
    }

    #[test]
    fn 취소는_대기만_푼다() {
        {
            let mut st = plock(inner());
            st.pending.entry("t-cancel".into()).or_default().insert("tk-c".into());
            st.ticket_session.insert("tk-c".into(), "t-cancel".into());
            st.track.entry("t-cancel".into()).or_default().on_accept();
        }
        agent_prompt_cancelled("tk-c".into());
        let st = plock(inner());
        assert!(st.pending.get("t-cancel").is_some_and(|p| p.is_empty()));
        assert!(!st.ticket_session.contains_key("tk-c"));
        // 완료 판정 재료(접수 이후 Running 을 못 봄)는 그대로
        let t = st.track.get("t-cancel").unwrap();
        assert!(t.prompted && !t.ran);
    }

    #[test]
    fn 토큰_검증() {
        let secret = [7u8; 32];
        let tok = format!("abc123.{}", token_for(&secret, "abc123"));
        assert_eq!(verify_token(&secret, &tok), Some("abc123"));
        // 다른 탭 id 로 바꿔 끼우면 실패
        let forged = format!("other.{}", token_for(&secret, "abc123"));
        assert_eq!(verify_token(&secret, &forged), None);
        // 다른 비밀값(이전 실행)으로 만든 토큰은 실패
        let old = format!("abc123.{}", token_for(&[8u8; 32], "abc123"));
        assert_eq!(verify_token(&secret, &old), None);
        assert_eq!(verify_token(&secret, "nodot"), None);
        assert_eq!(verify_token(&secret, ".abc"), None);
    }

    #[test]
    fn 호스트_검사() {
        assert!(host_ok(Some("127.0.0.1:5000"), 5000));
        assert!(host_ok(Some("localhost:5000"), 5000));
        assert!(!host_ok(Some("evil.com:5000"), 5000));
        assert!(!host_ok(Some("127.0.0.1:5001"), 5000));
        assert!(!host_ok(None, 5000));
    }

    #[test]
    fn 쿼리_파싱() {
        assert_eq!(query_param(Some("for=done&timeout=30"), "timeout"), Some("30"));
        assert_eq!(query_param(Some("for=done"), "lines"), None);
        assert_eq!(query_param(None, "for"), None);
    }

    #[test]
    fn 트리는_살아_있는_탭만_자식_부모_객체로() {
        let parent = tree(&[("c1", "p"), ("c2", "p"), ("c3", "dead"), ("dead2", "p")]);
        let live: HashSet<String> = ["p", "c1", "c2", "c3"].iter().map(|s| s.to_string()).collect();
        let v = serde_json::to_value(live_tree(&parent, &live)).unwrap();
        assert_eq!(v, json!({ "c1": "p", "c2": "p" }));
    }

    #[test]
    fn 결과는_끝부분만_남긴다() {
        assert_eq!(cap_tail("abc".into(), 3), "abc");
        assert_eq!(cap_tail("abcdef".into(), 3), "…def");
        // 다중 바이트 글자 중간에서 자르지 않는다
        assert_eq!(cap_tail("가나다".into(), 4), "…다");
        assert_eq!(cap_head_tail("abcdef".into(), 6), "abcdef");
        assert_eq!(cap_head_tail("abcdefgh".into(), 4), "ab\n…\ngh");
        // "가나다라" 각 3바이트: 앞 3바이트·끝 3바이트
        assert_eq!(cap_head_tail("가나다라".into(), 7), "가\n…\n라");
    }

    #[test]
    fn 종료된_중간_탭의_자식은_조부모에_붙는다() {
        {
            let mut st = plock(inner());
            st.parent.insert("t-mid".into(), "t-root".into());
            st.parent.insert("t-leaf".into(), "t-mid".into());
        }
        forget("t-mid");
        let st = plock(inner());
        assert_eq!(st.parent.get("t-leaf").map(String::as_str), Some("t-root"));
        assert!(!st.parent.contains_key("t-mid"));
    }

    #[test]
    fn 코덱스_mcp_등록과_제거() {
        let dir = std::env::temp_dir().join(format!("ta-agent-api-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "# 사용자 주석\nmodel = \"o3\"\n\n[tui]\nnotifications = true\n").unwrap();
        codex_register_at(&path, "/home/u/.terminal-assistance/bin/ta", true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# 사용자 주석"));
        assert!(text.contains("[mcp_servers.terminal-assistance]"));
        let doc: toml_edit::DocumentMut = text.parse().unwrap();
        let t = &doc["mcp_servers"][MCP_NAME];
        assert_eq!(t["command"].as_str(), Some("/home/u/.terminal-assistance/bin/ta"));
        assert_eq!(t["args"].as_array().unwrap().iter().next().unwrap().as_str(), Some("mcp"));
        assert_eq!(t["env_vars"].as_array().unwrap().len(), 3);
        assert_eq!(t["tool_timeout_sec"].as_integer(), Some(60));
        assert!(codex_registered_at(&path));
        assert!(path.with_extension("toml.bak-ta").exists());

        codex_register_at(&path, "ignored", false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("terminal-assistance"));
        assert!(text.contains("model = \"o3\""));
        assert!(!codex_registered_at(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 코덱스_인라인_표와_백업_보존() {
        let dir = std::env::temp_dir().join(format!("ta-agent-api-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "mcp_servers = { other = { command = \"x\" } }\n").unwrap();
        codex_register_at(&path, "/bin/ta", true).unwrap();
        let doc: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(doc["mcp_servers"]["other"]["command"].as_str(), Some("x"));
        assert_eq!(doc["mcp_servers"][MCP_NAME]["command"].as_str(), Some("/bin/ta"));
        let bak = std::fs::read_to_string(path.with_extension("toml.bak-ta")).unwrap();
        // 두 번째 등록이 첫 백업(원본)을 덮지 않는다
        codex_register_at(&path, "/bin/ta2", true).unwrap();
        assert_eq!(std::fs::read_to_string(path.with_extension("toml.bak-ta")).unwrap(), bak);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 코덱스_설정이_없으면_제거는_무동작() {
        let path = std::env::temp_dir().join(format!("ta-none-{}.toml", random_hex(6)));
        codex_register_at(&path, "x", false).unwrap();
        assert!(!path.exists());
    }
}
