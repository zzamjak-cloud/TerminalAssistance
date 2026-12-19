// 변경 검토 — 워크트리로 병렬 실행한 에이전트의 결과를 앱 안에서 diff 로 훑고
// 커밋·push 한 뒤 GitHub PR 작성 페이지 주소까지 돌려준다.
// git 은 항상 인자 배열로 실행하고(셸 미경유), 사용자 경로는 `--` 뒤에만 둔다.
use crate::i18n::{tr, trf};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

/// diff 본문 상한 — 이 이상은 잘라서 보낸다 (웹뷰가 거대한 diff 로 멈추지 않게)
const DIFF_LIMIT: usize = 512 * 1024;
/// 미추적 파일의 추가 줄 수를 세려고 읽는 최대 크기
const COUNT_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct ReviewFile {
    pub path: String,
    /// "M" 수정 / "A" 추가 / "D" 삭제 / "R" 이름 변경 / "?" 미추적
    pub status: String,
    pub added: u32,
    pub deleted: u32,
    /// 이름 변경 전 경로 — 커밋할 때 함께 넘겨야 옛 경로의 삭제도 같은 커밋에 들어간다
    #[serde(rename = "origPath", skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
}

#[derive(Serialize)]
pub struct ReviewStatus {
    pub branch: String,
    /// 기준 브랜치 — 찾지 못하면 빈 문자열
    pub base: String,
    /// 업스트림(없으면 기준 브랜치) 대비 push 하지 않은 커밋 수
    pub ahead: u32,
    #[serde(rename = "remoteUrl")]
    pub remote_url: String,
    pub working: Vec<ReviewFile>,
    pub committed: Vec<ReviewFile>,
}

#[derive(Serialize)]
pub struct ReviewDiff {
    pub diff: String,
    pub truncated: bool,
    pub binary: bool,
}

#[derive(Serialize)]
pub struct PushResult {
    /// GitHub 원격일 때만 — PR 작성 페이지 주소
    #[serde(rename = "prUrl", skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
}

// ── git 실행 ──

/// git 을 실행해 stdout 원문을 돌려준다. `ok_codes` 에 든 종료 코드는 성공으로 본다
/// (`diff --no-index` 는 차이가 있으면 1). 실패하면 stderr 를 그대로 사용자에게 보인다.
/// 출력을 다듬지 않는 이유: porcelain 의 선행 공백·diff 의 끝 빈 문맥 줄이 의미를 가진다.
fn run_git(cwd: &str, args: &[&str], ok_codes: &[i32]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("git");
    // core.quotepath=false: 한글 등 비ASCII 경로가 8진 이스케이프로 오지 않게 한다
    cmd.arg("-C").arg(cwd).args(["-c", "core.quotepath=false"]).args(args);
    // 자격증명 입력 프롬프트로 멈추지 않게 한다 (push 가 네트워크를 탄다)
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd
        .output()
        .map_err(|e| trf("git 을 실행할 수 없습니다: {e}", &[("e", &e)]))?;
    let code = out.status.code().unwrap_or(-1);
    if out.status.success() || ok_codes.contains(&code) {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Err(if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        tr("git 실행에 실패했습니다").to_string()
    })
}

fn git_text(cwd: &str, args: &[&str]) -> Result<String, String> {
    run_git(cwd, args, &[]).map(|b| String::from_utf8_lossy(&b).trim().to_string())
}

/// 실패를 "없음" 으로 취급하는 조회용
fn git_opt(cwd: &str, args: &[&str]) -> Option<String> {
    git_text(cwd, args).ok().filter(|s| !s.is_empty())
}

// ── 파서 (순수 함수 — 테스트 대상) ──

/// `git status --porcelain=v1 -z` → (경로, X, Y, 이름 변경 전 경로).
/// 이름 변경·복사 항목은 뒤따르는 토큰이 원본 경로다.
fn parse_porcelain_z(text: &str) -> Vec<(String, char, char, Option<String>)> {
    let mut out = Vec::new();
    let mut it = text.split('\0');
    while let Some(tok) = it.next() {
        let mut chars = tok.chars();
        let (Some(x), Some(y)) = (chars.next(), chars.next()) else {
            continue;
        };
        let path: String = tok.chars().skip(3).collect();
        if path.is_empty() || x == '!' {
            continue;
        }
        let orig = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            it.next().filter(|s| !s.is_empty()).map(|s| s.to_string())
        } else {
            None
        };
        out.push((path, x, y, orig));
    }
    out
}

