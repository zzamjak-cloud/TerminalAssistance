// Terminal Assistance — Tauri 진입점 + IPC 커맨드 정의
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod claude;
mod agent_api;
mod agent_cli;
mod agent_history;
mod agent_hooks;
mod agents;
mod antigravity_usage;
mod claude_usage;
mod codex;
mod context;
mod crash;
mod explorer;
mod hooks;
mod i18n;
mod images;
#[cfg(target_os = "macos")]
mod notify_macos;
mod orphans;
mod plans;
mod pty;
mod screens;
mod shell_integration;
mod remote;
mod resume;
mod store;
mod sub_watch;
mod tray;
mod util;
mod worktree;
mod review;

use crate::i18n::{tr, trf};
use pty::PtyManager;
use serde_json::json;
use std::fs;
use std::sync::Mutex;
use store::{new_id, LaunchRecipe, Preset, Project, SavedSession, Store};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
#[cfg(not(any(windows, target_os = "macos")))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use util::{plock, reorder_by_ids};

type StoreState<'a> = State<'a, Mutex<Store>>;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

// ── 초기 상태 ──
#[tauri::command]
fn get_state(store: StoreState, ptys: State<PtyManager>) -> serde_json::Value {
    let s = plock(&store);
    json!({
        "projects": s.data.projects,
        "presets": s.data.presets,
        "recipes": s.data.recipes,
        "settings": s.data.settings,
        "drafts": s.data.drafts,
        "sessions": ptys.list(),
        "platform": std::env::consts::OS,
        "version": env!("CARGO_PKG_VERSION") // 헤더 버전 표기용
    })
}

#[tauri::command]
fn list_subagents(ptys: State<PtyManager>) -> std::collections::HashMap<String, Vec<hooks::SubagentInfo>> {
    ptys.list_subagents()
}

// ── 시스템 CPU·메모리 현황 (헤더 표시용) ──
type MemState = Mutex<sysinfo::System>;

#[tauri::command]
fn get_memory(mem: State<MemState>) -> serde_json::Value {
    let mut s = plock(&mem);
    s.refresh_memory();
    // CPU 사용률은 직전 refresh 와의 차이로 계산되므로 2초 폴링 간격이 곧 측정 구간이 된다
    s.refresh_cpu_usage();
    let cpu = s.global_cpu_usage().round() as u32;
    let total = s.total_memory();
    let used = s.used_memory();
    let pct = if total > 0 {
        (used as f64 / total as f64 * 100.0).round() as u32
    } else {
        0
    };
    json!({
        "pct": pct,
        "cpu": cpu,
        "usedGb": (used as f64 / GIB * 10.0).round() / 10.0,
        "totalGb": (total as f64 / GIB * 10.0).round() / 10.0
    })
}

// ── 설치된 AI CLI (상단바 사용량 게이지 표시 대상) ──
// 설치된 도구만 게이지를 띄우기 위한 판별. 사용 기록이 없어도 설치되어 있으면 게이지는 유지한다.
#[tauri::command]
fn ai_tools_installed() -> serde_json::Value {
    json!({
        "claude": claude_usage::is_installed(),
        "codex": codex::is_installed(),
        "antigravity": antigravity_usage::is_installed()
    })
}

// ── '다음 프롬프트' 초안 (프로젝트별 영속화, 키: projectId 또는 "") ──
#[tauri::command]
fn set_drafts(store: StoreState, key: String, drafts: Vec<store::Draft>) -> Result<(), String> {
    let mut s = plock(&store);
    if drafts.is_empty() {
        s.data.drafts.remove(&key);
    } else {
        s.data.drafts.insert(key, drafts);
    }
    s.save()
}

// ── 프로젝트 ──
#[tauri::command]
fn add_project(
    store: StoreState,
    name: String,
    path: String,
    color: Option<String>,
    parent_id: Option<String>,
    branch: Option<String>,
) -> Result<Project, String> {
    // parentId·branch 는 워크트리 프로젝트에서만 함께 들어온다 (한쪽만 오면 일반 프로젝트로 둔다)
    let worktree = parent_id.is_some() && branch.is_some();
    let p = Project {
        id: new_id(),
        name,
        path,
        color: color.unwrap_or_else(|| "#4f8cc9".into()),
        parent_id: if worktree { parent_id } else { None },
        branch: if worktree { branch } else { None },
    };
    let mut s = plock(&store);
    // 워크트리는 부모 바로 뒤에 끼워 넣어 사이드바 순서와 저장 순서를 일치시킨다
    let at = p.parent_id.as_ref().and_then(|pid| {
        let start = s.data.projects.iter().position(|x| &x.id == pid)?;
        // 이미 달려 있는 형제 워크트리들 뒤로 보낸다
        let mut idx = start + 1;
        while idx < s.data.projects.len()
            && s.data.projects[idx].parent_id.as_deref() == Some(pid.as_str())
        {
            idx += 1;
        }
        Some(idx)
    });
    match at {
        Some(i) => s.data.projects.insert(i, p.clone()),
        // 새 일반 프로젝트는 목록 맨 앞 — 사이드바에서 고정된 '일반 터미널' 바로 아래 첫 자리로 온다
        None => s.data.projects.insert(0, p.clone()),
    }
    s.save()?;
    Ok(p)
}

#[tauri::command]
fn update_project(
    store: StoreState,
    id: String,
    name: Option<String>,
    path: Option<String>,
    color: Option<String>,
) -> Result<(), String> {
    let mut s = plock(&store);
    let Some(p) = s.data.projects.iter_mut().find(|p| p.id == id) else {
        return Err(tr("프로젝트를 찾을 수 없습니다").into());
    };
    if let Some(v) = name {
        p.name = v;
    }
    if let Some(v) = path {
        p.path = v;
    }
    if let Some(v) = color {
        p.color = v;
    }
    s.save()
}

// 사이드바 드래그앤드롭 정렬 결과를 그대로 저장 (ids 순서 = 표시 순서)
#[tauri::command]
fn reorder_projects(store: StoreState, ids: Vec<String>) -> Result<(), String> {
    let mut s = plock(&store);
    reorder_by_ids(&mut s.data.projects, &ids, |p| &p.id);
    s.save()
}

#[tauri::command]
fn remove_project(store: StoreState, id: String) -> Result<(), String> {
    let mut s = plock(&store);
    // 부모를 지워도 워크트리 폴더는 git 이 소유하므로 건드리지 않는다.
    // 등록만 최상위 프로젝트로 승격시켜 목록에서 사라지지 않게 한다.
    for p in s.data.projects.iter_mut() {
        if p.parent_id.as_deref() == Some(id.as_str()) {
            p.parent_id = None;
        }
    }
    s.data.projects.retain(|p| p.id != id);
    s.data
        .presets
        .retain(|p| p.project_id.as_deref() != Some(id.as_str()));
    s.data
        .recipes
        .retain(|r| r.project_id.as_deref() != Some(id.as_str()));
    s.save()
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Option<String> {
    // blocking 다이얼로그는 async 커맨드(워커 스레드)에서 호출해 UI 를 막지 않는다
    app.dialog()
        .file()
        .blocking_pick_folder()
        .map(|p| p.to_string())
}

/// 시스템 글꼴 폴더 — 글꼴 파일 선택 다이얼로그의 시작 위치
fn system_font_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    return std::env::var("WINDIR")
        .ok()
        .map(|w| std::path::PathBuf::from(w).join("Fonts"));
    #[cfg(target_os = "macos")]
    return Some(std::path::PathBuf::from("/System/Library/Fonts"));
    #[cfg(all(unix, not(target_os = "macos")))]
    return Some(std::path::PathBuf::from("/usr/share/fonts"));
}

