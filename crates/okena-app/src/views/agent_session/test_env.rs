//! The TEST ENVIRONMENT section: what runs for the session's checkout, how to
//! start one, and where the config it starts from comes from.
//! `docs/reference/test-environments.md`.
//!
//! Three parts, top to bottom:
//! - **Running environments**, one card each: a header (status dot, "Dev
//!   server" or "Preview", where it runs and which backend, Stop) and a row
//!   per address (health dot, role, the address itself, open and copy).
//! - **Start**, one group per checkout: a Backend choice (the config's modes)
//!   with one line saying what it runs, a Where choice (this machine or a
//!   preview deployment), one button saying exactly what happens, and the
//!   mode's requirements as a checklist. Collapsed to "+ Start another" while
//!   something runs.
//! - **Provenance**, one quiet line: where the config is from, Re-detect,
//!   Save to okena.yaml, View.
//!
//! What the session started is read from the workspace mirror each frame
//! (`AgentSessionState::test_envs`, the checkout's services). What each
//! checkout offers — its modes in words, its requirements checked, a
//! preview, okena's detection session — and whether each link answers its
//! health check are asked of the daemon (`TestEnvStatus`), once per session
//! shown and every few seconds while something runs or is being detected,
//! since only the daemon reads the config and can reach the ports.
//!
//! When okena does not know how to run a checkout, Start opens okena's own
//! detection session (`TestEnvDetect`): the session's agent is never asked.

use super::AgentSessionPanel;
use crate::theme::theme;
use crate::ui::tokens::ui_text_ms;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::api::{ActionRequest, ApiServiceInfo};
use okena_core::test_env::{
    EnvState, HealthSeen, Link, Liveness, PREVIEW_MODE, RequirementState, ServiceSeen, Source,
    Target, TestEnvRecord, liveness,
};
use std::collections::HashMap;
use std::time::Duration;

/// How often the section asks again while something runs or is detected.
const POLL: Duration = Duration::from_secs(3);

/// How many characters of an address a row shows before it shortens the
/// middle. A 320px panel fits about this many beside the role and buttons.
const URL_BUDGET: usize = 28;

/// A backend a checkout can run against, as an older `TestEnvStatus` says.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct BackendChoice {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// A mode a checkout can start in, in words.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct ModeInfo {
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// One sentence on what it runs ("Web on this machine, API calls
    /// forwarded to …"), "this machine" being where the daemon runs.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// A requirement of the config, checked by the daemon.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct RequirementCheck {
    pub label: String,
    /// Empty: every mode that runs on the machine.
    #[serde(default)]
    pub modes: Vec<String>,
    #[serde(default)]
    pub state: RequirementState,
    #[serde(default)]
    pub hint: Option<String>,
}

/// The config a checkout starts from.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct ConfigInfo {
    #[serde(default)]
    pub source: Option<Source>,
    /// Where it is kept: the checkout's okena.yaml, or okena's file for the
    /// repository. None for a guess.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub yaml: String,
}

/// okena's detection session working on a checkout's repository.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct Detecting {
    pub session_id: String,
    #[serde(default)]
    pub name: String,
}

/// What one checkout offers, as `TestEnvStatus` says.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub(super) struct Offer {
    pub checkout_id: String,
    pub name: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub backends: Vec<BackendChoice>,
    #[serde(default)]
    pub default_backend: Option<String>,
    #[serde(default)]
    pub preview: bool,
    /// `None`: okena does not know how to run it yet.
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub detecting: Option<Detecting>,
    /// The modes the detection session saw healthy.
    #[serde(default)]
    pub verified: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub modes: Vec<ModeInfo>,
    #[serde(default)]
    pub preview_summary: Option<String>,
    #[serde(default)]
    pub config: Option<ConfigInfo>,
    #[serde(default)]
    pub requirements: Vec<RequirementCheck>,
}

/// Ask the daemon what a session's checkouts offer (`TestEnvStatus`).
/// Blocking: call it off the UI thread.
pub(super) fn fetch_status(
    client: &okena_transport::remote_action::RemoteActionClient,
    project_id: String,
    refresh: bool,
) -> Result<StatusReply, String> {
    client
        .post_action(ActionRequest::TestEnvStatus {
            project_id,
            refresh,
        })
        .and_then(|v| v.ok_or_else(|| "no answer".to_string()))
        .and_then(|v| {
            serde_json::from_value::<StatusReply>(v).map_err(|e| format!("unexpected answer: {e}"))
        })
}

/// The parts of a `TestEnvStatus` reply the section reads.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub(super) struct StatusReply {
    #[serde(default)]
    pub checkouts: Vec<Offer>,
    #[serde(default)]
    environments: Vec<EnvHealth>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