/// porcelain 의 두 글자 상태를 화면용 한 글자로 접는다
fn status_letter(x: char, y: char) -> &'static str {
    if x == '?' && y == '?' {
        "?"
    } else if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
        "R"
    } else if x == 'D' || y == 'D' {
        "D"
    } else if x == 'A' || y == 'A' {
        "A"
    } else {
        "M"
    }
}

/// `git diff --numstat -z` → 새 경로 → (추가, 삭제). 바이너리(`-`)는 0.
/// 이름 변경은 `추가\t삭제\t\0원본\0새경로\0` 로 온다.
fn parse_numstat_z(text: &str) -> HashMap<String, (u32, u32)> {
    let mut out = HashMap::new();
    let mut it = text.split('\0');
    while let Some(tok) = it.next() {
        if tok.is_empty() {
            continue;
        }
        let mut parts = tok.splitn(3, '\t');
        let (Some(a), Some(d), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let counts = (a.parse().unwrap_or(0), d.parse().unwrap_or(0));
        let path = if p.is_empty() {
            let _orig = it.next();
            it.next().unwrap_or("").to_string()
        } else {
            p.to_string()
        };
        if !path.is_empty() {
            out.insert(path, counts);
        }
    }
    out
}

/// `git diff --name-status -z` → (상태, 경로, 이름 변경 전 경로)
fn parse_name_status_z(text: &str) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    let mut it = text.split('\0');
    while let Some(st) = it.next() {
        let Some(first) = st.chars().next() else {
            continue;
        };
        let letter = match first {
            'A' | 'C' => "A",
            'D' => "D",
            'R' => "R",
            _ => "M",
        };
        let Some(p1) = it.next() else { break };
        if matches!(first, 'R' | 'C') {
            let p2 = it.next().unwrap_or("");
            // 복사는 새 파일 하나가 늘어난 것이므로 원본을 이름 변경 전 경로로 쓰지 않는다
            let orig = if first == 'R' { Some(p1.to_string()) } else { None };
            out.push((letter.to_string(), p2.to_string(), orig));
        } else {
            out.push((letter.to_string(), p1.to_string(), None));
        }
    }
    out
}

/// 기준 브랜치 선택: origin/HEAD 가 가리키는 브랜치 → main → master 중 실제로 있는 것.
/// `exists` 는 브랜치 이름(원격 접두사 없이)이 로컬 또는 원격에 있는지 알려준다.
fn pick_base(origin_head: Option<&str>, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let from_head = origin_head
        .map(|s| s.trim())
        .and_then(|s| s.strip_prefix("origin/").or(Some(s)))
        .filter(|s| !s.is_empty() && *s != "HEAD");
    from_head
        .into_iter()
        .chain(["main", "master"])
        .find(|n| exists(n))
        .map(|n| n.to_string())
}

/// GitHub 원격 URL(ssh·https)에서 (owner, repo) 를 뽑는다. GitHub 가 아니면 None.
fn parse_github_remote(url: &str) -> Option<(String, String)> {
    let u = url.trim();
    let path = if let Some(rest) = u.strip_prefix("git@github.com:") {
        rest
    } else {
        let after = u.split_once("://")?.1;
        let (authority, path) = after.split_once('/')?;
        let host = authority.rsplit('@').next()?.split(':').next()?;
        if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com") {
            return None;
        }
        path
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

/// URL 경로 조각 인코딩 — 슬래시는 브랜치 이름의 일부이므로 그대로 둔다
fn encode_ref(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 원격 URL → PR 작성 페이지 주소. GitHub 가 아니거나 기준·브랜치가 같으면 None.
fn pr_url(remote: &str, base: &str, branch: &str) -> Option<String> {
    if base.is_empty() || branch.is_empty() || base == branch {
        return None;
    }
    let (owner, repo) = parse_github_remote(remote)?;
    Some(format!(
        "https://github.com/{owner}/{repo}/compare/{}...{}?expand=1",
        encode_ref(base),
        encode_ref(branch)
    ))
}

/// diff 를 상한에서 줄 경계로 자른다. 잘렸으면 true.
fn truncate_diff(mut text: String) -> (String, bool) {
    if text.len() <= DIFF_LIMIT {
        return (text, false);
    }
    let mut cut = DIFF_LIMIT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = text[..cut].rfind('\n') {
        cut = nl + 1;
    }
    text.truncate(cut);
    (text, true)
}

fn is_binary_diff(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("Binary files ") || l.starts_with("GIT binary patch"))
}

// ── 저장소 조회 ──

fn branch_exists(cwd: &str, name: &str) -> bool {
    let local = format!("refs/heads/{name}");
    let remote = format!("refs/remotes/origin/{name}");
    run_git(cwd, &["show-ref", "--verify", "--quiet", &local], &[]).is_ok()
        || run_git(cwd, &["show-ref", "--verify", "--quiet", &remote], &[]).is_ok()
}

fn current_branch(cwd: &str) -> Result<String, String> {
    if let Some(b) = git_opt(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        return Ok(b);
    }
    // detached HEAD — 저장소는 맞지만 브랜치가 없다
    git_text(cwd, &["rev-parse", "--is-inside-work-tree"]).map_err(|_| tr("git 저장소가 아닙니다").to_string())?;
    Ok("HEAD".to_string())
}

fn find_base(cwd: &str) -> Option<String> {
    let head = git_opt(cwd, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]);
    pick_base(head.as_deref(), &|n| branch_exists(cwd, n))
}

