// PTY 세션 수명주기 + 상태 머신 (portable-pty).
// 상태 감지는 훅 신호 우선 + 출력 활동 휴리스틱 보조:
//   - 훅(Claude Code)이 붙은 세션은 Stop 훅만이 '완료'의 근거다. 도구 실행·응답 대기로
//     출력이 잠깐 끊겨도 완료로 승격하지 않는다 (작업 중 오알림의 원인이었다).
//   - 훅이 없는 세션(codex·셸)은 출력 휴리스틱: 출력 수신 → busy, DONE_QUIET_MS 무출력 +
//     DONE_MIN_MS 이상 busy 였으면 'done'. TUI 가 1초 간격으로 경과 시간을 다시 그리는
//     구간을 완료로 오판하지 않도록 무출력 판정을 넉넉히 잡는다.
// 폴링은 앱 전체에 500ms 스레드 1개뿐 — 세션 수와 무관하게 가볍다.
//
// 출력 경로 (웹뷰 과부하/OOM 방지 3단 방어):
//   리더 스레드(PTY read → pending 버퍼) → 이미터 스레드(16ms 코얼레싱 → emit)
//   1) 버스트 수집 코얼레싱: 출력이 잠잠해질 때까지(2ms 공백, 최대 16ms) 모아
//      TUI 재그리기를 한 프레임으로 보내고, emit 을 최대 초당 ~60회로 묶어 IPC 폭주 차단
//   2) flow control: 프론트가 ack 하지 않은 바이트가 FLOW_HIGH 를 넘으면 emit 일시정지
//   3) 백프레셔: pending 이 PENDING_CAP 을 넘으면 PTY read 자체를 멈춰
//      OS 파이프 버퍼가 차게 만들고, 결국 자식 프로세스의 write 가 블록된다
// 또한 emit 한 텍스트를 세션별 링버퍼(scrollback)에 보관해,
// 웹뷰가 크래시/리로드돼도 get_scrollback 으로 화면을 복원할 수 있다.
// (재시작 후 화면 복원은 screens.rs 가 이 스크롤백의 꼬리를 파일로 저장·되살린다.
// 과거 작업 재개는 Claude Code 자체 세션 저장소를 통한다. claude.rs 참고)
// 셸 통합(OSC 133, shell_integration.rs)이 켜진 zsh·bash 는 명령의 시작·종료를 알려 주므로,
// 훅 없는 세션은 명령 종료(133;D)를 받는 즉시 완료/유휴를 판정한다 (next_status).
use crate::i18n::{tr, trf};
use crate::screens::{sizes_from, SizeMark};
use crate::util::plock;
use portable_pty::{native_pty_system, Child, MasterPty, PtySize};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast;

const BUSY_HOLD_MS: u128 = 800; // 마지막 출력 후 이 시간 동안은 busy 유지
const DONE_MIN_MS: u128 = 3000; // 이보다 오래 busy 였다가 멈추면 '완료'로 간주
// 훅 없는 세션의 완료 판정 무출력 시간. TUI 의 초 단위 재그리기(≈1s)보다 충분히 길어야
// 작업 중 공백을 완료로 오판하지 않는다.
const DONE_QUIET_MS: u128 = 5000;
// 훅 세션에서 Stop 신호 없이 이만큼 조용하면 판정을 포기하고 idle 로 내린다 —
// 인터럽트(Esc)·훅 유실로 Running 에 갇히는 것을 막되, 근거 없는 완료 알림은 보내지 않는다.
const HOOK_STALE_MS: u128 = 20_000;

const COALESCE_MS: u64 = 16; // 버스트 수집 최대 지연 (~60fps 하한)
const QUIET_MS: u64 = 2; // 버스트 종료 판정 공백 — 이 시간 동안 새 출력이 없으면 방출
const SCROLLBACK_CAP: usize = 2 * 1024 * 1024; // 세션당 백엔드 보관 스크롤백 (복구용)
const SCROLLBACK_SLACK: usize = SCROLLBACK_CAP / 4; // 트리밍 슬랙 — emit 마다 memmove 하지 않도록 일괄 처리
const FLOW_HIGH: u64 = 512 * 1024; // 미확인(un-acked) 바이트 상한 — 넘으면 emit 일시정지
const FLOW_STALL_MS: u64 = 3000; // ack 유실(웹뷰 리로드 등) 시 이 시간 후 강제 재개
// 원격 구독자가 있을 때: 마지막 ack(또는 대기 시작) 후 이만큼 ack 가 없으면 강제 재개.
// 숨겨지거나 멈춘 데스크톱 웹뷰 때문에 폰 스트림이 매번 3초씩 막히지 않게 한다. 상한은 FLOW_STALL_MS
const REMOTE_STALL_MS: u64 = 1000;
const PENDING_CAP: usize = 8 * 1024 * 1024; // pending 상한 — 넘으면 PTY read 중단(OS 백프레셔)
const EMIT_CHUNK: usize = 512 * 1024; // 이벤트 1건당 최대 크기 — 스톨 해제 직후 대형 IPC 폭탄 방지
// 원격 tap 버퍼(청크 수). 넘치면 그 구독자만 Lagged → 스냅샷 재동기화 — 데스크톱 경로는 막지 않는다
const TAP_CAP: usize = 256;
const EVENT_CAP: usize = 256; // 원격용 세션 이벤트 버퍼

/// 현재 시각 (unix millis) — 세션 생성 순서 보존용
pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// 세션 상태. serde 직렬화 결과는 소문자 문자열 — 프론트의 기존 비교 문자열과 동일
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Idle,
    Running,
    Waiting, // AI 도구가 실행 허가를 기다림 (훅/OSC 신호 기반 — 출력 휴리스틱보다 우선)
    Done,
    Exited,
}

#[derive(Clone)]
pub struct SessionMeta {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub cwd: String,
    pub status: Status,
    pub last_output: Instant,
    pub busy_since: Instant,
    pub exited: bool,
    pub created_at_ms: u64, // 생성 시각 — 목록 정렬·재시작 복원 순서 보존용
    pub waiting: bool,      // 허가 대기 신호 (훅 상태 파일 또는 OSC 알림)
    pub waiting_cleared_ms: u64, // 마지막 사용자 입력 시각 — 이보다 낡은 훅 waiting 은 무시
    pub input_dirty: bool,  // 마지막 Enter 뒤로 친 글이 있는가 (입력창에 쓰던 글이 남아 있을 수 있다)
    pub hook_seen: bool,    // 이 세션의 훅 상태 파일이 살아 있는가 (= 완료를 훅으로 판정)
    pub hook_done: bool,    // 마지막 훅 이벤트가 Stop(완료) 인가
    pub hook_done_ts: u64,  // 그 Stop 신호의 시각
    pub hook_done_used_ts: u64, // 이미 완료로 소비한 Stop 신호 — 같은 신호로 두 번 알리지 않는다
    pub agent_cmd: Option<String>, // 마지막으로 셸에서 실행한 claude/codex 명령 줄 — 업데이트 후 이어하기의 플래그 출처
    // ── OSC 133 셸 통합 (zsh·bash 주입 또는 셸 자체 출력) ──
    pub cmd_started: Option<Instant>,      // 실행 중인 명령의 시작 시각 (133;C ~ 133;D)
    pub cmd_end: Option<(Option<i32>, u128)>, // 방금 끝난 명령 (종료 코드, 소요 ms) — 상태 스레드가 소비한다
    pub at_prompt: bool,                   // 명령이 끝나 프롬프트에서 입력을 기다리는 중 (다음 133;C 까지)
    pub exit_code: Option<i32>,            // 마지막 명령의 종료 코드 — 완료 표시의 성공/실패 근거
}

#[derive(Serialize, Clone, Debug)]
pub struct SessionInfo {
    pub id: String,
    #[serde(rename = "projectId")]
    pub project_id: Option<String>,
    pub title: String,
    pub status: Status,
    pub cwd: String,
    #[serde(rename = "createdAtMs")]
    pub created_at_ms: u64, // 채팅 뷰 신선도 기준 (세션 생성 이전 대화는 표시하지 않음)
    /// 원격 제어권 보유 기기 id (없으면 null) — 목록 조회 시에만 채운다
    #[serde(rename = "controlHolder")]
    pub control_holder: Option<String>,
    #[serde(rename = "controlDeviceName")]
    pub control_device_name: Option<String>,
    /// 현재 PTY 크기 — 웹뷰 리로드 시 제어 중 세션의 격자를 복원하는 근거
    pub cols: u16,
    pub rows: u16,
    /// 마지막 명령의 종료 코드 (OSC 133;D) — 완료 상태에서만 채운다
    #[serde(rename = "exitCode")]
    pub exit_code: Option<i32>,
}

impl SessionMeta {
    fn info(&self) -> SessionInfo {
        SessionInfo {
            id: self.id.clone(),
            project_id: self.project_id.clone(),
            title: self.title.clone(),
            status: self.status,
            cwd: self.cwd.clone(),
            created_at_ms: self.created_at_ms,
            control_holder: None,
            control_device_name: None,
            cols: 100, // create 의 초기 openpty 크기 — 목록 조회 시 실제 값으로 채운다
            rows: 30,
            exit_code: if self.status == Status::Done { self.exit_code } else { None },
        }
    }
}

/// 원격(모바일) 구독자에게 팬아웃되는 출력 청크. off 는 데스크톱 ta:data 의 off 와 같은 의미
#[derive(Debug)]
pub struct RemoteChunk {
    pub off: u64,
    pub data: String,
}

/// 원격 구독 시작 결과 — rx 는 스냅샷 직후부터의 청크만 받는다 (같은 락 안에서 생성)
pub struct RemoteSub {
    pub rx: broadcast::Receiver<Arc<RemoteChunk>>,
    pub data: String,
    pub off: u64,
    pub cols: u16,
    pub rows: u16,
    pub bracketed_paste: bool, // 스냅샷 시점의 DECSET 2004 상태 — 폰이 여러 줄 입력을 감쌀지 판단
    pub control_holder: Option<String>, // 제어권 보유 기기 id
}

const BRACKETED_ON: &str = "\x1b[?2004h";
const BRACKETED_OFF: &str = "\x1b[?2004l";

/// 출력 스트림에서 bracketed paste 모드(`ESC[?2004h/l`)의 마지막 상태를 추적한다.
/// 시퀀스가 emit 청크 경계에 걸쳐도 잡도록 직전 청크 끝(시퀀스 길이-1)을 이월한다
#[derive(Default)]
struct PasteModeTracker {
    tail: String,
    on: bool,
}

impl PasteModeTracker {
    fn feed(&mut self, piece: &str) {
        let mut s = std::mem::take(&mut self.tail);
        s.push_str(piece);
        let on = s.rfind(BRACKETED_ON);
        let off = s.rfind(BRACKETED_OFF);
        match (on, off) {
            (Some(a), Some(b)) => self.on = a > b,
            (Some(_), None) => self.on = true,
            (None, Some(_)) => self.on = false,
            (None, None) => {}
        }
        // 이월분은 시퀀스 전체 길이보다 짧아 완성된 시퀀스를 다시 세지 않는다
        let keep = BRACKETED_ON.len() - 1;
        let mut start = s.len().saturating_sub(keep);
        while !s.is_char_boundary(start) {
            start += 1;
        }
        self.tail = s[start..].to_string();
    }
}

/// 원격 서버·푸시가 구독하는 세션 이벤트 (데스크톱은 기존 Tauri 이벤트를 그대로 쓴다)
#[derive(Clone, Debug)]
pub enum PtyEvent {
    Status { id: String, status: Status, busy_ms: u64, exit_code: Option<i32> },
    Created(SessionInfo),
    Exited { id: String },
    Resize { id: String, cols: u16, rows: u16 },
    /// 제어권 변경. holder None = 데스크톱으로 반환. cols/rows 는 변경 후 PTY 크기
    Control { id: String, holder: Option<String>, device_name: Option<String>, cols: u16, rows: u16 },
}

/// 원격 제어권 — 보유 중에는 PTY 크기를 폰이 정하고, 데스크톱 resize 는 희망 크기로만 기록한다
#[derive(Clone)]
struct Control {
    device_id: String,
    device_name: String,
    conn_id: u64,              // 같은 기기의 재연결이 겹쳐도 옛 연결 종료가 새 보유를 풀지 않게
    desktop: (u16, u16),       // 반환 시 복원할 데스크톱 희망 크기
}