struct EnvHealth {
    #[serde(default)]
    links: Vec<LinkHealth>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
struct LinkHealth {
    url: String,
    #[serde(default)]
    health_status: Option<String>,
    #[serde(default)]
    down_for_ms: u64,
}

/// A record's checkout as the mirror has it: its test-env services, and the
/// host its daemon is reached at.
type Snapshot = (Vec<ApiServiceInfo>, Option<String>);

/// The section's own state on the panel.
#[derive(Default)]
pub(super) struct TestEnvUi {
    /// The session the offers below are for.
    asked_for: Option<String>,
    offers: Option<Result<Vec<Offer>, String>>,
    /// What each link's last probe said, by URL as recorded.
    health: HashMap<String, HealthSeen>,
    /// A start, stop or refresh on its way.
    busy: bool,
    /// A poll is scheduled.
    polling: bool,
}

impl TestEnvUi {
    /// Forget everything about the session that was shown.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

// ─── Pure helpers ────────────────────────────────────────────────────────────

/// The id this client knows a daemon-side project id by: the session's own
/// id carries the connection's prefix, and a record's checkout id does not.
pub(super) fn local_id(session_local_id: &str, session_daemon_id: &str, daemon_id: &str) -> String {
    let prefix = session_local_id
        .strip_suffix(session_daemon_id)
        .unwrap_or_default();
    format!("{prefix}{daemon_id}")
}

/// A link as a person here can open it: a loopback address of a project on
/// another machine points at that machine instead.
pub(super) fn reachable_url(url: &str, remote_host: Option<&str>) -> String {
    let Some(host) = remote_host
        .map(str::trim)
        .filter(|h| !h.is_empty() && !is_loopback(h))
    else {
        return url.to_string();
    };
    for loopback in ["localhost", "127.0.0.1", "0.0.0.0"] {
        for scheme in ["http://", "https://"] {
            let from = format!("{scheme}{loopback}");
            if let Some(rest) = url.strip_prefix(&from)
                && (rest.is_empty() || rest.starts_with([':', '/']))
            {
                return format!("{scheme}{host}{rest}");
            }
        }
    }
    url.to_string()
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
}

/// A URL as its row shows it: `host:port/path`, the scheme and a bare
/// trailing `/` left out, so the part that tells two rows apart is what fits.
pub(super) fn display_url(url: &str) -> String {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    rest.strip_suffix('/').unwrap_or(rest).to_string()
}

/// How an environment really stands ([`liveness`]): its record, its
/// services as the workspace mirror has them, and its links' last probes.
pub(super) fn liveness_of(
    record: &TestEnvRecord,
    services: &[ApiServiceInfo],
    health: &HashMap<String, HealthSeen>,
) -> Liveness {
    let seen: Vec<ServiceSeen> = services
        .iter()
        .map(|s| ServiceSeen {
            status: s.status.clone(),
            exit_code: s.exit_code,
        })
        .collect();
    let probes: Vec<Option<HealthSeen>> = record
        .links
        .iter()
        .map(|l| health.get(&l.url).copied())
        .collect();
    liveness(record, &seen, &probes)
}

/// The colour of an environment's state.
pub(super) fn liveness_tone(state: &Liveness) -> Tone {
    match state {
        Liveness::Running => Tone::Good,
        Liveness::Starting | Liveness::Detecting | Liveness::Deploying => Tone::Live,
        Liveness::NotResponding | Liveness::Crashed { .. } | Liveness::Failed => Tone::Bad,
        Liveness::Stopped | Liveness::Unknown => Tone::Muted,
    }
}

/// The words for an environment's state, with the exit code of a crash.
pub(super) fn liveness_text(state: &Liveness) -> String {
    match state {
        Liveness::Crashed {
            exit_code: Some(code),
        } => format!("crashed (exit {code})"),
        other => other.label().to_string(),
    }
}

/// A link's dot: green when it answers, red when it does not (blue while
/// its environment is still starting, grey once that is gone), the
/// environment's own colour before the first probe.
pub(super) fn link_tone(health: Option<HealthSeen>, env: &Liveness) -> Tone {
    if env.is_dead() {
        return Tone::Muted;
    }
    match health {
        Some(h) if h.up => Tone::Good,
        Some(h)
            if matches!(env, Liveness::Starting | Liveness::Unknown)
                && h.down_for_ms < okena_core::test_env::NOT_RESPONDING_AFTER_MS =>
        {
            Tone::Live
        }
        Some(_) => Tone::Bad,
        None if matches!(env, Liveness::Running) => Tone::Muted,
        None => liveness_tone(env),
    }
}

/// What a card offers to do about its environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardAction {
    Stop,
    /// Stop waiting on the detection.
    Cancel,
    /// Start it again, as it was.
    Restart,
    /// Take it off the panel.
    Remove,
}

impl CardAction {
    fn label(self) -> &'static str {
        match self {
            CardAction::Stop => "Stop",
            CardAction::Cancel => "Cancel",
            CardAction::Restart => "Restart",
            CardAction::Remove => "Remove",
        }
    }
}

/// The actions of a card. okena can stop and restart what it started; an
/// agent's server it can only take off the panel.
pub(super) fn card_actions(record: &TestEnvRecord, state: &Liveness) -> Vec<CardAction> {
    if record.target != Target::Machine {
        return Vec::new();
    }
    let okenas =
        !record.services.is_empty() || !matches!(record.source, Source::Agent | Source::Agentic);
    match state {
        Liveness::Detecting => vec![CardAction::Cancel],
        _ if state.is_dead() && okenas => vec![CardAction::Restart, CardAction::Remove],
        _ if state.is_dead() => vec![CardAction::Remove],
        _ if record.services.is_empty() => vec![CardAction::Remove],
        _ => vec![CardAction::Stop],
    }
}

/// Where something runs, as a person names it: this Mac (or machine), or the
/// other machine's short name.
pub(super) fn machine_label(remote_host: Option<&str>) -> String {
    match remote_host
        .map(str::trim)
        .filter(|h| !h.is_empty() && !is_loopback(h))
    {
        Some(host) if host.parse::<std::net::IpAddr>().is_ok() => host.to_string(),
        Some(host) => host.split('.').next().unwrap_or(host).to_string(),
        None if cfg!(target_os = "macos") => "This Mac".to_string(),
        None => "This machine".to_string(),
    }
}

/// A mode's summary with "this machine" said as the Where choice says it.
pub(super) fn localize_summary(summary: &str, machine: &str) -> String {
    let place = match machine {
        "This Mac" => "this Mac".to_string(),
        "This machine" => "this machine".to_string(),
        other => other.to_string(),
    };
    summary.replace("this machine", &place)
}

/// The modes to choose from: the daemon's, or (from an older daemon) its
/// bare backend names.
pub(super) fn modes_of(offer: &Offer) -> Vec<ModeInfo> {
    if !offer.modes.is_empty() {
        return offer.modes.clone();
    }
    offer
        .backends
        .iter()
        .map(|b| ModeInfo {
            name: b.name.clone(),
            label: okena_core::test_env::mode_label(&b.name),
            summary: b.description.clone().unwrap_or_default(),
            description: None,
        })
        .collect()
}

/// The requirements that apply to `mode` (`preview` for a deployment).
pub(super) fn requirements_for<'a>(offer: &'a Offer, mode: &str) -> Vec<&'a RequirementCheck> {
    offer
        .requirements
        .iter()
        .filter(|r| {
            if r.modes.is_empty() {
                mode != PREVIEW_MODE
            } else {
                r.modes.iter().any(|m| m == mode)
            }
        })
        .collect()
}

/// A requirement's mark and colour.
pub(super) fn requirement_mark(state: RequirementState) -> (&'static str, Tone) {
    match state {
        RequirementState::Met => ("\u{2713}", Tone::Good),
        RequirementState::Missing => ("\u{2717}", Tone::Bad),
        RequirementState::Unknown => ("?", Tone::Muted),
    }
}

/// What the Start button says: exactly what pressing it does.
pub(super) fn start_label(target: Target, offer: &Offer, busy: bool) -> &'static str {
    match (target, offer.source, &offer.detecting) {
        _ if busy => "Working\u{2026}",
        (Target::Preview, _, _) => "Deploy preview",
        (_, None, Some(_)) => "Start when detected",
        (_, None, None) => "Detect and start",
        (_, Some(_), _) => "Start dev server",
    }
}

/// A role's name as its chip shows it.
fn role_label(role: Option<&str>) -> &'static str {
    match role.map(str::to_ascii_lowercase).as_deref() {
        Some("api" | "backend") => "API",
        Some("proxy") => "Proxy",
        _ => "Web",
    }
}

/// A link's short name: its own when it is one, else its role's. An agent's
/// sentence ("PR #42 (Radix dialogs) web, against shared dev backend")
/// reads as `Web`, the sentence going to the tooltip.
pub(super) fn short_label(link: &Link) -> String {
    let label = link.label.trim();
    let short =
        !label.is_empty() && label.chars().count() <= 16 && label.split_whitespace().count() <= 3;
    if short {
        label.to_string()
    } else {
        role_label(link.role.as_deref()).to_string()
    }
}

