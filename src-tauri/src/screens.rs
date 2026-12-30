// 재시작 후 터미널 화면 복원용 스크롤백 꼬리 저장.
// 세션마다 `<앱 데이터>/screens/<세션id>.txt` 에 최근 출력 일부를 남기고, 다음 실행의 restore_sessions 가
// 같은 id 로 되살린 세션의 스크롤백 초기값(seed)으로 쓴다. 모든 경로는 best-effort —
// 저장·읽기가 실패하면 '화면 복원 없이' 기존대로 세션만 되살아난다.
use crate::pty::PtyManager;
use crate::util::plock;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// 세션당 저장 상한 — 스크롤백(2MB) 전체를 디스크에 쓰지 않는다
pub const TAIL_MAX: usize = 256 * 1024;
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

static DIR: OnceLock<PathBuf> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
// 세션별로 마지막에 저장한 출력 오프셋 — 바뀐 세션만 다시 쓴다
static SAVED_OFF: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn saved_off() -> &'static Mutex<HashMap<String, u64>> {
    SAVED_OFF.get_or_init(|| Mutex::new(HashMap::new()))
}

/// (바이트 위치, cols, rows) — 그 위치부터의 출력이 기록된 터미널 크기.
/// TUI 출력은 커서 이동으로 가득해 기록 때와 다른 크기로 재생하면 글자가 흩어진다.
pub type SizeMark = (u64, u16, u16);

/// 복원 시드 — 지난 화면과 그 구간별 크기
pub struct Seed {
    pub text: String,
    pub sizes: Vec<SizeMark>,
}

// 저장 파일 첫머리의 크기 이력. 사설 OSC 라 이 형식을 모르는 구버전 앱이 그대로 재생해도 보이지 않는다
const SIZES_PREFIX: &str = "\x1b]7717;";
// 크기 이력이 없는 구버전 저장본의 추정 크기 — 좁게 잡으면 깨지고 넓으면 대체로 온전하다
const LEGACY_SIZE: SizeMark = (0, 120, 45);

/// start 이후 구간의 크기 이력 (위치는 start 기준). start 시점에 유효하던 크기가 첫 항목이 된다
pub fn sizes_from(sizes: &[SizeMark], start: u64) -> Vec<SizeMark> {
    let first = sizes.iter().rposition(|m| m.0 <= start).unwrap_or(0);
    let at = |i: usize, off: u64| if i == 0 { 0 } else { off - start };
    sizes[first..].iter().enumerate().map(|(i, &(off, c, r))| (at(i, off), c, r)).collect()
}

fn encode_saved(text: &str, sizes: &[SizeMark]) -> String {
    let marks: Vec<String> = sizes.iter().map(|(o, c, r)| format!("{o},{c},{r}")).collect();
    format!("{SIZES_PREFIX}{}\x07{text}", marks.join(";"))
}

fn decode_saved(saved: &str) -> Seed {
    let parsed = saved.strip_prefix(SIZES_PREFIX).and_then(|s| s.split_once('\x07')).and_then(|(head, text)| {
        let sizes = head
            .split(';')
            .map(|m| {
                let mut it = m.split(',');
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
            })
            .collect::<Option<Vec<SizeMark>>>()?;
        Some(Seed { text: text.to_string(), sizes })
    });
    parsed.unwrap_or_else(|| Seed { text: saved.to_string(), sizes: vec![LEGACY_SIZE] })
}

/// 파일 이름으로 써도 안전한 세션 id 인가 (경로 이탈 방지)
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn file_path(dir: &Path, id: &str) -> Option<PathBuf> {
    safe_id(id).then(|| dir.join(format!("{id}.txt")))
}

