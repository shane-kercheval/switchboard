//! Interactive (TUI) resume-command construction, per harness.
//!
//! Switchboard drives harnesses headlessly (`claude -p`, `codex exec`, …). This
//! module produces the interactive command a user runs in their own terminal to
//! pick a session back up by hand. It passes no model flag even when Switchboard
//! runs the agent with a selected model; by default Codex restores the thread's
//! saved model and reasoning effort. It does pass the agent's compaction limit
//! when that is a size, because neither harness keeps one with a conversation.
//! On `auto` it passes nothing, so a Claude session uses the size saved in
//! Claude Code, if there is one.
//!
//! The app shows the command for copying, and its button that runs the command
//! in the user's terminal app refuses while the agent has pending work; nothing
//! reserves the session afterward.
//!
//! Flag knowledge lives here (with the adapters), not in the app layer.

use std::path::Path;

use switchboard_core::{AgentRecord, HarnessKind};

use crate::model_list::compaction_size_in_effect;

/// The interactive resume command for `agent`, as program + args, given the
/// harness's session/conversation id (`session_ref`) and the agent's working
/// directory (`cwd`). `None` for a harness with no usable resume-by-id form.
///
/// The returned tokens are unquoted; the caller shell-quotes and prepends a `cd`
/// into `cwd`, where Claude looks up the session. Codex finds a thread by id
/// anywhere and would offer to open it in the folder last recorded for it, so
/// `--cd .` opens it in `cwd` without asking, unless another Codex client has
/// the thread open in Codex's shared server, where a session started without
/// `-c` joins the open thread in that thread's folder. **Antigravity
/// additionally needs `--add-dir <cwd>`**: `cd` alone leaves it with "no active
/// workspace," running file/command tools against `$HOME` — so the interactive
/// command mirrors the headless dispatch's `--add-dir` (see
/// `antigravity::build_args`).
#[must_use]
pub fn interactive_resume_command(
    agent: &AgentRecord,
    session_ref: &str,
    cwd: &Path,
) -> Option<Vec<String>> {
    let id = session_ref.to_owned();
    let size = compaction_size_in_effect(agent);
    let mut tokens = match agent.harness {
        HarnessKind::ClaudeCode => vec![
            "claude".to_owned(),
            "--resume".to_owned(),
            id,
            "--dangerously-skip-permissions".to_owned(),
        ],
        HarnessKind::Codex => vec![
            "codex".to_owned(),
            "resume".to_owned(),
            id,
            "--cd".to_owned(),
            ".".to_owned(),
            "--dangerously-bypass-approvals-and-sandbox".to_owned(),
        ],
        HarnessKind::Antigravity => vec![
            "agy".to_owned(),
            "--conversation".to_owned(),
            id,
            "--add-dir".to_owned(),
            cwd.to_string_lossy().into_owned(),
            "--dangerously-skip-permissions".to_owned(),
        ],
        _ => return None,
    };
    if let Some(size) = size {
        match size.model_context_window {
            Some(window) => {
                tokens.extend(["-c".to_owned(), format!("model_context_window={window}")]);
            }
            None => tokens.extend(["--autocompact".to_owned(), size.tokens.to_string()]),
        }
    }
    Some(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/proj";

    fn agent(harness: HarnessKind, limit: Option<&str>) -> AgentRecord {
        AgentRecord {
            id: uuid::Uuid::now_v7(),
            project_id: uuid::Uuid::now_v7(),
            name: "a".to_owned(),
            harness,
            session_locator: None,
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            compaction_limit: limit.map(str::to_owned),
            forked_from_session: None,
            created_at: chrono::Utc::now(),
        }
    }

    fn resume(agent: &AgentRecord) -> String {
        interactive_resume_command(agent, "sid", Path::new(CWD))
            .unwrap()
            .join(" ")
    }

    #[test]
    fn the_command_passes_a_size_and_nothing_for_auto() {
        let claude = "claude --resume sid --dangerously-skip-permissions";
        let codex = "codex resume sid --cd . --dangerously-bypass-approvals-and-sandbox";
        for (harness, limit, command) in [
            (
                HarnessKind::ClaudeCode,
                "500k",
                format!("{claude} --autocompact 500000"),
            ),
            (HarnessKind::ClaudeCode, "auto", claude.to_owned()),
            (
                HarnessKind::Codex,
                "828k",
                format!("{codex} -c model_context_window=872000"),
            ),
            (HarnessKind::Codex, "auto", codex.to_owned()),
        ] {
            assert_eq!(resume(&agent(harness, Some(limit))), command);
        }
        let too_small = AgentRecord {
            model: Some("claude-sonnet-4-6".to_owned()),
            ..agent(HarnessKind::ClaudeCode, Some("1m"))
        };
        assert_eq!(resume(&too_small), claude);
    }

    #[test]
    fn claude_resume_uses_resume_flag_and_skip_permissions() {
        assert_eq!(
            interactive_resume_command(
                &agent(HarnessKind::ClaudeCode, Some("auto")),
                "abc",
                Path::new(CWD)
            ),
            Some(vec![
                "claude".to_owned(),
                "--resume".to_owned(),
                "abc".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ])
        );
    }

    #[test]
    fn codex_resume_opens_the_thread_in_the_current_folder() {
        // Without `--cd`, Codex asks whether to use the thread's recorded folder
        // whenever it differs from the folder the command changed into.
        assert_eq!(
            interactive_resume_command(
                &agent(HarnessKind::Codex, Some("auto")),
                "sid",
                Path::new(CWD)
            ),
            Some(vec![
                "codex".to_owned(),
                "resume".to_owned(),
                "sid".to_owned(),
                "--cd".to_owned(),
                ".".to_owned(),
                "--dangerously-bypass-approvals-and-sandbox".to_owned(),
            ])
        );
    }

    #[test]
    fn antigravity_resume_passes_conversation_and_add_dir() {
        // `--add-dir <cwd>` establishes the workspace so the interactive resume
        // runs tools in the project dir, not $HOME (mirrors the headless dispatch).
        assert_eq!(
            interactive_resume_command(
                &agent(HarnessKind::Antigravity, None),
                "conv",
                Path::new(CWD)
            ),
            Some(vec![
                "agy".to_owned(),
                "--conversation".to_owned(),
                "conv".to_owned(),
                "--add-dir".to_owned(),
                CWD.to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ])
        );
    }
}