const CONTROL_COLS: (u16, u16) = (20, 500);
const CONTROL_ROWS: (u16, u16) = (5, 200);

/// flow control 강제 재개 시각 (순수 함수). 원격 구독자가 없으면 기존 규칙 그대로 —
/// 데스크톱 단독 동작은 바뀌지 않는다. 있으면 ack 진행이 멈춘 지 REMOTE_STALL_MS 후로 앞당기되,
/// ack 가 계속 오는(느리지만 살아 있는) 웹뷰는 FLOW_STALL_MS 까지 기다려 준다
fn stall_deadline(wait_start: Instant, last_ack: Instant, remote: bool) -> Instant {
    let cap = wait_start + Duration::from_millis(FLOW_STALL_MS);
    if !remote {
        return cap;
    }
    (wait_start.max(last_ack) + Duration::from_millis(REMOTE_STALL_MS)).min(cap)
}

/// 입출력 핸들 (메타와 분리해 락 경합 최소화).
/// 세션별 락으로 감싸므로 한 세션의 블로킹 write 가 다른 세션의 I/O 를 막지 않는다.
/// child 는 별도 맵에 보관 — write 가 블록된 세션도 close 시 kill 로 즉시 해제 가능.
/// writer·master 도 락을 나눈다 — 블록된 write 가 resize(제어권 전환 포함)를 붙잡지 않게.
struct SessionIo {
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
}

/// 리더 ↔ 이미터 ↔ 프론트(ack) 사이의 세션별 출력 채널 상태
struct ChanInner {
    pending: Vec<u8>,    // 리더가 쌓고 이미터가 가져가는 미전송 출력
    scrollback: Vec<u8>, // 웹뷰 복구용 최근 출력 (emit 된 텍스트 기준, CAP 로 잘림)
    total: u64,          // off 발급용 논리 오프셋 (재시작 복원 시드 포함) — 복구 시 중복 제거 기준점
    seed_len: u64,       // total 중 재시작 복원 시드가 차지한 바이트 — 셸이 실제로 낸 출력과 구분한다
    outstanding: u64,    // emit 했지만 프론트가 아직 ack 하지 않은 바이트
    closed: bool,        // 셸 종료 또는 사용자 닫기
    cols: u16,           // 현재 PTY 크기 — 원격 뷰가 같은 격자로 그리도록 스냅샷에 싣는다
    rows: u16,
    sizes: Vec<SizeMark>, // total 기준 크기 이력 — 스크롤백을 기록 당시 크기로 재생하는 데 쓴다
    paste_mode: PasteModeTracker,
    last_ack: Instant, // 마지막 데스크톱 ack — 원격 구독 중 stall 판정 기준
}

struct SessionChan {
    inner: Mutex<ChanInner>,
    cv: Condvar, // pending 도착 / pending 비움 / ack / 종료 모두 이 cv 로 통지
    // 원격 팬아웃. send 는 논블로킹이고 outstanding 을 건드리지 않아 데스크톱 flow control 과 무관하다
    tap: broadcast::Sender<Arc<RemoteChunk>>,
}

impl SessionChan {
    fn new() -> Self {
        SessionChan {
            inner: Mutex::new(ChanInner {
                pending: Vec::new(),
                scrollback: Vec::new(),
                total: 0,
                seed_len: 0,
                outstanding: 0,
                closed: false,
                cols: 100,
                rows: 30,
                sizes: vec![(0, 100, 30)],
                paste_mode: PasteModeTracker::default(),
                last_ack: Instant::now(),
            }),
            cv: Condvar::new(),
            tap: broadcast::channel(TAP_CAP).0,
        }
    }

    /// 재시작 복원: 지난 화면을 스크롤백 초기값으로 깐다. 리더·이미터가 뜨기 전에 호출해야 셸 출력보다 앞선다.
    /// emit 하지 않으므로 outstanding 은 그대로이고, 프론트는 스냅샷(getScrollback)으로 받는다.
    /// PasteModeTracker 는 거치지 않는다 — 지난 세션의 모드가 새 셸의 상태로 오인되지 않게.
    fn seeded(seed: &str, sizes: &[SizeMark]) -> Self {
        let chan = Self::new();
        {
            let mut g = plock(&chan.inner);
            g.scrollback.extend_from_slice(seed.as_bytes());
            g.total = seed.len() as u64;
            g.seed_len = g.total;
            let shell = (g.total, g.cols, g.rows);
            g.sizes = sizes.iter().copied().filter(|m| m.0 < shell.0).chain([shell]).collect();
        }
        chan
    }

    /// 스크롤백 적재 + off 발급 + 원격 tap 송신 (emit 순서 보장을 위해 같은 락 안에서)
    fn append_emitted(&self, piece: &str) -> u64 {
        let take = piece.len() as u64;
        let mut g = plock(&self.inner);
        let off = g.total;
        g.total += take;
        g.outstanding += take;
        g.scrollback.extend_from_slice(piece.as_bytes());
        g.paste_mode.feed(piece);
        // 슬랙을 두고 일괄 트리밍 — 포화 상태에서 emit 마다 2MB memmove 가
        // (락을 쥔 채) 일어나는 것을 방지. 복사 횟수가 1/SLACK 로 줄어든다.
        if g.scrollback.len() > SCROLLBACK_CAP + SCROLLBACK_SLACK {
            let excess = g.scrollback.len() - SCROLLBACK_CAP;
            g.scrollback.drain(..excess);
            let start = g.total - g.scrollback.len() as u64;
            let keep = g.sizes.iter().rposition(|m| m.0 <= start).unwrap_or(0);
            g.sizes.drain(..keep);
        }
        // 원격 구독자가 있을 때만 복사본을 만든다. 같은 락 안에서 보내야
        // 원격 스냅샷과 청크 경계가 어긋나지 않는다
        if self.tap.receiver_count() > 0 {
            let _ = self.tap.send(Arc::new(RemoteChunk { off, data: piece.to_string() }));
        }
        off
    }

    /// 원격 스냅샷 + 수신기. scrollback() 과 달리 outstanding 을 건드리지 않는다
    fn remote_sub(&self, tail_bytes: usize) -> RemoteSub {
        let g = plock(&self.inner);
        // 락 안에서 subscribe — append_emitted 가 같은 락 안에서 send 하므로 스냅샷 이후 청크만 받는다
        let rx = self.tap.subscribe();
        RemoteSub {
            rx,
            data: tail_text(&g.scrollback, tail_bytes),
            off: g.total,
            cols: g.cols,
            rows: g.rows,
            bracketed_paste: g.paste_mode.on,
            control_holder: None,
        }
    }
}

pub struct PtyManager {
    metas: Arc<Mutex<HashMap<String, SessionMeta>>>,
    ios: Mutex<HashMap<String, Arc<SessionIo>>>,
    children: Mutex<HashMap<String, Box<dyn Child + Send + Sync>>>,
    chans: Mutex<HashMap<String, Arc<SessionChan>>>,
    events: broadcast::Sender<PtyEvent>,
    controls: Mutex<HashMap<String, Control>>,
    subagents: Arc<Mutex<HashMap<String, Vec<crate::hooks::SubagentInfo>>>>,
}

fn default_shell(override_shell: &str) -> String {
    if !override_shell.is_empty() {
        return override_shell.to_string();
    }
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".into())
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| {
            if cfg!(target_os = "macos") { "/bin/zsh".into() } else { "/bin/bash".into() }
        })
    }
}

/// 셸 지정 해석 결과 — Windows 의 git-bash 처럼 지정 문자열과 실제 실행 파일·인자가
/// 다른 경우를 흡수한다
struct ResolvedShell {
    program: String,
    args: Vec<&'static str>,
    msys_bash: bool, // Git Bash(MSYS) 여부 — CHERE_INVOKE 등 전용 env 적용 근거
}

/// Windows 에서 Git Bash 실행 파일(bin\bash.exe)을 찾는다.
/// spec 이 경로면 그 설치본 기준(런처 git-bash.exe → 같은 설치본의 bin\bash.exe),
/// 이름뿐이면 표준 설치 위치와 PATH 의 git.exe 위치로부터 유추한다 (scoop 등 비표준 설치 대응).
fn find_git_bash(spec: &str) -> Option<String> {
    use std::path::{Path, PathBuf};
    let existing = |pb: PathBuf| pb.is_file().then(|| pb.to_string_lossy().into_owned());
    let p = Path::new(spec);
    if p.components().count() > 1 {
        let base = p.file_name()?.to_str()?.to_ascii_lowercase();
        if base.starts_with("git-bash") {
            return existing(p.parent()?.join("bin").join("bash.exe"));
        }
        return existing(p.to_path_buf());
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Ok(v) = std::env::var(var) {
            roots.push(PathBuf::from(v).join("Git"));
        }
    }
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(v).join("Programs").join("Git"));
    }
    // git.exe 는 보통 Git\cmd\ 에 있어 PATH 에 잡힌다 → 그 부모가 설치 루트
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.join("git.exe").is_file() {
                if let Some(root) = dir.parent() {
                    roots.push(root.to_path_buf());
                }
            }
        }
    }
    roots.into_iter().find_map(|root| existing(root.join("bin").join("bash.exe")))
}

/// PATH 에서 실행 파일 존재 여부
fn on_path(name: &str) -> bool {
    std::env::var("PATH")
        .ok()
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// 설치된 셸 자동 감지 — 설정 UI 의 셸 드롭다운 항목.
/// value 는 settings.shell 에 저장되는 문자열(빈 값 = OS 기본), label 은 표시용.
/// 저장된 value 의 해석은 세션 생성 시 resolve_shell 이 담당한다.
#[tauri::command]
pub fn list_shells() -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut push =
        |label: String, value: &str| out.push(serde_json::json!({ "label": label, "value": value }));
    if cfg!(windows) {
        push(tr("OS 기본").into(), "");
        push("PowerShell".into(), "powershell.exe");
        if on_path("pwsh.exe") {
            push("PowerShell 7 (pwsh)".into(), "pwsh.exe");
        }
        push(tr("명령 프롬프트 (cmd)").into(), "cmd.exe");
        if find_git_bash("git-bash").is_some() {
            push("Git Bash".into(), "git-bash");
        }
    } else {
        let sys = std::env::var("SHELL").unwrap_or_default();
        let label = if sys.is_empty() { tr("OS 기본").into() } else { trf("OS 기본 ({sys})", &[("sys", &sys)]) };
        push(label, "");
        for sh in ["/bin/zsh", "/bin/bash"] {
            if sh != sys && std::path::Path::new(sh).is_file() {
                push(sh.into(), sh);
            }
        }
    }
    out
}

/// 셸 설정 문자열을 실행 가능한 (프로그램, 인자) 로 해석한다.
/// Windows 의 bash 계열 지정은 Git Bash 를 탐색해 실제 셸로 바꾼다 — GUI 런처(git-bash.exe)는
/// PTY 에 붙지 않고 새 창을 띄우며, Git 의 bash.exe 는 보통 PATH 에 없어 이름만으론 못 찾는다.
fn resolve_shell(override_shell: &str) -> Result<ResolvedShell, String> {
    // 경로 복사 시 흔한 둘러싼 따옴표는 허용
    let shell = default_shell(override_shell).trim_matches('"').to_string();
    if !cfg!(windows) {
        // 로그인 셸: 사용자 PATH·프롬프트 환경을 그대로 상속 (GUI 앱은 셸 env 를 못 받음)
        return Ok(ResolvedShell { program: shell, args: vec!["-l"], msys_bash: false });
    }
    let base = shell.rsplit(['/', '\\']).next().unwrap_or(&shell).to_ascii_lowercase();
    let bashish = matches!(base.as_str(), "bash" | "bash.exe" | "git-bash" | "git-bash.exe");
    if !bashish {
        return Ok(ResolvedShell { program: shell, args: Vec::new(), msys_bash: false });
    }
    if let Some(program) = find_git_bash(&shell) {
        // System32 의 bash.exe 는 WSL 런처 — MSYS 전용 인자를 주지 않고 그대로 실행
        if program.to_ascii_lowercase().contains("system32") {
            return Ok(ResolvedShell { program, args: Vec::new(), msys_bash: false });
        }
        // --login: Git Bash 의 PATH·프롬프트 초기화, -i: 대화형 (Windows Terminal 프로필과 동일)
        return Ok(ResolvedShell { program, args: vec!["--login", "-i"], msys_bash: true });
    }
    Err(trf(
        "Git Bash 를 찾을 수 없습니다 — 설정의 셸에 bash.exe 전체 경로를 입력하세요 \
         (예: C:\\Program Files\\Git\\bin\\bash.exe). 입력값: {shell}",
        &[("shell", &shell)],
    ))
}