/// 스크롤백 끝에서 저장할 꼬리를 만든다. 잘라야 할 때는 UTF-8 문자 경계로 민 뒤
/// 첫 개행 다음에서 시작해 이스케이프 시퀀스 중간에서 시작하지 않게 한다.
/// 잘렸는데 개행이 없거나 내용이 비어 있으면 None.
pub fn tail_for_save(buf: &[u8]) -> Option<String> {
    let mut start = buf.len().saturating_sub(TAIL_MAX);
    if start > 0 {
        while start < buf.len() && (buf[start] & 0xC0) == 0x80 {
            start += 1;
        }
        let nl = buf[start..].iter().position(|&b| b == b'\n')?;
        start += nl + 1;
    }
    let text = String::from_utf8_lossy(&buf[start..]).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

// 모드 리셋: 대체 화면 해제 · SGR · 커서 표시 · 마우스 추적 · bracketed paste · 앱 커서 키/키패드 · 스크롤 영역.
// 대체 화면은 ?1049l 대신 ?1047l 로 푼다 — xterm.js 의 1049l 은 저장된 커서(기본 좌상단)로 복귀해
// 방금 쓴 복원 내용 위에 덮어쓰게 된다. 스크롤 영역 해제(CSI r)도 커서를 좌상단으로 보내므로 저장·복귀로 감싼다.
const MODE_RESET: &str = "\x1b[?1047l\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b>\x1b7\x1b[r\x1b8";

/// 저장된 꼬리 → 새 세션 스크롤백 초기값. 뒤에 모드 리셋과 구분선을 붙여
/// 지난 화면의 TUI 모드가 새 셸 화면으로 새어 나오지 않게 한다.
pub fn build_seed(text: &str, banner: &str) -> String {
    let mut s = String::with_capacity(text.len() + 160);
    s.push_str(text);
    if !s.ends_with('\n') {
        s.push_str("\r\n");
    }
    s.push_str(MODE_RESET);
    s.push_str("\r\n\x1b[2m");
    s.push_str(banner);
    s.push_str("\x1b[0m\r\n");
    s
}

/// 임시 파일에 쓴 뒤 rename — 쓰는 도중 종료돼도 반쯤 쓴 파일이 남지 않는다
fn write_atomic(dir: &Path, id: &str, text: &str) -> std::io::Result<()> {
    let Some(path) = file_path(dir, id) else {
        return Err(std::io::Error::other("bad id"));
    };
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{id}.tmp"));
    // 터미널 출력에는 비밀이 섞일 수 있다 — 소유자만 읽도록 (unix)
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    std::io::Write::write_all(&mut opts.open(&tmp)?, text.as_bytes())?;
    std::fs::rename(&tmp, &path)
}

fn read_in(dir: &Path, id: &str) -> Option<String> {
    let bytes = std::fs::read(file_path(dir, id)?).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn remove_in(dir: &Path, id: &str) {
    if let Some(p) = file_path(dir, id) {
        let _ = std::fs::remove_file(p);
    }
}

/// keep 에 없는 id 의 파일(과 남은 임시 파일)을 지운다
fn prune_in(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let is_tmp = path.extension().is_some_and(|x| x == "tmp");
        if is_tmp || !keep.contains(stem) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn clear_in(dir: &Path) {
    prune_in(dir, &HashSet::new());
}

// ── 앱 연결부 ──

/// 앱 시작 시 1회 — 저장 위치·설정 반영 + 30초 주기 저장 스레드
pub fn init(app: &AppHandle, data_dir: PathBuf, enabled: bool) {
    let _ = DIR.set(data_dir.join("screens"));
    ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        if let Some(d) = DIR.get() {
            clear_in(d);
        }
    }
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(SAVE_INTERVAL);
        save_all(&app);
    });
}

/// 설정 토글 반영 — 끄면 저장된 파일을 모두 지운다
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        plock(saved_off()).clear();
        if let Some(d) = DIR.get() {
            clear_in(d);
        }
    }
}

/// 출력이 바뀐 세션의 화면 꼬리를 저장한다 (주기 스레드·종료 경로 공용)
pub fn save_all(app: &AppHandle) {
    let Some(dir) = DIR.get() else { return };
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let ptys = app.state::<PtyManager>();
    let saved = plock(saved_off()).clone();
    for (id, off, raw, sizes) in ptys.screen_tails(&saved) {
        let Some(text) = tail_for_save(&raw) else { continue };
        let sizes = sizes_from(&sizes, raw.len().saturating_sub(text.len()) as u64);
        if write_atomic(dir, &id, &encode_saved(&text, &sizes)).is_ok() {
            plock(saved_off()).insert(id, off);
        }
    }
}

/// 복원 대상 세션의 저장본 → seed (설정이 꺼져 있거나 파일이 없으면 None)
pub fn load_seed(id: &str, banner: &str) -> Option<Seed> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    let saved = decode_saved(&read_in(DIR.get()?, id)?);
    Some(Seed { text: build_seed(&saved.text, banner), sizes: saved.sizes })
}

/// 사용자가 탭을 닫았다 — 그 세션의 저장본을 지운다
pub fn remove(id: &str) {
    plock(saved_off()).remove(id);
    if let Some(d) = DIR.get() {
        remove_in(d, id);
    }
}