/// 글꼴 파일의 name 테이블에서 CSS 로 지정 가능한 패밀리 이름을 추출한다
/// (16 = 조판용 패밀리 우선 — Bold 등 스타일이 빠진 순수 패밀리명, 없으면 1 = 기본 패밀리)
fn font_family_name(data: &[u8]) -> Option<String> {
    let face = ttf_parser::Face::parse(data, 0).ok()?;
    let mut family = None;
    for name in face.names() {
        let decoded = match name.to_string() {
            Some(s) if !s.trim().is_empty() => s,
            _ => continue,
        };
        if name.name_id == ttf_parser::name_id::TYPOGRAPHIC_FAMILY {
            return Some(decoded);
        }
        if name.name_id == ttf_parser::name_id::FAMILY && family.is_none() {
            family = Some(decoded);
        }
    }
    family
}

/// 시스템 글꼴 폴더를 열어 사용자가 고른 글꼴 파일의 패밀리 이름을 돌려준다 (취소 시 None)
#[tauri::command]
async fn pick_font(app: AppHandle) -> Result<Option<String>, String> {
    let mut dlg = app
        .dialog()
        .file()
        .add_filter(tr("글꼴 파일"), &["ttf", "otf", "ttc"]);
    if let Some(dir) = system_font_dir() {
        dlg = dlg.set_directory(dir);
    }
    let Some(picked) = dlg.blocking_pick_file() else {
        return Ok(None);
    };
    let data = std::fs::read(picked.to_string())
        .map_err(|e| trf("글꼴 파일을 읽지 못했습니다: {e}", &[("e", &e)]))?;
    font_family_name(&data)
        .map(Some)
        .ok_or_else(|| tr("글꼴 이름(name 테이블)을 읽지 못했습니다").to_string())
}

// ── 프리셋 ──
#[tauri::command]
fn add_preset(
    store: StoreState,
    label: String,
    command: String,
    project_id: Option<String>,
    color: Option<String>,
) -> Result<Preset, String> {
    let p = Preset {
        id: new_id(),
        label,
        command,
        project_id,
        color: color.filter(|c| !c.is_empty()),
    };
    let mut s = plock(&store);
    s.data.presets.push(p.clone());
    s.save()?;
    Ok(p)
}

#[tauri::command]
fn update_preset(
    store: StoreState,
    id: String,
    label: Option<String>,
    command: Option<String>,
    project_id: Option<String>,
    clear_project: Option<bool>,
    color: Option<String>,
) -> Result<(), String> {
    let mut s = plock(&store);
    let Some(p) = s.data.presets.iter_mut().find(|p| p.id == id) else {
        return Err(tr("프리셋을 찾을 수 없습니다").into());
    };
    if let Some(v) = label {
        p.label = v;
    }
    if let Some(v) = command {
        p.command = v;
    }
    if clear_project == Some(true) {
        p.project_id = None;
    } else if project_id.is_some() {
        p.project_id = project_id;
    }
    // 빈 문자열 = 색 해제
    if let Some(c) = color {
        p.color = if c.is_empty() { None } else { Some(c) };
    }
    s.save()
}

// 프리셋 드래그앤드롭 정렬 (ids 순서 = 표시 순서)
#[tauri::command]
fn reorder_presets(store: StoreState, ids: Vec<String>) -> Result<(), String> {
    let mut s = plock(&store);
    reorder_by_ids(&mut s.data.presets, &ids, |p| &p.id);
    s.save()
}

#[tauri::command]
fn remove_preset(store: StoreState, id: String) -> Result<(), String> {
    let mut s = plock(&store);
    s.data.presets.retain(|p| p.id != id);
    s.save()
}

// ── 런치 레시피 ──
#[tauri::command]
fn add_recipe(
    store: StoreState,
    label: String,
    commands: Vec<String>,
    project_id: Option<String>,
) -> Result<LaunchRecipe, String> {
    let r = LaunchRecipe {
        id: new_id(),
        label,
        commands,
        project_id,
    };
    let mut s = plock(&store);
    s.data.recipes.push(r.clone());
    s.save()?;
    Ok(r)
}

#[tauri::command]
fn update_recipe(
    store: StoreState,
    id: String,
    label: Option<String>,
    commands: Option<Vec<String>>,
    project_id: Option<String>,
    clear_project: Option<bool>,
) -> Result<(), String> {
    let mut s = plock(&store);
    let Some(r) = s.data.recipes.iter_mut().find(|r| r.id == id) else {
        return Err(tr("런치 레시피를 찾을 수 없습니다").into());
    };
    if let Some(v) = label {
        r.label = v;
    }
    if let Some(v) = commands {
        r.commands = v;
    }
    if clear_project == Some(true) {
        r.project_id = None;
    } else if project_id.is_some() {
        r.project_id = project_id;
    }
    s.save()
}

#[tauri::command]
fn remove_recipe(store: StoreState, id: String) -> Result<(), String> {
    let mut s = plock(&store);
    s.data.recipes.retain(|r| r.id != id);
    s.save()
}

// ── 설정 ──
#[tauri::command]
fn update_settings(
    app: AppHandle,
    store: StoreState,
    font_size: Option<u32>,
    font_family: Option<String>,
    shell: Option<String>,
    notify_on_done: Option<bool>,
    notify_on_waiting: Option<bool>,
    show_prompt_input: Option<bool>,
    line_height: Option<f32>,
    letter_spacing: Option<f32>,
    min_contrast: Option<f32>,
    claude_classic_renderer: Option<bool>,
    kill_background_on_close: Option<bool>,
    keep_running_on_close: Option<bool>,
    context_warn_claude_k: Option<u32>,
    context_warn_codex_pct: Option<u32>,
    agent_control: Option<bool>,
    restore_screen: Option<bool>,
    shell_integration: Option<bool>,
    subagent_auto_wake: Option<bool>,
) -> Result<store::Settings, String> {
    let mut s = plock(&store);
    if let Some(v) = font_size {
        s.data.settings.font_size = v;
    }
    if let Some(v) = font_family {
        s.data.settings.font_family = v.trim().to_string();
    }
    if let Some(v) = shell {
        s.data.settings.shell = v;
    }
    if let Some(v) = notify_on_done {
        s.data.settings.notify_on_done = v;
    }
    if let Some(v) = notify_on_waiting {
        s.data.settings.notify_on_waiting = v;
    }
    if let Some(v) = show_prompt_input {
        s.data.settings.show_prompt_input = v;
    }
    if let Some(v) = line_height {
        s.data.settings.line_height = v.clamp(1.0, 2.0);
    }
    if let Some(v) = letter_spacing {
        s.data.settings.letter_spacing = v.clamp(0.0, 4.0);
    }
    if let Some(v) = claude_classic_renderer {
        s.data.settings.claude_classic_renderer = v;
    }
    if let Some(v) = kill_background_on_close {
        s.data.settings.kill_background_on_close = v;
    }
    if let Some(v) = keep_running_on_close {
        s.data.settings.keep_running_on_close = v;
    }
    if let Some(v) = context_warn_claude_k {
        s.data.settings.context_warn_claude_k = v.min(10_000);
    }
    if let Some(v) = context_warn_codex_pct {
        s.data.settings.context_warn_codex_pct = v.min(100);
    }
    if let Some(v) = min_contrast {
        s.data.settings.min_contrast = v.clamp(1.0, 21.0);
    }
    if let Some(v) = agent_control {
        s.data.settings.agent_control = v;
    }
    if let Some(v) = restore_screen {
        s.data.settings.restore_screen = v;
    }
    if let Some(v) = shell_integration {
        s.data.settings.shell_integration = v;
    }
    if let Some(v) = subagent_auto_wake {
        s.data.settings.subagent_auto_wake = v;
    }
    s.save()?;
    let out = s.data.settings.clone();
    drop(s);
    // 서버 기동·정지는 설정 락 밖에서 — init·상태 조회가 같은 락을 다시 잡는다
    if agent_control.is_some() {
        agent_api::set_enabled(&app, out.agent_control);
    }
    if restore_screen.is_some() {
        screens::set_enabled(out.restore_screen);
    }
    Ok(out)
}

