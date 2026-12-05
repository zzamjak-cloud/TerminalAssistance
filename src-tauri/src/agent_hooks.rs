// Claude·Codex 밖의 에이전트 허가 대기 감지 연동 — Gemini CLI·Copilot CLI 는 명령 훅, opencode 는 플러그인.
// 모두 Claude 훅과 같은 상태 파일(~/.terminal-assistance/hooks/state/<TA_SESSION_ID>.json)에
// {state, ts, sid, agent} 를 쓴다. 상태 판정(pty.rs)·이어하기(resume.rs)는 그 파일만 본다.
// 설치는 opt-in: Gemini 는 settings.json 에 병합(.bak-ta 백업), Copilot·opencode 는 우리 파일 하나만 둔다.
use crate::hooks::{atomic_write, home, hooks_dir, MARKER};
use crate::i18n::{tr, trf};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

/// 범용 수신기 (macOS/Linux): `ta-agent-hook.sh <agent> <busy|done|waiting|end>`.
/// waiting 은 알림 본문에 permission 이 있을 때만 (유휴 알림 등은 무시). 어떤 실패도 도구를 막지 않게 항상 exit 0
const AGENT_HOOK_SH: &str = r#"#!/bin/bash
# Terminal Assistance — 에이전트 상태 훅 수신기 ta-hook (자동 생성 파일, 수정하지 말 것)
[ -n "$TA_SESSION_ID" ] || exit 0
case "$TA_SESSION_ID" in *[!A-Za-z0-9_-]*) exit 0 ;; esac
agent="$1"
want="$2"
input=$(cat)
sid=$(printf '%s' "$input" | sed -nE 's/.*"session(_id|Id)"[[:space:]]*:[[:space:]]*"([A-Za-z0-9_-]*)".*/\2/p' | head -1)
dir="$HOME/.terminal-assistance/hooks/state"
file="$dir/$TA_SESSION_ID.json"
write_state() {
  mkdir -p "$dir" 2>/dev/null
  ts=$(($(date +%s) * 1000))
  tmp="$file.tmp.$$"
  printf '{"state":"%s","ts":%s,"sid":"%s","agent":"%s"}' "$1" "$ts" "$sid" "$agent" > "$tmp" 2>/dev/null && mv -f "$tmp" "$file" 2>/dev/null
}
case "$want" in
  busy|done) write_state "$want" ;;
  waiting) printf '%s' "$input" | grep -qi 'permission' && write_state waiting ;;
  end) rm -f "$file" 2>/dev/null ;;
esac
exit 0
"#;