/// 상태 전이 판정 (순수 함수 — 테스트 가능하게 분리).
/// `hook_fresh_done` 은 "아직 소비하지 않은 Stop 훅 신호가 있는가".
fn decide_status(
    cur: Status,
    waiting: bool,
    quiet_ms: u128,
    busy_ms: u128,
    hook_seen: bool,
    hook_fresh_done: bool,
) -> Status {
    if waiting {
        return Status::Waiting;
    }
    if quiet_ms < BUSY_HOLD_MS {
        return Status::Running;
    }
    if cur == Status::Running {
        if hook_seen {
            // 훅 세션: Stop 훅이 유일한 완료 근거 — 도구 실행 중 출력 공백으로는 알리지 않는다.
            if hook_fresh_done {
                Status::Done
            } else if quiet_ms >= HOOK_STALE_MS {
                Status::Idle // 인터럽트·훅 유실 — 조용히 유휴로 (근거 없는 완료 알림 금지)
            } else {
                Status::Running
            }
        } else if busy_ms < DONE_MIN_MS {
            Status::Idle // 짧은 출력(에코 등)
        } else if quiet_ms >= DONE_QUIET_MS {
            Status::Done
        } else {
            Status::Running // TUI 재그리기 간격일 수 있어 판정 보류
        }
    } else if cur == Status::Waiting {
        Status::Idle // waiting 해제 후 무출력 — 승인 직후 잠깐의 공백
    } else {
        cur
    }
}

fn emit_status(
    app: &AppHandle,
    events: &broadcast::Sender<PtyEvent>,
    id: &str,
    status: Status,
    busy_ms: u128,
    exit_code: Option<i32>,
) {
    let _ = app.emit(
        "ta:status",
        serde_json::json!({ "sessionId": id, "status": status, "busyMs": busy_ms, "exitCode": exit_code }),
    );
    let _ = events.send(PtyEvent::Status { id: id.to_string(), status, busy_ms: busy_ms as u64, exit_code });
}

/// 스크롤백 끝에서 최대 max 바이트를 UTF-8 문자 경계에서 잘라 낸다
fn tail_text(buf: &[u8], max: usize) -> String {
    let mut start = buf.len().saturating_sub(max);
    // 연속 바이트(10xxxxxx)에서 시작하면 깨진 문자가 생기므로 다음 문자 시작까지 민다
    while start < buf.len() && (buf[start] & 0xC0) == 0x80 {
        start += 1;
    }
    String::from_utf8_lossy(&buf[start..]).into_owned()
}

/// carry(이월 버퍼)에서 완성된 UTF-8 프리픽스를 잘라낸다.
/// 반환: (전송할 텍스트, 다음으로 이월할 미완성 바이트)
fn carve_utf8(carry: &[u8]) -> (String, Vec<u8>) {
    match std::str::from_utf8(carry) {
        Ok(s) => (s.to_string(), Vec::new()),
        Err(e) => {
            let valid = e.valid_up_to();
            if carry.len() - valid < 4 {
                (
                    String::from_utf8_lossy(&carry[..valid]).into_owned(),
                    carry[valid..].to_vec(),
                )
            } else {
                // 4바이트 넘게 invalid 면 진짜 비 UTF-8 → lossy 로 전부 방출
                (String::from_utf8_lossy(carry).into_owned(), Vec::new())
            }
        }
    }
}

/// PTY 출력에서 OSC(터미널 알림) 페이로드를 추출하는 증분 스캐너.
/// 시퀀스(`ESC ] … BEL` 또는 `ESC ] … ESC \`)가 read 청크 경계에서 잘려도 동작한다.
/// Codex 의 [tui] notifications(OSC 9), OSC 777(notify) 를 잡기 위한 것 —
/// OSC 52(클립보드) 같은 대형 페이로드는 캡을 넘기면 수집을 포기하고 종결자까지 건너뛴다.
struct OscScanner {
    state: OscState,
    payload: Vec<u8>,
    overflow: bool,
}

#[derive(PartialEq)]
enum OscState {
    Ground,
    Esc,      // ESC 수신
    InOsc,    // ESC ] 수신 — 페이로드 수집 중
    InOscEsc, // 페이로드 중 ESC 수신 — 다음이 '\' 면 ST 종결
}

const OSC_PAYLOAD_CAP: usize = 1024;

impl OscScanner {
    fn new() -> Self {
        OscScanner { state: OscState::Ground, payload: Vec::new(), overflow: false }
    }

