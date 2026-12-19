// OSC 133 셸 통합 — zsh·bash 세션에 프롬프트/명령 경계 표식을 심는다.
// 스크립트는 바이너리에 임베드해 시작 시 `<앱 데이터>/shell-integration/` 에 써 둔다.
// 모든 실패는 '주입 없이 기존 방식으로 셸 실행'으로 떨어진다 — 사용자의 셸 시작을 깨뜨리지 않는 것이 최우선.
//   - zsh: ZDOTDIR 를 우리 폴더로 지정, 그 폴더의 .zshenv/.zprofile/.zshrc 가 사용자의 원래 파일을 대신 읽고
//          마지막에 ZDOTDIR 를 사용자 값으로 되돌린다 (스크립트 본문은 shell-integration/zsh 참고)
//   - bash: 로그인 셸(-l)은 --init-file 을 무시하므로 -l 대신 --init-file 로 띄운다
//   - 그 외 셸·Windows 는 주입하지 않는다 (셸이 스스로 133 을 내면 pty.rs 가 인식만 한다)
use portable_pty::CommandBuilder;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILES: [(&str, &str); 5] = [
    ("zsh/.zshenv", include_str!("../shell-integration/zsh/.zshenv")),
    ("zsh/.zprofile", include_str!("../shell-integration/zsh/.zprofile")),
    ("zsh/.zshrc", include_str!("../shell-integration/zsh/.zshrc")),
    ("zsh/ta-integration.zsh", include_str!("../shell-integration/zsh/ta-integration.zsh")),
    ("bash/ta-init.bash", include_str!("../shell-integration/bash/ta-init.bash")),
];

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// 앱 시작 시 1회 — 스크립트를 써 둔다. 하나라도 실패하면 통합을 쓰지 않는다
pub fn init(data_dir: &Path) {
    let dir = data_dir.join("shell-integration");
    if install_into(&dir).is_ok() {
        let _ = DIR.set(dir);
    }
}

/// 새 세션이 쓸 스크립트 폴더 (설치 실패 시 None)
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// 내용이 다를 때만 쓴다 — 매 실행마다 mtime 을 건드리지 않는다
fn install_into(dir: &Path) -> std::io::Result<()> {
    for (rel, body) in FILES {
        let path = dir.join(rel);
        if std::fs::read_to_string(&path).is_ok_and(|cur| cur == body) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, body)?;
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Kind {
    Zsh,
    Bash,
}

/// 주입 대상 셸인가 — 실행 파일 이름이 정확히 zsh / bash 일 때만 (fish·pwsh·사용자 지정은 제외)
fn kind_of(program: &str) -> Option<Kind> {
    if cfg!(windows) {
        return None;
    }
    match program.rsplit('/').next()? {
        "zsh" => Some(Kind::Zsh),
        "bash" => Some(Kind::Bash),
        _ => None,
    }
}

/// 셸 실행 명령을 만든다. integration 이 Some(폴더)이고 그 안에 스크립트가 실제로 있을 때만 주입하고,
/// 아니면 base_args 그대로 띄운다. orig_zdotdir 는 앱 프로세스가 물려받은 ZDOTDIR (보통 없음).
pub fn command(program: &str, base_args: &[&str], integration: Option<&Path>, orig_zdotdir: Option<&str>) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(program);
    let injected = integration.and_then(|dir| inject(&mut cmd, program, dir, orig_zdotdir));
    if injected.is_none() {
        for a in base_args {
            cmd.arg(a);
        }
    }
    cmd
}

