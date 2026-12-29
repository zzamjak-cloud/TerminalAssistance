// 프로젝트·프리셋·설정을 앱 설정 디렉토리의 ta-config.json 에 영속화하는 저장소
use crate::i18n::trf;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// 타임스탬프+시퀀스 기반 고유 id (외부 크레이트 없이)
pub fn new_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let n = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{:x}{:x}", ts, n)
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub color: String,
    /// git 워크트리로 만들어진 프로젝트면 부모(원본 저장소) 프로젝트 id.
    /// None 이면 일반 최상위 프로젝트 — 기존 설정 파일과의 호환을 위해 default 를 둔다.
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// 워크트리가 체크아웃한 브랜치 이름 (parent_id 와 짝을 이룬다)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Preset {
    pub id: String,
    pub label: String,
    pub command: String,
    /// None 이면 전역 프리셋, Some(id) 면 해당 프로젝트 전용
    #[serde(rename = "projectId")]
    pub project_id: Option<String>,
    /// 드롭다운 항목 배경색 (None 이면 기본 스타일)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LaunchRecipe {
    pub id: String,
    pub label: String,
    /// 각 줄/항목마다 새 세션을 만들고 해당 명령을 즉시 실행한다
    pub commands: Vec<String>,
    /// None 이면 전역 레시피, Some(id) 면 해당 프로젝트 전용
    #[serde(rename = "projectId")]
    pub project_id: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    #[serde(rename = "fontSize", default = "default_font_size")]
    pub font_size: u32,
    /// 터미널 글꼴 이름 (빈 값이면 기본 글꼴 체인 사용)
    #[serde(rename = "fontFamily", default)]
    pub font_family: String,
    /// 빈 값이면 OS 기본 셸
    #[serde(default)]
    pub shell: String,
    /// 비활성 세션 작업 완료 시 데스크톱 알림
    #[serde(rename = "notifyOnDone", default = "default_true")]
    pub notify_on_done: bool,
    /// 비활성 세션이 실행 허가를 기다릴 때 데스크톱 알림
    #[serde(rename = "notifyOnWaiting", default = "default_true")]
    pub notify_on_waiting: bool,
    /// 하단 프롬프트 입력창 표시 여부 (기본 표시)
    #[serde(rename = "showPromptInput", default = "default_true")]
    pub show_prompt_input: bool,
    /// 터미널 줄 간격 배수 (1.0 = xterm 기본)
    #[serde(rename = "lineHeight", default = "default_line_height")]
    pub line_height: f32,
    /// 터미널 자간(px). 좁은 폭의 한글·기호 판독을 돕는다
    #[serde(rename = "letterSpacing", default)]
    pub letter_spacing: f32,
    /// 배경 대비 최소 명암비 — dim/회색 출력이 배경에 묻히는 것을 자동 보정 (1.0 = 끔)
    #[serde(rename = "minContrast", default = "default_min_contrast")]
    pub min_contrast: f32,
    /// Claude Code 를 클래식 렌더러로 실행 (CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1).
    /// 대화가 터미널 자체 스크롤백에 남아 PC·폰 모두 네이티브로 매끄럽게 스크롤되고 드래그 선택도 된다.
    /// 끄면 Claude Code 기본(전체 화면 모드) — 깜빡임 없는 그리기·마우스 클릭 기능 대신 스크롤백이 없다.
    #[serde(rename = "claudeClassicRenderer", default = "default_true")]
    pub claude_classic_renderer: bool,
    /// 탭·앱을 닫을 때 그 세션이 띄운 백그라운드 프로세스(서버 등)도 함께 끝낸다 — 남아서 자원을 쓰지 않게
    #[serde(rename = "killBackgroundOnClose", default = "default_true")]
    pub kill_background_on_close: bool,
    /// 창을 닫으면 앱을 끝내지 않고 메뉴 막대·알림 영역 아이콘으로 숨긴다 — 세션·폰 원격·알림은 계속 동작
    #[serde(rename = "keepRunningOnClose", default = "default_true")]
    pub keep_running_on_close: bool,
    /// '창을 닫아도 계속 실행' 안내를 이미 보였는가 (처음 숨길 때 한 번만)
    #[serde(rename = "closeHintShown", default)]
    pub close_hint_shown: bool,
    /// 에이전트 응답 완료 시 Claude 컨텍스트가 이 값(K 토큰) 이상이면 경고 배너 (0 = 끔)
    #[serde(rename = "contextWarnClaudeK", default = "default_context_warn_claude_k")]
    pub context_warn_claude_k: u32,
    /// Codex 컨텍스트가 창 대비 이 비율(%) 이상이면 경고 배너 (0 = 끔)
    #[serde(rename = "contextWarnCodexPct", default = "default_context_warn_codex_pct")]
    pub context_warn_codex_pct: u32,
    /// 탭 안의 에이전트가 로컬 API(`ta` CLI·MCP)로 탭을 만들고 지시하도록 허용 — 켠 뒤 새로 연 탭부터 적용
    #[serde(rename = "agentControl", default)]
    pub agent_control: bool,
    /// 재시작 후 세션의 지난 화면 내용을 복원 — 끄면 저장하지 않는다 (켜면 세션당 최근 출력 256KB 가 이 컴퓨터 디스크에 저장된다)
    #[serde(rename = "restoreScreen", default = "default_true")]
    pub restore_screen: bool,
    /// zsh·bash 세션에 OSC 133 셸 통합(명령 종료 코드·프롬프트 위치)을 주입 — 새 세션부터 적용
    #[serde(rename = "shellIntegration", default = "default_true")]
    pub shell_integration: bool,
    /// Claude Code 서브 에이전트가 멈추거나 메인이 결과를 이어받지 않으면 메인에 확인 프롬프트를 자동으로 보낸다 (토큰을 쓰므로 기본 꺼짐)
    #[serde(rename = "subagentAutoWake", default)]
    pub subagent_auto_wake: bool,
}