/// 범용 수신기 (Windows). AGENT_HOOK_SH 와 같은 동작
const AGENT_HOOK_PS1: &str = r#"# Terminal Assistance — 에이전트 상태 훅 수신기 ta-hook (자동 생성 파일, 수정하지 말 것)
try {
  if (-not $env:TA_SESSION_ID -or $env:TA_SESSION_ID -notmatch '^[A-Za-z0-9_-]+$') { exit 0 }
  $agent = $args[0]
  $want = $args[1]
  $ms = New-Object System.IO.MemoryStream
  [Console]::OpenStandardInput().CopyTo($ms)
  $inp = [System.Text.Encoding]::UTF8.GetString($ms.ToArray())
  $j = $inp | ConvertFrom-Json
  $sid = "$($j.session_id)"
  if (-not $sid) { $sid = "$($j.sessionId)" }
  if ($sid -notmatch '^[A-Za-z0-9_-]*$') { $sid = "" }
  $dir = Join-Path $env:USERPROFILE ".terminal-assistance\hooks\state"
  $file = Join-Path $dir "$($env:TA_SESSION_ID).json"
  function Write-State($s) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $ts = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $tmp = "$file.tmp.$PID"
    $body = "{""state"":""$s"",""ts"":$ts,""sid"":""$sid"",""agent"":""$agent""}"
    [System.IO.File]::WriteAllText($tmp, $body, (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -Force $tmp $file
  }
  switch ($want) {
    "busy" { Write-State "busy" }
    "done" { Write-State "done" }
    "waiting" { if ($inp -match "permission") { Write-State "waiting" } }
    "end" { Remove-Item -Force $file -ErrorAction SilentlyContinue }
  }
} catch {}
exit 0
"#;

fn script_path(home: &PathBuf) -> PathBuf {
    hooks_dir(home).join(if cfg!(windows) { "ta-agent-hook.ps1" } else { "ta-agent-hook.sh" })
}

fn write_script(home: &PathBuf) -> Result<(), String> {
    let path = script_path(home);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    // PowerShell 5.1 은 BOM 없는 스크립트를 ANSI 로 읽어 한글 주석이 다음 줄을 삼킨다
    let body = if cfg!(windows) { format!("\u{feff}{AGENT_HOOK_PS1}") } else { AGENT_HOOK_SH.to_string() };
    fs::write(&path, body).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

fn unix_cmd(home: &PathBuf, agent: &str, want: &str) -> String {
    format!("\"{}\" {agent} {want}", hooks_dir(home).join("ta-agent-hook.sh").display())
}

fn ps_cmd(home: &PathBuf, agent: &str, want: &str) -> String {
    format!(
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"{}\" {agent} {want}",
        hooks_dir(home).join("ta-agent-hook.ps1").display()
    )
}

fn os_cmd(home: &PathBuf, agent: &str, want: &str) -> String {
    if cfg!(windows) { ps_cmd(home, agent, want) } else { unix_cmd(home, agent, want) }
}

// ── Gemini CLI: ~/.gemini/settings.json 의 hooks 에 병합 ──

/// (이벤트, 수신기에 넘길 상태). 응답 시작·도구 실행 후 = 작업 중, 응답 끝 = 완료, 허가 알림 = 대기
const GEMINI_EVENTS: [(&str, &str); 5] = [
    ("BeforeAgent", "busy"),
    ("AfterTool", "busy"),
    ("AfterAgent", "done"),
    ("Notification", "waiting"),
    ("SessionEnd", "end"),
];

fn gemini_settings(home: &PathBuf) -> PathBuf {
    home.join(".gemini").join("settings.json")
}

fn install_gemini(home: &PathBuf) -> Result<(), String> {
    write_script(home)?;
    let path = gemini_settings(home);
    let mut root: Value = if path.exists() {
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        // 깨진 JSON(또는 주석이 든 JSON)은 덮어쓰지 않는다
        serde_json::from_str(&text).map_err(|e| trf("settings.json 파싱 실패 (설치 중단): {e}", &[("e", &e)]))?
    } else {
        json!({})
    };
    if path.exists() {
        let _ = fs::copy(&path, path.with_extension("json.bak-ta"));
    }
    let obj = root.as_object_mut().ok_or(tr("settings.json 루트가 객체가 아닙니다"))?;
    let hooks = obj.entry("hooks").or_insert(json!({}));
    let hooks = hooks.as_object_mut().ok_or(tr("settings.json 의 hooks 가 객체가 아닙니다"))?;
    for (ev, want) in GEMINI_EVENTS {
        let arr = hooks.entry(ev).or_insert(json!([]));
        let arr = arr.as_array_mut().ok_or_else(|| trf("hooks.{ev} 가 배열이 아닙니다", &[("ev", &ev)]))?;
        arr.retain(|e| !e.to_string().contains(MARKER));
        arr.push(json!({ "hooks": [{ "type": "command", "name": MARKER, "command": os_cmd(home, "gemini", want) }] }));
    }
    atomic_write(&path, &serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?)
}

fn uninstall_gemini(home: &PathBuf) -> Result<(), String> {
    let path = gemini_settings(home);
    let Ok(text) = fs::read_to_string(&path) else { return Ok(()) };
    let mut root: Value = serde_json::from_str(&text).map_err(|_| tr("settings.json 파싱 실패 (제거 중단)").to_string())?;
    let mut changed = false;
    if let Some(hooks) = root.get_mut("hooks").and_then(|h| h.as_object_mut()) {
        for (ev, _) in GEMINI_EVENTS {
            if let Some(arr) = hooks.get_mut(ev).and_then(|a| a.as_array_mut()) {
                let before = arr.len();
                arr.retain(|e| !e.to_string().contains(MARKER));
                changed |= arr.len() != before;
                if arr.is_empty() {
                    hooks.remove(ev);
                }
            }
        }
        if hooks.is_empty() {
            root.as_object_mut().map(|o| o.remove("hooks"));
        }
    }
    if changed {
        atomic_write(&path, &serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?)?;
    }
    Ok(())
}

fn gemini_installed(home: &PathBuf) -> bool {
    fs::read_to_string(gemini_settings(home)).is_ok_and(|t| t.contains(MARKER))
}

// ── Copilot CLI: ~/.copilot/hooks/ta-status.json (우리 파일 하나) ──

const COPILOT_EVENTS: [(&str, &str); 5] = [
    ("userPromptSubmitted", "busy"),
    ("postToolUse", "busy"),
    ("agentStop", "done"),
    ("notification", "waiting"),
    ("sessionEnd", "end"),
];

fn copilot_file(home: &PathBuf) -> PathBuf {
    let base = std::env::var_os("COPILOT_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".copilot"));
    base.join("hooks").join("ta-status.json")
}

fn copilot_config(home: &PathBuf) -> Value {
    let mut hooks = serde_json::Map::new();
    for (ev, want) in COPILOT_EVENTS {
        let mut entry = json!({
            "type": "command",
            "bash": unix_cmd(home, "copilot", want),
            "powershell": ps_cmd(home, "copilot", want),
            "timeoutSec": 10
        });
        // 알림은 허가 요청만 받는다 (작업 완료·유휴 알림 본문에 permission 이 섞여도 오판하지 않게)
        if ev == "notification" {
            entry["matcher"] = json!("permission_prompt");
        }
        hooks.insert(ev.to_string(), json!([entry]));
    }
    json!({ "version": 1, "hooks": hooks })
}

fn install_copilot(home: &PathBuf) -> Result<(), String> {
    write_script(home)?;
    atomic_write(&copilot_file(home), &serde_json::to_string_pretty(&copilot_config(home)).map_err(|e| e.to_string())?)
}

fn uninstall_copilot(home: &PathBuf) -> Result<(), String> {
    let path = copilot_file(home);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn copilot_installed(home: &PathBuf) -> bool {
    copilot_file(home).is_file()
}

// ── opencode: ~/.config/opencode/plugins/ta-status.js (우리 파일 하나) ──
// opencode 안에서 도는 플러그인이 이벤트를 받아 상태 파일을 직접 쓴다. 하위 에이전트 세션도 같은 탭에서
// 돌므로, 세션별 작업 중·허가 대기를 모아 '하나라도 대기면 대기, 하나라도 작업 중이면 작업 중'으로 낸다.
const OPENCODE_PLUGIN: &str = r#"// Terminal Assistance — opencode 상태 플러그인 ta-hook (자동 생성 파일, 수정하지 말 것)
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export const TerminalAssistanceStatus = async () => {
  const tab = process.env.TA_SESSION_ID;
  if (!tab || !/^[A-Za-z0-9_-]+$/.test(tab)) return {};
  const dir = path.join(os.homedir(), ".terminal-assistance", "hooks", "state");
  const subDir = path.join(os.homedir(), ".terminal-assistance", "hooks", "subagents", tab);
  const file = path.join(dir, tab + ".json");
  const busy = new Set();
  const asking = new Map(); // 허가 요청 id → 세션 id
  const children = new Map(); // 자식 세션 id → { name, startedAt }
  let main = "";
  const safeId = (s) => String(s || "").replace(/[^A-Za-z0-9_-]/g, "").slice(0, 128);
  const write = () => {
    const state = asking.size ? "waiting" : busy.size ? "busy" : "done";
    try {
      fs.mkdirSync(dir, { recursive: true });
      const tmp = file + ".tmp." + process.pid;
      fs.writeFileSync(tmp, JSON.stringify({ state, ts: Date.now(), sid: main, agent: "opencode" }));
      fs.renameSync(tmp, file);
    } catch {}
  };
  const writeSub = (sid, state) => {
    const id = safeId(sid);
    if (!id || !children.has(sid)) return;
    const meta = children.get(sid);
    try {
      fs.mkdirSync(subDir, { recursive: true });
      const sf = path.join(subDir, id + ".json");
      const tmp = sf + ".tmp." + process.pid;
      const now = Date.now();
      fs.writeFileSync(tmp, JSON.stringify({
        id, name: meta.name || id, role: "subagent", state, detail: "",
        startedAt: meta.startedAt || now, updatedAt: now, source: "opencode",
      }));
      fs.renameSync(tmp, sf);
    } catch {}
  };
  const removeSub = (sid) => {
    const id = safeId(sid);
    if (!id) return;
    try { fs.unlinkSync(path.join(subDir, id + ".json")); } catch {}
  };
  // 이어하기 대상 = 가장 최근에 일한 최상위 세션 (/new 로 새 대화를 열면 그쪽으로 바뀐다)
  const note = (sid) => {
    if (sid && !children.has(sid) && /^[A-Za-z0-9_-]+$/.test(sid)) main = sid;
  };
  // opencode 가 끝나면 상태 파일을 지운다 — 남아 있으면 이 탭의 다음 셸 작업까지 에이전트 작업으로 보인다.
  // (SIGINT 처리기는 opencode 자신의 Ctrl+C 처리를 가릴 수 있어 걸지 않는다)
  process.on("exit", () => {
    try { fs.unlinkSync(file); } catch {}
    try { fs.rmSync(subDir, { recursive: true, force: true }); } catch {}
  });
  return {
    event: async ({ event }) => {
      try {
        const p = event.properties || {};
        const info = p.info || {};
        switch (event.type) {
          case "session.created":
          case "session.updated":
            if (info.parentID && info.id) {
              const prev = children.get(info.id);
              children.set(info.id, {
                name: info.title || (prev && prev.name) || info.id,
                startedAt: (prev && prev.startedAt) || Date.now(),
              });
              if (event.type === "session.created") writeSub(info.id, "running");
            }
            return;
          case "session.status": {
            const t = p.status && p.status.type;
            if (t === "busy" || t === "retry") {
              note(p.sessionID);
              busy.add(p.sessionID);
              if (children.has(p.sessionID)) writeSub(p.sessionID, "running");
            }
            else if (t === "idle") {
              busy.delete(p.sessionID);
              if (children.has(p.sessionID)) writeSub(p.sessionID, "idle");
            }
            else return;
            break;
          }
          case "session.idle":
            busy.delete(p.sessionID);
            for (const [k, s] of asking) if (s === p.sessionID) asking.delete(k);
            if (children.has(p.sessionID)) writeSub(p.sessionID, "idle");
            break;
          case "permission.asked":
          case "permission.updated":
            asking.set(p.id || p.requestID || p.sessionID, p.sessionID);
            if (children.has(p.sessionID)) writeSub(p.sessionID, "waiting");
            break;
          case "permission.replied": {
            const reqId = p.requestID || p.permissionID || p.id;
            const targetSid = asking.get(reqId);
            asking.delete(reqId);
            if (targetSid && children.has(targetSid)) writeSub(targetSid, busy.has(targetSid) ? "running" : "idle");
            break;
          }
          case "session.deleted":
            if (children.has(info.id)) {
              children.delete(info.id);
              busy.delete(info.id);
              removeSub(info.id);
              break;
            }
            if (info.id === main) {
              try { fs.unlinkSync(file); } catch {}
              try { fs.rmSync(subDir, { recursive: true, force: true }); } catch {}
              return;
            }
            return;
          default:
            return;
        }
        write();
      } catch {}
    },
  };
};
"#;

fn opencode_file(home: &PathBuf) -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    base.join("opencode").join("plugins").join("ta-status.js")
}

fn install_opencode(home: &PathBuf) -> Result<(), String> {
    atomic_write(&opencode_file(home), OPENCODE_PLUGIN)
}

fn uninstall_opencode(home: &PathBuf) -> Result<(), String> {
    match fs::remove_file(opencode_file(home)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn opencode_installed(home: &PathBuf) -> bool {
    opencode_file(home).is_file()
}

// ── IPC ──

pub fn status() -> Value {
    let Ok(home) = home() else { return json!({}) };
    json!({
        "gemini": gemini_installed(&home),
        "copilot": copilot_installed(&home),
        "opencode": opencode_installed(&home),
    })
}

/// 앱 업데이트로 수신기 스크립트·플러그인이 바뀌었을 수 있다 — 설치된 연동이 있으면 다시 쓴다
pub fn refresh_script() {
    if let Ok(home) = home() {
        if gemini_installed(&home) || copilot_installed(&home) {
            let _ = write_script(&home);
        }
        if opencode_installed(&home) {
            let _ = install_opencode(&home);
        }
    }
}

#[tauri::command]
pub fn set_agent_hooks(agent: String, enable: bool) -> Result<(), String> {
    let home = home()?;
    match (agent.as_str(), enable) {
        ("gemini", true) => install_gemini(&home),
        ("gemini", false) => uninstall_gemini(&home),
        ("copilot", true) => install_copilot(&home),
        ("copilot", false) => uninstall_copilot(&home),
        ("opencode", true) => install_opencode(&home),
        ("opencode", false) => uninstall_opencode(&home),
        _ => Err(format!("unknown agent: {agent}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_home(tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("ta-ah-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&h);
        fs::create_dir_all(&h).unwrap();
        h
    }

    #[test]
    fn gemini_merge_keeps_user_hooks_and_removes_only_ours() {
        let home = tmp_home("gemini");
        let path = gemini_settings(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"model":{"name":"pro"},"hooks":{"AfterAgent":[{"hooks":[{"type":"command","command":"mine"}]}]}}"#).unwrap();
        install_gemini(&home).unwrap();
        install_gemini(&home).unwrap(); // 두 번 설치해도 한 번만
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["model"]["name"], "pro");
        assert_eq!(v["hooks"]["AfterAgent"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["Notification"].as_array().unwrap().len(), 1);
        assert!(gemini_installed(&home));
        assert!(path.with_extension("json.bak-ta").exists());
        uninstall_gemini(&home).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["hooks"]["AfterAgent"].as_array().unwrap().len(), 1, "사용자 훅은 남는다");
        assert!(v["hooks"].get("Notification").is_none());
        assert!(!gemini_installed(&home));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn gemini_refuses_broken_settings() {
        let home = tmp_home("gemini-bad");
        let path = gemini_settings(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ // 주석\n}").unwrap();
        assert!(install_gemini(&home).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ // 주석\n}");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn copilot_and_opencode_files() {
        let home = tmp_home("files");
        install_copilot(&home).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(copilot_file(&home)).unwrap()).unwrap();
        assert_eq!(v["version"], 1);
        assert!(v["hooks"]["notification"][0]["bash"].as_str().unwrap().ends_with("copilot waiting"));
        uninstall_copilot(&home).unwrap();
        uninstall_copilot(&home).unwrap(); // 없어도 오류 아님
        assert!(!copilot_installed(&home));
        install_opencode(&home).unwrap();
        assert!(opencode_installed(&home));
        uninstall_opencode(&home).unwrap();
        assert!(!opencode_installed(&home));
        let _ = fs::remove_dir_all(&home);
    }

    /// 수신기 스크립트를 실제로 돌려 상태 파일 내용을 확인한다 (bash 필요)
    #[cfg(unix)]
    #[test]
    fn receiver_writes_state() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let home = tmp_home("recv");
        write_script(&home).unwrap();
        let run = |want: &str, input: &str| {
            let mut c = Command::new(script_path(&home))
                .args(["gemini", want])
                .env("HOME", &home)
                .env("TA_SESSION_ID", "tab-1")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            assert!(c.wait().unwrap().success());
        };
        let state = || -> Value {
            let p = home.join(".terminal-assistance/hooks/state/tab-1.json");
            fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
        };
        run("busy", r#"{"session_id":"ae8e03ca-3ebb-4ad3-8187-b4faafd6abc3","hook_event_name":"BeforeAgent"}"#);
        assert_eq!(state()["state"], "busy");
        assert_eq!(state()["agent"], "gemini");
        assert_eq!(state()["sid"], "ae8e03ca-3ebb-4ad3-8187-b4faafd6abc3");
        run("waiting", r#"{"sessionId":"x","notification_type":"idle"}"#);
        assert_eq!(state()["state"], "busy", "허가 요청이 아닌 알림은 무시");
        run("waiting", r#"{"sessionId":"x","notification_type":"ToolPermission"}"#);
        assert_eq!(state()["state"], "waiting");
        assert_eq!(state()["sid"], "x", "camelCase sessionId 도 읽는다");
        run("busy", r#"{"session_id":"a\";rm -rf /"}"#);
        assert_eq!(state()["sid"], "", "허용되지 않는 문자가 든 id 는 버린다");
        run("end", "{}");
        assert!(state().is_null());
        let _ = fs::remove_dir_all(&home);
    }
}