/// What a link's row says on hover: its description (or the long label its
/// short one replaced), then the full address.
pub(super) fn link_tip(link: &Link, url: &str) -> String {
    let long_label = Some(link.label.trim()).filter(|l| !l.is_empty() && *l != short_label(link));
    let lines: Vec<&str> = [link.description.as_deref().or(long_label), Some(url)]
        .into_iter()
        .flatten()
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines.join("\n")
}

/// `text` in at most `max` characters, the middle left out. The port and
/// what follows it are kept whole when they fit in half: they tell two rows
/// apart.
pub(super) fn middle_truncate(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max || max < 5 {
        return text.to_string();
    }
    let host_end = chars.iter().position(|c| *c == '/').unwrap_or(chars.len());
    let port_tail = chars[..host_end]
        .iter()
        .rposition(|c| *c == ':')
        .map(|i| chars.len() - i)
        .filter(|tail| *tail <= max / 2);
    let tail = port_tail.unwrap_or((max - 1) / 2);
    let head = max - 1 - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push('\u{2026}');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The quiet words beside a card's name: where it runs, and which backend.
pub(super) fn card_tags(record: &TestEnvRecord, remote_host: Option<&str>) -> String {
    if record.target == Target::Preview {
        return "Preview deployment".to_string();
    }
    let mut tags = vec![machine_label(remote_host)];
    let backend = record.backend.trim();
    if !backend.is_empty() {
        tags.push(format!("{backend} backend"));
    }
    tags.join(" \u{b7} ")
}

/// Where a checkout's config is from, in the footer's words.
pub(super) fn source_text(offer: &Offer) -> &'static str {
    match offer.source {
        Some(Source::Config) => "okena.yaml",
        Some(Source::Proposed) => "detected by okena",
        Some(_) => "guessed from package.json",
        None => "none yet",
    }
}