// ── 세션 ──
// ── 세션 배치 영속화 (재시작 복원용) ──
// 살아 있는 세션 목록만 스냅샷해 설정에 남긴다. 화면 내용은 별도 파일로 저장한다 (screens.rs).
// 호출 지점은 세션 생성·종료·이름변경 세 곳뿐이라 상시 부하가 없다.
// 목록 스냅샷~저장을 직렬화 — 동시 호출(데스크톱·원격)에서 늦게 찍은 낡은 목록이 최신을 덮지 않게
static LAYOUT_LOCK: Mutex<()> = Mutex::new(());
// 세션 생성 전체를 직렬화 — 동시 생성이 같은 S 번호를 받거나 세션 상한을 넘지 않게
static CREATE_LOCK: Mutex<()> = Mutex::new(());

fn save_session_layout(store: &Mutex<Store>, ptys: &PtyManager) {
    let _layout = plock(&LAYOUT_LOCK);
    let saved: Vec<SavedSession> = ptys
        .list()
        .into_iter()
        .filter(|s| s.status != pty::Status::Exited)
        .map(|s| SavedSession {
            id: s.id,
            project_id: s.project_id,
            title: s.title,
            cwd: s.cwd,
            created_at_ms: s.created_at_ms,
        })
        .collect();
    let mut s = plock(store);
    if s.data.session_layout.len() == saved.len()
        && s.data
            .session_layout
            .iter()
            .zip(&saved)
            .all(|(a, b)| a.id == b.id && a.title == b.title)
    {
        return; // 바뀐 게 없으면 디스크를 건드리지 않는다
    }
    s.data.session_layout = saved;
    let _ = s.save(); // 배치 저장 실패는 사용자 조작을 막을 이유가 아니다 (다음 변경 때 재시도)
    drop(s);
    crash::poke(); // 탭 구성이 바뀌었다 — 비정상 종료 대비 스냅샷도 곧 갱신
}

/// 지난 실행에서 열려 있던 세션을 되살린다. 프론트가 부팅 중 한 번 호출한다.
/// 프로젝트가 사라졌거나 작업 폴더가 없어진 항목(제거된 워크트리 등)은 건너뛰고,
/// 무엇을 왜 건너뛰었는지 함께 돌려줘 프론트가 사용자에게 알릴 수 있게 한다.
#[tauri::command]
fn restore_sessions(
    app: AppHandle,
    store: StoreState,
    ptys: State<PtyManager>,
) -> serde_json::Value {
    // 원격 생성과 겹치면 '세션 없음' 판정이 어긋나므로 생성 경로와 함께 직렬화한다
    let _create = plock(&CREATE_LOCK);
    // 이미 세션이 있으면(웹뷰 리로드) 아무것도 하지 않는다 — 중복 생성 방지
    if !ptys.list().is_empty() {
        return json!({ "restored": [], "skipped": [], "alreadyRunning": true });
    }
    let (saved, shell, classic, integration, project_ids) = {
        let s = plock(&store);
        (
            s.data.session_layout.clone(),
            s.data.settings.shell.clone(),
            s.data.settings.claude_classic_renderer,
            s.data.settings.shell_integration,
            s.data
                .projects
                .iter()
                .map(|p| p.id.clone())
                .collect::<std::collections::HashSet<_>>(),
        )
    };

    let mut restored = Vec::new();
    let mut skipped = Vec::new();
    for item in saved {
        if let Some(reason) =
            store::session_restore_skip_reason(&item, &project_ids, |p| {
                std::path::Path::new(p).is_dir()
            })
        {
            skipped.push(json!({ "title": item.title, "cwd": item.cwd, "reason": reason }));
            continue;
        }
        match ptys.create(
            app.clone(),
            item.project_id.clone(),
            Some(item.cwd.clone()),
            &shell,
            classic,
            Some(item.title.clone()),
            Some((item.id.clone(), item.created_at_ms)),
            screens::load_seed(&item.id, tr("── 이전 화면 (복원됨) ──")),
            integration,
        ) {
            Ok(info) => restored.push(info),
            Err(e) => {
                skipped.push(json!({ "title": item.title, "cwd": item.cwd, "reason": e }));
            }
        }
    }
    // 건너뛴 항목이 저장 목록에 계속 남아 매 실행 경고를 반복하지 않도록 정리한다
    save_session_layout(&store, &ptys);
    let keep: std::collections::HashSet<String> = restored.iter().map(|r| r.id.clone()).collect();
    hooks::prune_last_sessions(&keep);
    screens::prune(&keep); // 되살리지 못한 세션의 화면 저장본
    json!({ "restored": restored, "skipped": skipped, "alreadyRunning": false })
}

#[tauri::command]
fn create_session(
    app: AppHandle,
    store: StoreState,
    ptys: State<PtyManager>,
    project_id: Option<String>,
) -> Result<pty::SessionInfo, String> {
    create_session_inner(&app, &store, &ptys, project_id, None)
}

/// 데스크톱 커맨드와 원격(모바일) 생성이 공유하는 세션 생성 본문
fn create_session_inner(
    app: &AppHandle,
    store: &Mutex<Store>,
    ptys: &PtyManager,
    project_id: Option<String>,
    // Some(상한) = 원격 생성: 세션 수 상한을 검사하고, 데스크톱에 ta:session-created 로 알린다
    remote_max: Option<usize>,
) -> Result<pty::SessionInfo, String> {
    let _create = plock(&CREATE_LOCK);
    if let Some(max) = remote_max {
        if ptys.list().len() >= max {
            return Err(trf("세션이 너무 많습니다 (최대 {max}개)", &[("max", &max)]));
        }
    }
    let (cwd, shell, classic, integration) = {
        let s = plock(&store);
        let proj = project_id
            .as_ref()
            .and_then(|pid| s.data.projects.iter().find(|p| &p.id == pid));
        (
            proj.map(|p| p.path.clone()),
            s.data.settings.shell.clone(),
            s.data.settings.claude_classic_renderer,
            s.data.settings.shell_integration,
        )
    };
    // 세션 제목: 같은 그룹(프로젝트 또는 홈) 안의 순번 — S1, S2…
    // 프로젝트명 중복 표기를 없애고 '프로젝트명 — S2' 형태로 식별 가능하게 한다 (표기는 프론트)
    let n = ptys
        .list()
        .iter()
        .filter(|s| s.project_id == project_id)
        .filter_map(|s| {
            s.title
                .strip_prefix('S')
                .and_then(|r| r.parse::<u32>().ok())
        })
        .max()
        .unwrap_or(0)
        + 1;
    let info = ptys.create(app.clone(), project_id, cwd, &shell, classic, Some(format!("S{}", n)), None, None, integration)?;
    if remote_max.is_some() {
        // 레이아웃 저장(디스크 I/O)보다 먼저 — 데스크톱 탭이 늦게 붙지 않게
        let _ = app.emit("ta:session-created", &info);
    }
    save_session_layout(store, ptys);
    Ok(info)
}

