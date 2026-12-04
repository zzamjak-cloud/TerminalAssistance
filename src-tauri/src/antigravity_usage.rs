// Antigravity 남은 사용량 조회.
// `agy usage --json` 이 그룹별(Gemini / Claude·GPT) 5시간·주간 잔여 비율을 준다. Antigravity 앱 없이
// 동작하고 OAuth 토큰을 직접 다루지 않는다. 한 번에 수 초 걸리고 프로세스를 띄우므로 드물게 부르며,
// 실패하면 마지막 성공값을 옅게 유지한다.
use crate::claude::home_dir;
use crate::claude_usage::{rfc3339_secs, UsageWindow};
use crate::util::plock;
use serde::Serialize;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

// 호출마다 프로세스를 띄우고 수 초 걸린다
const OK_INTERVAL_MS: u64 = 300_000;
const RETRY_MS: u64 = 120_000;
const CLI_TIMEOUT_MS: u64 = 30_000;
const FIVE_HOUR_MIN: u64 = 300;
const WEEK_MIN: u64 = 10080;

#[derive(Serialize, Clone)]
pub struct QuotaGroup {
    pub name: String,
    pub windows: Vec<UsageWindow>,
}

/// 다른 게이지와 같은 모양 { windows, plan, mtimeMs, error } 에 그룹별 상세(groups)를 더한다.
/// windows 는 윈도우(5시간·주간)마다 가장 적게 남은 그룹의 값 — 소진 경고가 게이지의 목적이다.
#[derive(Serialize, Clone)]
pub struct AntigravityUsage {
    pub windows: Vec<UsageWindow>,
    pub groups: Vec<QuotaGroup>,
    pub plan: Option<String>,
    #[serde(rename = "mtimeMs")]
    pub mtime_ms: u64,
    // not_running(agy 없음) / network(실행 실패·시간 초과) / no_data. 성공이면 없음
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    #[serde(rename = "retryAtMs", skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
}

#[derive(Default)]
struct State {
    last_good: Option<AntigravityUsage>,
    error: Option<&'static str>,
    next_try_ms: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// agy 실행 파일 위치 — GUI 실행 시 PATH 를 믿을 수 없어 흔한 설치 위치를 먼저 본다.
fn agy_path() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "agy.exe" } else { "agy" };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = home_dir() {
        dirs.push(home.join(".local").join("bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    dirs.into_iter().map(|d| d.join(exe)).find(|p| p.is_file())
}

/// Antigravity CLI(agy) 설치 여부 — 실행 파일이나 CLI 가 만드는 상태 디렉토리로 판단한다.
pub fn is_installed() -> bool {
    home_dir().is_some_and(|h| h.join(".gemini").join("antigravity-cli").is_dir()) || agy_path().is_some()
}

fn window_minutes(w: &str) -> Option<u64> {
    match w {
        "5h" => Some(FIVE_HOUR_MIN),
        "weekly" => Some(WEEK_MIN),
        _ => None,
    }
}

/// `agy usage --json` 응답 → 표시용 사용량. 인식 가능한 버킷이 하나도 없으면 None.
fn parse(v: &serde_json::Value, now: u64) -> Option<AntigravityUsage> {
    let groups: Vec<QuotaGroup> = v
        .get("command")?
        .get("data")?
        .get("groups")?
        .as_array()?
        .iter()
        .filter_map(|g| {
            let mut windows: Vec<UsageWindow> = g
                .get("buckets")?
                .as_array()?
                .iter()
                .filter_map(|b| {
                    let minutes = window_minutes(b.get("window")?.as_str()?)?;
                    // proto 기반 JSON 은 기본값 0 을 생략할 수 있다 — 필드가 없으면 소진(0 남음)으로 본다
                    let left = b.get("remaining_fraction").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    Some(UsageWindow {
                        window_minutes: minutes,
                        used_percent: ((1.0 - left) * 100.0).clamp(0.0, 100.0),
                        // 아직 안 쓴 그룹은 리셋 시각이 1970-01-01 로 온다 — 없음으로 본다
                        resets_at: b
                            .get("reset_time")
                            .and_then(|x| x.as_str())
                            .and_then(rfc3339_secs)
                            .filter(|&t| t > 0),
                    })
                })
                .collect();
            if windows.is_empty() {
                return None;
            }
            windows.sort_by_key(|w| w.window_minutes);
            let name = g.get("name").and_then(|x| x.as_str()).unwrap_or("?").to_string();
            Some(QuotaGroup { name, windows })
        })
        .collect();
    if groups.is_empty() {
        return None;
    }
    let mut windows: Vec<UsageWindow> = Vec::new();
    for w in groups.iter().flat_map(|g| g.windows.iter()) {
        match windows.iter_mut().find(|x| x.window_minutes == w.window_minutes) {
            Some(x) if w.used_percent > x.used_percent => *x = w.clone(),
            Some(_) => {}
            None => windows.push(w.clone()),
        }
    }
    windows.sort_by_key(|w| w.window_minutes);
    Some(AntigravityUsage { windows, groups, plan: None, mtime_ms: now, error: None, retry_at_ms: None })
}

/// `agy usage --json` 의 stdout. 멈춘 프로세스가 폴링을 붙잡지 않게 시간 제한을 둔다.
fn run_cli(agy: &PathBuf) -> Option<String> {
    let mut cmd = Command::new(agy);
    cmd.args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // 파이프가 차서 자식이 멈추지 않도록 따로 읽는다
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        stdout.read_to_string(&mut s).ok().map(|_| s)
    });
    let deadline = now_ms() + CLI_TIMEOUT_MS;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if now_ms() < deadline => std::thread::sleep(std::time::Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().ok().flatten()?;
    status.filter(|s| s.success())?;
    Some(out)
}

fn fetch(now: u64) -> Result<AntigravityUsage, &'static str> {
    let agy = agy_path().ok_or("not_running")?;
    let out = run_cli(&agy).ok_or("network")?;
    let v: serde_json::Value = serde_json::from_str(out.trim()).map_err(|_| "no_data")?;
    parse(&v, now).ok_or("no_data")
}