/// The detection session's notes as separate points.
pub(super) fn note_points(notes: &str) -> Vec<String> {
    let lines: Vec<&str> = notes
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '\u{2022}']).trim())
        .filter(|l| !l.is_empty())
        .collect();
    let split = if lines.len() == 1 {
        lines[0].split("; ").collect()
    } else {
        lines
    };
    split
        .into_iter()
        .map(|p| p.trim().trim_end_matches(';').to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// A path with the home folder said as `~`.
pub(super) fn tilde(path: &str) -> String {
    match dirs::home_dir().map(|h| h.to_string_lossy().to_string()) {
        Some(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_string(),
    }
}

/// Whether an environment counts as running for the Start group's collapse.
pub(super) fn is_live(record: &TestEnvRecord) -> bool {
    matches!(
        record.state,
        EnvState::Running | EnvState::WaitingForAgent | EnvState::Deploying
    )
}

/// What a down address says on hover.
pub(super) fn health_note(health: Option<HealthSeen>) -> Option<String> {
    let h = health.filter(|h| !h.up)?;
    Some(match h.down_for_ms / 1000 {
        0 => "Not responding".to_string(),
        secs => format!("Not responding for {secs}s"),
    })
}

/// What a compact row says it belongs to on hover.
pub(super) fn compact_context(target: Target, tags: &str, state: &Liveness) -> String {
    let base = format!("{} \u{b7} {tags}", env_title(target));
    if state.is_up() {
        base
    } else {
        format!("{base} \u{b7} {}", liveness_text(state))
    }
}

/// What a card calls an environment.
pub(super) fn env_title(target: Target) -> &'static str {
    match target {
        Target::Machine => "Dev server",
        Target::Preview => "Preview",
    }
}

/// The repository's short name, for "Working out how to run webapp…".
pub(super) fn repo_name(offer: &Offer) -> &str {
    offer
        .repo
        .rsplit('/')
        .next()
        .filter(|r| !r.is_empty())
        .unwrap_or(offer.name.as_str())
}

/// What an address row says on hover: what it belongs to (in the compact
/// block, where there is no card header), then [`link_tip`].
pub(super) fn row_tip(context: &str, link: &Link, url: &str) -> String {
    let tip = link_tip(link, url);
    match context.trim() {
        "" => tip,
        context => format!("{context}\n{tip}"),
    }
}

/// The button that opens the Start dialog: its icon and words.
pub(super) fn start_button_label(live: bool, compact: bool) -> (&'static str, &'static str) {
    match (live, compact) {
        (true, _) => ("icons/plus.svg", "Start another"),
        (false, true) => ("icons/play.svg", "Test environment"),
        (false, false) => ("icons/plus.svg", "Start test environment"),
    }
}

/// Whether the section should ask again soon.
fn needs_poll(records: &[TestEnvRecord], offers: Option<&Result<Vec<Offer>, String>>) -> bool {
    records.iter().any(is_live)
        || matches!(offers, Some(Ok(list)) if list.iter().any(|o| o.detecting.is_some()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Muted,
    Live,
    Good,
    Bad,
}

impl Tone {
    fn color(self, cx: &App) -> u32 {
        let t = theme(cx);
        match self {
            Tone::Muted => t.text_muted,
            Tone::Live => t.term_blue,
            Tone::Good => t.success,
            Tone::Bad => t.error,
        }
    }
}

// ─── The panel's half ────────────────────────────────────────────────────────

impl AgentSessionPanel {
    fn daemon_session_id(&self) -> String {
        okena_transport::client::strip_prefix(&self.project_id, self.client.connection_id())
    }

    /// Ask the daemon what the session's checkouts offer and whether each
    /// link answers: once per session shown, again after an action
    /// (`force`), and on the poll. `refresh` also looks for previews again.
    fn fetch_test_env_offers(&mut self, force: bool, refresh: bool, cx: &mut Context<Self>) {
        if !force && self.test_env.asked_for.as_deref() == Some(self.project_id.as_str()) {
            return;
        }
        self.test_env.asked_for = Some(self.project_id.clone());
        if refresh {
            self.test_env.busy = true;
        }
        let client = self.client.clone();
        let project_id = self.daemon_session_id();
        let asked_for = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let result =
                crate::blocking::unblock(move || fetch_status(&client, project_id, refresh)).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.project_id != asked_for {
                        return;
                    }
                    if refresh {
                        this.test_env.busy = false;
                    }
                    match result {
                        Ok(reply) => {
                            this.test_env.health = reply
                                .environments
                                .iter()
                                .flat_map(|e| e.links.iter())
                                .filter_map(|l| {
                                    l.health_status.as_deref().map(|h| {
                                        (
                                            l.url.clone(),
                                            HealthSeen {
                                                up: h == "up",
                                                down_for_ms: l.down_for_ms,
                                            },
                                        )
                                    })
                                })
                                .collect();
                            this.test_env.offers = Some(Ok(reply.checkouts));
                        }
                        Err(error) => this.test_env.offers = Some(Err(error)),
                    }
                    this.schedule_test_env_poll(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Ask again in a moment while something runs or is being detected.
    fn schedule_test_env_poll(&mut self, cx: &mut Context<Self>) {
        let records = self
            .workspace
            .read(cx)
            .project(&self.project_id)
            .and_then(|p| p.agent.as_ref())
            .map(|a| a.test_envs.clone())
            .unwrap_or_default();
        if self.test_env.polling || !needs_poll(&records, self.test_env.offers.as_ref()) {
            return;
        }
        self.test_env.polling = true;
        let asked_for = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.test_env.polling = false;
                    if this.project_id == asked_for {
                        this.fetch_test_env_offers(true, false, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// Send a test-env action, toasting a failure (and `success`), then read
    /// the offers again.
    fn post_test_env(
        &mut self,
        action: ActionRequest,
        failure: &'static str,
        success: Option<fn(&serde_json::Value) -> String>,
        cx: &mut Context<Self>,
    ) {
        if self.test_env.busy {
            return;
        }
        self.test_env.busy = true;
        cx.notify();
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || client.post_action(action)).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.test_env.busy = false;
                    match result {
                        Ok(value) => {
                            if let Some(success) = success {
                                let text = success(&value.unwrap_or_default());
                                crate::views::panels::toast::ToastManager::success(text, cx);
                            }
                            this.fetch_test_env_offers(true, false, cx);
                        }
                        Err(error) => crate::views::panels::toast::ToastManager::error(
                            format!("{failure}: {error}"),
                            cx,
                        ),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Stop, cancel, restart or remove a card's environment.
    fn card_action(&mut self, action: CardAction, record: &TestEnvRecord, cx: &mut Context<Self>) {
        let project_id = self.daemon_session_id();
        let checkout_id = Some(record.checkout_id.clone());
        let (request, failure) = match action {
            CardAction::Stop | CardAction::Cancel | CardAction::Remove => (
                ActionRequest::TestEnvStop {
                    project_id,
                    checkout_id,
                    target: record.target,
                    remove: action == CardAction::Remove,
                },
                "Could not stop the test environment",
            ),
            CardAction::Restart => (
                ActionRequest::TestEnvStart {
                    project_id,
                    checkout_id,
                    backend: Some(record.backend.clone()).filter(|b| !b.trim().is_empty()),
                    target: record.target,
                },
                "Could not start the test environment",
            ),
        };
        self.post_test_env(request, failure, None, cx);
    }

    /// Open the Start a test environment dialog for this session.
    fn open_test_env_dialog(&mut self, cx: &mut Context<Self>) {
        let project_id = self.project_id.clone();
        self.request_broker.update(cx, |broker, cx| {
            broker.push_overlay_request(
                okena_workspace::requests::OverlayRequest::Project(
                    okena_workspace::requests::ProjectOverlay {
                        project_id,
                        kind: okena_workspace::requests::ProjectOverlayKind::TestEnvStart,
                    },
                ),
                cx,
            );
        });
    }

    /// Ask once per session shown, and keep asking while something runs: a
    /// start from the dialog makes an environment appear here without this
    /// panel having asked.
    fn ensure_test_env_fetch(&self, records: &[TestEnvRecord], cx: &mut Context<Self>) {
        let first = self.test_env.asked_for.as_deref() != Some(self.project_id.as_str());
        let poll = !self.test_env.polling && needs_poll(records, self.test_env.offers.as_ref());
        if !first && !poll {
            return;
        }
        // Render cannot change the panel; ask right after it.
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| {
                if first {
                    this.fetch_test_env_offers(false, false, cx);
                } else {
                    this.schedule_test_env_poll(cx);
                }
            });
        });
    }

    /// The session's test environments with their checkouts' state, as the
    /// workspace mirror has them.
    fn test_env_records(&self, cx: &App) -> (Vec<TestEnvRecord>, Vec<Snapshot>) {
        let session_local = self.project_id.clone();
        let session_daemon = self.daemon_session_id();
        let ws = self.workspace.read(cx);
        let records = ws
            .project(&session_local)
            .and_then(|p| p.agent.as_ref())
            .map(|a| a.test_envs.clone())
            .unwrap_or_default();
        let snapshots = records
            .iter()
            .map(|r| {
                let id = local_id(&session_local, &session_daemon, &r.checkout_id);
                let snapshot = ws.remote_snapshot(&id);
                let services = snapshot
                    .map(|s| {
                        s.services
                            .iter()
                            .filter(|svc| r.services.contains(&svc.name))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                (services, snapshot.and_then(|s| s.host.clone()))
            })
            .collect();
        (records, snapshots)
    }

    /// One line per checkout okena's detection session is working on.
    fn render_detecting_lines(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(Ok(offers)) = &self.test_env.offers else {
            return Vec::new();
        };
        let t = theme(cx);
        offers
            .iter()
            .filter_map(|offer| {
                let detecting = offer.detecting.as_ref()?;
                let session = local_id(
                    &self.project_id,
                    &self.daemon_session_id(),
                    &detecting.session_id,
                );
                Some(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(spinner(cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_secondary))
                                .child(format!(
                                    "Detecting how to run {}\u{2026}",
                                    repo_name(offer)
                                )),
                        )
                        .child(text_link(
                            format!("test-env-open-detect-{}", offer.checkout_id),
                            "Open session",
                            cx,
                            cx.listener(move |this, _, _, cx| {
                                this.open_project(session.clone(), cx)
                            }),
                        ))
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// The section. Offered while the session is open: the running
    /// environments, a line while okena detects, and one button that opens
    /// the Start dialog.
    pub(super) fn render_test_env(&self, cx: &mut Context<Self>) -> AnyElement {
        let (records, snapshots) = self.test_env_records(cx);
        self.ensure_test_env_fetch(&records, cx);

        let t = theme(cx);
        let older = matches!(&self.test_env.offers, Some(Err(e)) if super::is_older_daemon(e));
        let mut header = h_flex()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .pt(px(14.0))
            .pb(px(4.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_muted))
                    .child("TEST ENVIRONMENT"),
            );
        if !older {
            header = header.child(
                okena_ui::icon_button::icon_button_sized(
                    "test-env-refresh",
                    "icons/refresh.svg",
                    18.0,
                    11.0,
                    &t,
                )
                .flex_shrink_0()
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Check again, previews too")
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| this.fetch_test_env_offers(true, true, cx))),
            );
        }
        let mut body = v_flex().w_full().gap(px(8.0)).child(header);

        // An older daemon cannot do any of this: say that, and only that.
        if older {
            return body.child(note(super::OLDER_DAEMON, cx)).into_any_element();
        }

        let live = records.iter().any(is_live);
        for (record, (services, host)) in records.iter().zip(snapshots) {
            body = body.child(self.render_env_card(record, &services, host.as_deref(), cx));
        }
        body = body.children(self.render_detecting_lines(cx));
        match &self.test_env.offers {
            Some(Err(error)) => {
                body = body.child(error_line(
                    format!("Test environments unavailable: {error}"),
                    cx,
                ));
            }
            Some(Ok(offers)) => {
                for offer in offers {
                    if let Some(error) = &offer.error {
                        body = body.child(error_line(
                            format!("The test_env config does not read: {error}"),
                            cx,
                        ));
                    }
                }
                body = body.child(self.render_start_button(live, false, cx));
            }
            None => {}
        }
        body.into_any_element()
    }

    /// "+ Start test environment", or "+ Start another" when one runs.
    fn render_start_button(&self, live: bool, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let (icon, label) = start_button_label(live, compact);
        h_flex()
            .id("test-env-open-dialog")
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(rgb(t.border))
            .cursor_pointer()
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary)))
            .child(
                svg()
                    .path(icon)
                    .size(px(11.0))
                    .flex_shrink_0()
                    .text_color(rgb(t.text_secondary)),
            )
            .child(label)
            .on_click(cx.listener(|this, _, _, cx| this.open_test_env_dialog(cx)))
            .into_any_element()
    }

    /// The floating summary card's part: each running environment's
    /// addresses in a row (where it runs on hover), else a small button
    /// that opens the Start dialog.
    pub(super) fn render_test_env_compact(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (records, snapshots) = self.test_env_records(cx);
        self.ensure_test_env_fetch(&records, cx);
        if matches!(&self.test_env.offers, Some(Err(e)) if super::is_older_daemon(e)) {
            return None;
        }
        let t = theme(cx);
        let mut block = v_flex().w_full().min_w_0().gap(px(2.0));
        let mut any = false;
        for (record, (services, host)) in records.iter().zip(snapshots) {
            let alive = liveness_of(record, &services, &self.test_env.health);
            // Only what can be used, or is on its way: a dead one is the
            // panel's to show.
            if !is_live(record) || alive.is_dead() {
                continue;
            }
            any = true;
            let tone = liveness_tone(&alive);
            let state = liveness_text(&alive);
            let tags = card_tags(record, host.as_deref());
            let key = format!("compact-{}-{:?}", record.checkout_id, record.target);
            if record.links.is_empty() {
                block = block.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(4.0))
                        .child(dot_sized(tone, 6.0, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_secondary))
                                .child(format!("{} \u{b7} {state}", env_title(record.target))),
                        ),
                );
            }
            for (i, link) in record.links.iter().enumerate() {
                let health = self.test_env.health.get(&link.url).copied();
                let url = reachable_url(&link.url, host.as_deref());
                let mut row = self.link_row(
                    link,
                    &format!("{key}-{i}"),
                    &url,
                    link_tone(health, &alive),
                    &compact_context(record.target, &tags, &alive),
                    health,
                    cx,
                );
                row = row.py(px(1.0));
                block = block.child(row);
            }
        }
        if any {
            return Some(block.into_any_element());
        }
        if !matches!(self.test_env.offers, Some(Ok(_))) {
            return None;
        }
        let detecting = self.render_detecting_lines(cx);
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.0))
                .children(detecting)
                .child(h_flex().child(self.render_start_button(false, true, cx)))
                .into_any_element(),
        )
    }

    fn render_env_card(
        &self,
        record: &TestEnvRecord,
        services: &[ApiServiceInfo],
        remote_host: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let alive = liveness_of(record, services, &self.test_env.health);
        let tone = liveness_tone(&alive);
        let state = liveness_text(&alive);
        let title = env_title(record.target);
        let key = format!("{}-{:?}", record.checkout_id, record.target);

        let mut head = h_flex()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .child(dot(tone, cx))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_primary))
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(rgb(t.text_muted))
                    .child(card_tags(record, remote_host)),
            );
        // The dot says "running"; anything else is worth a word.
        if state != "running" {
            head = head.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_color(rgb(tone.color(cx)))
                    .child(state),
            );
        }
        for action in card_actions(record, &alive) {
            let record = record.clone();
            head = head.child(text_link(
                format!("test-env-{}-{key}", action.label()),
                action.label(),
                cx,
                cx.listener(move |this, _, _, cx| this.card_action(action, &record, cx)),
            ));
        }

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(4.0))
            .p(px(8.0))
            .rounded(px(6.0))
            .bg(rgb(t.bg_secondary))
            .border_1()
            .border_color(rgb(t.border))
            .child(head);

        for (i, link) in record.links.iter().enumerate() {
            let health = self.test_env.health.get(&link.url).copied();
            card = card.child(self.link_row(
                link,
                &format!("{key}-{i}"),
                &reachable_url(&link.url, remote_host),
                link_tone(health, &alive),
                "",
                health,
                cx,
            ));
        }
        if alive == Liveness::NotResponding && record.services.is_empty() {
            card = card.child(note(
                "Its address has stopped answering: the agent's server is probably gone.",
                cx,
            ));
        }
        if record.links.is_empty() && record.state == EnvState::Deploying {
            card = card.child(note("The link appears when the deploy finishes.", cx));
        }
        if record.links.is_empty() && record.state == EnvState::WaitingForAgent {
            card = card.child(note(
                "Starts here once okena has worked out how to run it.",
                cx,
            ));
        }
        for service in services.iter().filter(|s| s.status != "running") {
            card = card.child(note(
                format!(
                    "{}: {}",
                    service
                        .name
                        .trim_start_matches(okena_core::test_env::SERVICE_PREFIX),
                    service.status
                ),
                cx,
            ));
        }
        if let Some(detail) = &record.detail {
            card = card.child(if record.state == EnvState::Failed {
                error_line(detail.clone(), cx)
            } else {
                note(detail.clone(), cx)
            });
        }
        card.into_any_element()
    }

    /// One address: health dot, role chip, the address (the row's main
    /// part), open and copy. A click on the row opens it; its description
    /// and the full address show on hover.
    #[allow(clippy::too_many_arguments)]
    fn link_row(
        &self,
        link: &Link,
        key: &str,
        url: &str,
        tone: Tone,
        context: &str,
        health: Option<HealthSeen>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = theme(cx);
        let open = url.to_string();
        let copy = url.to_string();
        let open_button = url.to_string();
        let tip = match health_note(health) {
            Some(note) => format!("{note}\n{}", row_tip(context, link, url)),
            None => row_tip(context, link, url),
        };
        h_flex()
            .id(SharedString::from(format!("test-env-link-{key}")))
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .px(px(4.0))
            .py(px(2.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .on_click(move |_, _window, cx| cx.open_url(&open))
            .child(dot_sized(tone, 6.0, cx))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .rounded(px(3.0))
                    .bg(rgb(t.bg_hover))
                    .text_size(px(10.0))
                    .text_color(rgb(t.text_secondary))
                    .child(short_label(link)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.term_blue))
                    .child(middle_truncate(&display_url(url), URL_BUDGET)),
            )
            .child(
                okena_ui::icon_button::icon_button_sized(
                    SharedString::from(format!("test-env-open-{key}")),
                    "icons/external-link.svg",
                    20.0,
                    12.0,
                    &t,
                )
                .flex_shrink_0()
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Open in the browser").build(window, cx)
                })
                .on_click(move |_, _window, cx| {
                    cx.stop_propagation();
                    cx.open_url(&open_button);
                }),
            )
            .child(
                okena_ui::icon_button::icon_button_sized(
                    SharedString::from(format!("test-env-copy-{key}")),
                    "icons/copy.svg",
                    20.0,
                    12.0,
                    &t,
                )
                .flex_shrink_0()
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Copy address").build(window, cx)
                })
                .on_click(move |_, _window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    crate::workspace::toast::ToastManager::success("Copied the address", cx);
                }),
            )
    }
}