fn default_font_size() -> u32 {
    13
}
fn default_line_height() -> f32 {
    1.0
}
fn default_min_contrast() -> f32 {
    1.0
}
fn default_context_warn_claude_k() -> u32 {
    200
}
fn default_context_warn_codex_pct() -> u32 {
    60
}
fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            font_size: 13,
            font_family: String::new(),
            shell: String::new(),
            notify_on_done: true,
            notify_on_waiting: true,
            show_prompt_input: true,
            line_height: 1.0,
            letter_spacing: 0.0,
            min_contrast: 1.0,
            claude_classic_renderer: true,
            kill_background_on_close: true,
            keep_running_on_close: true,
            close_hint_shown: false,
            context_warn_claude_k: 200,
            context_warn_codex_pct: 60,
            agent_control: false,
            restore_screen: true,
            shell_integration: true,
            subagent_auto_wake: false,
        }
    }
}

/// '다음 프롬프트' 초안 — 프로젝트별로 영속화 (키: projectId, 홈 세션은 "")
#[derive(Serialize, Deserialize, Clone)]
pub struct Draft {
    pub id: String,
    pub text: String,
    /// 에이전트 API 로 예약된 프롬프트의 ticket — 화면을 다시 불러와도 전달·취소를 백엔드에 알릴 수 있게
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
}

/// 재시작 후 되살릴 세션 한 칸. 여기에는 '어느 프로젝트의 어느 경로에 무슨 이름의 세션이 있었는가'만 남긴다.
/// 화면 내용은 설정(restoreScreen)이 켜져 있을 때만 별도 파일(screens.rs)에 저장되고,
/// 에이전트 대화의 연속성은 Claude/Codex 자신의 `--resume` 에 맡긴다.
#[derive(Serialize, Deserialize, Clone)]
pub struct SavedSession {
    /// 지난 실행의 세션 id — 분할 배치가 이 id 로 저장돼 있어 그대로 복원해야 레이아웃이 산다
    pub id: String,
    #[serde(rename = "projectId", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub title: String,
    pub cwd: String,
    #[serde(rename = "createdAtMs", default)]
    pub created_at_ms: u64,
}