#[tauri::command]
fn write_session(ptys: State<PtyManager>, id: String, data: String) {
    ptys.write(&id, &data);
}

#[tauri::command]
fn rename_session(
    store: StoreState,
    ptys: State<PtyManager>,
    id: String,
    title: String,
) -> Result<(), String> {
    let t = title.trim();
    if t.is_empty() {
        return Err(tr("제목이 비어 있습니다").into());
    }
    ptys.rename(&id, t);
    save_session_layout(&store, &ptys);
    Ok(())
}

#[tauri::command]
fn resize_session(ptys: State<PtyManager>, id: String, cols: u16, rows: u16) {
    ptys.resize(&id, cols, rows);
}

#[tauri::command]
fn close_session(store: StoreState, ptys: State<PtyManager>, id: String) {
    let reap = plock(&store).data.settings.kill_background_on_close;
    ptys.close(&id, reap);
    save_session_layout(&store, &ptys);
}

#[tauri::command]
fn ack_session(app: AppHandle, ptys: State<PtyManager>, id: String) {
    ptys.ack(&app, &id);
}

// 웹뷰 리로드/크래시 복구: 백엔드가 보관한 세션 스크롤백 스냅샷 반환
#[tauri::command]
fn get_scrollback(ptys: State<PtyManager>, id: String) -> serde_json::Value {
    ptys.scrollback(&id)
}

// 프론트의 출력 소비 확인(flow control) — xterm 기록 완료 바이트 수
#[tauri::command]
fn ack_data(ptys: State<PtyManager>, id: String, bytes: u64) {
    ptys.ack_data(&id, bytes);
}

// ── 이미지 첨부 ──
// 클립보드에 이미지가 있으면 PNG 저장 후 경로 반환, 없으면 None (프론트가 텍스트 붙여넣기로 폴백)
#[tauri::command]
fn clipboard_image(app: AppHandle) -> Option<String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let img = app.clipboard().read_image().ok()?;
    let rgba = img.rgba().to_vec();
    let (w, h) = (img.width(), img.height());
    let buf = image::RgbaImage::from_raw(w, h, rgba)?;

    let dir = app.path().app_data_dir().ok()?.join("images");
    let path = images::save_png(&dir, &buf).ok()?;
    Some(path.to_string_lossy().into_owned())
}

// WKWebView 의 navigator.clipboard 권한 문제를 피해 텍스트도 Rust 쪽에서 읽는다
#[tauri::command]
fn clipboard_text(app: AppHandle) -> Option<String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard().read_text().ok()
}

// ── 활성 세션 git 브랜치 (헤더 표시용) ──
// git 프로세스를 띄우지 않고 .git/HEAD 를 직접 읽는다 (2초 폴링에도 부담 없게)
fn read_git_head(gitdir: &std::path::Path) -> Option<String> {
    let head = fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref: refs/heads/") {
        return Some(r.to_string());
    }
    // detached HEAD → 짧은 해시로 표시
    Some(format!("({})", head.chars().take(7).collect::<String>()))
}

#[tauri::command]
fn git_branch(cwd: String) -> Option<String> {
    let mut dir = std::path::PathBuf::from(&cwd);
    loop {
        let dotgit = dir.join(".git");
        if dotgit.is_dir() {
            return read_git_head(&dotgit);
        }
        if dotgit.is_file() {
            // 워크트리/서브모듈: ".git" 파일이 "gitdir: <경로>" 포인터를 담는다
            let s = fs::read_to_string(&dotgit).ok()?;
            let p = s.trim().strip_prefix("gitdir:")?.trim();
            let gd = std::path::Path::new(p);
            let gd = if gd.is_absolute() {
                gd.to_path_buf()
            } else {
                dir.join(gd)
            };
            return read_git_head(&gd);
        }
        if !dir.pop() {
            return None; // git 저장소 아님
        }
    }
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|err| err.to_string())
}

/// 파일이 든 폴더를 OS 탐색기로 열고 그 파일을 선택 상태로 둔다 (macOS 는 Finder)
#[tauri::command]
fn reveal_path(app: AppHandle, path: String) -> Result<(), String> {
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    app.opener()
        .open_url(url, None::<String>)
        .map_err(|err| err.to_string())
}

// ── 자동 업데이트 ──
// 태그 릴리즈의 latest.json 을 확인 → 새 버전이 있으면 버전·노트를 반환하고 Update 객체를 보관
type PendingUpdate = Mutex<Option<tauri_plugin_updater::Update>>;
// 미리 받아 둔 설치 파일 (버전, 바이트) — '작업 끝나면 설치'가 다운로드와 설치 시점을 나눈다.
// 6시간 재확인으로 더 새 Update 가 들어올 수 있어 버전으로 짝을 확인한다
type DownloadedUpdate = Mutex<Option<(String, Vec<u8>)>>;

// 업데이트 재시작·종료 확인 후 종료는 '작업 중 종료 확인'을 다시 띄우지 않는다
static QUIT_CONFIRMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(serde::Serialize)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
}

#[tauri::command]
async fn check_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app.updater().map_err(|e| e.to_string())?;
    match updater.check().await {
        Ok(Some(update)) => {
            let info = UpdateInfo {
                version: update.version.clone(),
                notes: update.body.clone(),
            };
            *plock(&pending) = Some(update);
            Ok(Some(info))
        }
        _ => Ok(None), // 업데이트 없음 또는 네트워크 오류 → 조용히 무시
    }
}