// ─── Small elements ──────────────────────────────────────────────────────────

pub(super) fn dot(tone: Tone, cx: &App) -> AnyElement {
    dot_sized(tone, 8.0, cx)
}

pub(super) fn dot_sized(tone: Tone, size: f32, cx: &App) -> AnyElement {
    div()
        .flex_shrink_0()
        .size(px(size))
        .rounded_full()
        .bg(rgb(tone.color(cx)))
        .into_any_element()
}

pub(super) fn spinner(cx: &App) -> AnyElement {
    svg()
        .path("icons/refresh.svg")
        .size(px(12.0))
        .flex_shrink_0()
        .text_color(rgb(theme(cx).term_blue))
        .with_animation(
            "test-env-spinner",
            Animation::new(Duration::from_millis(1200)).repeat(),
            |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
        )
        .into_any_element()
}

pub(super) fn note(text: impl Into<String>, cx: &App) -> AnyElement {
    let t = theme(cx);
    div()
        .w_full()
        .min_w_0()
        .text_size(px(11.0))
        .text_color(rgb(t.text_muted))
        .child(text.into())
        .into_any_element()
}

pub(super) fn error_line(text: impl Into<String>, cx: &App) -> AnyElement {
    let t = theme(cx);
    div()
        .w_full()
        .min_w_0()
        .text_size(px(11.0))
        .text_color(rgb(t.error))
        .child(text.into())
        .into_any_element()
}