/// 업데이트 재시작 직후 자동으로 이어 실행할 에이전트 명령 — 재시작 전에 기록하고 복원 후 1회 소비한다
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ResumeEntry {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub command: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PendingResume {
    #[serde(rename = "createdMs")]
    pub created_ms: u64,
    pub entries: Vec<ResumeEntry>,
}

/// 기록 후 이 시간이 지나면 버린다 — 업데이트 설치가 실패해 한참 뒤 수동 재시작했을 때
/// 엉뚱한 시점에 에이전트가 자동 실행되지 않게
pub const PENDING_RESUME_TTL_MS: u64 = 30 * 60 * 1000;

/// 기록 시각이 미래(시계 역행)이거나 TTL 을 넘겼으면 무효
pub fn pending_resume_valid(created_ms: u64, now_ms: u64) -> bool {
    now_ms >= created_ms && now_ms - created_ms <= PENDING_RESUME_TTL_MS
}

/// 저장된 세션을 되살릴 수 있는지 판정한다. 되살릴 수 없으면 사유를 돌려준다.
/// (사라진 작업 폴더를 홈으로 폴백시키지 않는 이유: 엉뚱한 경로에서 열린 세션은
///  복원이 아니라 혼란이고, 특히 제거된 워크트리를 조용히 홈으로 바꿔치기하게 된다)
pub fn session_restore_skip_reason(
    item: &SavedSession,
    project_ids: &std::collections::HashSet<String>,
    dir_exists: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    if let Some(pid) = item.project_id.as_ref() {
        if !project_ids.contains(pid) {
            return Some("project");
        }
    }
    if !dir_exists(&item.cwd) {
        return Some("cwd");
    }
    None
}

/// 페어링된 원격 기기. 토큰 원문은 저장하지 않는다 (SHA-256 hex 만)
#[derive(Serialize, Deserialize, Clone)]
pub struct RemoteDevice {
    pub id: String,
    pub name: String,
    #[serde(rename = "tokenHash")]
    pub token_hash: String,
    #[serde(rename = "createdMs", default)]
    pub created_ms: u64,
    #[serde(rename = "lastSeenMs", default)]
    pub last_seen_ms: u64,
    /// 페어링 시 접속 IP — Tailscale 피어 온라인 상태를 찾는 열쇠
    #[serde(rename = "tailscaleIp", default, skip_serializing_if = "Option::is_none")]
    pub tailscale_ip: Option<String>,
    /// android | ios | other — 오프라인 안내 분기
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// 페어링한 출처 스킴 (http | https). 쿠키는 출처별이라 HTTPS 전환 후 http 기기는 재페어링해야 한다
    #[serde(default = "default_device_scheme")]
    pub scheme: String,
}

fn default_device_scheme() -> String {
    "http".into()
}

/// 원격 푸시 설정. kind 는 "off" | "ntfy" — 모르는 값(향후 추가 종류)도 설정 파일 전체를
/// 깨뜨리지 않도록 문자열로 받고 사용 시점에 해석한다
#[derive(Serialize, Deserialize, Clone)]
pub struct PushConfig {
    #[serde(default = "default_push_kind")]
    pub kind: String,
    #[serde(default = "default_ntfy_url")]
    pub url: String,
    /// 빈 값이면 원격 모듈이 최초 로드 시 랜덤 토픽을 발급해 저장한다
    #[serde(default)]
    pub topic: String,
    #[serde(rename = "onDone", default = "default_true")]
    pub on_done: bool,
    #[serde(rename = "onWaiting", default = "default_true")]
    pub on_waiting: bool,
    /// 알림 본문에 프로젝트명을 넣을지 — 기본은 세션 제목만 (외부 서버에 남는 정보 최소화)
    #[serde(rename = "includeProject", default)]
    pub include_project: bool,
}

fn default_push_kind() -> String {
    "off".into()
}
fn default_ntfy_url() -> String {
    "https://ntfy.sh".into()
}

impl Default for PushConfig {
    fn default() -> Self {
        PushConfig {
            kind: default_push_kind(),
            url: default_ntfy_url(),
            topic: String::new(),
            on_done: true,
            on_waiting: true,
            include_project: false,
        }
    }
}

/// 모바일 원격 제어 설정. Settings 와 분리한 이유: get_state 가 settings 를 렌더러로
/// 통째 보내므로, 여기 든 토큰 해시가 웹뷰로 새지 않게 한다
#[derive(Serialize, Deserialize, Clone)]
pub struct RemoteConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_remote_bind")]
    pub bind: String,
    #[serde(default = "default_remote_port")]
    pub port: u16,
    #[serde(default)]
    pub devices: Vec<RemoteDevice>,
    #[serde(default)]
    pub push: PushConfig,
}

fn default_remote_bind() -> String {
    "127.0.0.1".into()
}
fn default_remote_port() -> u16 {
    7788
}

