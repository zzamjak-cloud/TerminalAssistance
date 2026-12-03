// 에이전트 목록 — 터미널에서 돌리는 AI 코딩 도구마다 '어떻게 알아보고, 어떻게 이어 가고,
// 상태를 어디서 읽는지'를 한 곳에 모은다. 새 도구는 여기 한 줄(AgentSpec)을 더해 추가한다.

/// 앱이 알아보는 에이전트. 값 자체는 표(AGENTS)의 행을 가리키는 열쇠다.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Agent {
    Claude,
    Codex,
    Gemini,
    Opencode,
    Antigravity,
    Cursor,
    Copilot,
}

#[cfg(test)]
impl Agent {
    pub const ALL: [Agent; 7] =
        [Agent::Claude, Agent::Codex, Agent::Gemini, Agent::Opencode, Agent::Antigravity, Agent::Cursor, Agent::Copilot];
}

/// 업데이트 재시작 뒤 이어하기 명령의 모양과, 원래 실행 줄에서 살려 둘 플래그
pub struct ResumeSpec {
    /// `{flags}` 는 앞에 공백이 붙은 플래그들(없으면 빈 문자열), `{id}` 는 대화 id
    pub template: &'static str,
    /// 값 없이 쓰는 플래그
    pub bool_flags: &'static [&'static str],
    /// 다음 토큰(또는 `--k=v`)을 값으로 받는 플래그
    pub value_flags: &'static [&'static str],
    /// 대화 id 가 UUID 인가. 아니면 영숫자·`_`·`-` 만 허용한다 (id 는 셸 명령에 그대로 들어간다)
    pub uuid_ids: bool,
}

pub struct AgentSpec {
    pub agent: Agent,
    /// 셸에서 치는 명령 이름 — 실행 줄 인식과 플래그 추출의 기준
    pub command: &'static str,
    /// 프로세스 이름(comm·argv[0] 의 파일명)으로 알아볼 이름들. 실행 중 제목을 바꾸는 도구는 그 제목도 넣는다
    pub process_names: &'static [&'static str],
    /// npm 래퍼 등 인터프리터로 돌 때 args 에 들어 있는 패키지 표식
    pub package_markers: &'static [&'static str],
    /// 실행 줄로는 인정하지 않는 이름 (프로세스 제목일 뿐 사용자가 치는 명령이 아님)
    pub title_only: &'static [&'static str],
    /// 같은 실행 파일이지만 대화 세션이 아닌 하위 명령 (프로그램 바로 다음 토큰) — 작업 중으로 보지 않는다
    pub side_commands: &'static [&'static str],
    /// None 이면 업데이트 뒤 이어하기를 하지 않는다 (대화 기록 위치를 믿을 수 없는 도구)
    pub resume: Option<ResumeSpec>,
    /// 허가(승인) 절차를 건너뛰게 하는 실행 플래그. `--k=v` 꼴은 그 값일 때만 해당한다.
    /// 에이전트가 띄운 탭의 실행 명령에서 막는다 (agent_api) — 허가는 사람만 한다
    pub bypass_flags: &'static [&'static str],
}