/// A small text button for the quiet actions (Stop, Re-detect, View).
pub(super) fn text_link(
    id: String,
    label: &str,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let t = theme(cx);
    div()
        .id(SharedString::from(id))
        .flex_shrink_0()
        .cursor_pointer()
        .text_size(px(11.0))
        .text_color(rgb(t.text_secondary))
        .hover(|s| s.text_color(rgb(t.text_primary)).underline())
        .child(label.to_string())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        .into_any_element()
}

/// A labelled control in the Start group.
pub(super) fn field(label: &str, control: AnyElement, cx: &App) -> AnyElement {
    let t = theme(cx);
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(t.text_muted))
                .child(label.to_string()),
        )
        .child(control)
        .into_any_element()
}

/// The frame of a segmented control; its segments share the width.
pub(super) fn segmented(cx: &App) -> Div {
    let t = theme(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(5.0))
        .bg(rgb(t.bg_secondary))
        .border_1()
        .border_color(rgb(t.border))
}

pub(super) fn segment(
    id: String,
    label: &str,
    selected: bool,
    enabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = theme(cx);
    div()
        .id(SharedString::from(id))
        .flex_1()
        .min_w_0()
        .flex()
        .justify_center()
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .text_size(ui_text_ms(cx))
        .when(selected, |el| {
            el.bg(rgb(t.bg_hover))
                .text_color(rgb(t.text_primary))
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!selected, |el| el.text_color(rgb(t.text_secondary)))
        .when(enabled && !selected, |el| {
            el.cursor_pointer()
                .hover(|s| s.text_color(rgb(t.text_primary)))
        })
        .when(!enabled, |el| el.opacity(0.45))
        .child(div().min_w_0().truncate().child(label.to_string()))
}

/// One line of the checklist: ✓/✗/? and the requirement, with how to fix
/// one that is not met (a click copies it).
pub(super) fn requirement_row(need: &RequirementCheck, key: &str, cx: &App) -> AnyElement {
    let t = theme(cx);
    let (mark, tone) = requirement_mark(need.state);
    let mut row = v_flex().w_full().min_w_0().gap(px(1.0)).child(
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(10.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(tone.color(cx)))
                    .child(mark),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(rgb(if need.state == RequirementState::Met {
                        t.text_muted
                    } else {
                        t.text_secondary
                    }))
                    .child(need.label.clone()),
            ),
    );
    if need.state != RequirementState::Met
        && let Some(hint) = need.hint.clone().filter(|h| !h.trim().is_empty())
    {
        let copy = hint.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("test-env-hint-{key}")))
                .pl(px(16.0))
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(rgb(t.text_muted))
                .hover(|s| s.text_color(rgb(t.text_secondary)))
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Copy").build(window, cx)
                })
                .on_click(move |_, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    crate::workspace::toast::ToastManager::success("Copied", cx);
                })
                .child(hint),
        );
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings gpui's own `test` attribute over std's.
    use super::{
        ApiServiceInfo, CardAction, HealthSeen, Link, Liveness, ModeInfo, Offer, RequirementCheck,
        RequirementState, Source, Target, TestEnvRecord, Tone, card_actions, card_tags,
        display_url, health_note, link_tip, link_tone, liveness_of, local_id, localize_summary,
        machine_label, middle_truncate, modes_of, note_points, reachable_url, requirement_mark,
        requirements_for, row_tip, short_label, source_text, start_button_label, start_label,
    };
    use std::collections::HashMap;

    #[test]
    fn a_daemon_id_takes_the_sessions_connection_prefix() {
        assert_eq!(local_id("remote:c1:s1", "s1", "wt9"), "remote:c1:wt9");
        assert_eq!(local_id("s1", "s1", "wt9"), "wt9");
    }

    #[test]
    fn a_loopback_link_of_another_machine_points_at_that_machine() {
        let devbox = Some("devbox-me-code");
        assert_eq!(
            reachable_url("http://localhost:41000/app", devbox),
            "http://devbox-me-code:41000/app"
        );
        assert_eq!(
            reachable_url("http://127.0.0.1:41000", devbox),
            "http://devbox-me-code:41000"
        );
        assert_eq!(
            reachable_url("http://localhost:41000", Some("127.0.0.1")),
            "http://localhost:41000"
        );
        assert_eq!(
            reachable_url("http://localhost:41000", None),
            "http://localhost:41000"
        );
        assert_eq!(
            reachable_url("https://pr-1.preview.example.com", devbox),
            "https://pr-1.preview.example.com"
        );
        assert_eq!(
            reachable_url("http://localhostish.dev", devbox),
            "http://localhostish.dev"
        );
    }

    fn service(name: &str, status: &str) -> ApiServiceInfo {
        serde_json::from_value(serde_json::json!({
            "name": name, "status": status, "terminal_id": null, "ports": [],
            "exit_code": null, "kind": "okena", "is_extra": false,
        }))
        .unwrap()
    }

    #[test]
    fn a_card_reads_its_state_from_its_services_and_probes() {
        let record = TestEnvRecord {
            services: vec!["test-env: web".into(), "test-env: api".into()],
            links: vec![Link {
                url: "http://localhost:47000".into(),
                ..Link::default()
            }],
            ..TestEnvRecord::default()
        };
        let both = |a, b| vec![service("test-env: web", a), service("test-env: api", b)];
        let mut health = HashMap::new();
        assert_eq!(
            liveness_of(&record, &both("running", "running"), &health),
            Liveness::Starting
        );
        health.insert(
            "http://localhost:47000".to_string(),
            HealthSeen {
                up: true,
                down_for_ms: 0,
            },
        );
        assert_eq!(
            liveness_of(&record, &both("running", "running"), &health),
            Liveness::Running
        );
        assert_eq!(liveness_of(&record, &[], &health), Liveness::Stopped);
        assert!(matches!(
            liveness_of(&record, &both("crashed", "running"), &health),
            Liveness::Crashed { .. }
        ));
        assert_eq!(
            card_actions(&record, &Liveness::Stopped),
            [CardAction::Restart, CardAction::Remove]
        );
        assert_eq!(
            card_actions(&record, &Liveness::Running),
            [CardAction::Stop]
        );

        // The user's case: an agent's server that is gone.
        let reported = TestEnvRecord {
            source: Source::Agent,
            links: vec![Link {
                url: "http://localhost:41000".into(),
                ..Link::default()
            }],
            ..TestEnvRecord::default()
        };
        let mut gone = HashMap::new();
        assert_eq!(liveness_of(&reported, &[], &gone), Liveness::Unknown);
        gone.insert(
            "http://localhost:41000".to_string(),
            HealthSeen {
                up: false,
                down_for_ms: 45_000,
            },
        );
        let state = liveness_of(&reported, &[], &gone);
        assert_eq!(state, Liveness::NotResponding);
        assert_eq!(card_actions(&reported, &state), [CardAction::Remove]);
        assert_eq!(
            link_tone(gone.get("http://localhost:41000").copied(), &state),
            Tone::Bad
        );
        assert_eq!(
            health_note(gone.get("http://localhost:41000").copied()).as_deref(),
            Some("Not responding for 45s")
        );
    }

    #[test]
    fn a_row_shows_host_and_port_without_the_scheme() {
        assert_eq!(display_url("http://devbox-me:41001/"), "devbox-me:41001");
        assert_eq!(
            display_url("https://pr-7.preview.dev.x.ai/app"),
            "pr-7.preview.dev.x.ai/app"
        );
        assert_eq!(display_url("localhost:3000"), "localhost:3000");
    }

    #[test]
    fn a_long_address_loses_its_middle_and_keeps_its_port() {
        assert_eq!(middle_truncate("localhost:41001", 28), "localhost:41001");
        let long = "devbox.tailnet-12345.ts.net:41001";
        let short = middle_truncate(long, 28);
        assert_eq!(short.chars().count(), 28);
        assert_eq!(short, "devbox.tailnet-12345.\u{2026}:41001");
        let path = middle_truncate("devbox.tailnet-12345.ts.net:41001/app/x", 28);
        assert!(path.ends_with(":41001/app/x"), "{path}");
        let host = middle_truncate("pr-1234.preview.staging.example.com", 28);
        assert_eq!(host.chars().count(), 28);
        assert!(
            host.starts_with("pr-1234.") && host.ends_with("example.com"),
            "{host}"
        );
    }

    #[test]
    fn where_it_runs_is_this_machine_or_the_other_ones_short_name() {
        let here = if cfg!(target_os = "macos") {
            "This Mac"
        } else {
            "This machine"
        };
        assert_eq!(machine_label(None), here);
        assert_eq!(machine_label(Some("127.0.0.1")), here);
        assert_eq!(
            machine_label(Some("devbox.tailnet-1234.ts.net")),
            "devbox"
        );
        assert_eq!(machine_label(Some("10.0.0.7")), "10.0.0.7");

        let record = TestEnvRecord {
            backend: "dev".into(),
            ..TestEnvRecord::default()
        };
        assert_eq!(
            card_tags(&record, Some("devbox")),
            "devbox \u{b7} dev backend"
        );
        let reported = TestEnvRecord::default();
        assert_eq!(card_tags(&reported, Some("devbox")), "devbox");
        let preview = TestEnvRecord {
            target: Target::Preview,
            ..TestEnvRecord::default()
        };
        assert_eq!(card_tags(&preview, None), "Preview deployment");
    }

    #[test]
    fn an_agents_sentence_becomes_a_short_label_and_a_tooltip() {
        let agent = Link {
            label: "PR #42 (Radix dialogs) web, against shared dev backend".into(),
            url: "http://localhost:5173".into(),
            tags: vec!["local".into()],
            ..Link::default()
        };
        assert_eq!(short_label(&agent), "Web");
        assert_eq!(
            link_tip(&agent, "http://localhost:5173"),
            "PR #42 (Radix dialogs) web, against shared dev backend\nhttp://localhost:5173"
        );
        let api = Link {
            label: "the backend api for this branch".into(),
            role: Some("api".into()),
            description: Some("FastAPI".into()),
            ..Link::default()
        };
        assert_eq!(short_label(&api), "API");
        assert_eq!(link_tip(&api, "http://x:1"), "FastAPI\nhttp://x:1");
        let own = Link {
            label: "Storybook".into(),
            ..Link::default()
        };
        assert_eq!(short_label(&own), "Storybook");
        assert_eq!(link_tip(&own, "http://x:2"), "http://x:2");
    }

    #[test]
    fn a_links_dot_follows_its_probe_within_its_environment() {
        let up = Some(HealthSeen {
            up: true,
            down_for_ms: 0,
        });
        let just_down = Some(HealthSeen {
            up: false,
            down_for_ms: 2_000,
        });
        let long_down = Some(HealthSeen {
            up: false,
            down_for_ms: 40_000,
        });
        assert_eq!(link_tone(up, &Liveness::Running), Tone::Good);
        assert_eq!(link_tone(just_down, &Liveness::Starting), Tone::Live);
        assert_eq!(link_tone(long_down, &Liveness::NotResponding), Tone::Bad);
        assert_eq!(link_tone(just_down, &Liveness::Running), Tone::Bad);
        assert_eq!(link_tone(up, &Liveness::Stopped), Tone::Muted);
        assert_eq!(link_tone(None, &Liveness::Unknown), Tone::Muted);
        assert_eq!(health_note(up), None);
        assert_eq!(
            health_note(Some(HealthSeen {
                up: false,
                down_for_ms: 300
            }))
            .as_deref(),
            Some("Not responding")
        );
    }

    fn webapp_offer() -> Offer {
        serde_json::from_value(serde_json::json!({
            "checkout_id": "wt1", "name": "webapp", "repo": "github.com/acme/webapp",
            "backends": [{"name": "local"}, {"name": "dev"}, {"name": "staging"}],
            "default_backend": "dev", "preview": true, "source": "proposed",
            "detecting": null, "verified": ["dev", "local"], "notes": null,
            "modes": [
                {"name": "local", "label": "Local", "summary": "Web and API on this machine"},
                {"name": "dev", "label": "Dev", "summary": "Web on this machine, API calls forwarded to dev.example.com"},
            ],
            "preview_summary": "Adds the `preview` label to this branch's pull request; the link appears when the deploy finishes",
            "config": {"source": "proposed", "path": "/p/test-envs/x.yaml", "yaml": "components: []\n"},
            "requirements": [
                {"label": "Node.js", "modes": [], "state": "met"},
                {"label": "Staging env", "modes": ["staging"], "state": "missing", "hint": "copy it"},
                {"label": "gcloud login", "modes": ["local"], "state": "unknown"},
                {"label": "gh login", "modes": ["preview"], "state": "met"},
            ],
        }))
        .unwrap()
    }

    #[test]
    fn an_offer_reads_its_modes_requirements_and_config() {
        let offer = webapp_offer();
        assert_eq!(offer.modes.len(), 2);
        assert_eq!(offer.config.as_ref().unwrap().yaml, "components: []\n");
        let labels = |mode: &str| {
            requirements_for(&offer, mode)
                .iter()
                .map(|r| r.label.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("staging"), ["Node.js", "Staging env"]);
        assert_eq!(labels("local"), ["Node.js", "gcloud login"]);
        assert_eq!(labels("preview"), ["gh login"]);
        assert_eq!(
            requirement_mark(RequirementState::Met),
            ("\u{2713}", Tone::Good)
        );
        assert_eq!(
            requirement_mark(RequirementState::Missing),
            ("\u{2717}", Tone::Bad)
        );
        assert_eq!(
            requirement_mark(RequirementState::Unknown),
            ("?", Tone::Muted)
        );
        let unchecked: RequirementCheck =
            serde_json::from_value(serde_json::json!({"label": "x"})).unwrap();
        assert_eq!(unchecked.state, RequirementState::Unknown);
    }

    #[test]
    fn a_mode_is_described_where_it_runs() {
        let dev = "Web on this machine, API calls forwarded to dev.example.com";
        let here = machine_label(None);
        let expected = if cfg!(target_os = "macos") {
            "Web on this Mac, API calls forwarded to dev.example.com"
        } else {
            dev
        };
        assert_eq!(localize_summary(dev, &here), expected);
        assert_eq!(
            localize_summary("Web and API on this machine", "devbox"),
            "Web and API on devbox"
        );
    }

    #[test]
    fn an_older_daemons_backends_still_make_modes() {
        let offer = Offer {
            backends: vec![super::BackendChoice {
                name: "staging".into(),
                description: Some("shared staging".into()),
            }],
            ..Offer::default()
        };
        assert_eq!(
            modes_of(&offer),
            [ModeInfo {
                name: "staging".into(),
                label: "Staging".into(),
                summary: "shared staging".into(),
                description: None,
            }]
        );
    }

    #[test]
    fn the_button_says_what_happens() {
        let offer = webapp_offer();
        assert_eq!(
            start_label(Target::Machine, &offer, false),
            "Start dev server"
        );
        assert_eq!(
            start_label(Target::Preview, &offer, false),
            "Deploy preview"
        );
        assert_eq!(
            start_label(Target::Machine, &offer, true),
            "Working\u{2026}"
        );
        let unknown = Offer::default();
        assert_eq!(
            start_label(Target::Machine, &unknown, false),
            "Detect and start"
        );
        let detecting = Offer {
            detecting: Some(super::Detecting::default()),
            ..Offer::default()
        };
        assert_eq!(
            start_label(Target::Machine, &detecting, false),
            "Start when detected"
        );
    }

    #[test]
    fn the_footer_says_where_the_config_is_from_and_notes_become_points() {
        assert_eq!(source_text(&webapp_offer()), "detected by okena");
        let config = Offer {
            source: Some(Source::Config),
            ..Offer::default()
        };
        assert_eq!(source_text(&config), "okena.yaml");
        assert_eq!(source_text(&Offer::default()), "none yet");
        assert_eq!(
            note_points("local needs gcloud ADC; staging needs .env.staging"),
            ["local needs gcloud ADC", "staging needs .env.staging"]
        );
        assert_eq!(note_points("- one\n- two\n\n"), ["one", "two"]);
        assert!(note_points("  ").is_empty());
    }

    #[test]
    fn the_panel_button_says_start_or_start_another() {
        assert_eq!(
            start_button_label(false, false),
            ("icons/plus.svg", "Start test environment")
        );
        assert_eq!(
            start_button_label(true, false),
            ("icons/plus.svg", "Start another")
        );
        assert_eq!(
            start_button_label(false, true),
            ("icons/play.svg", "Test environment")
        );
        assert_eq!(
            start_button_label(true, true),
            ("icons/plus.svg", "Start another")
        );
    }

    #[test]
    fn a_compact_row_says_what_it_belongs_to_on_hover() {
        let link = Link {
            label: "Web".into(),
            description: Some("Vite".into()),
            ..Link::default()
        };
        assert_eq!(row_tip("", &link, "http://x:1"), "Vite\nhttp://x:1");
        assert_eq!(
            row_tip(
                "Dev server \u{b7} This Mac \u{b7} dev backend",
                &link,
                "http://x:1"
            ),
            "Dev server \u{b7} This Mac \u{b7} dev backend\nVite\nhttp://x:1"
        );
        assert_eq!(super::env_title(Target::Preview), "Preview");
        let offer = Offer {
            name: "webapp-wt".into(),
            repo: "github.com/acme/webapp".into(),
            ..Offer::default()
        };
        assert_eq!(super::repo_name(&offer), "webapp");
        let local = Offer {
            name: "shop".into(),
            ..Offer::default()
        };
        assert_eq!(super::repo_name(&local), "shop");
    }
}