impl Default for RemoteConfig {
    fn default() -> Self {
        RemoteConfig {
            enabled: false,
            bind: default_remote_bind(),
            port: default_remote_port(),
            devices: Vec::new(),
            push: PushConfig::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct StoreData {
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub presets: Vec<Preset>,
    #[serde(default)]
    pub recipes: Vec<LaunchRecipe>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub drafts: std::collections::HashMap<String, Vec<Draft>>,
    /// 마지막으로 열려 있던 세션 목록 (재시작 복원용). 세션 생성·종료·이름변경 때만 갱신한다.
    #[serde(rename = "sessionLayout", default)]
    pub session_layout: Vec<SavedSession>,
    #[serde(default)]
    pub remote: RemoteConfig,
    #[serde(rename = "pendingResume", default, skip_serializing_if = "Option::is_none")]
    pub pending_resume: Option<PendingResume>,
    /// 비정상 종료 대비 — 실행 중인 에이전트의 재개 명령 스냅샷 (crash.rs 가 주기적으로 갱신)
    #[serde(rename = "crashResume", default, skip_serializing_if = "Option::is_none")]
    pub crash_resume: Option<PendingResume>,
}

pub struct Store {
    file: PathBuf,
    pub data: StoreData,
}

impl Store {
    pub fn load(config_dir: PathBuf) -> Self {
        let file = config_dir.join("ta-config.json");
        let data = match fs::read_to_string(&file) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(d) => d,
                Err(_) => {
                    // 손상된 설정을 조용히 버리지 않는다 — 백업해 두면 수동 복구 가능
                    let _ = fs::copy(&file, file.with_extension("json.corrupt"));
                    StoreData::default()
                }
            },
            Err(_) => StoreData::default(),
        };
        Store { file, data }
    }

    /// 저장 실패를 호출부(IPC 커맨드)로 전파해 프론트가 사용자에게 알릴 수 있게 한다
    pub fn save(&self) -> Result<(), String> {
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        // 원자적 저장: 임시 파일에 완성한 뒤 rename — 저장 도중 크래시로 인한 설정 파일 손상 방지
        let json = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        let tmp = self.file.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| trf("설정 저장 실패: {e}", &[("e", &e)]))?;
        fs::rename(&tmp, &self.file).map_err(|e| trf("설정 저장 실패: {e}", &[("e", &e)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn saved(id: &str, project: Option<&str>, cwd: &str) -> SavedSession {
        SavedSession {
            id: id.into(),
            project_id: project.map(|s| s.to_string()),
            title: "S1".into(),
            cwd: cwd.into(),
            created_at_ms: 1,
        }
    }

    #[test]
    fn 초안_ticket_은_있을_때만_저장() {
        let old: Draft = serde_json::from_str(r#"{"id":"a","text":"hi"}"#).unwrap();
        assert!(old.ticket.is_none());
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"id":"a","text":"hi"}"#);
        let d: Draft = serde_json::from_str(r#"{"id":"b","text":"go","ticket":"t1"}"#).unwrap();
        assert_eq!(d.ticket.as_deref(), Some("t1"));
        assert!(serde_json::to_string(&d).unwrap().contains(r#""ticket":"t1""#));
    }

    #[test]
    fn restore_skips_deleted_project_and_missing_cwd() {
        let ids: HashSet<String> = ["p1".to_string()].into_iter().collect();
        let exists = |p: &str| p == "/live";

        // 정상: 프로젝트가 있고 폴더도 있다
        assert_eq!(
            session_restore_skip_reason(&saved("a", Some("p1"), "/live"), &ids, exists),
            None
        );
        // 프로젝트가 지워졌다
        assert_eq!(
            session_restore_skip_reason(&saved("b", Some("gone"), "/live"), &ids, exists),
            Some("project")
        );
        // 작업 폴더가 사라졌다 (제거된 워크트리 등) — 홈으로 폴백하지 않고 건너뛴다
        assert_eq!(
            session_restore_skip_reason(&saved("c", Some("p1"), "/removed"), &ids, exists),
            Some("cwd")
        );
        // 프로젝트 없는 홈 터미널도 폴더 존재 여부만 본다
        assert_eq!(
            session_restore_skip_reason(&saved("d", None, "/live"), &ids, exists),
            None
        );
    }

    #[test]
    fn saved_session_roundtrips_and_tolerates_old_config() {
        let item = saved("id1", Some("p1"), "C:/work");
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains("\"projectId\""), "{json}");
        assert!(json.contains("\"createdAtMs\""), "{json}");
        let back: SavedSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "id1");
        assert_eq!(back.project_id.as_deref(), Some("p1"));

        // sessionLayout 이 없는 기존 설정 파일도 그대로 읽힌다
        let old: StoreData = serde_json::from_str(r#"{"projects":[],"presets":[]}"#).unwrap();
        assert!(old.session_layout.is_empty());

        // 프로젝트에 워크트리 필드가 없던 설정도 마찬가지
        let older: StoreData = serde_json::from_str(
            r##"{"projects":[{"id":"1","name":"n","path":"/p","color":"#fff"}]}"##,
        )
        .unwrap();
        assert_eq!(older.projects.len(), 1);
        assert!(older.projects[0].parent_id.is_none());
    }

    #[test]
    fn pending_resume_expires_after_ttl_and_tolerates_old_config() {
        let t0 = 1_000_000;
        assert!(pending_resume_valid(t0, t0));
        assert!(pending_resume_valid(t0, t0 + PENDING_RESUME_TTL_MS));
        assert!(!pending_resume_valid(t0, t0 + PENDING_RESUME_TTL_MS + 1));
        assert!(!pending_resume_valid(t0, t0 - 1), "시계가 거꾸로 가면 무효");

        let old: StoreData = serde_json::from_str(r#"{"projects":[]}"#).unwrap();
        assert!(old.pending_resume.is_none());
        assert!(!serde_json::to_string(&old).unwrap().contains("pendingResume"));

        let mut d = StoreData::default();
        d.pending_resume = Some(PendingResume {
            created_ms: 5,
            entries: vec![ResumeEntry { session_id: "s1".into(), command: "claude --resume x".into() }],
        });
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("\"sessionId\":\"s1\""), "{json}");
        let back: StoreData = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pending_resume, d.pending_resume);
    }

    #[test]
    fn remote_config_defaults_for_old_store_and_roundtrips() {
        // remote 필드가 없던 설정 파일: 기본값(꺼짐, 127.0.0.1:7788, 푸시 off)
        let old: StoreData = serde_json::from_str(r#"{"projects":[],"settings":{"fontSize":14}}"#).unwrap();
        assert!(!old.remote.enabled);
        assert_eq!(old.remote.bind, "127.0.0.1");
        assert_eq!(old.remote.port, 7788);
        assert_eq!(old.remote.push.kind, "off");
        assert_eq!(old.remote.push.url, "https://ntfy.sh");
        assert!(old.remote.devices.is_empty());

        // 일부 필드만 있는 remote, 모르는 푸시 종류도 설정 전체를 깨뜨리지 않는다
        let partial: StoreData = serde_json::from_str(
            r#"{"remote":{"enabled":true,"push":{"kind":"telegram"},"devices":[{"id":"d","name":"폰","tokenHash":"ab"}]}}"#,
        )
        .unwrap();
        assert!(partial.remote.enabled);
        assert_eq!(partial.remote.port, 7788);
        assert_eq!(partial.remote.push.kind, "telegram");
        assert!(partial.remote.push.on_done);
        assert!(!partial.remote.push.include_project);
        assert_eq!(partial.remote.devices[0].last_seen_ms, 0);
        // 진단 필드가 없던 구버전 기기도 읽히고, 없으면 저장 시에도 쓰지 않는다
        assert!(partial.remote.devices[0].tailscale_ip.is_none() && partial.remote.devices[0].platform.is_none());
        assert!(!serde_json::to_string(&partial.remote.devices[0]).unwrap().contains("tailscaleIp"));
        assert_eq!(partial.remote.devices[0].scheme, "http", "구버전 기기는 http 로 페어링된 것");

        let json = serde_json::to_string(&partial).unwrap();
        let back: StoreData = serde_json::from_str(&json).unwrap();
        assert_eq!(back.remote.devices[0].token_hash, "ab");
        // 토큰 해시는 settings 가 아닌 remote 에만 있다 (get_state 로 렌더러에 새지 않음)
        let settings_json = serde_json::to_string(&back.settings).unwrap();
        assert!(!settings_json.contains("tokenHash"));
    }
}
