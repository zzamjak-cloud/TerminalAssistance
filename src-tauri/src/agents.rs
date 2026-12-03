// 에이전트 목록 — 터미널에서 돌리는 AI 코딩 도구마다 '어떻게 알아보고, 어떻게 이어 가고,
// 상태를 어디서 읽는지'를 한 곳에 모은다. 새 도구는 여기 한 줄(AgentSpec)을 더해 추가한다.

/// 앱이 알아보는 에이전트. 값 자체는 표(AGENTS)의 행을 가리키는 열쇠다.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Agent {
    Claude,
    Codex,
}

/// 업데이트 재시작 뒤 이어하기 명령의 모양과, 원래 실행 줄에서 살려 둘 플래그
pub struct ResumeSpec {
    /// `{flags}` 는 앞에 공백이 붙은 플래그들(없으면 빈 문자열), `{id}` 는 대화 id
    pub template: &'static str,
    /// 값 없이 쓰는 플래그
    pub bool_flags: &'static [&'static str],
    /// 다음 토큰(또는 `--k=v`)을 값으로 받는 플래그
    pub value_flags: &'static [&'static str],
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
    pub resume: Option<ResumeSpec>,
}

pub const AGENTS: &[AgentSpec] = &[
    AgentSpec {
        agent: Agent::Claude,
        command: "claude",
        // 실행 중인 Claude Code 는 프로세스 제목을 `Claude` 로 덮어쓴다
        process_names: &["claude", "Claude"],
        package_markers: &["@anthropic-ai/claude-code"],
        title_only: &["Claude"],
        resume: Some(ResumeSpec {
            template: "claude{flags} --resume {id}",
            bool_flags: &["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions"],
            value_flags: &["--permission-mode", "--model"],
        }),
    },
    AgentSpec {
        agent: Agent::Codex,
        command: "codex",
        process_names: &["codex"],
        package_markers: &["@openai/codex"],
        title_only: &[],
        resume: Some(ResumeSpec {
            template: "codex{flags} resume {id}",
            bool_flags: &["--yolo", "--dangerously-bypass-approvals-and-sandbox", "--full-auto"],
            value_flags: &["-m", "--model", "-a", "--ask-for-approval", "-s", "--sandbox"],
        }),
    },
];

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_has_exactly_one_row() {
        for a in [Agent::Claude, Agent::Codex] {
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
    }
}