pub const AGENTS: &[AgentSpec] = &[
    AgentSpec {
        agent: Agent::Claude,
        command: "claude",
        // 실행 중인 Claude Code 는 프로세스 제목을 `Claude` 로 덮어쓴다
        process_names: &["claude", "Claude"],
        package_markers: &["@anthropic-ai/claude-code"],
        title_only: &["Claude"],
        side_commands: &[],
        resume: Some(ResumeSpec {
            template: "claude{flags} --resume {id}",
            bool_flags: &["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions"],
            value_flags: &["--permission-mode", "--model"],
            uuid_ids: true,
        }),
        bypass_flags: &["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--permission-mode=bypassPermissions"],
    },
    AgentSpec {
        agent: Agent::Codex,
        command: "codex",
        process_names: &["codex"],
        package_markers: &["@openai/codex"],
        title_only: &[],
        side_commands: &[],
        resume: Some(ResumeSpec {
            template: "codex{flags} resume {id}",
            bool_flags: &["--yolo", "--dangerously-bypass-approvals-and-sandbox", "--full-auto"],
            value_flags: &["-m", "--model", "-a", "--ask-for-approval", "-s", "--sandbox"],
            uuid_ids: true,
        }),
        bypass_flags: &["--yolo", "--dangerously-bypass-approvals-and-sandbox", "--full-auto"],
    },
    // 아래 도구들은 실행 판별(작업 중 확인)만 한다. 이어하기는 대화 기록 읽기를 확인한 뒤 하나씩 켠다.
    // Gemini CLI: npm/brew 모두 node 스크립트이며 자식 node 로 다시 뜬다 — args 의 패키지 경로로 알아본다
    AgentSpec {
        agent: Agent::Gemini,
        command: "gemini",
        process_names: &["gemini"],
        package_markers: &["@google/gemini-cli"],
        title_only: &[],
        side_commands: &["mcp", "extensions"],
        // 대화 id 는 훅(설정의 'Gemini CLI 훅')이 알려 줄 때만 안다 — 폴더별 기록 위치 규칙이 바뀌는 중이라 직접 찾지 않는다
        resume: Some(ResumeSpec {
            template: "gemini{flags} --resume {id}",
            bool_flags: &["--yolo", "-y", "--sandbox", "-s"],
            value_flags: &["-m", "--model", "--approval-mode"],
            uuid_ids: true,
        }),
        bypass_flags: &["--yolo", "-y", "--approval-mode=yolo", "--approval-mode=auto_edit"],
    },
    // opencode: node 런처(opencode-ai) → 플랫폼 실행 파일 opencode
    AgentSpec {
        agent: Agent::Opencode,
        command: "opencode",
        process_names: &["opencode"],
        package_markers: &["/opencode-ai/"],
        title_only: &[],
        side_commands: &["serve", "web", "acp", "mcp", "auth", "models", "session", "export", "import", "upgrade", "stats", "debug"],
        // 기록: ~/.local/share/opencode/opencode.db 의 session 표 (agent_history.rs). id 는 `ses_…`
        resume: Some(ResumeSpec {
            template: "opencode{flags} -s {id}",
            bool_flags: &[],
            value_flags: &["-m", "--model", "--agent"],
            uuid_ids: false,
        }),
        bypass_flags: &[],
    },
    // Antigravity CLI: 단일 실행 파일 agy. acp·remote-control 은 대화가 아닌 상주 서버다
    AgentSpec {
        agent: Agent::Antigravity,
        command: "agy",
        process_names: &["agy"],
        package_markers: &[],
        title_only: &[],
        side_commands: &["acp", "remote-control", "mic-serve", "mcp", "models", "agent", "agents", "changelog", "help", "install"],
        // 기록: ~/.gemini/antigravity-cli/conversation_summaries.db (agent_history.rs)
        resume: Some(ResumeSpec {
            template: "agy{flags} --resume {id}",
            bool_flags: &["--dangerously-skip-permissions", "--sandbox"],
            value_flags: &["--mode", "--model", "--effort", "--agent", "--project", "--add-dir"],
            uuid_ids: true,
        }),
        bypass_flags: &["--dangerously-skip-permissions", "--mode=auto", "--mode=accept-edits"],
    },
    // Cursor CLI: `agent` 별칭은 너무 흔한 이름이라 넣지 않는다 (오판하면 종료·업데이트가 막힌다)
    AgentSpec {
        agent: Agent::Cursor,
        command: "cursor-agent",
        process_names: &["cursor-agent"],
        package_markers: &[],
        title_only: &[],
        side_commands: &["ls", "status", "login", "logout", "mcp", "update"],
        resume: None,
        bypass_flags: &["--force", "-f"],
    },
    // GitHub Copilot CLI: npm @github/copilot (node) 또는 단일 실행 파일
    AgentSpec {
        agent: Agent::Copilot,
        command: "copilot",
        process_names: &["copilot"],
        package_markers: &["@github/copilot"],
        title_only: &[],
        side_commands: &[],
        // 대화 id 는 훅(설정의 'Copilot CLI 훅')이 알려 줄 때만 — 기록 폴더 형식은 공개되지 않았다
        resume: Some(ResumeSpec {
            template: "copilot{flags} --resume {id}",
            bool_flags: &["--allow-all-tools", "--allow-all", "--yolo", "--allow-all-paths"],
            value_flags: &["--model", "--add-dir"],
            uuid_ids: false,
        }),
        bypass_flags: &["--allow-all-tools", "--allow-all", "--yolo", "--allow-all-paths"],
    },
];

impl Agent {
    /// 훅 상태 파일·설정에 쓰는 소문자 이름
    pub fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Gemini => "gemini",
            Agent::Opencode => "opencode",
            Agent::Antigravity => "antigravity",
            Agent::Cursor => "cursor",
            Agent::Copilot => "copilot",
        }
    }
}

pub fn spec(agent: Agent) -> &'static AgentSpec {
    AGENTS
        .iter()
        .find(|s| s.agent == agent)
        .expect("모든 Agent 값은 AGENTS 에 행이 있다")
}

/// 프로세스 이름(파일명)으로 찾기
pub fn by_process_name(name: &str) -> Option<Agent> {
    AGENTS.iter().find(|s| s.process_names.contains(&name)).map(|s| s.agent)
}

/// args 안의 패키지 표식으로 찾기
pub fn by_package(args: &str) -> Option<Agent> {
    AGENTS
        .iter()
        .find(|s| s.package_markers.iter().any(|m| args.contains(m)))
        .map(|s| s.agent)
}

/// 셸에서 친 줄의 첫 토큰으로 찾기 — 프로세스 제목 전용 이름은 제외
pub fn by_command(first: &str) -> Option<Agent> {
    AGENTS
        .iter()
        .find(|s| s.process_names.contains(&first) && !s.title_only.contains(&first))
        .map(|s| s.agent)
}

/// 프로그램 다음 토큰(`next`)이 대화가 아닌 하위 명령인가
pub fn is_side_command(agent: Agent, next: Option<&str>) -> bool {
    next.is_some_and(|n| spec(agent).side_commands.contains(&n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_has_exactly_one_row() {
        for a in Agent::ALL {
            assert_eq!(AGENTS.iter().filter(|s| s.agent == a).count(), 1, "{a:?}");
        }
    }

    #[test]
    fn resume_templates_have_placeholders() {
        for s in AGENTS {
            if let Some(r) = &s.resume {
                assert!(r.template.starts_with(s.command), "{}", s.command);
                assert!(r.template.contains("{flags}") && r.template.contains("{id}"), "{}", s.command);
            }
        }
    }

    #[test]
    fn lookups() {
        assert_eq!(by_process_name("Claude"), Some(Agent::Claude));
        assert_eq!(by_command("Claude"), None, "제목 전용");
        assert_eq!(by_command("codex"), Some(Agent::Codex));
        assert_eq!(by_package("node /x/node_modules/@openai/codex/bin/codex.js"), Some(Agent::Codex));
        assert_eq!(by_process_name("claude-foo"), None);
        assert_eq!(by_command("agent"), None, "Cursor 의 흔한 별칭은 인정하지 않는다");
        assert!(is_side_command(Agent::Antigravity, Some("acp")));
        assert!(!is_side_command(Agent::Antigravity, Some("--resume")));
        assert!(!is_side_command(Agent::Claude, None));
    }
}