/// 비교에 쓸 ref — 로컬 브랜치가 있으면 그것, 없으면 origin/<이름>
fn base_ref(cwd: &str, base: &str) -> String {
    let local = format!("refs/heads/{base}");
    if run_git(cwd, &["show-ref", "--verify", "--quiet", &local], &[]).is_ok() {
        base.to_string()
    } else {
        format!("origin/{base}")
    }
}

fn merge_base(cwd: &str, base: &str) -> Option<String> {
    let r = base_ref(cwd, base);
    git_opt(cwd, &["merge-base", &r, "HEAD"])
}

fn count_lines(cwd: &str, rel: &str) -> u32 {
    let p = Path::new(cwd).join(rel);
    let Ok(meta) = std::fs::metadata(&p) else { return 0 };
    if !meta.is_file() || meta.len() > COUNT_LIMIT {
        return 0;
    }
    let Ok(bytes) = std::fs::read(&p) else { return 0 };
    if bytes.contains(&0) {
        return 0;
    }
    let n = bytes.iter().filter(|&&b| b == b'\n').count() as u32;
    n + u32::from(bytes.last().is_some_and(|&b| b != b'\n'))
}

fn working_files(cwd: &str) -> Result<Vec<ReviewFile>, String> {
    let porcelain = run_git(cwd, &["status", "--porcelain=v1", "-z", "--untracked-files=all"], &[])?;
    // 첫 커밋 전에는 HEAD 가 없어 diff 가 실패한다 — 줄 수만 비워 둔다
    let numstat = run_git(cwd, &["diff", "HEAD", "--numstat", "-z"], &[])
        .map(|b| parse_numstat_z(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    let mut out: Vec<ReviewFile> = parse_porcelain_z(&String::from_utf8_lossy(&porcelain))
        .into_iter()
        .map(|(path, x, y, orig)| {
            let status = status_letter(x, y);
            let (added, deleted) = if status == "?" {
                (count_lines(cwd, &path), 0)
            } else {
                numstat.get(&path).copied().unwrap_or((0, 0))
            };
            ReviewFile { path, status: status.to_string(), added, deleted, orig_path: orig }
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn committed_files(cwd: &str, mb: &str) -> Result<Vec<ReviewFile>, String> {
    let range = [mb, "HEAD"];
    let ns = run_git(cwd, &["diff", "--name-status", "-z", range[0], range[1]], &[])?;
    let num = run_git(cwd, &["diff", "--numstat", "-z", range[0], range[1]], &[])?;
    let counts = parse_numstat_z(&String::from_utf8_lossy(&num));
    Ok(parse_name_status_z(&String::from_utf8_lossy(&ns))
        .into_iter()
        .map(|(status, path, orig)| {
            let (added, deleted) = counts.get(&path).copied().unwrap_or((0, 0));
            ReviewFile { path, status, added, deleted, orig_path: orig }
        })
        .collect())
}

fn status_impl(cwd: &str) -> Result<ReviewStatus, String> {
    let branch = current_branch(cwd)?;
    let base = find_base(cwd);
    let remote_url = git_opt(cwd, &["remote", "get-url", "origin"]).unwrap_or_default();
    let working = working_files(cwd)?;

    // 현재 브랜치가 곧 기준이면 브랜치 커밋분이라는 개념이 없다
    let base_for_diff = base.as_deref().filter(|b| *b != branch);
    let committed = match base_for_diff.and_then(|b| merge_base(cwd, b)) {
        Some(mb) => committed_files(cwd, &mb)?,
        None => Vec::new(),
    };

    let count = |range: &str| -> Option<u32> {
        git_opt(cwd, &["rev-list", "--count", range]).and_then(|s| s.parse().ok())
    };
    let ahead = if git_opt(cwd, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_some() {
        count("@{u}..HEAD").unwrap_or(0)
    } else if let Some(b) = base_for_diff {
        count(&format!("{}..HEAD", base_ref(cwd, b))).unwrap_or(0)
    } else {
        0
    };

    Ok(ReviewStatus {
        branch,
        base: base.unwrap_or_default(),
        ahead,
        remote_url,
        working,
        committed,
    })
}

fn diff_impl(cwd: &str, path: &str, scope: &str) -> Result<ReviewDiff, String> {
    if path.is_empty() || path.contains('\0') {
        return Err(tr("경로가 올바르지 않습니다").to_string());
    }
    let bytes = match scope {
        "working" => {
            let untracked = git_opt(cwd, &["ls-files", "--others", "--exclude-standard", "--", path]).is_some();
            if untracked {
                // 차이가 있으면 종료 코드 1 — 정상이다
                run_git(cwd, &["diff", "--no-index", "--no-color", "--", "/dev/null", path], &[1])?
            } else {
                run_git(cwd, &["diff", "HEAD", "--no-color", "--", path], &[])?
            }
        }
        "branch" => {
            let base = find_base(cwd).ok_or_else(|| tr("기준 브랜치를 찾지 못했습니다").to_string())?;
            let mb = merge_base(cwd, &base).ok_or_else(|| tr("기준 브랜치를 찾지 못했습니다").to_string())?;
            run_git(cwd, &["diff", "--no-color", &mb, "HEAD", "--", path], &[])?
        }
        _ => return Err(tr("알 수 없는 비교 범위입니다").to_string()),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let binary = is_binary_diff(&text);
    let (diff, truncated) = truncate_diff(text);
    Ok(ReviewDiff { diff, truncated, binary })
}

fn commit_impl(cwd: &str, message: &str, paths: &[String]) -> Result<String, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err(tr("커밋 메시지를 입력하세요").to_string());
    }
    if paths.is_empty() || paths.iter().any(|p| p.is_empty() || p.contains('\0')) {
        return Err(tr("커밋할 파일을 선택하세요").to_string());
    }
    // 이름 변경의 옛 경로는 이미 인덱스에서 빠져 있어 add 의 경로명세로 쓸 수 없다 (commit 에는 필요)
    let mut add: Vec<&str> = vec!["add", "--"];
    for p in paths {
        if Path::new(cwd).join(p).exists() || git_opt(cwd, &["ls-files", "--", p]).is_some() {
            add.push(p.as_str());
        }
    }
    if add.len() > 2 {
        run_git(cwd, &add, &[])?;
    }
    // 경로를 지정하면 그 파일만 커밋한다 — 이미 스테이징된 다른 파일은 건드리지 않는다
    let mut commit: Vec<&str> = vec!["commit", "-m", message, "--"];
    commit.extend(paths.iter().map(|s| s.as_str()));
    let out = run_git(cwd, &commit, &[])?;
    Ok(String::from_utf8_lossy(&out).lines().next().unwrap_or("").trim().to_string())
}

fn push_impl(cwd: &str) -> Result<PushResult, String> {
    let branch = git_opt(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok_or_else(|| tr("브랜치에서만 push 할 수 있습니다").to_string())?;
    run_git(cwd, &["push", "-u", "origin", &branch], &[])?;
    let remote = git_opt(cwd, &["remote", "get-url", "origin"]).unwrap_or_default();
    let base = find_base(cwd).unwrap_or_default();
    Ok(PushResult { pr_url: pr_url(&remote, &base, &branch) })
}

// ── 커맨드 ──

#[tauri::command]
pub async fn review_status(cwd: String) -> Result<ReviewStatus, String> {
    status_impl(&cwd)
}

#[tauri::command]
pub async fn review_diff(cwd: String, path: String, scope: String) -> Result<ReviewDiff, String> {
    diff_impl(&cwd, &path, &scope)
}

#[tauri::command]
pub async fn review_commit(cwd: String, message: String, paths: Vec<String>) -> Result<String, String> {
    commit_impl(&cwd, &message, &paths)
}

#[tauri::command]
pub async fn review_push(cwd: String) -> Result<PushResult, String> {
    push_impl(&cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn porcelain_parses_status_rename_and_spaces() {
        let text = " M src/a.rs\0A  new file.txt\0R  new.rs\0old.rs\0?? 한글.md\0 D gone.rs\0";
        let got = parse_porcelain_z(text);
        assert_eq!(got.len(), 5);
        assert_eq!((got[0].0.as_str(), got[0].1, got[0].2), ("src/a.rs", ' ', 'M'));
        assert_eq!(got[1].0, "new file.txt");
        assert_eq!(got[2].0, "new.rs");
        assert_eq!(got[2].3.as_deref(), Some("old.rs"));
        assert_eq!(got[3].0, "한글.md");
        assert_eq!(status_letter(got[0].1, got[0].2), "M");
        assert_eq!(status_letter(got[1].1, got[1].2), "A");
        assert_eq!(status_letter(got[2].1, got[2].2), "R");
        assert_eq!(status_letter(got[3].1, got[3].2), "?");
        assert_eq!(status_letter(got[4].1, got[4].2), "D");
    }

    #[test]
    fn numstat_parses_rename_binary_and_spaces() {
        let text = "3\t1\tsrc/a b.rs\0-\t-\timg.png\0\x35\t0\t\0old.rs\0new.rs\0";
        let got = parse_numstat_z(text);
        assert_eq!(got["src/a b.rs"], (3, 1));
        assert_eq!(got["img.png"], (0, 0));
        assert_eq!(got["new.rs"], (5, 0));
        assert!(!got.contains_key("old.rs"));
    }

    #[test]
    fn name_status_parses_rename_and_copy() {
        let text = "M\0a.rs\0R087\0old name.rs\0new name.rs\0A\0b.rs\0D\0c.rs\0C100\0src.rs\0copy.rs\0";
        let got = parse_name_status_z(text);
        assert_eq!(got.len(), 5);
        assert_eq!(got[1], ("R".into(), "new name.rs".into(), Some("old name.rs".into())));
        assert_eq!(got[2].0, "A");
        assert_eq!(got[3].0, "D");
        assert_eq!(got[4], ("A".into(), "copy.rs".into(), None));
    }

    #[test]
    fn github_remote_urls_become_compare_urls() {
        for url in [
            "git@github.com:o/r.git",
            "https://github.com/o/r.git",
            "https://github.com/o/r",
            "https://user:tok@github.com/o/r.git/",
            "ssh://git@github.com/o/r.git",
        ] {
            assert_eq!(parse_github_remote(url), Some(("o".into(), "r".into())), "{url}");
        }
        assert_eq!(parse_github_remote("git@gitlab.com:o/r.git"), None);
        assert_eq!(parse_github_remote("https://example.com/github.com/o/r"), None);
        assert_eq!(parse_github_remote("/local/path/repo.git"), None);
        assert_eq!(
            pr_url("git@github.com:o/r.git", "main", "feat/로그인 #1").as_deref(),
            Some("https://github.com/o/r/compare/main...feat/%EB%A1%9C%EA%B7%B8%EC%9D%B8%20%231?expand=1")
        );
        assert_eq!(pr_url("git@github.com:o/r.git", "main", "main"), None);
        assert_eq!(pr_url("git@gitlab.com:o/r.git", "main", "x"), None);
    }

    #[test]
    fn base_prefers_origin_head_then_main_then_master() {
        let has = |set: &'static [&'static str]| move |n: &str| set.contains(&n);
        assert_eq!(pick_base(Some("origin/develop"), &has(&["develop", "main"])).as_deref(), Some("develop"));
        // origin/HEAD 가 가리키는 브랜치가 사라졌으면 main 으로
        assert_eq!(pick_base(Some("origin/develop"), &has(&["main"])).as_deref(), Some("main"));
        assert_eq!(pick_base(None, &has(&["master"])).as_deref(), Some("master"));
        assert_eq!(pick_base(None, &has(&["main", "master"])).as_deref(), Some("main"));
        assert_eq!(pick_base(None, &has(&[])), None);
    }

    #[test]
    fn truncate_cuts_on_line_boundary() {
        let line = "x".repeat(99) + "\n";
        let big = line.repeat(DIFF_LIMIT / 100 + 50);
        let (t, cut) = truncate_diff(big);
        assert!(cut);
        assert!(t.len() <= DIFF_LIMIT && t.ends_with('\n'));
        let (t, cut) = truncate_diff("small\n".into());
        assert!(!cut && t == "small\n");
        assert!(is_binary_diff("diff --git a/x b/x\nBinary files a/x and b/x differ\n"));
    }

    // ── 실제 저장소 ──

    fn temp_repo() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ta-review-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "tester"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            run_git(&cwd, &args, &[]).unwrap();
        }
        cwd
    }

    fn write(cwd: &str, rel: &str, body: &str) {
        std::fs::write(Path::new(cwd).join(rel), body).unwrap();
    }

    #[test]
    fn real_repo_status_diff_commit() {
        let cwd = temp_repo();
        write(&cwd, "a.txt", "one\ntwo\n");
        commit_impl(&cwd, "init", &["a.txt".into()]).unwrap();

        // main 위에서는 브랜치 커밋분이 없다
        let st = status_impl(&cwd).unwrap();
        assert_eq!((st.branch.as_str(), st.base.as_str()), ("main", "main"));
        assert!(st.committed.is_empty() && st.working.is_empty());

        run_git(&cwd, &["checkout", "-q", "-b", "feat/x"], &[]).unwrap();
        write(&cwd, "a.txt", "one\nTWO\nthree\n");
        write(&cwd, "with space.txt", "new\nfile\n");
        commit_impl(&cwd, "feat commit", &["a.txt".into()]).unwrap();
        write(&cwd, "a.txt", "one\nTWO\nthree\nfour\n");

        let st = status_impl(&cwd).unwrap();
        assert_eq!((st.branch.as_str(), st.base.as_str()), ("feat/x", "main"));
        assert_eq!(st.ahead, 1); // 업스트림이 없으니 기준 브랜치 대비
        assert_eq!(st.committed.len(), 1);
        assert_eq!(st.committed[0].path, "a.txt");
        assert_eq!((st.committed[0].added, st.committed[0].deleted), (2, 1));
        let w: HashMap<_, _> = st.working.iter().map(|f| (f.path.as_str(), f)).collect();
        assert_eq!(w["a.txt"].status, "M");
        assert_eq!(w["a.txt"].added, 1);
        assert_eq!(w["with space.txt"].status, "?");
        assert_eq!(w["with space.txt"].added, 2);

        let d = diff_impl(&cwd, "a.txt", "working").unwrap();
        assert!(d.diff.contains("+four") && !d.binary && !d.truncated);
        let d = diff_impl(&cwd, "with space.txt", "working").unwrap();
        assert!(d.diff.contains("+new") && d.diff.contains("new file mode"));
        let d = diff_impl(&cwd, "a.txt", "branch").unwrap();
        assert!(d.diff.contains("+three") && !d.diff.contains("+four"));
        assert!(diff_impl(&cwd, "a.txt", "bogus").is_err());

        // 선택한 파일만 커밋된다
        assert!(commit_impl(&cwd, "  ", &["a.txt".into()]).is_err());
        assert!(commit_impl(&cwd, "msg", &[]).is_err());
        commit_impl(&cwd, "add file", &["with space.txt".into()]).unwrap();
        let st = status_impl(&cwd).unwrap();
        assert_eq!(st.working.len(), 1);
        assert_eq!(st.working[0].path, "a.txt");
        assert_eq!(st.committed.len(), 2);

        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn real_repo_rename_and_binary() {
        let cwd = temp_repo();
        write(&cwd, "old.txt", "a\nb\nc\nd\ne\n");
        commit_impl(&cwd, "init", &["old.txt".into()]).unwrap();
        run_git(&cwd, &["mv", "old.txt", "new.txt"], &[]).unwrap();
        std::fs::write(Path::new(&cwd).join("img.bin"), [0u8, 1, 2, 0, 255]).unwrap();

        let st = status_impl(&cwd).unwrap();
        let r = st.working.iter().find(|f| f.path == "new.txt").unwrap();
        assert_eq!(r.status, "R");
        assert_eq!(r.orig_path.as_deref(), Some("old.txt"));
        let d = diff_impl(&cwd, "img.bin", "working").unwrap();
        assert!(d.binary);

        // 이름 변경은 원본 경로까지 넘겨야 한 커밋에 들어간다
        commit_impl(&cwd, "rename", &["new.txt".into(), "old.txt".into()]).unwrap();
        let st = status_impl(&cwd).unwrap();
        assert!(st.working.iter().all(|f| f.path == "img.bin"));

        let _ = std::fs::remove_dir_all(&cwd);
    }
}