/// 설치 파일만 내려받아 보관한다. 진행률은 `ta:update-progress {done,total}` 으로 알린다
async fn download_bytes(app: &AppHandle, update: &tauri_plugin_updater::Update) -> Result<Vec<u8>, String> {
    let mut done: u64 = 0;
    let mut last_emit: u64 = 0;
    update
        .download(
            |chunk, total| {
                done += chunk as u64;
                // 청크마다 보내면 IPC 가 넘친다 — 256KB 단위로만 알린다
                if done - last_emit >= 256 * 1024 || total == Some(done) {
                    last_emit = done;
                    let _ = app.emit("ta:update-progress", json!({ "done": done, "total": total }));
                }
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn download_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
    downloaded: State<'_, DownloadedUpdate>,
) -> Result<(), String> {
    // Update 는 Clone — 락을 await 너머로 쥐지 않고, 원본은 재시도·나중 설치를 위해 남긴다
    let update = plock(&pending).clone().ok_or(tr("보류 중인 업데이트가 없습니다"))?;
    if plock(&downloaded).as_ref().is_some_and(|(v, _)| *v == update.version) {
        return Ok(());
    }
    let bytes = download_bytes(&app, &update).await?;
    *plock(&downloaded) = Some((update.version.clone(), bytes));
    Ok(())
}

fn clear_pending_resume(store: &Mutex<Store>) {
    let mut s = plock(store);
    if s.data.pending_resume.take().is_some() {
        let _ = s.save();
    }
}

/// 설치 → 재시작. 재시작 직후 이어 실행할 에이전트 명령을 먼저 디스크에 남긴다
/// (Windows 설치는 install() 안에서 프로세스를 바로 끝내므로 그 전에 기록돼 있어야 한다)
#[tauri::command]
async fn install_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
    downloaded: State<'_, DownloadedUpdate>,
    store: StoreState<'_>,
    ptys: State<'_, PtyManager>,
) -> Result<(), String> {
    if let Err(e) = prepare_and_install(&app, &pending, &downloaded, &store, &ptys).await {
        // 어떤 단계에서 실패하든 다음 실행에서 엉뚱하게 자동 실행되지 않게 지운다
        clear_pending_resume(&store);
        return Err(e);
    }
    QUIT_CONFIRMED.store(true, std::sync::atomic::Ordering::SeqCst);
    app.restart();
}

async fn prepare_and_install(
    app: &AppHandle,
    pending: &PendingUpdate,
    downloaded: &DownloadedUpdate,
    store: &Mutex<Store>,
    ptys: &PtyManager,
) -> Result<(), String> {
    let update = plock(pending).clone().ok_or(tr("보류 중인 업데이트가 없습니다"))?;
    let ready = plock(downloaded)
        .take()
        .filter(|(v, _)| *v == update.version)
        .map(|(_, b)| b);
    let bytes = match ready {
        Some(b) => b,
        None => download_bytes(app, &update).await?,
    };
    save_session_layout(store, ptys);
    // 재시작 경로가 RunEvent::Exit 를 거치지 못하는 경우(Windows 설치는 프로세스를 바로 끝낸다)를 위해 먼저 저장
    screens::save_all(app);
    // 판별이 늦어져도 설치를 붙잡지 않는다 — 상한을 넘기면 이어하기 없이 설치한다
    let entries = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        resume::collect_resume_entries(ptys.resume_targets()),
    )
    .await
    .unwrap_or_default();
    let result = write_resume_and_install(store, &update, &bytes, entries);
    if result.is_err() {
        // 받은 파일은 되돌려 놓아 재시도 때 다시 내려받지 않게 한다
        *plock(downloaded) = Some((update.version.clone(), bytes));
    }
    result
}