/// 복원 대상이 아닌 id 의 파일 정리
pub fn prune(keep: &HashSet<String>) {
    if let Some(d) = DIR.get() {
        prune_in(d, keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ta-screens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn short_buffer_is_kept_whole() {
        assert_eq!(tail_for_save(b"a\r\nb\r\n").as_deref(), Some("a\r\nb\r\n"));
        assert_eq!(tail_for_save(b"   \r\n"), None, "공백뿐이면 저장하지 않는다");
        assert_eq!(tail_for_save(b""), None);
    }

    #[test]
    fn cut_starts_after_first_newline() {
        let mut buf = vec![b'x'; 100];
        buf.extend_from_slice(b"\nKEEP\n");
        buf.extend(std::iter::repeat_n(b'y', TAIL_MAX - 40));
        let t = tail_for_save(&buf).unwrap();
        assert!(t.starts_with("KEEP\n"), "잘린 줄 조각은 버리고 다음 줄부터");
        assert!(t.len() <= TAIL_MAX);
    }

    #[test]
    fn cut_does_not_split_multibyte_char() {
        // 한글(3바이트) 반복 — 잘리는 위치가 문자 중간이어도 유효한 UTF-8 로 시작한다
        let line = "가나다라마바사\n";
        let mut buf = Vec::new();
        while buf.len() < TAIL_MAX + 1000 {
            buf.extend_from_slice(line.as_bytes());
        }
        buf.truncate(buf.len() - 1); // 끝을 개행으로 두지 않아도 된다
        for extra in 0..3 {
            let mut b = vec![b'a'; extra];
            b.extend_from_slice(&buf);
            let t = tail_for_save(&b).unwrap();
            assert!(!t.contains('\u{FFFD}'), "깨진 문자 없음 (extra={extra})");
            assert!(t.len() <= TAIL_MAX);
            assert!(t.starts_with("가나다라마바사"), "줄 시작에서 시작 (extra={extra})");
        }
    }

    #[test]
    fn cut_without_newline_yields_none() {
        let buf = vec![b'z'; TAIL_MAX + 10];
        assert_eq!(tail_for_save(&buf), None);
    }

    #[test]
    fn seed_ends_with_mode_reset_and_banner() {
        let s = build_seed("hello\r\nworld", "── 이전 화면 (복원됨) ──");
        assert!(s.starts_with("hello\r\nworld\r\n"), "개행으로 끝나지 않으면 보충");
        for seq in [
            "\x1b[?1047l", "\x1b[0m", "\x1b[?25h", "\x1b[?1000l", "\x1b[?1002l", "\x1b[?1003l", "\x1b[?1006l",
            "\x1b[?2004l", "\x1b[?1l", "\x1b>", "\x1b7\x1b[r\x1b8",
        ] {
            assert!(s.contains(seq), "{seq:?} 누락");
        }
        assert!(!s.contains("\x1b[?1049l"), "1049l 은 커서를 좌상단으로 보낸다");
        assert!(s.ends_with("\x1b[2m── 이전 화면 (복원됨) ──\x1b[0m\r\n"));
        // 이미 개행으로 끝나면 빈 줄을 더하지 않는다
        assert!(build_seed("a\n", "b").starts_with("a\n\x1b[?1047l"));
    }

    #[test]
    fn saved_sizes_roundtrip_and_legacy_fallback() {
        let sizes = vec![(0, 100, 45), (7, 66, 45)];
        let s = decode_saved(&encode_saved("한글\r\nb", &sizes));
        assert_eq!((s.text.as_str(), &s.sizes), ("한글\r\nb", &sizes));
        for legacy in ["old\r\n", "\x1b]7717;깨짐\x07x"] {
            let s = decode_saved(legacy);
            assert_eq!((s.text.as_str(), s.sizes), (legacy, vec![LEGACY_SIZE]));
        }
    }

    #[test]
    fn sizes_from_keeps_size_in_effect_at_cut() {
        let sizes = [(0, 100, 30), (10, 80, 40), (20, 66, 40)];
        assert_eq!(sizes_from(&sizes, 0), sizes);
        assert_eq!(sizes_from(&sizes, 15), [(0, 80, 40), (5, 66, 40)]);
        assert_eq!(sizes_from(&sizes, 20), [(0, 66, 40)]);
        assert_eq!(sizes_from(&sizes, 99), [(0, 66, 40)]);
    }

    #[test]
    fn file_roundtrip_prune_and_remove() {
        let dir = tmp("rt");
        write_atomic(&dir, "s1", "one\r\n").unwrap();
        write_atomic(&dir, "s2", "two\r\n").unwrap();
        write_atomic(&dir, "s1", "one-new\r\n").unwrap(); // 덮어쓰기
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("s1.txt")).unwrap().permissions().mode() & 0o077, 0, "그룹·타인 권한 없음");
        }
        assert_eq!(read_in(&dir, "s1").as_deref(), Some("one-new\r\n"));
        assert!(!dir.join("s1.tmp").exists(), "임시 파일이 남지 않는다");
        std::fs::write(dir.join("junk.tmp"), "x").unwrap();
        let keep: HashSet<String> = ["s1".to_string()].into();
        prune_in(&dir, &keep);
        assert!(read_in(&dir, "s1").is_some());
        assert!(read_in(&dir, "s2").is_none(), "복원 대상이 아니면 지운다");
        assert!(!dir.join("junk.tmp").exists());
        remove_in(&dir, "s1");
        assert!(read_in(&dir, "s1").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsafe_ids_are_rejected() {
        let dir = tmp("ids");
        assert!(write_atomic(&dir, "../evil", "x").is_err());
        assert!(read_in(&dir, "a/b").is_none());
        assert!(safe_id("ab12-_Z") && !safe_id("") && !safe_id("a.b"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