/// 리셋 시각이 지난 윈도우는 회복된 것이므로 0% 로 보낸다
fn reset_passed(ws: &mut [UsageWindow], now_secs: u64) {
    for w in ws {
        if w.resets_at.is_some_and(|t| t <= now_secs) {
            w.used_percent = 0.0;
            w.resets_at = None;
        }
    }
}

fn view(st: &State, now_secs: u64) -> AntigravityUsage {
    let mut u = st.last_good.clone().unwrap_or(AntigravityUsage {
        windows: Vec::new(),
        groups: Vec::new(),
        plan: None,
        mtime_ms: 0,
        error: None,
        retry_at_ms: None,
    });
    reset_passed(&mut u.windows, now_secs);
    for g in &mut u.groups {
        reset_passed(&mut g.windows, now_secs);
    }
    u.error = st.error;
    u.retry_at_ms = st.error.map(|_| st.next_try_ms);
    u
}

#[tauri::command]
pub async fn antigravity_usage() -> Option<AntigravityUsage> {
    let now = now_ms();
    {
        let mut g = plock(&STATE);
        let st = g.get_or_insert_with(State::default);
        if now < st.next_try_ms {
            return Some(view(st, now / 1000));
        }
        // 동시 폴링의 중복 호출 방지 — CLI 는 수 초 걸리므로 그보다 길게 잡는다
        st.next_try_ms = now + CLI_TIMEOUT_MS + RETRY_MS;
    }
    let res = tauri::async_runtime::spawn_blocking(move || fetch(now))
        .await
        .unwrap_or(Err("network"));
    let mut g = plock(&STATE);
    let st = g.get_or_insert_with(State::default);
    let now = now_ms();
    match res {
        Ok(u) => {
            st.last_good = Some(u);
            st.error = None;
            st.next_try_ms = now + OK_INTERVAL_MS;
        }
        Err(e) => {
            st.error = Some(e);
            st.next_try_ms = now + RETRY_MS;
        }
    }
    Some(view(st, now / 1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_groups_and_takes_worst_per_window() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"command":{"data":{"groups":[
              {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":0.8,"reset_time":"2026-12-03T01:06:24Z"},
                {"window":"5h","remaining_fraction":0.5,"reset_time":"2026-11-26T06:06:24Z"}]},
              {"name":"Claude and GPT models","buckets":[
                {"window":"weekly","remaining_fraction":0.3},
                {"window":"5h"}]}]}}}"#,
        )
        .unwrap();
        let u = parse(&v, 1).unwrap();
        assert_eq!(u.groups.len(), 2);
        assert_eq!(u.windows.len(), 2);
        assert_eq!(u.windows[0].window_minutes, FIVE_HOUR_MIN);
        assert_eq!(u.windows[0].used_percent, 100.0);
        assert_eq!(u.windows[1].window_minutes, WEEK_MIN);
        assert!((u.windows[1].used_percent - 70.0).abs() < 1e-9);
        // remaining_fraction 생략 = 소진 (100% 사용) → 5시간 최악값도 이 그룹
        assert_eq!(u.groups[1].windows[0].used_percent, 100.0);
    }

    #[test]
    fn parses_cli_json_and_drops_epoch_reset() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
              {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-10T16:18:11Z"},
                {"window":"5h","remaining_fraction":1,"reset_time":"2026-12-04T12:14:37Z"}]},
              {"name":"Claude and GPT models","buckets":[
                {"window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},
                {"window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#,
        )
        .unwrap();
        let u = parse(&v, 1).unwrap();
        assert_eq!(u.groups[0].name, "Gemini Models");
        assert!((u.windows[1].used_percent - 25.0).abs() < 1e-9);
        assert!(u.groups[0].windows[0].resets_at.is_some());
        assert!(u.groups[1].windows.iter().all(|w| w.resets_at.is_none()));
    }

    #[test]
    fn empty_response_is_none() {
        let v: serde_json::Value = serde_json::from_str(r#"{"command":{"data":{"groups":[]}}}"#).unwrap();
        assert!(parse(&v, 1).is_none());
    }
}