fn write_resume_and_install(
    store: &Mutex<Store>,
    update: &tauri_plugin_updater::Update,
    bytes: &[u8],
    entries: Vec<store::ResumeEntry>,
) -> Result<(), String> {
    {
        let mut s = plock(store);
        s.data.pending_resume = if entries.is_empty() {
            None
        } else {
            Some(store::PendingResume { created_ms: now_ms(), entries })
        };
        s.save()?;
    }
    #[cfg(windows)]
    QUIT_CONFIRMED.store(true, std::sync::atomic::Ordering::SeqCst);
    // Windows 설치는 install() 안에서 프로세스를 바로 끝내 종료 처리기가 돌지 않는다 — 표식을 먼저 지운다
    crash::clear_marker();
    let r = update.install(bytes).map_err(|e| e.to_string());
    if r.is_err() {
        crash::restore_marker();
        #[cfg(windows)]
        QUIT_CONFIRMED.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    r
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 복원 직후 1회 → { kind: "update"|"crash"|null, entries, crashed }.
/// 업데이트 기록(30분 이내)이 우선이고, 없으면 비정상 종료 스냅샷(24시간 이내)을 쓴다.
/// 어느 쪽이든 한 번 가져가면 지운다 — 이어하기 도중 또 죽어도 같은 명령을 반복 실행하지 않게
#[tauri::command]
fn take_pending_resume(store: StoreState, crash: State<crash::CrashRecovery>) -> serde_json::Value {
    let update = {
        let mut s = plock(&store);
        let p = s.data.pending_resume.take();
        if p.is_some() {
            let _ = s.save();
        }
        p
    };
    let crash_entries = plock(&crash.entries).take();
    let (kind, entries) = match update.filter(|p| store::pending_resume_valid(p.created_ms, now_ms())) {
        Some(p) => (Some("update"), p.entries),
        None => match crash_entries {
            Some(p) => (Some("crash"), p.entries),
            None => (None, Vec::new()),
        },
    };
    json!({ "kind": kind, "entries": entries, "crashed": crash.crashed })
}

// ── 작업 중 종료 확인 ──
/// 작업 중 세션이 있으면 종료를 막고 프론트에 확인을 요청한다. true = 막았음
fn intercept_quit(app: &AppHandle) -> bool {
    use std::sync::atomic::Ordering;
    if QUIT_CONFIRMED.load(Ordering::SeqCst) {
        return false;
    }
    #[cfg(windows)]
    if CRASH_RECREATING.load(Ordering::SeqCst) {
        return false;
    }
    let busy = resume::agent_busy(app.state::<PtyManager>().busy_candidates());
    if busy.is_empty() {
        return false;
    }
    // 웹뷰가 죽었거나 부팅 중이라 모달을 못 띄우면 영영 종료할 수 없게 된다 —
    // 확인 요청 직후 다시 종료를 요청하면 그대로 종료한다
    let now = now_ms();
    if quit_retry_within(LAST_QUIT_PROMPT_MS.load(Ordering::SeqCst), now) {
        save_session_layout(&app.state::<Mutex<Store>>(), &app.state::<PtyManager>());
        QUIT_CONFIRMED.store(true, Ordering::SeqCst);
        return false;
    }
    LAST_QUIT_PROMPT_MS.store(now, Ordering::SeqCst);
    // 모달이 이미 떠 있으면 프론트가 중복 요청을 무시한다
    let list: Vec<_> = busy.iter().map(|(id, title)| json!({ "id": id, "title": title })).collect();
    let _ = app.emit("ta:confirm-quit", json!({ "sessions": list }));
    true
}

static LAST_QUIT_PROMPT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const QUIT_RETRY_WINDOW_MS: u64 = 5000;

/// 직전 종료 확인 요청 후 5초 안의 재요청인가
fn quit_retry_within(last_ms: u64, now_ms: u64) -> bool {
    last_ms != 0 && now_ms >= last_ms && now_ms - last_ms <= QUIT_RETRY_WINDOW_MS
}

/// 에이전트가 실행·허가 대기 중인 탭 id — '작업 끝나면 설치'와 업데이트 안내의 작업 중 판정
#[tauri::command]
async fn busy_agent_sessions(ptys: State<'_, PtyManager>) -> Result<Vec<String>, String> {
    let cands = ptys.busy_candidates();
    tauri::async_runtime::spawn_blocking(move || resume::agent_busy(cands).into_iter().map(|(id, _)| id).collect())
        .await
        .map_err(|e| e.to_string())
}

/// 레이아웃 저장 후 확인 없이 종료
fn quit_now(app: &AppHandle) {
    save_session_layout(&app.state::<Mutex<Store>>(), &app.state::<PtyManager>());
    QUIT_CONFIRMED.store(true, std::sync::atomic::Ordering::SeqCst);
    app.exit(0);
}

/// 종료 확인 모달의 [종료]
#[tauri::command]
fn confirm_quit(app: AppHandle) {
    quit_now(&app);
}

/// 메뉴의 '종료'(Cmd+Q·트레이) — 작업 중이면 확인 모달, 아니면 바로 종료.
/// 창이 숨어 있으면 모달이 보이지 않으므로 먼저 창을 띄운다.
pub(crate) fn request_quit(app: &AppHandle) {
    if intercept_quit(app) {
        reveal_session(app, None);
    } else {
        quit_now(app);
    }
}

/// 창 닫기(X·Cmd+W)를 숨기기로 처리할 것인가 — 설정이 켜져 있고 되돌아올 아이콘이 떠 있을 때만
fn hide_on_close(app: &AppHandle) -> bool {
    use std::sync::atomic::Ordering;
    !QUIT_CONFIRMED.load(Ordering::SeqCst)
        && tray::is_ready()
        && app
            .try_state::<Mutex<Store>>()
            .is_some_and(|s| plock(&s).data.settings.keep_running_on_close)
}

/// 처음 창을 숨겼을 때 한 번만 '계속 실행 중' 안내 알림
fn hint_first_hide(app: &AppHandle) {
    let Some(store) = app.try_state::<Mutex<Store>>() else { return };
    {
        let mut s = plock(&store);
        if s.data.settings.close_hint_shown {
            return;
        }
        s.data.settings.close_hint_shown = true;
        let _ = s.save();
    }
    let _ = show_clickable_notification(
        app,
        tr("창을 닫아도 계속 실행 중").to_string(),
        tr("세션은 백그라운드에서 계속 실행됩니다. 메뉴 막대(Windows: 알림 영역) 아이콘에서 다시 열거나 종료할 수 있습니다.").to_string(),
        None,
    );
}

// macOS 의 기본 Quit 메뉴(Cmd+Q)는 NSApp terminate: 로 바로 끝나 ExitRequested 를 거치지 않는다
// (tao 에 applicationShouldTerminate 가 없음) — 직접 만든 항목으로 바꿔 종료 확인을 거치게 한다
#[cfg(target_os = "macos")]
const QUIT_MENU_ID: &str = "ta-quit";

// 언어 전환 때 글자를 바꾸려고 종료 메뉴 항목을 붙잡아 둔다
#[cfg(target_os = "macos")]
static QUIT_MENU_ITEM: std::sync::Mutex<Option<tauri::menu::MenuItem<tauri::Wry>>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
pub(crate) fn refresh_menu_language() {
    if let Some(item) = plock(&QUIT_MENU_ITEM).as_ref() {
        let _ = item.set_text(i18n::tr("Terminal Assistance 종료"));
    }
}

/// 기본 macOS 메뉴와 같은 구성에서 Quit 만 교체한다. 편집 메뉴의 복사·붙여넣기 등은
/// 웹뷰 터미널의 Cmd+C/V 가 이 항목들(NSResponder 셀렉터)로 동작하므로 반드시 유지한다
#[cfg(target_os = "macos")]
fn build_macos_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID};
    let pkg = app.package_info();
    let about = AboutMetadata {
        name: Some(pkg.name.clone()),
        version: Some(pkg.version.to_string()),
        copyright: app.config().bundle.copyright.clone(),
        authors: app.config().bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };
    let quit = MenuItem::with_id(app, QUIT_MENU_ID, i18n::tr("Terminal Assistance 종료"), true, Some("CmdOrCtrl+Q"))?;
    *plock(&QUIT_MENU_ITEM) = Some(quit.clone());
    let app_menu = Submenu::with_items(
        app,
        pkg.name.clone(),
        true,
        &[
            &PredefinedMenuItem::about(app, None, Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    let file_menu = Submenu::with_items(app, "File", true, &[&PredefinedMenuItem::close_window(app, None)?])?;
    let edit_menu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let view_menu = Submenu::with_items(app, "View", true, &[&PredefinedMenuItem::fullscreen(app, None)?])?;
    let window_menu = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;
    let help_menu = Submenu::with_id_and_items(app, HELP_SUBMENU_ID, "Help", true, &[])?;
    Menu::with_items(app, &[&app_menu, &file_menu, &edit_menu, &view_menu, &window_menu, &help_menu])
}

// ── 데스크톱 알림 — 종류별(완료/허가 대기) 게이트는 프론트가 각 설정으로 판단한다 ──
// tauri-plugin-notification 의 show() 는 알림을 띄우기만 하고 클릭 콜백을 주지 않는다.
// 그래서 알림을 눌러도 앱이 앞으로 나오지 않았다 — 플랫폼 알림 API 를 직접 써서
// "클릭 → 창 복원·포커스 → 알림을 띄운 세션 활성화"까지 잇는다.
#[tauri::command]
fn notify(
    app: AppHandle,
    title: String,
    body: String,
    session_id: Option<String>,
) -> Result<(), String> {
    show_clickable_notification(&app, title, body, session_id)
}

// 알림 클릭 처리 — 창을 복원·포커스하고 프론트에 대상 세션을 알린다.
// 크래시 복구로 재생성된 창은 라벨이 "main" 이 아닐 수 있어 아무 창이나 찾는다.
pub(crate) fn reveal_session(app: &AppHandle, session_id: Option<String>) {
    if let Some(win) = app.webview_windows().values().next().cloned() {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
    if let Some(id) = session_id {
        let _ = app.emit("ta:activate-session", id);
    }
}

// Windows: 토스트의 Activated 이벤트로 클릭을 받는다. AppUserModelID 는 설치본에서만
// 유효하므로(시작 메뉴 바로가기가 등록한다) 개발 빌드는 PowerShell AUMID 로 대체한다 —
// 플러그인이 app_id 를 붙이는 조건과 동일하게 맞춘다.
#[cfg(windows)]
pub(crate) fn show_clickable_notification(
    app: &AppHandle,
    title: String,
    body: String,
    session_id: Option<String>,
) -> Result<(), String> {
    use tauri_winrt_notification::Toast;

    let exe_dir = tauri::utils::platform::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let dev_build =
        exe_dir.ends_with(r"\target\debug") || exe_dir.ends_with(r"\target\release");
    let app_id = if dev_build {
        Toast::POWERSHELL_APP_ID.to_string()
    } else {
        app.config().identifier.clone()
    };

    let handle = app.clone();
    Toast::new(&app_id)
        .title(&title)
        .text1(&body)
        .on_activated(move |_action| {
            reveal_session(&handle, session_id.clone());
            Ok(())
        })
        .show()
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
pub(crate) fn show_clickable_notification(
    app: &AppHandle,
    title: String,
    body: String,
    session_id: Option<String>,
) -> Result<(), String> {
    notify_macos::show(app, title, body, session_id)
}

// 그 외 플랫폼: 클릭 처리 없이 기존 플러그인 경로를 그대로 쓴다
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn show_clickable_notification(
    app: &AppHandle,
    title: String,
    body: String,
    _session_id: Option<String>,
) -> Result<(), String> {
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|e| e.to_string())
}

// WebView2 프로세스가 죽으면 자동 복구한다 — 종류별로:
//  - 렌더러/GPU 사망: Reload (리로드 후 프론트 boot() 가 get_scrollback 으로 내용 복원)
//  - 브라우저 프로세스 사망: Reload 불가(브라우저 자체가 소멸) → 창을 destroy 하고 같은
//    설정으로 재생성. PTY·스크롤백은 Rust 쪽에 있어 새 창의 boot() 가 그대로 복원한다.
// 모든 ProcessFailed 이벤트는 종류·시각·조치를 app_data_dir/crash-recovery.log 에 남긴다 —
// "깜빡임"이 렌더러 크래시였는지, GPU 재시작이었는지 사후 판별용.
#[cfg(windows)]
fn install_crash_recovery(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2ProcessFailedEventArgs, COREWEBVIEW2_PROCESS_FAILED_KIND,
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    use webview2_com::ProcessFailedEventHandler;

    let app = window.app_handle().clone();
    let log_path = app.path().app_data_dir().ok().map(|d| d.join("crash-recovery.log"));

    let _ = window.with_webview(move |webview| unsafe {
        let Ok(core) = webview.controller().CoreWebView2() else {
            return;
        };
        let handler = ProcessFailedEventHandler::create(Box::new(
            move |sender: Option<ICoreWebView2>,
                  args: Option<ICoreWebView2ProcessFailedEventArgs>| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(a) = &args {
                    let _ = a.ProcessFailedKind(&mut kind);
                }
                // 종류 라벨 (COREWEBVIEW2_PROCESS_FAILED_KIND 정수값 기준)
                let label = match kind.0 {
                    0 => "browser_exited",       // 브라우저 프로세스 사망 — 아래에서 창 재생성
                    1 => "render_exited",        // 렌더러 사망 — 아래에서 자동 리로드
                    2 => "render_unresponsive",  // 무응답 — 스스로 회복 가능
                    3 => "frame_render_exited",
                    4 => "utility_exited",
                    5 => "sandbox_helper_exited",
                    6 => "gpu_exited",           // GPU 사망 — 컴포지팅이 깨진 채 남을 수 있어 리로드
                    _ => "other",
                };
                let reload = kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED;
                let recreate = kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                if let Some(p) = &log_path {
                    let secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let action = if reload { "reload" } else if recreate { "recreate" } else { "none" };
                    let _ = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(p)
                        .and_then(|mut f| {
                            use std::io::Write;
                            writeln!(f, "{secs}\tkind={} ({label})\taction={action}", kind.0)
                        });
                }
                if reload {
                    if let Some(wv) = &sender {
                        let _ = wv.Reload();
                    }
                }
                if recreate {
                    // 이 콜백은 메인 스레드에서 실행되고, run_on_main_thread 는 메인 스레드에서
                    // 부르면 "즉시 동기 실행"이다(tauri-runtime-wry send_user_message). 그대로
                    // 부르면 WebView2 이벤트 디스패치 안에서 재진입해 새 environment 초기화가
                    // 끝나지 않는다(실측: 재생성 창이 about:blank 에서 멈춤) — 별도 스레드를
                    // 거쳐 다음 이벤트 루프 턴으로 미룬다.
                    CRASH_RECREATING.store(true, std::sync::atomic::Ordering::SeqCst);
                    let app_task = app.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        let a = app_task.clone();
                        let _ = app_task.run_on_main_thread(move || recreate_main_window(&a));
                    });
                }
                Ok(())
            },
        ));
        let mut token = 0i64;
        let _ = core.add_ProcessFailed(&handler, &mut token);
    });
}

// 크래시 복구로 창을 재생성하는 동안 true — "마지막 창 닫힘 = 앱 종료" 판정을 막는 가드.
// (destroy 와 재생성 사이에 창 개수가 0 이 되는 순간이 있다)
#[cfg(windows)]
static CRASH_RECREATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// 브라우저 프로세스 사망 시 창 재생성. 순서가 중요하다:
//  1) 죽은 창(기존 WebView2 controller/environment 참조)을 먼저 전부 destroy 로 해제 —
//     죽은 인스턴스 참조가 남은 채 새 environment 를 만들면 초기화가 끝나지 않아
//     새 창이 about:blank 에서 멈춘다(실측). MS 권고 순서도 "전부 해제 후 재생성".
//  2) 창 0개 순간의 종료 요청은 CRASH_RECREATING 가드(RunEvent 콜백)가 막는다.
//  3) 같은 라벨은 destroy 완료 전 재사용이 불가해 매번 고유 라벨을 쓴다.
#[cfg(windows)]
fn recreate_main_window(app: &tauri::AppHandle) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static RECREATE_SEQ: AtomicU32 = AtomicU32::new(1);
    for w in app.webview_windows().values() {
        let _ = w.destroy();
    }
    let Some(mut cfg) = app.config().app.windows.first().cloned() else { return };
    cfg.label = format!("main-r{}", RECREATE_SEQ.fetch_add(1, Ordering::Relaxed));
    cfg.title = versioned_title(app); // 재생성 창도 버전 붙은 제목 유지
    let created = tauri::WebviewWindowBuilder::from_config(app, &cfg).and_then(|b| b.build());
    CRASH_RECREATING.store(false, Ordering::SeqCst);
    match created {
        Ok(win) => install_crash_recovery(&win),
        Err(e) => {
            // 재생성까지 실패하면 창 없는 좀비로 남지 않게 종료 (다음 실행에서 정상 복구)
            eprintln!("크래시 복구: 창 재생성 실패 — {e}");
            app.exit(1);
        }
    }
}