fn inject(cmd: &mut CommandBuilder, program: &str, dir: &Path, orig_zdotdir: Option<&str>) -> Option<()> {
    match kind_of(program)? {
        Kind::Zsh => {
            let zdir = dir.join("zsh");
            if !zdir.join(".zshrc").is_file() {
                return None;
            }
            // 이미 우리 폴더를 가리키는 값(중첩 실행)은 '원래 없음' 으로 본다
            let orig = orig_zdotdir.filter(|z| Path::new(z) != zdir).unwrap_or("");
            cmd.env("ZDOTDIR", &zdir);
            cmd.env("TA_ORIG_ZDOTDIR", orig);
            cmd.arg("-l");
            Some(())
        }
        Kind::Bash => {
            let init = dir.join("bash").join("ta-init.bash");
            if !init.is_file() {
                return None;
            }
            cmd.arg("--init-file");
            cmd.arg(&init);
            cmd.arg("-i");
            Some(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portable_pty::{native_pty_system, PtySize};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ta-shint-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn args_of(cmd: &CommandBuilder) -> Vec<String> {
        cmd.get_argv().iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn only_zsh_and_bash_are_injected() {
        let d = tmp("kind");
        install_into(&d).unwrap();
        for p in ["/usr/bin/fish", "pwsh", "/opt/custom/sh", "/bin/zsh.exe"] {
            let c = command(p, &["-l"], Some(&d), None);
            assert_eq!(args_of(&c), vec!["-l"], "{p} 는 주입하지 않는다");
            assert!(c.get_env("ZDOTDIR").is_none());
        }
        let z = command("/bin/zsh", &["-l"], Some(&d), None);
        assert_eq!(args_of(&z), vec!["-l"]);
        assert_eq!(z.get_env("ZDOTDIR").unwrap(), d.join("zsh").as_os_str());
        assert_eq!(z.get_env("TA_ORIG_ZDOTDIR").unwrap(), "");
        let b = command("/bin/bash", &["-l"], Some(&d), None);
        let a = args_of(&b);
        assert_eq!((a[0].as_str(), a[2].as_str()), ("--init-file", "-i"));
        assert!(a[1].ends_with("bash/ta-init.bash"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_scripts_fall_back_to_plain_launch() {
        let gone = std::env::temp_dir().join("ta-shint-does-not-exist-xyz");
        for p in ["/bin/zsh", "/bin/bash"] {
            let c = command(p, &["-l"], Some(&gone), None);
            assert_eq!(args_of(&c), vec!["-l"]);
            assert!(c.get_env("ZDOTDIR").is_none());
            let c = command(p, &["-l"], None, None);
            assert_eq!(args_of(&c), vec!["-l"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn orig_zdotdir_is_forwarded_unless_it_is_ours() {
        let d = tmp("zd");
        install_into(&d).unwrap();
        let c = command("/bin/zsh", &["-l"], Some(&d), Some("/home/u/.config/zsh"));
        assert_eq!(c.get_env("TA_ORIG_ZDOTDIR").unwrap(), "/home/u/.config/zsh");
        let ours = d.join("zsh");
        let c = command("/bin/zsh", &["-l"], Some(&d), Some(ours.to_str().unwrap()));
        assert_eq!(c.get_env("TA_ORIG_ZDOTDIR").unwrap(), "");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn install_is_idempotent() {
        let d = tmp("inst");
        install_into(&d).unwrap();
        let p = d.join("zsh/.zshrc");
        let m1 = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        install_into(&d).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), m1, "같은 내용이면 다시 쓰지 않는다");
        let _ = std::fs::remove_dir_all(&d);
    }

    // ── 실제 PTY ──

    struct Session {
        out: Arc<Mutex<Vec<u8>>>,
        writer: Box<dyn Write + Send>,
        child: Box<dyn portable_pty::Child + Send + Sync>,
        _master: Box<dyn portable_pty::MasterPty + Send>,
    }

    impl Session {
        fn start(mut cmd: CommandBuilder, home: &Path) -> Option<Session> {
            let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 }).ok()?;
            cmd.cwd(home);
            cmd.env("HOME", home);
            cmd.env("TERM", "xterm-256color");
            cmd.env("LANG", "en_US.UTF-8");
            if cmd.get_env("ZDOTDIR").is_none() {
                cmd.env_remove("ZDOTDIR"); // 개발자 셸에서 물려받은 값이 비교를 흐리지 않게 (주입한 값은 유지)
            }
            cmd.env_remove("HISTFILE");
            cmd.env_remove("PROMPT_COMMAND");
            let child = pair.slave.spawn_command(cmd).ok()?;
            drop(pair.slave);
            let mut reader = pair.master.try_clone_reader().ok()?;
            let writer = pair.master.take_writer().ok()?;
            let out = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&out);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
            Some(Session { out, writer, child, _master: pair.master })
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
        }

        /// needle 이 from 이후 출력에 나타날 때까지 기다린다. 나타난 뒤의 위치(끝)를 돌려준다
        fn wait(&self, needle: &str, from: usize) -> Option<usize> {
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                let t = self.text();
                if let Some(i) = t.get(from..).and_then(|s| s.find(needle)) {
                    return Some(from + i + needle.len());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        }

        fn send(&mut self, line: &str) {
            self.writer.write_all(line.as_bytes()).unwrap();
            self.writer.flush().unwrap();
        }

        /// 프로브 출력(`X<값>X`)이 나올 때까지 기다린다
        fn probe(&self) -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(v) = probe_value(&self.text()) {
                    return Some(v);
                }
                if Instant::now() > deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn finish(mut self) -> String {
            self.send("exit\n");
            std::thread::sleep(Duration::from_millis(200));
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.text()
        }
    }

    /// `X<값>X` 형태로 찍힌 마지막 값 — 입력 에코(`%s` 가 그대로 보이는 줄)는 건너뛴다
    fn probe_value(text: &str) -> Option<String> {
        let mut best = None;
        let mut rest = text;
        while let Some(i) = rest.find("X<") {
            let after = &rest[i + 2..];
            let Some(j) = after.find(">X") else { break };
            let v = &after[..j];
            if !v.contains("%s") {
                best = Some(v.to_string());
            }
            rest = &after[j + 2..];
        }
        best
    }

    fn have(bin: &str) -> bool {
        Path::new(bin).is_file()
    }

    // 프롬프트에서 ZDOTDIR|HISTFILE 을 찍어 돌려준다. integration=None 이면 주입 없이 띄운 기준값.
    // user_zdotdir 는 앱이 물려받은 ZDOTDIR (주입 없는 기준 실행에서는 셸 환경에 그대로 둔다)
    fn zsh_probe(home: &Path, integration: Option<&Path>, user_zdotdir: Option<&str>) -> Option<(String, String)> {
        let mut cmd = command("/bin/zsh", &["-l"], integration, user_zdotdir);
        if integration.is_none() {
            if let Some(z) = user_zdotdir {
                cmd.env("ZDOTDIR", z);
            }
        }
        let mut s = Session::start(cmd, home)?;
        s.wait("TA_RC_DONE", 0)?;
        std::thread::sleep(Duration::from_millis(500));
        s.send("printf 'X<%s|%s>X\\n' \"$ZDOTDIR\" \"$HISTFILE\"\n");
        let probe = s.probe();
        let all = s.finish();
        probe.map(|v| (v, all))
    }

    #[test]
    fn real_zsh_injection_respects_user_zdotdir() {
        if !have("/bin/zsh") {
            return;
        }
        let base = tmp("zsh-zd");
        let home = base.join("home");
        let integ = base.join("integ");
        let custom = base.join("custom zdot"); // 공백이 있는 경로
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        install_into(&integ).unwrap();
        std::fs::write(custom.join(".zshrc"), "PS1='%# '\necho TA_RC_DONE\n").unwrap();
        let c = custom.to_string_lossy().into_owned();
        // 1) 앱이 ZDOTDIR 를 물려받은 경우
        let Some((plain, _)) = zsh_probe(&home, None, Some(&c)) else { return };
        let (injected, _) = zsh_probe(&home, Some(&integ), Some(&c)).expect("주입 zsh");
        assert_eq!(injected, plain);
        assert!(plain.starts_with(&format!("{c}|")), "기준값이 사용자 ZDOTDIR: {plain}");
        // 2) 사용자 .zshenv 가 ZDOTDIR 를 지정하는 경우
        std::fs::write(home.join(".zshenv"), format!("export ZDOTDIR=\"{c}\"\n")).unwrap();
        let (plain, _) = zsh_probe(&home, None, None).expect("기준 zsh");
        let (injected, _) = zsh_probe(&home, Some(&integ), None).expect("주입 zsh");
        assert_eq!(injected, plain, "사용자 .zshenv 의 ZDOTDIR 도 그대로 따라간다");
        assert!(plain.starts_with(&format!("{c}|")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_zsh_injection_keeps_user_environment() {
        if !have("/bin/zsh") {
            eprintln!("zsh 가 없어 건너뜀");
            return;
        }
        let base = tmp("zsh");
        let home = base.join("home");
        let integ = base.join("integ");
        std::fs::create_dir_all(&home).unwrap();
        install_into(&integ).unwrap();
        std::fs::write(home.join(".zshenv"), "export TA_T_ENV=env1\n").unwrap();
        std::fs::write(home.join(".zprofile"), "export TA_T_PROFILE=prof1\n").unwrap();
        std::fs::write(
            home.join(".zshrc"),
            "export TA_T_MARK=alive\n\
             typeset -A TA_T_ASSOC; TA_T_ASSOC[k]=assoc_ok\n\
             PS1='%# '\n\
             precmd() { print -r -- ran >> \"$HOME/precmd.log\"; }\n\
             preexec() { print -r -- ran >> \"$HOME/preexec.log\"; }\n\
             echo TA_RC_DONE\n",
        )
        .unwrap();
        std::fs::write(home.join(".zlogin"), "export TA_T_LOGIN=login1\n").unwrap();

        let Some(base_probe) = zsh_probe(&home, None, None) else {
            eprintln!("PTY·zsh 기동 실패로 건너뜀");
            let _ = std::fs::remove_dir_all(&base);
            return;
        };
        let (base_val, _) = base_probe;

        // 주입 세션: true / false 의 종료 코드와 사용자 환경 확인
        let cmd = command("/bin/zsh", &["-l"], Some(&integ), None);
        let mut s = Session::start(cmd, &home).expect("주입 zsh 기동");
        s.wait("TA_RC_DONE", 0).expect("사용자 .zshrc 가 실행되지 않음");
        let p0 = s.wait("133;A", 0).expect("첫 프롬프트 표식(A) 없음");
        s.send("true\n");
        let p1 = s.wait("133;D;0", p0).expect("true → D;0 없음");
        s.wait("133;A", p1).expect("다음 프롬프트 A 없음");
        let c_pos = s.text().get(p0..p1).unwrap_or("").contains("133;C");
        assert!(c_pos, "명령 실행 직전 C 가 D 보다 먼저 나와야 한다");
        let p2 = s.wait("133;A", p1).unwrap();
        s.send("false\n");
        let p3 = s.wait("133;D;1", p2).expect("false → D;1 없음");
        s.wait("133;A", p3).expect("다음 프롬프트 A 없음");
        s.send("printf 'X<%s|%s|%s|%s|%s|%s>X\\n' \"$TA_T_ENV\" \"$TA_T_PROFILE\" \"$TA_T_MARK\" \"${TA_T_ASSOC[k]}\" \"$ZDOTDIR\" \"$HISTFILE\"\n");
        let probe_end = s.wait("env1|prof1|alive|assoc_ok|", p3).expect("사용자 환경 변수가 사라졌다");
        let _ = probe_end;
        let all = s.finish();
        let v = probe_value(&all).expect("프로브 값");
        let tail = v.strip_prefix("env1|prof1|alive|assoc_ok|").unwrap();
        // ZDOTDIR|HISTFILE 이 주입 없이 띄웠을 때와 같다
        assert_eq!(tail, base_val, "ZDOTDIR|HISTFILE 이 주입 여부에 따라 달라졌다");
        // 사용자 precmd/preexec 가 계속 돌았다
        let n_pre = std::fs::read_to_string(home.join("precmd.log")).unwrap_or_default().lines().count();
        let n_exec = std::fs::read_to_string(home.join("preexec.log")).unwrap_or_default().lines().count();
        assert!(n_pre >= 3, "사용자 precmd 실행 횟수 {n_pre}");
        assert!(n_exec >= 3, "사용자 preexec 실행 횟수 {n_exec}");
        assert!(all.contains("133;B"), "프롬프트 끝 표식(B)");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_zsh_starts_without_integration_dir() {
        if !have("/bin/zsh") {
            return;
        }
        let base = tmp("zsh-none");
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".zshrc"), "echo TA_RC_DONE\n").unwrap();
        let missing = base.join("no-such-dir");
        let cmd = command("/bin/zsh", &["-l"], Some(&missing), None);
        let Some(mut s) = Session::start(cmd, &home) else { return };
        assert!(s.wait("TA_RC_DONE", 0).is_some(), "통합 폴더가 없어도 셸이 정상 기동해야 한다");
        s.send("echo ALIVE_$((1+1))\n");
        assert!(s.wait("ALIVE_2", 0).is_some());
        let all = s.finish();
        assert!(!all.contains("133;"), "주입하지 않았으므로 133 표식이 없다");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn bash_probe(home: &Path, integration: Option<&Path>) -> Option<String> {
        let cmd = command("/bin/bash", &["-l"], integration, None);
        let mut s = Session::start(cmd, home)?;
        s.wait("TA_RC_DONE", 0)?;
        std::thread::sleep(Duration::from_millis(500));
        s.send("printf 'X<%s|%s>X\\n' \"$ZDOTDIR\" \"$HISTFILE\"\n");
        let v = s.probe();
        s.finish();
        v
    }

    #[test]
    fn real_bash_injection_keeps_user_environment() {
        if !have("/bin/bash") {
            eprintln!("bash 가 없어 건너뜀");
            return;
        }
        let base = tmp("bash");
        let home = base.join("home");
        let integ = base.join("integ");
        std::fs::create_dir_all(&home).unwrap();
        install_into(&integ).unwrap();
        // 로그인 셸 규칙: .bash_profile 이 있으면 .profile 은 읽지 않는다 (아래 .profile 은 읽히면 안 된다)
        std::fs::write(
            home.join(".bash_profile"),
            "export TA_T_MARK=alive\n\
             PROMPT_COMMAND='echo ran >> \"$HOME/pc.log\"'\n\
             trap 'echo dbg >> \"$HOME/dbg.log\"' DEBUG\n\
             PS1='$ '\n\
             echo TA_RC_DONE\n",
        )
        .unwrap();
        std::fs::write(home.join(".profile"), "export TA_T_WRONG=1\n").unwrap();

        let Some(base_val) = bash_probe(&home, None) else {
            eprintln!("PTY·bash 기동 실패로 건너뜀");
            let _ = std::fs::remove_dir_all(&base);
            return;
        };
        let _ = std::fs::remove_file(home.join("pc.log"));
        let _ = std::fs::remove_file(home.join("dbg.log"));

        let cmd = command("/bin/bash", &["-l"], Some(&integ), None);
        let mut s = Session::start(cmd, &home).expect("주입 bash 기동");
        s.wait("TA_RC_DONE", 0).expect(".bash_profile 이 실행되지 않음");
        let p0 = s.wait("133;A", 0).expect("첫 프롬프트 표식(A) 없음");
        s.send("true\n");
        let p1 = s.wait("133;D;0", p0).expect("true → D;0 없음");
        assert!(s.text().get(p0..p1).unwrap_or("").contains("133;C"), "C 가 D 보다 먼저");
        let p2 = s.wait("133;A", p1).expect("다음 프롬프트 A 없음");
        s.send("false\n");
        let p3 = s.wait("133;D;1", p2).expect("false → D;1 없음");
        s.wait("133;A", p3).expect("다음 프롬프트 A 없음");
        // 빈 Enter 는 D 를 내지 않는다
        let before = s.text().matches("133;D;").count();
        s.send("\n");
        s.wait("133;A", p3 + 1).expect("빈 Enter 뒤 프롬프트");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(s.text().matches("133;D;").count(), before, "빈 Enter 에 D 가 나오면 안 된다");
        s.send("printf 'X<%s|%s|%s>X\\n' \"$TA_T_MARK\" \"$TA_T_WRONG\" \"$ZDOTDIR|$HISTFILE\"\n");
        s.wait("alive||", 0).expect("사용자 환경 변수가 사라졌거나 .profile 이 잘못 읽힘");
        let all = s.finish();
        let v = probe_value(&all).unwrap();
        assert_eq!(v.strip_prefix("alive||").unwrap(), base_val, "ZDOTDIR|HISTFILE 이 주입 여부에 따라 달라졌다");
        let pc = std::fs::read_to_string(home.join("pc.log")).unwrap_or_default().lines().count();
        let dbg = std::fs::read_to_string(home.join("dbg.log")).unwrap_or_default().lines().count();
        assert!(pc >= 3, "사용자 PROMPT_COMMAND 실행 횟수 {pc}");
        assert!(dbg >= 3, "사용자 DEBUG trap 실행 횟수 {dbg}");
        assert!(all.contains("133;B"), "프롬프트 끝 표식(B)");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_bash_starts_without_integration_dir() {
        if !have("/bin/bash") {
            return;
        }
        let base = tmp("bash-none");
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".bash_profile"), "echo TA_RC_DONE\n").unwrap();
        let missing = base.join("no-such-dir");
        let cmd = command("/bin/bash", &["-l"], Some(&missing), None);
        let Some(mut s) = Session::start(cmd, &home) else { return };
        assert!(s.wait("TA_RC_DONE", 0).is_some(), "통합 폴더가 없어도 셸이 정상 기동해야 한다");
        s.send("echo ALIVE_$((1+1))\n");
        assert!(s.wait("ALIVE_2", 0).is_some());
        let all = s.finish();
        assert!(!all.contains("133;"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
