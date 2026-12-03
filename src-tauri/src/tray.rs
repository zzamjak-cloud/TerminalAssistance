// 메뉴 막대(macOS)·알림 영역(Windows) 아이콘 — 창을 닫아도 앱이 상주할 때 다시 여는 손잡이.
// 허가 대기 세션 수를 아이콘 옆(macOS)·툴팁에 띄워, 창이 숨어 있어도 멈춘 세션을 알 수 있게 한다.
use crate::i18n::{tr, trf};
use crate::util::plock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Wry};

const OPEN_ID: &str = "ta-tray-open";
const WAITING_ID: &str = "ta-tray-waiting";
const QUIT_ID: &str = "ta-tray-quit";

struct Tray {
    icon: TrayIcon<Wry>,
    open: MenuItem<Wry>,
    waiting: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

static TRAY: Mutex<Option<Tray>> = Mutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);
// 허가 대기 세션 id (생성 순) — 메뉴의 '허가 대기' 항목이 첫 번째로 데려간다
static WAITING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 아이콘이 실제로 떠 있는가 — 없으면 창을 숨겼을 때 되돌아올 길이 없으므로 숨기지 않는다
pub fn is_ready() -> bool {
    READY.load(Ordering::SeqCst)
}

pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, OPEN_ID, tr("Terminal Assistance 열기"), true, None::<&str>)?;
    let waiting = MenuItem::with_id(app, WAITING_ID, tr("허가 대기 없음"), false, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT_ID, tr("Terminal Assistance 종료"), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &waiting, &PredefinedMenuItem::separator(app)?, &quit])?;

    // macOS 는 메뉴 막대 색에 맞춰 칠해지는 템플릿(검정+알파) 아이콘, Windows 는 앱 아이콘
    #[cfg(target_os = "macos")]
    let builder = TrayIconBuilder::with_id("ta-tray")
        .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray-template.png"))?)
        .icon_as_template(true)
        .show_menu_on_left_click(true);
    #[cfg(not(target_os = "macos"))]
    let builder = {
        let b = TrayIconBuilder::with_id("ta-tray").show_menu_on_left_click(false);
        match app.default_window_icon() {
            Some(icon) => b.icon(icon.clone()),
            None => b,
        }
    };

    let icon = builder
        .tooltip("Terminal Assistance")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            OPEN_ID => crate::reveal_session(app, None),
            WAITING_ID => {
                let first = plock(&WAITING).first().cloned();
                crate::reveal_session(app, first);
            }
            QUIT_ID => crate::request_quit(app),
            _ => {}
        })
        .on_tray_icon_event(|_tray, _event| {
            // Windows: 왼쪽 클릭은 창 열기, 오른쪽 클릭은 메뉴 (macOS 는 왼쪽 클릭이 메뉴)
            #[cfg(not(target_os = "macos"))]
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                button_state: tauri::tray::MouseButtonState::Up,
                ..
            } = _event
            {
                crate::reveal_session(_tray.app_handle(), None);
            }
        })
        .build(app)?;

    *plock(&TRAY) = Some(Tray { icon, open, waiting, quit });
    READY.store(true, Ordering::SeqCst);
    Ok(())
}

/// 허가 대기 세션 목록이 바뀌었을 때 — 같은 목록이면 아무것도 하지 않는다.
/// 아이콘·메뉴 setter 는 메인 스레드 응답을 기다리므로, 상태 스레드는 갱신을 맡기기만 하고 바로 돌아간다
pub fn set_waiting(app: &AppHandle, ids: Vec<String>) {
    {
        let mut cur = plock(&WAITING);
        if *cur == ids {
            return;
        }
        *cur = ids;
    }
    let _ = app.run_on_main_thread(refresh);
}

/// 언어가 바뀌었을 때 글자를 다시 맞춘다
pub fn refresh_language(app: &AppHandle) {
    let _ = app.run_on_main_thread(refresh);
}

// 항상 메인 스레드에서 돈다 — 여기서의 setter 는 즉시 실행되어 TRAY 잠금을 쥔 채 다른 스레드를 기다리지 않는다
fn refresh() {
    let n = plock(&WAITING).len();
    let guard = plock(&TRAY);
    let Some(t) = guard.as_ref() else { return };
    let _ = t.open.set_text(tr("Terminal Assistance 열기"));
    let _ = t.quit.set_text(tr("Terminal Assistance 종료"));
    if n == 0 {
        let _ = t.waiting.set_text(tr("허가 대기 없음"));
        let _ = t.waiting.set_enabled(false);
        let _ = t.icon.set_tooltip(Some("Terminal Assistance"));
    } else {
        let label = trf("허가 대기 {n} — 열기", &[("n", &n)]);
        let _ = t.waiting.set_text(&label);
        let _ = t.waiting.set_enabled(true);
        let _ = t.icon.set_tooltip(Some(format!("Terminal Assistance · {label}")));
    }
    // macOS 메뉴 막대: 아이콘 옆에 숫자 (Windows 트레이는 제목이 없어 툴팁으로만)
    #[cfg(target_os = "macos")]
    let _ = t.icon.set_title(if n == 0 { None } else { Some(n.to_string()) });
}