// 창 제목 = "Terminal Assistance v0.0.0".
// 버전 표기를 사이드바에서 OS 타이틀바로 옮긴 것 — macOS·Windows 모두 네이티브 제목 줄에 붙는다.
// 기준 문자열은 tauri.conf.json 의 창 title, 버전은 패키지 버전이라 릴리스 때 자동으로 따라간다.
fn versioned_title(app: &tauri::AppHandle) -> String {
    let base = app
        .config()
        .app
        .windows
        .first()
        .map(|w| w.title.clone())
        .unwrap_or_else(|| app.package_info().name.clone());
    format!("{} v{}", base, app.package_info().version)
}

fn main() {
    // `ta` CLI·MCP — 창·단일 인스턴스 검사 없이 바로 끝난다 (agent_cli.rs)
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("ta") {
        std::process::exit(agent_cli::run(args[2..].to_vec()));
    }
    let builder = tauri::Builder::default();
    // 단일 인스턴스(릴리즈 전용, 반드시 첫 번째로 등록) — 중복 실행 시 기존 창을 앞으로.
    // dev 빌드는 제외 — 같은 identifier 를 공유해 설치본이 떠 있으면 dev 실행이 차단된다.
    #[cfg(not(debug_assertions))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        // 크래시 복구로 재생성된 창은 라벨이 "main" 이 아닐 수 있어 아무 창이나 찾는다
        if let Some(win) = app.webview_windows().values().next().cloned() {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }));
    #[cfg(target_os = "macos")]
    let builder = builder.menu(build_macos_menu).on_menu_event(|app, event| {
        // 작업 중이면 확인 모달, 아니면 바로 종료 (업데이트 재시작 중이면 QUIT_CONFIRMED 로 통과)
        if event.id().as_ref() == QUIT_MENU_ID {
            request_quit(app);
        }
    });
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PtyManager::new())
        .manage(PendingUpdate::default())
        .manage(DownloadedUpdate::default())
        .manage(MemState::new(sysinfo::System::new()))
        .manage(remote::RemoteHub::new())
        .on_window_event(|win, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = win.app_handle();
                // 상주 모드: 창만 숨기고 세션·원격·알림은 계속 (완전 종료는 Cmd+Q·트레이 '종료')
                if hide_on_close(app) {
                    api.prevent_close();
                    let _ = win.hide();
                    hint_first_hide(app);
                    return;
                }
                if intercept_quit(app) {
                    api.prevent_close();
                }
            }
        })
        .setup(|app| {
            #[cfg(target_os = "macos")]
            notify_macos::init(app.handle(), &app.config().identifier);
            let config_dir = app.path().app_config_dir()?;
            app.manage(Mutex::new(Store::load(config_dir)));
            crash::init(app.handle(), app.path().app_data_dir()?);
            screens::init(
                app.handle(),
                app.path().app_data_dir()?,
                plock(&app.state::<Mutex<Store>>()).data.settings.restore_screen,
            );
            shell_integration::init(&app.path().app_data_dir()?); // 세션 복원보다 먼저 — 되살린 세션도 주입 대상
            let ptys = app.state::<PtyManager>();
            ptys.start_status_thread(app.handle().clone());
            sub_watch::start(app.handle().clone());
            let title = versioned_title(app.handle());
            for win in app.webview_windows().values() {
                let _ = win.set_title(&title);
            }
            remote::init(app.handle()); // 설정이 켜져 있으면 원격 서버 기동 + 푸시 감시
            agent_api::init(app.handle()); // 에이전트 조작이 켜져 있으면 로컬 API 기동 (탭 복원 전에)
            if let Err(e) = tray::init(app.handle()) {
                // 아이콘이 없으면 hide_on_close 가 꺼져 창 닫기 = 종료로 동작한다
                eprintln!("트레이 아이콘 생성 실패: {e}");
            }
            hooks::clean_state_dir(); // 이전 실행이 남긴 훅 상태 파일 정리
            hooks::refresh_hook_script(); // 설치된 훅 스크립트를 최신 임베드 버전으로 갱신
            agent_hooks::refresh_script();

            // 구버전(≤0.5.x)이 남긴 종료 시 세션 스냅샷 정리 —
            // 기능 제거 후에도 평문 터미널 기록이 디스크에 남지 않게 한다
            if let Ok(data_dir) = app.path().app_data_dir() {
                let _ = fs::remove_dir_all(data_dir.join("sessions"));
            }

            #[cfg(windows)]
            if let Some(win) = app.get_webview_window("main") {
                install_crash_recovery(&win);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            i18n::set_ui_language,
            agent_api::agent_api_reply,
            agent_api::agent_tree,
            agent_api::agent_prompt_delivered,
            agent_api::agent_prompt_cancelled,
            agent_api::agent_api_status,
            agent_api::agent_mcp_register_codex,
            get_state,
            add_project,
            update_project,
            reorder_projects,
            remove_project,
            pick_folder,
            pick_font,
            add_preset,
            update_preset,
            reorder_presets,
            remove_preset,
            add_recipe,
            update_recipe,
            remove_recipe,
            update_settings,
            context::context_usage,
            create_session,
            restore_sessions,
            write_session,
            rename_session,
            resize_session,
            close_session,
            ack_session,
            get_scrollback,
            ack_data,
            get_memory,
            set_drafts,
            clipboard_image,
            clipboard_text,
            open_path,
            reveal_path,
            open_url,
            check_update,
            download_update,
            install_update,
            take_pending_resume,
            confirm_quit,
            busy_agent_sessions,
            orphans::kill_orphans,
            resume::note_agent_command,
            orphans::list_orphans,
            orphans::kill_orphan,
            notify,
            git_branch,
            claude::list_claude_sessions,
            claude::claude_session_messages,
            plans::list_plan_docs,
            plans::get_plan_doc,
            plans::add_plan_doc,
            plans::register_plan_file,
            plans::dismiss_plan_doc,
            plans::create_memo_doc,
            plans::update_memo_doc,
            plans::delete_memo_doc,
            explorer::list_dir,
            explorer::git_status,
            explorer::git_remote_state,
            explorer::git_pull,
            explorer::git_discard_paths,
            explorer::read_text_file,
            explorer::write_text_file,
            explorer::create_file,
            explorer::create_dir,
            explorer::move_path,
            explorer::delete_file,
            explorer::resolve_project_file,
            explorer::resolve_link_candidates,
            worktree::repo_info,
            worktree::worktree_add,
            worktree::worktree_check,
            worktree::worktree_remove,
            review::review_status,
            review::review_diff,
            review::review_commit,
            review::review_push,
            codex::list_codex_sessions,
            codex::codex_session_messages,
            codex::codex_usage,
            claude_usage::claude_usage,
            antigravity_usage::antigravity_usage,
            ai_tools_installed,
            pty::list_shells,
            hooks::hooks_status,
            hooks::claude_session_of,
            hooks::last_claude_session,
            hooks::hook_prompt,
            hooks::set_claude_hooks,
            hooks::set_codex_hooks,
            hooks::clear_subagents,
            hooks::remove_subagent,
            list_subagents,
            agent_hooks::set_agent_hooks,
            remote::remote_get_config,
            remote::remote_set_config,
            remote::remote_start_pairing,
            remote::remote_revoke_device,
            remote::remote_test_push,
            remote::remote_release_control,
            remote::remote_quick_connect,
            remote::remote_enable_push,
            remote::remote_open_on_phone,
            remote::remote_setup_status,
            remote::remote_open_tailscale,
            remote::remote_qr
        ])
        .build(tauri::generate_context!())
        .expect("Terminal Assistance 실행 실패")
        .run(|_app, _event| {
            // 우리가 건 tailscale serve 매핑을 남기지 않는다 (best-effort)
            if let tauri::RunEvent::Exit = _event {
                screens::save_all(_app); // 셸이 아직 살아 있는 지금 — 백그라운드 정리보다 먼저
                crash::clear_marker(); // 정상 종료 — 다음 실행이 비정상 종료로 보지 않게
                remote::shutdown(_app);
                // 셸은 프로세스가 끝나며 SIGHUP 으로 죽지만 nohup·setsid 로 띄운 서버는 남는다 —
                // 셸이 아직 살아 있는 지금 트리를 떠서 정리한다 (최대 약 2초 대기 후 종료 진행)
                let reap = _app
                    .try_state::<Mutex<Store>>()
                    .is_some_and(|s| plock(&s).data.settings.kill_background_on_close);
                if reap {
                    orphans::reap_sessions(&_app.state::<PtyManager>().shell_pids(), std::time::Duration::from_secs(2));
                }
            }
            // macOS: 창을 숨긴 채 Dock 아이콘을 누르면 다시 띄운다
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                reveal_session(_app, None);
            }
            if let tauri::RunEvent::ExitRequested { code, api, .. } = &_event {
                // 크래시 복구 중(창 재생성 사이, 창 0개)의 자동 종료 요청만 무시 —
                // 사용자 종료(X 버튼, app.exit)는 그대로 진행된다.
                #[cfg(windows)]
                if code.is_none() && CRASH_RECREATING.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_exit();
                    return;
                }
                // 코드가 있는 종료(app.exit·재시작)는 앱이 스스로 결정한 것이라 묻지 않는다
                if code.is_none() && intercept_quit(_app) {
                    api.prevent_exit();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_retry_window() {
        assert!(!quit_retry_within(0, 10_000), "첫 요청");
        assert!(quit_retry_within(10_000, 10_000 + QUIT_RETRY_WINDOW_MS));
        assert!(!quit_retry_within(10_000, 10_001 + QUIT_RETRY_WINDOW_MS));
        assert!(!quit_retry_within(10_000, 9_000), "시계 역행");
    }
}