    /// 청크를 소비하고 완성된 OSC 페이로드들을 반환
    fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            match self.state {
                OscState::Ground => {
                    if b == 0x1b {
                        self.state = OscState::Esc;
                    }
                }
                OscState::Esc => {
                    if b == b']' {
                        self.state = OscState::InOsc;
                        self.payload.clear();
                        self.overflow = false;
                    } else if b != 0x1b {
                        self.state = OscState::Ground;
                    }
                }
                OscState::InOsc => {
                    if b == 0x07 {
                        self.finish(&mut out);
                    } else if b == 0x1b {
                        self.state = OscState::InOscEsc;
                    } else if self.payload.len() < OSC_PAYLOAD_CAP {
                        self.payload.push(b);
                    } else {
                        self.overflow = true;
                    }
                }
                OscState::InOscEsc => {
                    if b == b'\\' {
                        self.finish(&mut out);
                    } else {
                        // ESC 뒤 '\' 가 아니면 비정상 시퀀스 — 수집 포기
                        self.state = if b == 0x1b { OscState::Esc } else { OscState::Ground };
                        self.payload.clear();
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self, out: &mut Vec<String>) {
        self.state = OscState::Ground;
        if !self.overflow {
            out.push(String::from_utf8_lossy(&self.payload).into_owned());
        }
        self.payload.clear();
    }
}

/// 알림성 OSC 페이로드가 '허가 대기' 신호인지 분류.
/// OSC 9(`9;메시지`) / OSC 777(`777;notify;제목;본문`) 만 대상 — 그 외(창 제목 등)는 무시.
/// 미분류 메시지는 버린다 (오탐으로 배지가 잘못 켜지는 것보다 놓치는 쪽이 안전).
fn osc_waiting_signal(payload: &str) -> bool {
    if !(payload.starts_with("9;") || payload.starts_with("777;")) {
        return false;
    }
    let l = payload.to_lowercase();
    l.contains("approv") || l.contains("permission") || l.contains("허가")
}

/// OSC 133(셸 통합) 표식. 페이로드는 `133;A` · `133;B` · `133;C` · `133;D[;종료코드]` (뒤에 `;옵션` 이 붙을 수 있다)
#[derive(Debug, PartialEq, Eq)]
enum Osc133 {
    PromptStart,
    PromptEnd,
    CommandStart,
    CommandEnd(Option<i32>),
}

fn parse_osc133(payload: &str) -> Option<Osc133> {
    let mut parts = payload.strip_prefix("133;")?.split(';');
    match parts.next()? {
        "A" => Some(Osc133::PromptStart),
        "B" => Some(Osc133::PromptEnd),
        "C" => Some(Osc133::CommandStart),
        "D" => Some(Osc133::CommandEnd(parts.next().and_then(|c| c.trim().parse().ok()))),
        _ => None,
    }
}

/// 훅 없는 세션에서 명령이 끝났을 때의 즉시 판정 — DONE_MIN_MS 이상 돌았으면 완료, 아니면 유휴
fn status_after_command_end(cmd_ms: u128) -> Status {
    if cmd_ms >= DONE_MIN_MS {
        Status::Done
    } else {
        Status::Idle
    }
}

/// 상태 스레드의 한 세션 판정. 기존 decide_status 에 셸 통합(OSC 133)을 얹는다.
/// - 훅 없는 세션이 133;D 를 받으면 5초 정적을 기다리지 않고 즉시 판정한다 (돌려주는 값의 둘째 칸 = 그 명령의 소요 ms).
///   훅 세션은 기존대로 Stop 훅만 완료의 근거라 D 는 소비만 하고 버린다.
/// - 명령 실행 중(C~D)에는 기존 정적 휴리스틱을 그대로 쓴다 — 훅 없는 에이전트(Codex 등)의 턴 완료 감지가 여기에 의존한다.
fn next_status(m: &mut SessionMeta, quiet_ms: u128, busy_ms: u128, hook_fresh_done: bool) -> (Status, Option<u128>) {
    let cmd_end = m.cmd_end.take();
    match cmd_end {
        Some((code, ms)) if !m.hook_seen && !m.waiting => {
            m.at_prompt = true;
            m.exit_code = code;
            (status_after_command_end(ms), Some(ms))
        }
        // 프롬프트에서 입력을 기다리는 동안의 출력(프롬프트 재그리기·입력 에코)은 작업이 아니다 —
        // 방금 낸 판정이 곧바로 진행 중으로 뒤집히지 않게 한다 (다음 133;C 가 풀어 준다)
        _ if m.at_prompt && !m.hook_seen && !m.waiting && matches!(m.status, Status::Idle | Status::Done) => {
            (m.status, None)
        }
        _ => (decide_status(m.status, m.waiting, quiet_ms, busy_ms, m.hook_seen, hook_fresh_done), None),
    }
}

/// 입력 한 조각을 보낸 뒤 입력창에 글이 남는가. 붙여넣기는 글로, 그 밖의 ESC 시퀀스(방향키·포커스·마우스)는 무시,
/// Enter·Ctrl+C·Ctrl+U 는 비움으로 본다. 지우기(Backspace)는 다 지웠는지 알 수 없어 그대로 둔다
fn dirty_after(dirty: bool, data: &str) -> bool {
    if data.starts_with("\x1b[200~") {
        return true;
    }
    if data.starts_with('\x1b') {
        return dirty;
    }
    match data.rfind(['\r', '\x03', '\x15']) {
        Some(i) => data[i + 1..].chars().any(|c| !c.is_control()),
        None => dirty || data.chars().any(|c| !c.is_control()),
    }
}

impl PtyManager {
    pub fn new() -> Self {
        PtyManager {
            metas: Arc::new(Mutex::new(HashMap::new())),
            ios: Mutex::new(HashMap::new()),
            children: Mutex::new(HashMap::new()),
            chans: Mutex::new(HashMap::new()),
            events: broadcast::channel(EVENT_CAP).0,
            controls: Mutex::new(HashMap::new()),
            subagents: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 현재 세션별 서브 에이전트 스냅샷 (초기 부팅·리로드 시 조회용)
    pub fn list_subagents(&self) -> HashMap<String, Vec<crate::hooks::SubagentInfo>> {
        plock(&self.subagents).clone()
    }

    /// 원격 서버·푸시용 세션 이벤트 구독
    pub fn subscribe_events(&self) -> broadcast::Receiver<PtyEvent> {
        self.events.subscribe()
    }

    /// 상태 머신 폴링 스레드 (앱 시작 시 1회 기동).
    /// 출력 휴리스틱에 훅 상태 파일(claude)·OSC 신호(codex, 리더 스레드가 기록)를 병합한다.
    /// 우선순위: Waiting > Running(출력) > Done/Idle — waiting 중에도 스피너 출력이 나오므로.
    pub fn start_status_thread(&self, app: AppHandle) {
        let metas = Arc::clone(&self.metas);
        let subagents = Arc::clone(&self.subagents);
        let events = self.events.clone();
        std::thread::spawn(move || {
            let mut hook_mtime: Option<std::time::SystemTime> = None;
            let mut hook_states: std::collections::HashMap<String, crate::hooks::HookState> =
                std::collections::HashMap::new();
            let mut sub_sig: Option<u64> = None;
            let mut raw_subagents: HashMap<String, Vec<crate::hooks::SubagentInfo>> = HashMap::new();
            loop {
                std::thread::sleep(Duration::from_millis(500));
                // 훅 상태 파일 재로딩 — 디렉토리 mtime 이 그대로면 캐시 재사용
                if let Some(fresh) = crate::hooks::read_states(&mut hook_mtime) {
                    hook_states = fresh;
                }
                if let Some(fresh_subs) = crate::hooks::read_subagents(&mut sub_sig) {
                    raw_subagents = fresh_subs;
                }
                let mut changed: Vec<(String, Status, u128, Option<i32>)> = Vec::new();
                {
                    let mut map = plock(&metas);
                    let now = Instant::now();
                    for m in map.values_mut() {
                        if m.exited {
                            continue;
                        }
                        // 훅 신호 병합 — 상태 파일은 항상 '가장 최근 이벤트' 하나만 담으므로
                        // 완료 여부는 매 폴링마다 파일 내용에서 직접 읽는다(누적 상태를 두지 않는다).
                        // waiting 만 사용자 입력(waiting_cleared_ms)보다 낡으면 무시한다.
                        match hook_states.get(&m.id) {
                            Some(h) => {
                                m.hook_seen = true;
                                m.hook_done = h.state == "done";
                                if m.hook_done {
                                    m.hook_done_ts = h.ts;
                                }
                                if h.ts > m.waiting_cleared_ms {
                                    match h.state.as_str() {
                                        "waiting" => m.waiting = true,
                                        "busy" | "done" => {
                                            m.waiting = false;
                                            m.waiting_cleared_ms = h.ts;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            // 파일 없음 = 훅 미설치이거나 SessionEnd 로 정리됨 → 출력 휴리스틱으로
                            None => {
                                m.hook_seen = false;
                                m.hook_done = false;
                            }
                        }
                        let quiet_ms = now.duration_since(m.last_output).as_millis();
                        // 이미 소비한 Stop 신호로는 다시 완료가 되지 않는다 —
                        // 완료 후의 화면 재그리기가 같은 신호로 또 알림을 띄우는 것을 막는다.
                        let hook_fresh_done = m.hook_done && m.hook_done_ts > m.hook_done_used_ts;
                        let (new_status, cmd_ms) = next_status(
                            m,
                            quiet_ms,
                            now.duration_since(m.busy_since).as_millis(),
                            hook_fresh_done,
                        );
                        if new_status == Status::Done && hook_fresh_done {
                            m.hook_done_used_ts = m.hook_done_ts;
                        }
                        if new_status != m.status {
                            let busy_ms = match (new_status, cmd_ms) {
                                (Status::Done, Some(ms)) => ms,
                                (Status::Done, None) => now.duration_since(m.busy_since).as_millis(),
                                _ => 0,
                            };
                            m.status = new_status;
                            let code = if cmd_ms.is_some() && new_status == Status::Done { m.exit_code } else { None };
                            changed.push((m.id.clone(), m.status, busy_ms, code));
                        }
                    }
                }
                for (id, status, busy_ms, code) in changed {
                    emit_status(&app, &events, &id, status, busy_ms, code);
                }
                // 살아 있는 세션에 속한 서브 에이전트 스냅샷 — 변동이 있을 때만 화면에 브로드캐스트
                let filtered_subs: HashMap<String, Vec<crate::hooks::SubagentInfo>> = {
                    let map = plock(&metas);
                    raw_subagents
                        .iter()
                        .filter(|(sid, list)| !list.is_empty() && map.get(*sid).is_some_and(|m| !m.exited))
                        .map(|(sid, list)| (sid.clone(), list.clone()))
                        .collect()
                };
                let subs_changed = {
                    let mut guard = plock(&subagents);
                    if *guard != filtered_subs {
                        *guard = filtered_subs.clone();
                        true
                    } else {
                        false
                    }
                };
                if subs_changed {
                    let _ = app.emit("ta:subagents", &filtered_subs);
                }
                let waiting: Vec<String> = {
                    let map = plock(&metas);
                    let mut w: Vec<_> = map
                        .values()
                        .filter(|m| !m.exited && m.status == Status::Waiting)
                        .map(|m| (m.created_at_ms, m.id.clone()))
                        .collect();
                    w.sort();
                    w.into_iter().map(|(_, id)| id).collect()
                };
                crate::tray::set_waiting(&app, waiting);
            }
        });
    }

    /// `restore` 가 있으면 지난 실행의 세션 id·생성 시각을 그대로 이어받는다.
    /// 분할 배치(`ta-split-panes`)가 세션 id 로 저장돼 있어, id 를 보존해야 레이아웃까지 살아난다.
    pub fn create(
        &self,
        app: AppHandle,
        project_id: Option<String>,
        cwd: Option<String>,
        shell_override: &str,
        // true 면 Claude Code 를 클래식 렌더러로 (대화가 터미널 스크롤백에 남는다) — store::Settings 참고
        claude_classic_renderer: bool,
        title: Option<String>,
        restore: Option<(String, u64)>,
        // 재시작 복원 시 지난 화면(모드 리셋·구분선 포함) — 스크롤백 초기값
        seed: Option<crate::screens::Seed>,
        // true 면 zsh·bash 에 OSC 133 셸 통합을 주입 (스크립트가 없으면 조용히 주입 없이) — shell_integration.rs
        shell_integration: bool,
    ) -> Result<SessionInfo, String> {
        let (id, created_at_ms) = restore.unwrap_or_else(|| (crate::store::new_id(), now_ms()));
        let shell = resolve_shell(shell_override)?;
        let home = || std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_else(|_| ".".into());
        let mut cwd = cwd.unwrap_or_else(home);
        // cwd 가 사라졌으면(폴더 삭제·드라이브 미연결) 홈으로 폴백 — spawn 실패 방지
        if !std::path::Path::new(&cwd).is_dir() {
            cwd = home();
        }

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize { rows: 30, cols: 100, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| e.to_string())?;

        let mut cmd = crate::shell_integration::command(
            &shell.program,
            &shell.args,
            if shell_integration && !shell.msys_bash { crate::shell_integration::dir() } else { None },
            std::env::var("ZDOTDIR").ok().as_deref(),
        );
        if shell.msys_bash {
            // Git Bash 로그인 셸은 기본으로 홈으로 cd 한다 — 지정 cwd(프로젝트 폴더)를 유지시킨다
            cmd.env("CHERE_INVOKE", "1");
        }
        cmd.cwd(&cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // Claude Code 훅(자식 프로세스)이 자기 세션을 식별하는 열쇠 — hooks.rs 참고
        cmd.env("TA_SESSION_ID", &id);
        // 에이전트 조작이 켜져 있을 때만 TA_API·TA_TOKEN·PATH 가 들어간다 (꺼져 있으면 빈 목록)
        for (k, v) in crate::agent_api::env_for(&id) {
            cmd.env(k, v);
        }
        // 전체 화면(대체 버퍼) 모드는 스크롤백이 없어 PC 스크롤바·드래그 선택, 폰 스와이프가 모두 TUI 에
        // 의존한다. 클래식 렌더러는 대화를 터미널 스크롤백에 남겨 양쪽 다 네이티브로 스크롤된다.
        if claude_classic_renderer {
            cmd.env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1");
        }
        // GUI 앱은 LANG 을 상속받지 못해 셸이 C 로케일로 동작 → 한글 등 멀티바이트 입력이 깨짐
        if std::env::var("LANG").is_err() {
            cmd.env("LANG", "ko_KR.UTF-8");
            cmd.env("LC_ALL", "ko_KR.UTF-8");
        }

        crate::hooks::clear_state_file(&id);
        let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        let title = title.unwrap_or_else(|| {
            shell.program.rsplit(['/', '\\']).next().unwrap_or(&shell.program).to_string()
        });
        let now = Instant::now();
        let meta = SessionMeta {
            id: id.clone(),
            project_id,
            title,
            cwd,
            status: Status::Idle,
            last_output: now - Duration::from_secs(10), // 시작 직후 프롬프트 에코를 busy 로 오인하지 않게
            busy_since: now,
            exited: false,
            created_at_ms,
            waiting: false,
            waiting_cleared_ms: 0,
            input_dirty: false,
            hook_seen: false,
            hook_done: false,
            hook_done_ts: 0,
            hook_done_used_ts: 0,
            agent_cmd: None,
            cmd_started: None,
            cmd_end: None,
            at_prompt: false,
            exit_code: None,
        };
        let info = meta.info();

        let chan = Arc::new(match &seed {
            Some(s) if !s.text.is_empty() => SessionChan::seeded(&s.text, &s.sizes),
            _ => SessionChan::new(),
        });
        plock(&self.metas).insert(id.clone(), meta);
        plock(&self.ios).insert(
            id.clone(),
            Arc::new(SessionIo { writer: Mutex::new(writer), master: Mutex::new(pair.master) }),
        );
        plock(&self.children).insert(id.clone(), child);
        plock(&self.chans).insert(id.clone(), Arc::clone(&chan));
        // 스레드 기동 전에 알린다 — 즉시 종료하는 셸의 Exited 가 Created 보다 먼저 가지 않게
        let _ = self.events.send(PtyEvent::Created(info.clone()));

        // ── 리더 스레드: PTY 출력 → pending 버퍼 + 활동 시각 갱신 ──
        let metas = Arc::clone(&self.metas);
        let chan_r = Arc::clone(&chan);
        let sid = id.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut osc = OscScanner::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break, // EOF = 셸 종료
                    Ok(n) => {
                        // OSC 알림 감지 (codex approval-requested 등) — 어느 PTY 출력인지
                        // 여기서 원천적으로 알므로 세션 매칭이 필요 없다
                        let payloads = osc.feed(&buf[..n]);
                        let waiting_signal = payloads.iter().any(|p| osc_waiting_signal(p));
                        let marks: Vec<Osc133> = payloads.iter().filter_map(|p| parse_osc133(p)).collect();
                        {
                            let mut map = plock(&metas);
                            if let Some(m) = map.get_mut(&sid) {
                                let now = Instant::now();
                                // 작업 구간의 시작 시각. 진행 중(Running/Waiting)에는 갱신하지 않는다 —
                                // 중간 공백마다 리셋되면 완료 알림의 소요 시간이 마지막 버스트만 세게 된다.
                                if !matches!(m.status, Status::Running | Status::Waiting)
                                    && now.duration_since(m.last_output).as_millis() > BUSY_HOLD_MS
                                {
                                    m.busy_since = now; // idle → busy 진입 시각
                                }
                                m.last_output = now;
                                if waiting_signal {
                                    m.waiting = true;
                                }
                                for mark in &marks {
                                    match mark {
                                        Osc133::CommandStart => {
                                            m.cmd_started = Some(now);
                                            m.cmd_end = None;
                                            m.at_prompt = false;
                                            m.exit_code = None;
                                        }
                                        // 앞선 C 가 없는 D(빈 Enter 등)는 무시
                                        Osc133::CommandEnd(code) => {
                                            if let Some(t) = m.cmd_started.take() {
                                                m.cmd_end = Some((*code, now.duration_since(t).as_millis()));
                                            }
                                        }
                                        Osc133::PromptStart | Osc133::PromptEnd => {}
                                    }
                                }
                            }
                        }
                        let mut g = plock(&chan_r.inner);
                        // pending 이 가득이면 이미터가 비울 때까지 대기 → OS 파이프 백프레셔
                        while g.pending.len() >= PENDING_CAP && !g.closed {
                            g = chan_r.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        if g.closed {
                            break;
                        }
                        g.pending.extend_from_slice(&buf[..n]);
                        chan_r.cv.notify_all();
                    }
                }
            }
            // 셸 종료 표시 — 남은 출력 flush 와 exit 이벤트는 이미터가 처리
            {
                let mut map = plock(&metas);
                if let Some(m) = map.get_mut(&sid) {
                    m.exited = true;
                    m.status = Status::Exited;
                }
            }
            let mut g = plock(&chan_r.inner);
            g.closed = true;
            chan_r.cv.notify_all();
        });

        // ── 이미터 스레드: 코얼레싱 + flow control + 스크롤백 적재 → emit ──
        let chan_e = Arc::clone(&chan);
        let sid = id.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let mut carry: Vec<u8> = Vec::new(); // UTF-8 문자가 청크 경계에서 잘릴 때의 이월 버퍼
            loop {
                // 1) 데이터 도착 또는 종료 대기
                {
                    let mut g = plock(&chan_e.inner);
                    while g.pending.is_empty() && !g.closed {
                        g = chan_e.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    if g.pending.is_empty() && g.closed {
                        break;
                    }
                }
                // 2) 버스트 수집 코얼레싱 — 출력이 QUIET_MS 동안 잠잠해질 때까지 모아
                //    한 프레임으로 보낸다. TUI 재그리기(지우기+다시쓰기)가 emit 경계에서
                //    쪼개지면 반쯤 그려진 중간 상태가 화면에 비쳐 깜빡이기 때문.
                //    타이핑 에코(낱개 출력)는 첫 공백 판정에서 바로 나가 지연이 ~QUIET_MS 다.
                //    상한: 지연 COALESCE_MS, 수집량 EMIT_CHUNK/2 — 넘으면 스트리밍 전환
                let collect_start = Instant::now();
                loop {
                    let before = plock(&chan_e.inner).pending.len();
                    std::thread::sleep(Duration::from_millis(QUIET_MS));
                    let g = plock(&chan_e.inner);
                    if g.pending.len() == before
                        || g.closed
                        || g.pending.len() >= EMIT_CHUNK / 2
                        || collect_start.elapsed().as_millis() >= COALESCE_MS as u128
                    {
                        break;
                    }
                }
                // 3) flow control 확인 후 pending 인출
                let (raw, closed_now) = {
                    let mut g = plock(&chan_e.inner);
                    let wait_start = Instant::now();
                    while g.outstanding >= FLOW_HIGH && !g.closed {
                        let now = Instant::now();
                        // ack 가 오면 last_ack 가 바뀌므로 매 회 다시 계산
                        let deadline =
                            stall_deadline(wait_start, g.last_ack, chan_e.tap.receiver_count() > 0);
                        if now >= deadline {
                            g.outstanding = 0; // ack 유실(웹뷰 리로드/크래시) → 리셋 후 진행
                            break;
                        }
                        let (g2, _) = chan_e
                            .cv
                            .wait_timeout(g, deadline - now)
                            .unwrap_or_else(|e| e.into_inner());
                        g = g2;
                    }
                    (std::mem::take(&mut g.pending), g.closed)
                };
                chan_e.cv.notify_all(); // pending 비움 → 리더(백프레셔 대기) 재개
                if !raw.is_empty() {
                    carry.extend_from_slice(&raw);
                    let (text, rest) = carve_utf8(&carry);
                    carry = rest;
                    // EMIT_CHUNK 단위로 나눠 전송 (UTF-8 문자 경계 유지)
                    let mut remaining: &str = &text;
                    while !remaining.is_empty() {
                        let take = if remaining.len() <= EMIT_CHUNK {
                            remaining.len()
                        } else {
                            let mut i = EMIT_CHUNK;
                            while !remaining.is_char_boundary(i) {
                                i -= 1;
                            }
                            i
                        };
                        let (piece, rest) = remaining.split_at(take);
                        remaining = rest;
                        let off = chan_e.append_emitted(piece);
                        let _ = app.emit(
                            "ta:data",
                            serde_json::json!({
                                "sessionId": sid, "data": piece,
                                "off": off, "bytes": take
                            }),
                        );
                    }
                }
                if closed_now && plock(&chan_e.inner).pending.is_empty() {
                    break;
                }
            }
            // 종료 통지 — 남은 출력을 모두 flush 한 뒤에 보낸다
            emit_status(&app, &events, &sid, Status::Exited, 0, None);
            let _ = app.emit("ta:exit", serde_json::json!({ "sessionId": sid }));
            let _ = events.send(PtyEvent::Exited { id: sid.clone() });
        });

        Ok(info)
    }

    pub fn write(&self, id: &str, data: &str) {
        // 사용자 입력 = 허가 응답 가능성 — waiting 즉시 해제 (500ms 폴링을 기다리지 않음).
        // 낡은 훅 waiting 파일이 다시 켜지 않도록 해제 시각을 기록한다
        {
            let mut map = plock(&self.metas);
            if let Some(m) = map.get_mut(id) {
                m.waiting = false;
                m.waiting_cleared_ms = now_ms();
                m.input_dirty = dirty_after(m.input_dirty, data);
            }
        }
        // 맵 락은 조회 즉시 놓고 세션별 락으로 쓰기 — 한 세션의 블로킹 write 가
        // 다른 세션의 write/resize/close 를 막지 않는다
        let io = plock(&self.ios).get(id).cloned();
        if let Some(io) = io {
            let _ = plock(&io.writer).write_all(data.as_bytes());
        }
    }

    // ── PTY 크기·제어권 ──
    // 락 순서 고정: controls → ios(맵) → io.master → chans(맵) → chan.inner.
    // 크기 읽기·기록·적용·Control 이벤트 송신을 controls 락 안에서 끝내 상태와 이벤트 순서가 어긋나지 않게 한다.

    /// 데스크톱 resize. 원격이 제어권을 쥐고 있으면 PTY 에 적용하지 않고 희망 크기로만 기록한다
    pub fn resize(&self, id: &str, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        let mut controls = plock(&self.controls);
        if let Some(c) = controls.get_mut(id) {
            c.desktop = (cols, rows);
            return;
        }
        self.apply_size(id, cols, rows);
    }

    fn current_size(&self, id: &str) -> Option<(u16, u16)> {
        let chan = plock(&self.chans).get(id).cloned()?;
        let g = plock(&chan.inner);
        Some((g.cols, g.rows))
    }

    /// 호출부가 controls 락을 쥔 상태에서 부른다
    fn apply_size(&self, id: &str, cols: u16, rows: u16) {
        let io = plock(&self.ios).get(id).cloned();
        if let Some(io) = io {
            let _ = plock(&io.master).resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
        let chan = plock(&self.chans).get(id).cloned();
        if let Some(chan) = chan {
            let mut g = plock(&chan.inner);
            if g.cols == cols && g.rows == rows {
                return; // fit 재계산마다 같은 크기가 반복 호출된다 — 원격에 중복 통지하지 않는다
            }
            g.cols = cols;
            g.rows = rows;
            let mark = (g.total, cols, rows);
            match g.sizes.last_mut() {
                Some(last) if last.0 == mark.0 => *last = mark, // 그 사이 출력이 없었다
                _ => g.sizes.push(mark),
            }
        }
        let _ = self.events.send(PtyEvent::Resize { id: id.to_string(), cols, rows });
    }

    /// reap = 그 탭이 띄운 백그라운드 프로세스도 함께 끝낸다 (설정 killBackgroundOnClose)
    pub fn close(&self, id: &str, reap: bool) {
        // 맵 락은 remove 즉시 놓는다 (가드를 문장 스코프로 떨어뜨림) —
        // 락을 쥔 채 chan 통지·kill·파일 삭제를 하면 다른 세션의 생성/닫기가 그 뒤에서 대기한다
        let chan = plock(&self.chans).remove(id);
        if let Some(chan) = chan {
            let mut g = plock(&chan.inner);
            g.closed = true;
            chan.cv.notify_all();
        }
        // kill 은 세션 io 락과 무관하게 수행 — write 가 블록된 세션도 즉시 해제된다
        let child = plock(&self.children).remove(id);
        if let Some(mut child) = child {
            if reap {
                // ps 조회가 있어 UI 스레드를 막지 않게 별도 스레드에서 한다
                let sessions = vec![(id.to_string(), child.process_id())];
                std::thread::spawn(move || {
                    crate::orphans::reap_around(&sessions, Duration::from_secs(2), move || {
                        let _ = child.kill();
                    });
                });
            } else {
                let _ = child.kill();
            }
        }
        plock(&self.ios).remove(id);
        plock(&self.metas).remove(id);
        plock(&self.subagents).remove(id);
        // 보유 중이던 세션이 닫히면 원격·데스크톱 배너가 남지 않게 해제를 알린다
        if let Some(c) = plock(&self.controls).remove(id) {
            let (cols, rows) = c.desktop;
            let _ = self.events.send(PtyEvent::Control { id: id.to_string(), holder: None, device_name: None, cols, rows });
        }
        crate::hooks::remove_state(id); // SessionEnd 훅이 못 지운 경우의 보강 정리
        crate::screens::remove(id); // 닫은 탭의 화면 저장본
    }

    /// 화면 저장 대상 — 살아 있고 마지막 저장 이후 셸 출력이 늘어난 세션의 (id, 오프셋, 스크롤백 꼬리, 꼬리의 크기 이력).
    /// 시드만 있는 세션(복원 직후)은 건너뛴다 — 저장본을 시드로 덮어쓰면 구분선이 겹겹이 쌓인다.
    pub fn screen_tails(&self, saved: &HashMap<String, u64>) -> Vec<(String, u64, Vec<u8>, Vec<SizeMark>)> {
        let live: Vec<String> = plock(&self.metas).values().filter(|m| !m.exited).map(|m| m.id.clone()).collect();
        let mut out = Vec::new();
        for id in live {
            let Some(chan) = plock(&self.chans).get(&id).cloned() else { continue };
            let g = plock(&chan.inner);
            if g.total == g.seed_len || saved.get(&id) == Some(&g.total) {
                continue;
            }
            // 여유분을 더 떠 둔다 — tail_for_save 가 잘림 여부를 길이로 판단하고 문자·줄 경계를 맞춘다
            let start = g.scrollback.len().saturating_sub(crate::screens::TAIL_MAX + 4096);
            let tail = g.scrollback[start..].to_vec();
            let sizes = sizes_from(&g.sizes, g.total - tail.len() as u64);
            out.push((id, g.total, tail, sizes));
        }
        out
    }

    /// 웹뷰 복구용 스크롤백 스냅샷.
    /// off = 누적 emit 바이트 — 프론트는 off 이전의 큐잉된 이벤트를 중복으로 버린다.
    /// sizes = [[길이, cols, rows]] — data 를 앞에서부터 나눈 구간별 기록 당시 크기 (길이는 JS 문자열 단위 UTF-16).
    /// 새 웹뷰는 아직 아무것도 소비하지 않았으므로 outstanding 을 리셋한다.
    pub fn scrollback(&self, id: &str) -> serde_json::Value {
        let chan = plock(&self.chans).get(id).cloned();
        if let Some(chan) = chan {
            let mut g = plock(&chan.inner);
            g.outstanding = 0;
            chan.cv.notify_all();
            let marks = sizes_from(&g.sizes, g.total - g.scrollback.len() as u64);
            let mut text = String::with_capacity(g.scrollback.len());
            let mut sizes = Vec::with_capacity(marks.len());
            for (i, &(from, cols, rows)) in marks.iter().enumerate() {
                let to = marks.get(i + 1).map_or(g.scrollback.len(), |m| m.0 as usize);
                let part = String::from_utf8_lossy(&g.scrollback[from as usize..to]);
                sizes.push((part.encode_utf16().count(), cols, rows));
                text.push_str(&part);
            }
            serde_json::json!({ "data": text, "off": g.total, "seed": g.seed_len, "sizes": sizes })
        } else {
            serde_json::json!({ "data": "", "off": 0, "seed": 0 })
        }
    }

    /// 원격 구독 시작: 스크롤백 tail 스냅샷 + 이후 청크 수신기.
    /// scrollback() 과 달리 outstanding 을 건드리지 않는다 — 데스크톱 flow control 비간섭.
    pub fn remote_subscribe(&self, id: &str, tail_bytes: usize) -> Option<RemoteSub> {
        let chan = plock(&self.chans).get(id).cloned()?;
        let mut sub = chan.remote_sub(tail_bytes);
        sub.control_holder = self.control_of(id).map(|(d, _)| d);
        Some(sub)
    }

    /// 원격 제어권 가져오기 — 마지막 요청자 우선(다른 폰이 쥐고 있어도 빼앗는다).
    /// 데스크톱 희망 크기는 처음 빼앗길 때의 PTY 크기로 기록되고, 이후 데스크톱 resize 로 갱신된다
    pub fn take_control(
        &self,
        id: &str,
        device_id: &str,
        device_name: &str,
        conn_id: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        let mut map = plock(&self.controls);
        let cur = self.current_size(id).ok_or("no such session")?;
        let cols = cols.clamp(CONTROL_COLS.0, CONTROL_COLS.1);
        let rows = rows.clamp(CONTROL_ROWS.0, CONTROL_ROWS.1);
        let desktop = map.get(id).map(|c| c.desktop).unwrap_or(cur);
        map.insert(
            id.to_string(),
            Control { device_id: device_id.to_string(), device_name: device_name.to_string(), conn_id, desktop },
        );
        self.apply_size(id, cols, rows);
        let _ = self.events.send(PtyEvent::Control {
            id: id.to_string(),
            holder: Some(device_id.to_string()),
            device_name: Some(device_name.to_string()),
            cols,
            rows,
        });
        Ok(())
    }

    /// 제어권 반환 → 데스크톱 희망 크기로 복원. pred 가 참인 보유만 푼다
    fn release_where(&self, pred: impl Fn(&str, &Control) -> bool) {
        let mut map = plock(&self.controls);
        let ids: Vec<String> = map.iter().filter(|(k, c)| pred(k, c)).map(|(k, _)| k.clone()).collect();
        for id in ids {
            let Some(c) = map.remove(&id) else { continue };
            let (cols, rows) = c.desktop;
            self.apply_size(&id, cols, rows);
            let _ = self.events.send(PtyEvent::Control { id, holder: None, device_name: None, cols, rows });
        }
    }

    /// 데스크톱 되찾기 — 보유자와 무관하게 해제
    pub fn release_control(&self, id: &str) {
        self.release_where(|k, _| k == id);
    }

    /// 폰의 반환 요청 — 같은 기기면 어느 연결이 쥐었든 해제 (다른 기기가 빼앗았으면 무시)
    pub fn release_control_by_device(&self, id: &str, device_id: &str) {
        self.release_where(|k, c| k == id && c.device_id == device_id);
    }

    /// WS 연결 종료 — 그 연결이 쥔 보유 전부 반환
    pub fn release_conn(&self, conn_id: u64) {
        self.release_where(|_, c| c.conn_id == conn_id);
    }

    /// 기기 폐기·만료 — 그 기기의 보유 전부 반환
    pub fn release_device(&self, device_id: &str) {
        self.release_where(|_, c| c.device_id == device_id);
    }

    /// (보유 기기 id, 기기 이름)
    pub fn control_of(&self, id: &str) -> Option<(String, String)> {
        plock(&self.controls).get(id).map(|c| (c.device_id.clone(), c.device_name.clone()))
    }

    /// 프론트가 xterm 에 기록 완료한 바이트 수를 확인(ack) → flow control 재개
    pub fn ack_data(&self, id: &str, bytes: u64) {
        let chan = plock(&self.chans).get(id).cloned();
        if let Some(chan) = chan {
            let mut g = plock(&chan.inner);
            g.outstanding = g.outstanding.saturating_sub(bytes);
            g.last_ack = Instant::now();
            chan.cv.notify_all();
        }
    }

    /// 세션 제목 변경 (사이드바 인라인 편집)
    pub fn rename(&self, id: &str, title: &str) {
        let mut map = plock(&self.metas);
        if let Some(m) = map.get_mut(id) {
            m.title = title.to_string();
        }
    }

    /// 사용자가 해당 세션을 확인함 → '완료' 배지 해제
    pub fn ack(&self, app: &AppHandle, id: &str) {
        let mut map = plock(&self.metas);
        if let Some(m) = map.get_mut(id) {
            if m.status == Status::Done {
                m.status = Status::Idle;
                emit_status(app, &self.events, id, Status::Idle, 0, None);
            }
        }
    }

    /// PTY 전경 프로세스 그룹 (unix). 셸 pid 와 같으면 셸이 프롬프트에 있다
    fn fg_pgid(&self, id: &str) -> Option<i32> {
        #[cfg(unix)]
        {
            let io = plock(&self.ios).get(id).cloned()?;
            let pgid = plock(&io.master).process_group_leader();
            pgid
        }
        #[cfg(not(unix))]
        {
            let _ = id;
            None
        }
    }

    fn shell_pid(&self, id: &str) -> Option<u32> {
        plock(&self.children).get(id).and_then(|c| c.process_id())
    }

    /// 셸에서 낸 줄로 에이전트 실행 명령을 갱신한다 — 에이전트 줄이면 기억, 그 밖의 줄이면 지운다.
    /// (↑ 기록·별칭으로 다시 띄운 에이전트에 이전 실행의 권한 우회 플래그가 따라붙지 않게)
    /// 셸이 전경일 때만 받는다 — 에이전트 입력창에 친 프롬프트를 셸 명령으로 오인하지 않게.
    /// 전경 판정이 불가능한 Windows 는 호출부(resume::note_agent_command)가 거른다.
    pub fn note_agent_command(&self, id: &str, line: Option<&str>) {
        if let (Some(fg), Some(shell)) = (self.fg_pgid(id), self.shell_pid(id)) {
            if fg != shell as i32 {
                return;
            }
        }
        if let Some(m) = plock(&self.metas).get_mut(id) {
            m.agent_cmd = line.map(str::to_string);
        }
    }

    /// 업데이트 이어하기 판별 대상 — 살아 있는 세션 전부
    pub fn resume_targets(&self) -> Vec<crate::resume::ResumeTarget> {
        let base: Vec<(String, String, Option<String>, u64)> = plock(&self.metas)
            .values()
            .filter(|m| !m.exited)
            .map(|m| (m.id.clone(), m.cwd.clone(), m.agent_cmd.clone(), m.created_at_ms))
            .collect();
        base.into_iter().map(|b| self.target_of(b)).collect()
    }

    /// 살아 있는 세션 하나의 판별 스냅샷
    pub fn target(&self, id: &str) -> Option<crate::resume::ResumeTarget> {
        let base = plock(&self.metas)
            .get(id)
            .filter(|m| !m.exited)
            .map(|m| (m.id.clone(), m.cwd.clone(), m.agent_cmd.clone(), m.created_at_ms))?;
        Some(self.target_of(base))
    }

    fn target_of(&self, (id, cwd, agent_cmd, created_at_ms): (String, String, Option<String>, u64)) -> crate::resume::ResumeTarget {
        crate::resume::ResumeTarget {
            shell_pid: self.shell_pid(&id),
            fg_pgid: self.fg_pgid(&id),
            id,
            cwd,
            agent_cmd,
            created_at_ms,
        }
    }

    /// 실행·허가 대기 중인 탭 — 에이전트 탭인지는 resume::agent_busy 가 가린다
    pub fn busy_candidates(&self) -> Vec<crate::resume::BusyCandidate> {
        let base: Vec<(String, bool, (String, String, Option<String>, u64))> = {
            let map = plock(&self.metas);
            let mut v: Vec<&SessionMeta> = map
                .values()
                .filter(|m| !m.exited && matches!(m.status, Status::Running | Status::Waiting))
                .collect();
            v.sort_by_key(|m| m.created_at_ms);
            v.into_iter()
                .map(|m| (m.title.clone(), m.hook_seen, (m.id.clone(), m.cwd.clone(), m.agent_cmd.clone(), m.created_at_ms)))
                .collect()
        };
        base.into_iter()
            .map(|(title, hook_seen, t)| crate::resume::BusyCandidate { title, hook_seen, target: self.target_of(t) })
            .collect()
    }

    /// [(탭 id, 셸 pid)] — 앱 종료 시 백그라운드 정리 대상
    pub fn shell_pids(&self) -> Vec<(String, Option<u32>)> {
        let ids: Vec<String> = plock(&self.metas).values().filter(|m| !m.exited).map(|m| m.id.clone()).collect();
        ids.into_iter().map(|id| { let p = self.shell_pid(&id); (id, p) }).collect()
    }

    /// 훅 상태 파일이 살아 있는가 — 에이전트 조작 API 의 전경 에이전트 판별 근거 중 하나
    /// 입력창에 보내지 않은 글이 남아 있을 수 있는가
    pub fn input_dirty(&self, id: &str) -> bool {
        plock(&self.metas).get(id).is_some_and(|m| m.input_dirty)
    }

    /// 보냈지만 화면에 나타나지 않은(입력창이 받지 않은) 글을 '쓰던 글'로 세지 않는다
    pub fn clear_input_dirty(&self, id: &str) {
        if let Some(m) = plock(&self.metas).get_mut(id) {
            m.input_dirty = false;
        }
    }

    /// 누적 출력 위치와, `from` 뒤에 나온 출력 (지난 실행에서 복원한 화면은 뺀다)
    pub fn output_since(&self, id: &str, from: u64) -> (u64, Vec<u8>) {
        let Some(chan) = plock(&self.chans).get(id).cloned() else { return (0, Vec::new()) };
        let g = plock(&chan.inner);
        let n = (g.total.saturating_sub(from.max(g.seed_len)) as usize).min(g.scrollback.len());
        (g.total, g.scrollback[g.scrollback.len() - n..].to_vec())
    }

    pub fn hook_seen(&self, id: &str) -> bool {
        plock(&self.metas).get(id).is_some_and(|m| !m.exited && m.hook_seen)
    }

    /// 살아 있는 탭 id — 남은 프로세스 목록에서 '열린 탭 소속'을 가르는 기준
    pub fn live_ids(&self) -> std::collections::HashSet<String> {
        plock(&self.metas).values().filter(|m| !m.exited).map(|m| m.id.clone()).collect()
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        // HashMap 순회 순서는 무작위 → 생성 시각으로 정렬해 사이드바 순서를 안정화
        // 메타 락은 정보 복사 후 바로 놓는다 — 크기 조회(채널 락)와 겹쳐 잡지 않게
        let mut infos: Vec<SessionInfo> = {
            let map = plock(&self.metas);
            let mut metas: Vec<&SessionMeta> = map.values().collect();
            metas.sort_by_key(|m| m.created_at_ms);
            metas.into_iter().map(|m| m.info()).collect()
        };
        for i in &mut infos {
            if let Some((cols, rows)) = self.current_size(&i.id) {
                i.cols = cols;
                i.rows = rows;
            }
            if let Some((dev, name)) = self.control_of(&i.id) {
                i.control_holder = Some(dev);
                i.control_device_name = Some(name);
            }
        }
        infos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 상태 판정 (완료 알림의 근거) ──

    #[test]
    fn hook_session_stays_running_through_tool_gaps() {
        // Claude Code 훅 세션: Stop 신호가 없으면 출력이 끊겨도 완료가 아니다.
        // (작업 중인데 "작업 완료" 알림이 뜨던 원인)
        for quiet in [BUSY_HOLD_MS, 2_000, DONE_QUIET_MS, HOOK_STALE_MS - 1] {
            assert_eq!(
                decide_status(Status::Running, false, quiet, 60_000, true, false),
                Status::Running,
                "quiet={quiet}"
            );
        }
    }

    #[test]
    fn hook_session_done_only_on_stop_signal() {
        assert_eq!(
            decide_status(Status::Running, false, 900, 60_000, true, true),
            Status::Done
        );
        // 짧은 작업이어도 Stop 훅이 왔으면 완료 — 훅이 출력 휴리스틱보다 정확하다
        assert_eq!(
            decide_status(Status::Running, false, 900, 100, true, true),
            Status::Done
        );
    }

    #[test]
    fn hook_session_falls_back_to_idle_when_signal_missing() {
        // 인터럽트·훅 유실로 Stop 이 오지 않으면 Running 에 갇히지 않고 조용히 유휴로 —
        // 근거 없는 완료 알림은 보내지 않는다
        assert_eq!(
            decide_status(Status::Running, false, HOOK_STALE_MS, 60_000, true, false),
            Status::Idle
        );
    }

    #[test]
    fn plain_session_needs_long_quiet_before_done() {
        // 훅 없는 세션(codex·셸): TUI 가 1초 간격으로 경과 시간을 다시 그리는 구간을
        // 완료로 오판하지 않는다
        assert_eq!(
            decide_status(Status::Running, false, 1_200, 30_000, false, false),
            Status::Running
        );
        assert_eq!(
            decide_status(Status::Running, false, DONE_QUIET_MS, 30_000, false, false),
            Status::Done
        );
        // 짧은 출력(명령 에코 등)은 완료가 아니다
        assert_eq!(
            decide_status(Status::Running, false, DONE_QUIET_MS, DONE_MIN_MS - 1, false, false),
            Status::Idle
        );
    }

    #[test]
    fn waiting_and_recent_output_take_priority() {
        assert_eq!(
            decide_status(Status::Running, true, 60_000, 60_000, true, true),
            Status::Waiting
        );
        assert_eq!(
            decide_status(Status::Idle, false, 0, 0, false, false),
            Status::Running
        );
        // 완료 배지가 붙은 세션은 조용한 동안 그대로 — 재판정으로 다시 완료가 되지 않는다
        assert_eq!(
            decide_status(Status::Done, false, 60_000, 60_000, true, true),
            Status::Done
        );
    }

    // ── 셸 통합 (OSC 133) ──

    #[test]
    fn osc133_payloads_parse() {
        assert_eq!(parse_osc133("133;A"), Some(Osc133::PromptStart));
        assert_eq!(parse_osc133("133;B"), Some(Osc133::PromptEnd));
        assert_eq!(parse_osc133("133;C"), Some(Osc133::CommandStart));
        assert_eq!(parse_osc133("133;D"), Some(Osc133::CommandEnd(None)));
        assert_eq!(parse_osc133("133;D;0"), Some(Osc133::CommandEnd(Some(0))));
        assert_eq!(parse_osc133("133;D;127"), Some(Osc133::CommandEnd(Some(127))));
        assert_eq!(parse_osc133("133;D;130;aid=1"), Some(Osc133::CommandEnd(Some(130))));
        assert_eq!(parse_osc133("133;C;cmdline=ls"), Some(Osc133::CommandStart));
        assert_eq!(parse_osc133("133;D;x"), Some(Osc133::CommandEnd(None)), "숫자가 아니면 종료 코드 없음");
        for no in ["133", "133;", "133;Z", "1337;File=x", "9;hello", "0;title", "133A", ""] {
            assert_eq!(parse_osc133(no), None, "{no:?}");
        }
    }

    #[test]
    fn osc133_survives_scanner_chunk_split() {
        let mut sc = OscScanner::new();
        assert!(sc.feed(b"out\x1b]133;D;").is_empty());
        let got = sc.feed(b"2\x07\x1b]133;A\x1b\\$ ");
        assert_eq!(got, vec!["133;D;2".to_string(), "133;A".to_string()]);
        assert_eq!(parse_osc133(&got[0]), Some(Osc133::CommandEnd(Some(2))));
    }

    #[test]
    fn 쓰던_글이_남았는지_추적한다() {
        assert!(dirty_after(false, "a"));
        assert!(dirty_after(true, "\x7f"));
        assert!(!dirty_after(true, "\r"));
        assert!(!dirty_after(true, "\x03"));
        assert!(!dirty_after(false, "\x1b[A"));
        assert!(!dirty_after(false, "\x1b[I"));
        assert!(dirty_after(false, "\x1b[200~줄1\r줄2\x1b[201~"));
        assert!(!dirty_after(false, "ls\r"));
    }

    fn meta_for_status() -> SessionMeta {
        let now = Instant::now();
        SessionMeta {
            id: "s".into(),
            project_id: None,
            title: "S".into(),
            cwd: "/".into(),
            status: Status::Running,
            last_output: now,
            busy_since: now,
            exited: false,
            created_at_ms: 0,
            waiting: false,
            waiting_cleared_ms: 0,
            input_dirty: false,
            hook_seen: false,
            hook_done: false,
            hook_done_ts: 0,
            hook_done_used_ts: 0,
            agent_cmd: None,
            cmd_started: None,
            cmd_end: None,
            at_prompt: false,
            exit_code: None,
        }
    }

    #[test]
    fn command_end_without_hook_decides_immediately() {
        // 긴 명령: 5초 정적을 기다리지 않고 바로 완료 + 종료 코드
        let mut m = meta_for_status();
        m.cmd_end = Some((Some(1), DONE_MIN_MS));
        assert_eq!(next_status(&mut m, 0, 4000, false), (Status::Done, Some(DONE_MIN_MS)));
        assert_eq!((m.exit_code, m.at_prompt), (Some(1), true));
        // 짧은 명령: 유휴
        let mut m = meta_for_status();
        m.cmd_end = Some((Some(0), DONE_MIN_MS - 1));
        assert_eq!(next_status(&mut m, 0, 100, false).0, Status::Idle);
        // 출력 없이 오래 돈 명령도 (Idle 에서) 완료로
        let mut m = meta_for_status();
        m.status = Status::Idle;
        m.cmd_end = Some((Some(0), 10_000));
        assert_eq!(next_status(&mut m, 60_000, 0, false).0, Status::Done);
    }

    #[test]
    fn command_end_is_ignored_for_hook_sessions() {
        let mut m = meta_for_status();
        m.hook_seen = true;
        m.cmd_end = Some((Some(0), 60_000));
        // 기존 훅 규칙 그대로: Stop 신호 없이 출력이 막 있었으면 Running 유지
        assert_eq!(next_status(&mut m, 100, 60_000, false), (Status::Running, None));
        assert!(m.cmd_end.is_none(), "소비는 한다");
        assert!(!m.at_prompt);
        // 훅 세션의 완료는 Stop 훅 신호로만
        let mut m = meta_for_status();
        m.hook_seen = true;
        assert_eq!(next_status(&mut m, 1000, 60_000, true).0, Status::Done);
    }

    #[test]
    fn at_prompt_output_does_not_flip_status_back_to_running() {
        let mut m = meta_for_status();
        m.cmd_end = Some((Some(0), 5000));
        assert_eq!(next_status(&mut m, 0, 5000, false).0, Status::Done);
        m.status = Status::Done;
        // 프롬프트 재그리기 직후(quiet 짧음): 기존 규칙이면 Running 으로 뒤집혔을 구간
        assert_eq!(decide_status(Status::Done, false, 100, 5000, false, false), Status::Running);
        assert_eq!(next_status(&mut m, 100, 5000, false), (Status::Done, None));
        // 허가 대기는 그대로 우선
        m.waiting = true;
        assert_eq!(next_status(&mut m, 100, 5000, false).0, Status::Waiting);
        m.waiting = false;
        // 다음 명령이 시작되면(C) 기존 휴리스틱으로 복귀
        m.at_prompt = false;
        assert_eq!(next_status(&mut m, 100, 0, false).0, Status::Running);
    }

    #[test]
    fn running_command_keeps_static_heuristic() {
        // C~D 사이(at_prompt=false, cmd_end 없음)에는 기존 판정 그대로
        for (cur, quiet, busy, hook) in [
            (Status::Running, 100u128, 10_000u128, false),
            (Status::Running, 4000, 10_000, false),
            (Status::Running, 5000, 10_000, false),
            (Status::Running, 5000, 1000, false),
            (Status::Idle, 5000, 0, false),
        ] {
            let mut m = meta_for_status();
            m.status = cur;
            m.cmd_started = Some(Instant::now());
            assert_eq!(next_status(&mut m, quiet, busy, false).0, decide_status(cur, false, quiet, busy, hook, false));
        }
    }

    #[test]
    fn session_info_reports_exit_code_only_when_done() {
        let mut m = meta_for_status();
        m.exit_code = Some(2);
        m.status = Status::Done;
        assert_eq!(m.info().exit_code, Some(2));
        let v = serde_json::to_value(m.info()).unwrap();
        assert_eq!(v["exitCode"], 2);
        m.status = Status::Idle;
        assert_eq!(m.info().exit_code, None);
    }

    // ── 화면 복원 seed ──

    #[test]
    fn seeded_chan_orders_seed_before_output_with_consistent_offsets() {
        let seed = "old screen\r\n";
        let chan = SessionChan::seeded(seed, &[]);
        {
            let g = plock(&chan.inner);
            assert_eq!((g.total, g.seed_len, g.outstanding), (seed.len() as u64, seed.len() as u64, 0));
            assert!(!g.paste_mode.on, "seed 는 PasteModeTracker 에 들어가지 않는다");
        }
        let mut sub = chan.remote_sub(1 << 20);
        assert_eq!((sub.data.as_str(), sub.off), (seed, seed.len() as u64));
        // 이후 출력은 seed 끝 오프셋에서 이어진다 (중복 제거 규칙 `off >= snap.off`)
        let off = chan.append_emitted("$ ");
        assert_eq!(off, seed.len() as u64);
        let c = sub.rx.try_recv().unwrap();
        assert_eq!((c.off, c.data.as_str()), (seed.len() as u64, "$ "));
        // 웹뷰 스냅샷(getScrollback)도 같은 순서·오프셋이고, seed 길이를 알려 준다
        let m = PtyManager::new();
        plock(&m.chans).insert("s".into(), Arc::new(chan));
        let snap = m.scrollback("s");
        assert_eq!(snap["data"], "old screen\r\n$ ");
        assert_eq!((snap["off"].as_u64(), snap["seed"].as_u64()), (Some(14), Some(seed.len() as u64)));
    }

    #[test]
    fn snapshot_and_tail_carry_size_history() {
        let m = manager_with_session("s");
        let mut meta = meta_for_status();
        meta.id = "s".into();
        plock(&m.metas).insert("s".into(), meta);
        plock(&m.chans).insert("s".into(), Arc::new(SessionChan::seeded("한글\r\n", &[(0, 66, 45)])));
        m.resize("s", 90, 40); // 출력 전 크기 변경은 셸 시작 크기를 대체한다
        assert!(m.screen_tails(&HashMap::new()).is_empty(), "크기 변경만으로는 저장하지 않는다");
        let chan = plock(&m.chans).get("s").cloned().unwrap();
        chan.append_emitted("가나");
        m.resize("s", 50, 40);
        chan.append_emitted("end");
        assert_eq!(m.scrollback("s")["sizes"], serde_json::json!([[4, 66, 45], [2, 90, 40], [3, 50, 40]]));
        assert_eq!(m.screen_tails(&HashMap::new())[0].3, [(0, 66, 45), (8, 90, 40), (14, 50, 40)]);
        // 앞부분이 잘려도 남은 첫 구간의 크기를 안다
        let big = "x".repeat(SCROLLBACK_CAP + SCROLLBACK_SLACK);
        chan.append_emitted(&big);
        assert_eq!(m.scrollback("s")["sizes"], serde_json::json!([[SCROLLBACK_CAP, 50, 40]]));
    }

    #[test]
    fn seed_containing_bracketed_paste_does_not_leak_into_tracker() {
        let chan = SessionChan::seeded("\x1b[?2004h prompt", &[]);
        assert!(!chan.remote_sub(0).bracketed_paste);
        chan.append_emitted("\x1b[?2004h");
        assert!(chan.remote_sub(0).bracketed_paste);
    }

    #[test]
    fn screen_tails_skip_seed_only_and_unchanged_sessions() {
        let m = manager_with_session("s");
        let now = Instant::now();
        let mut meta = meta_for_status();
        meta.id = "s".into();
        meta.last_output = now;
        plock(&m.metas).insert("s".into(), meta);
        // chan 을 시드 채널로 교체
        plock(&m.chans).insert("s".into(), Arc::new(SessionChan::seeded("seed\r\n", &[(0, 66, 45)])));
        assert!(m.screen_tails(&HashMap::new()).is_empty(), "시드뿐이면 저장하지 않는다");
        let chan = plock(&m.chans).get("s").cloned().unwrap();
        chan.append_emitted("new\r\n");
        let tails = m.screen_tails(&HashMap::new());
        assert_eq!(tails.len(), 1);
        assert_eq!(tails[0].1, 11);
        assert!(String::from_utf8_lossy(&tails[0].2).ends_with("new\r\n"));
        let saved: HashMap<String, u64> = [("s".to_string(), 11)].into();
        assert!(m.screen_tails(&saved).is_empty(), "마지막 저장 이후 출력이 없으면 건너뛴다");
    }

    // ── 원격 tap ──

    #[test]
    fn remote_tap_continues_from_snapshot_without_duplicates() {
        let chan = SessionChan::new();
        assert_eq!(chan.append_emitted("hello "), 0); // 구독자 없음 — tap 송신 생략
        let mut sub = chan.remote_sub(1024);
        assert_eq!(sub.data, "hello ");
        assert_eq!(sub.off, 6);
        assert_eq!((sub.cols, sub.rows), (100, 30));
        chan.append_emitted("world");
        chan.append_emitted("!");
        let a = sub.rx.try_recv().unwrap();
        let b = sub.rx.try_recv().unwrap();
        // 스냅샷 끝(off) 에서 정확히 이어진다 — 클라이언트 규칙 `off >= snap.off` 로 모두 유지
        assert_eq!((a.off, a.data.as_str()), (6, "world"));
        assert_eq!((b.off, b.data.as_str()), (11, "!"));
        assert!(a.off >= sub.off && b.off == a.off + a.data.len() as u64);
        assert!(sub.rx.try_recv().is_err());
    }

    #[test]
    fn remote_subscribe_does_not_touch_desktop_flow_control() {
        let chan = SessionChan::new();
        chan.append_emitted("abc");
        let _sub = chan.remote_sub(10);
        assert_eq!(plock(&chan.inner).outstanding, 3);
    }

    #[test]
    fn remote_tap_lag_reports_to_that_subscriber_only() {
        let chan = SessionChan::new();
        let mut slow = chan.remote_sub(0);
        for _ in 0..TAP_CAP + 10 {
            chan.append_emitted("x");
        }
        assert!(matches!(slow.rx.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))));
        // 재구독 스냅샷은 그동안의 출력을 담고 off 가 누적값과 일치한다
        let fresh = chan.remote_sub(1 << 20);
        assert_eq!(fresh.off, (TAP_CAP + 10) as u64);
        assert_eq!(fresh.data.len(), TAP_CAP + 10);
    }

    #[test]
    fn paste_mode_tracks_last_state_across_chunk_split() {
        let chan = SessionChan::new();
        assert!(!chan.remote_sub(0).bracketed_paste);
        // 시퀀스가 두 emit 청크에 걸쳐 있어도 잡는다
        chan.append_emitted("prompt \x1b[?20");
        chan.append_emitted("04h$ ");
        assert!(chan.remote_sub(0).bracketed_paste);
        // 한 청크 안에 켜짐·꺼짐이 모두 있으면 마지막 것이 이긴다
        chan.append_emitted("\x1b[?2004l run \x1b[?2004h");
        assert!(chan.remote_sub(0).bracketed_paste);
        chan.append_emitted("가\x1b[?2004");
        chan.append_emitted("l나");
        assert!(!chan.remote_sub(0).bracketed_paste);
        // 무관한 출력은 상태를 바꾸지 않는다
        chan.append_emitted("\x1b[?1049h plain");
        assert!(!chan.remote_sub(0).bracketed_paste);
    }

    // ── 원격 제어권 ──

    fn manager_with_session(id: &str) -> PtyManager {
        let m = PtyManager::new();
        plock(&m.chans).insert(id.into(), Arc::new(SessionChan::new())); // PTY 없이 크기 기록만 검증
        m
    }

    fn controls_seen(rx: &mut broadcast::Receiver<PtyEvent>) -> Vec<(Option<String>, u16, u16)> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let PtyEvent::Control { holder, cols, rows, .. } = ev {
                out.push((holder, cols, rows));
            }
        }
        out
    }

    #[test]
    fn control_suppresses_desktop_resize_and_restores_on_release() {
        let m = manager_with_session("s");
        let mut rx = m.subscribe_events();
        m.resize("s", 120, 40);
        m.take_control("s", "phone", "폰", 1, 50, 25).unwrap();
        assert_eq!(m.current_size("s"), Some((50, 25)));
        assert_eq!(m.remote_subscribe("s", 0).unwrap().control_holder.as_deref(), Some("phone"));
        // 보유 중 데스크톱 resize 는 희망 크기로만 기록
        m.resize("s", 130, 45);
        assert_eq!(m.current_size("s"), Some((50, 25)));
        m.release_control("s");
        assert_eq!(m.current_size("s"), Some((130, 45)));
        assert!(m.control_of("s").is_none());
        assert_eq!(
            controls_seen(&mut rx),
            vec![(Some("phone".into()), 50, 25), (None, 130, 45)]
        );
        // 반환 후엔 데스크톱 resize 가 다시 바로 적용된다
        m.resize("s", 90, 30);
        assert_eq!(m.current_size("s"), Some((90, 30)));
    }

    #[test]
    fn control_last_requester_wins_and_conn_release_is_scoped() {
        let m = manager_with_session("s");
        m.resize("s", 120, 40);
        m.take_control("s", "a", "A", 1, 60, 20).unwrap();
        m.take_control("s", "b", "B", 2, 70, 22).unwrap(); // 빼앗기 — 데스크톱 희망 크기는 유지
        assert_eq!(m.control_of("s").map(|c| c.0), Some("b".into()));
        m.release_conn(1); // 빼앗긴 연결의 종료는 새 보유자에 영향 없음
        m.release_control_by_device("s", "a"); // 다른 기기의 반환 요청도 무시
        assert_eq!(m.current_size("s"), Some((70, 22)));
        m.release_device("b");
        assert_eq!(m.current_size("s"), Some((120, 40)));
        // 범위 밖 크기는 클램프, 없는 세션은 거절
        m.take_control("s", "a", "A", 3, 1, 1000).unwrap();
        assert_eq!(m.current_size("s"), Some((CONTROL_COLS.0, CONTROL_ROWS.1)));
        assert!(m.take_control("nope", "a", "A", 3, 80, 24).is_err());
        assert_eq!(m.list().len(), 0); // metas 없이 chans 만 넣은 테스트 세션
    }

    #[test]
    fn list_reports_size_and_control_state() {
        let m = manager_with_session("s");
        let now = Instant::now();
        plock(&m.metas).insert(
            "s".into(),
            SessionMeta {
                id: "s".into(),
                project_id: None,
                title: "S1".into(),
                cwd: "/".into(),
                status: Status::Idle,
                last_output: now,
                busy_since: now,
                exited: false,
                created_at_ms: 1,
                waiting: false,
                waiting_cleared_ms: 0,
                input_dirty: false,
                hook_seen: false,
                hook_done: false,
                hook_done_ts: 0,
                hook_done_used_ts: 0,
                agent_cmd: None,
                cmd_started: None,
                cmd_end: None,
                at_prompt: false,
                exit_code: None,
            },
        );
        // 에이전트 실행 줄은 기억하고, 다른 줄(↑ 재실행 등 추적 불가 포함)이 오면 지운다
        m.note_agent_command("s", Some("claude --dangerously-skip-permissions"));
        assert_eq!(m.resume_targets()[0].agent_cmd.as_deref(), Some("claude --dangerously-skip-permissions"));
        m.note_agent_command("s", None);
        assert!(m.resume_targets()[0].agent_cmd.is_none());
        m.resize("s", 120, 40);
        let i = &m.list()[0];
        assert_eq!((i.cols, i.rows, i.control_holder.is_none(), i.control_device_name.is_none()), (120, 40, true, true));
        m.take_control("s", "phone", "폰", 1, 60, 20).unwrap();
        let v = serde_json::to_value(&m.list()[0]).unwrap();
        assert_eq!(v["controlHolder"], "phone");
        assert_eq!(v["controlDeviceName"], "폰");
        assert_eq!((v["cols"].as_u64(), v["rows"].as_u64()), (Some(60), Some(20)));
    }

    #[test]
    fn release_by_same_device_from_another_connection() {
        let m = manager_with_session("s");
        m.resize("s", 120, 40);
        m.take_control("s", "a", "A", 1, 60, 20).unwrap();
        m.release_control_by_device("s", "a"); // 연결 2(같은 기기)에서 반환
        assert!(m.control_of("s").is_none());
        assert_eq!(m.current_size("s"), Some((120, 40)));
    }

    #[test]
    fn close_while_controlled_announces_release() {
        let m = manager_with_session("s");
        m.take_control("s", "a", "A", 1, 60, 20).unwrap();
        let mut rx = m.subscribe_events();
        m.close("s", false);
        assert!(m.control_of("s").is_none());
        assert_eq!(controls_seen(&mut rx), vec![(None, 100, 30)]);
    }

    #[test]
    fn concurrent_control_changes_keep_events_consistent_with_state() {
        // 가져오기·반환·데스크톱 resize 가 동시에 일어나도 마지막 Control 이벤트가 최종 상태와 같아야 한다
        let m = Arc::new(manager_with_session("s"));
        let mut rx = m.subscribe_events();
        let mut handles = Vec::new();
        for t in 0..4u16 {
            let m = Arc::clone(&m);
            handles.push(std::thread::spawn(move || {
                for i in 0..200u16 {
                    match (t + i) % 3 {
                        0 => {
                            let _ = m.take_control("s", &format!("d{t}"), "x", t as u64, 40 + t, 10 + (i % 50));
                        }
                        1 => m.release_control("s"),
                        _ => m.resize("s", 80 + (i % 40), 24 + t),
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let mut last = None;
        loop {
            match rx.try_recv() {
                Ok(PtyEvent::Control { holder, cols, rows, .. }) => last = Some((holder, cols, rows)),
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => continue, // 버퍼 끝의 최신 이벤트까지 읽는다
                Err(_) => break,
            }
        }
        let (holder, cols, rows) = last.expect("Control 이벤트 없음");
        assert_eq!(holder, m.control_of("s").map(|c| c.0));
        if holder.is_some() {
            // 보유 중이면 PTY 크기는 마지막 가져오기 크기 그대로 (그 뒤 데스크톱 resize 는 희망 크기로만)
            assert_eq!(m.current_size("s"), Some((cols, rows)));
        }
    }

    #[test]
    fn stall_deadline_unchanged_without_remote() {
        let t0 = Instant::now();
        let cap = t0 + Duration::from_millis(FLOW_STALL_MS);
        // 원격 구독자 없음: 기존 규칙(대기 시작 + 3초) 그대로
        assert_eq!(stall_deadline(t0, t0 + Duration::from_millis(2500), false), cap);
        // 원격 구독 중: ack 가 멈춰 있으면 1초 후 재개
        assert_eq!(
            stall_deadline(t0, t0 - Duration::from_secs(60), true),
            t0 + Duration::from_millis(REMOTE_STALL_MS)
        );
        // ack 가 계속 오면 연장되지만 3초 상한은 넘지 않는다
        assert_eq!(
            stall_deadline(t0, t0 + Duration::from_millis(1500), true),
            t0 + Duration::from_millis(1500 + REMOTE_STALL_MS)
        );
        assert_eq!(stall_deadline(t0, t0 + Duration::from_millis(2900), true), cap);
    }

    #[test]
    fn tail_text_cuts_on_char_boundary() {
        let s = "가나다"; // 각 3바이트
        assert_eq!(tail_text(s.as_bytes(), 4), "다");
        assert_eq!(tail_text(s.as_bytes(), 6), "나다");
        assert_eq!(tail_text(b"abc", 10), "abc");
    }

    #[test]
    fn osc_scanner_handles_chunk_split() {
        // 시퀀스가 read 청크 경계에서 잘려도 이어서 조립돼야 한다
        let mut s = OscScanner::new();
        assert!(s.feed(b"hello \x1b]9;approval requ").is_empty());
        let out = s.feed(b"ested\x07 world");
        assert_eq!(out, vec!["9;approval requested".to_string()]);
        assert!(osc_waiting_signal(&out[0]));
    }

    #[test]
    fn osc_scanner_st_terminator_and_title_noise() {
        let mut s = OscScanner::new();
        let out = s.feed(b"\x1b]777;notify;Codex;approval requested\x1b\\\x1b]0;window title\x07");
        assert_eq!(out.len(), 2);
        assert!(osc_waiting_signal(&out[0]));
        assert!(!osc_waiting_signal(&out[1])); // 창 제목(OSC 0)은 알림이 아님
    }

    #[test]
    fn osc_scanner_drops_oversized_payload() {
        // OSC 52(클립보드) 같은 대형 페이로드는 수집 포기 — 이후 시퀀스는 정상 처리
        let mut s = OscScanner::new();
        let mut big = b"\x1b]52;c;".to_vec();
        big.extend(std::iter::repeat(b'A').take(OSC_PAYLOAD_CAP * 2));
        big.extend(b"\x07\x1b]9;permission needed\x07");
        let out = s.feed(&big);
        assert_eq!(out, vec!["9;permission needed".to_string()]);
    }
}
