//! okena's test-env detection session (`docs/reference/test-environments.md`).
//!
//! When okena does not know how a repository runs for testing, it opens a
//! session of its own in the repository's main checkout, briefed by the
//! `test-env-detect` flow, rather than asking the session a person is working
//! with. The daemon decides when (`okena-daemon-core`'s `test_env`); this
//! opens it, the way a project scan opens a map session.

use super::ActionResult;
use super::briefs;
use crate::workspace::persistence::AppSettings;
use crate::workspace::state::{WindowId, Workspace};
use okena_knowledge::prompts::{Flow, Vars};

/// The detection session okena opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectSession {
    pub project_id: String,
    pub name: String,
}

/// What the brief is told about one repository.
pub struct DetectBrief<'a> {
    /// The repository's project name.
    pub project: &'a str,
    /// Its main checkout, where the session runs.
    pub path: &'a str,
    /// `okena_core::test_env::repo_key`.
    pub repo: &'a str,
    /// What okena runs today, in words.
    pub current: &'a str,
    /// The gold example, a whole `okena.yaml`.
    pub example: &'a str,
}

/// Open a detection session for `brief.repo` in `brief.path`.
#[allow(clippy::too_many_arguments)]
pub fn open_detect_session(
    ws: &mut Workspace,
    window_id: WindowId,
    brief: &DetectBrief<'_>,
    backend: &dyn okena_terminal::backend::TerminalBackend,
    terminals: &okena_terminal::TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl okena_workspace::context::WorkspaceCx,
) -> Result<DetectSession, String> {
    let prompts = briefs::prompt_roots(&ws.data.projects, settings);
    let text = render(brief, &prompts);
    let Some(shell) = super::specs::spec_agent_shell(
        settings,
        None,
        &text,
        &Default::default(),
        &briefs::launch_model(Flow::TestEnvDetect, &prompts, None),
    ) else {
        return Err(
            "no agent to detect how this repository runs: set the agent command in Settings → \
             Harness, or add test_env: to okena.yaml"
                .into(),
        );
    };
    let name = format!("{} (test env)", brief.project);
    let project_id = ws.add_project(
        name.clone(),
        brief.path.to_string(),
        true,
        &settings.hooks,
        window_id,
        cx,
    )?;
    // Marked and given its agent before the terminal spawns, as a scan is:
    // the terminal reads the project's shell as it starts.
    if let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == project_id) {
        p.custom_session = Some(format!("Detect test env · {}", brief.project));
        p.agent_purpose = Some(okena_core::harness::AgentPurpose::TestEnvDetect {
            repo: brief.repo.to_string(),
        });
        p.default_shell = Some(shell);
    }
    if let ActionResult::Err(e) =
        super::spawn_session_terminals(ws, &project_id, backend, terminals, settings, cx)
    {
        log::warn!("[test-env] detection session terminal failed to spawn: {e}");
    }
    ws.notify_data(cx);
    Ok(DetectSession { project_id, name })
}

fn render(brief: &DetectBrief<'_>, prompts: &briefs::PromptRoots) -> String {
    let mut vars = Vars::new();
    vars.insert("project", brief.project.to_string());
    vars.insert("path", brief.path.to_string());
    vars.insert("repo", brief.repo.to_string());
    vars.insert("current", brief.current.trim().to_string());
    vars.insert("example", brief.example.trim().to_string());
    briefs::build(Flow::TestEnvDetect, prompts, &vars)
        .rendered
        .text
}
