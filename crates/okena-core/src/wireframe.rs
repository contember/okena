//! Wireframes: screens an agent drew for a UI change, reviewed by a person
//! before the UI is built.
//!
//! A wireframe is a resource of an agent session, like a test environment:
//! a [`WireframeRecord`] kept on the session that **waits** on it
//! ([`crate::harness::AgentSessionState::wireframes`]), with the session that
//! draws it in [`WireframeRecord::made_by`] when that is another one. Agents
//! register and revise it over MCP (`okena_wireframe_register`); a person
//! approves it or asks for changes; the daemon tells the agents.
//!
//! Everything here is pure: the state machine, applying a registration or a
//! review, merging the screens okena finds in a change's `design/` folder,
//! deciding whether a session likely needs one (and so which button shows),
//! the gate that holds implementation back, and the Linear comment. The daemon
//! does the I/O. See `docs/reference/wireframes.md`.

use serde::{Deserialize, Serialize};

/// The bundle id of the OpenPencil desktop app, which opens `.pen` files.
pub const OPENPENCIL_BUNDLE_ID: &str = "net.dannote.open-pencil";

/// The id of the draft okena makes from a change's `design/` folder before
/// anyone registered a wireframe for it.
pub fn discovered_id(change: &str) -> String {
    format!("change:{change}")
}

/// Where a wireframe stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireframeStatus {
    /// Being drawn, or registered without asking for a review yet.
    #[default]
    Draft,
    /// Waiting on a person.
    InReview,
    /// A person asked for changes; the drawing agent is revising it.
    ChangesRequested,
    /// A person approved it: UI may be built against it.
    Approved,
}

/// What happens to a wireframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireframeEvent {
    /// The agent registered screens without asking for a review.
    Save,
    /// The agent registered screens and asked for a review.
    Submit,
    Approve,
    RequestChanges,
}

impl WireframeStatus {
    pub const fn label(self) -> &'static str {
        match self {
            WireframeStatus::Draft => "draft",
            WireframeStatus::InReview => "in review",
            WireframeStatus::ChangesRequested => "changes requested",
            WireframeStatus::Approved => "approved",
        }
    }

    /// The status after `event`, or why it cannot happen now.
    ///
    /// Saving an approved wireframe is refused: new screens after approval
    /// are a new review, so they must be submitted. Approving twice is a
    /// no-op refusal, so a double click does not tell the agents twice.
    pub fn after(self, event: WireframeEvent) -> Result<WireframeStatus, String> {
        use WireframeEvent as E;
        use WireframeStatus as S;
        match (self, event) {
            (S::Approved, E::Save) => {
                Err("this wireframe is approved; submit the new screens for review".into())
            }
            (S::Approved, E::Approve) => Err("this wireframe is already approved".into()),
            (_, E::Save) => Ok(S::Draft),
            (_, E::Submit) => Ok(S::InReview),
            (_, E::Approve) => Ok(S::Approved),
            (S::ChangesRequested, E::RequestChanges) => Ok(S::ChangesRequested),
            (_, E::RequestChanges) => Ok(S::ChangesRequested),
        }
    }

    /// Whether a person is being waited on.
    pub const fn wants_review(self) -> bool {
        matches!(self, WireframeStatus::InReview)
    }
}

/// One screen of a wireframe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeScreen {
    /// Short, file-name-like: `login`, `settings-billing`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The PNG, relative to [`WireframeRecord::root`] (or absolute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The component it was rendered from (`.jsx`), likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// An OpenPencil document (`.pen`), likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pen: Option<String>,
    /// The image's size and modification time (Unix millis), for discovered
    /// screens: what a client keys its copy of the image on.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub size: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub modified_ms: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A person's verdict on one revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
}

/// A note on one screen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenNote {
    pub screen: String,
    pub text: String,
}

/// What a person said about a revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeFeedback {
    pub revision: u32,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<ScreenNote>,
    /// Unix millis.
    pub at: u64,
}

/// A revision posted on a ticket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeShare {
    /// The ticket's display key.
    pub ticket: String,
    pub revision: u32,
    pub at: u64,
}

/// A wireframe: one or more screens, its review state and history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeRecord {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub status: WireframeStatus,
    /// 1 for the first screens registered; one more for each set registered
    /// after a review.
    #[serde(default = "first_revision")]
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<WireframeScreen>,
    /// The absolute directory the screens' paths are relative to, on the
    /// daemon that keeps the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// The OpenSpec change it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The tickets it belongs to, by display key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    /// The session drawing it (daemon project id), when it is not the one
    /// keeping the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
    /// The machine it is being drawn on, when not this one: a devbox
    /// session's wireframe drawn on the Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_on: Option<String>,
    /// The branch its files are pushed to when drawn on another machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The agent's own words about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback: Vec<WireframeFeedback>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<WireframeShare>,
    /// Another daemon's record this one stands for: a wireframe drawn on
    /// this machine for a session on a devbox. Approving it approves that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<WireframeRelay>,
    /// Made by okena from the files in a change's `design/` folder, not
    /// registered by an agent. Never stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discovered: bool,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

fn first_revision() -> u32 {
    1
}

/// Where a relayed wireframe's real record is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeRelay {
    /// The desktop's connection id of the other daemon.
    pub connection_id: String,
    /// The session there (daemon project id).
    pub project_id: String,
    pub wireframe_id: String,
}

/// How a wireframe is started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreateMode {
    /// Tell the session's own agent to draw it (`wireframe-create`).
    #[default]
    Agent,
    /// Start a wireframe agent in the session's group, briefed to draw it.
    NewAgent,
    /// It is drawn on another machine: only record a placeholder saying so,
    /// and answer the branch and change the drawing agent needs.
    Elsewhere,
}

/// A wireframe drawn here for a session on another daemon (a devbox): sent
/// with `WireframeCreate` to this machine's daemon, on a project that is a
/// clone of the same repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayRequest {
    /// Where the waiting session's record is.
    pub target: WireframeRelay,
    /// The branch the session works on: the screens are pushed to it.
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// Where the screens go, relative to the repository: the change's
    /// `design/` folder, or `design/` at the top.
    pub design_dir: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    /// The machine the session is on, by name.
    #[serde(default)]
    pub machine: String,
    /// The repository, as `github.com/owner/name`: this machine draws in its
    /// own clone of it.
    #[serde(default)]
    pub repo: String,
    /// The agent the waiting session runs (e.g. `claude`): the one that
    /// draws here, so it is the same agent whatever this machine's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<String>,
}

/// Where a wireframe's screens go in a checkout: the change's `design/`
/// folder, else `design/` at the top.
pub fn design_dir(change: Option<&str>) -> String {
    match change {
        Some(c) if !c.trim().is_empty() => format!("openspec/changes/{c}/design"),
        _ => "design".to_string(),
    }
}

impl WireframeRecord {
    /// The last person's feedback asking for changes, if that is where it
    /// stands.
    pub fn open_feedback(&self) -> Option<&WireframeFeedback> {
        (self.status == WireframeStatus::ChangesRequested)
            .then(|| self.feedback.last())
            .flatten()
            .filter(|f| f.verdict == ReviewVerdict::RequestChanges)
    }

    /// The screen named `name`.
    pub fn screen(&self, name: &str) -> Option<&WireframeScreen> {
        self.screens.iter().find(|s| s.name == name)
    }

    /// Whether this revision is already on `ticket`.
    pub fn shared_on(&self, ticket: &str) -> bool {
        self.shared
            .iter()
            .any(|s| s.ticket == ticket && s.revision == self.revision)
    }

    /// The tickets it was shared on at its current revision.
    pub fn shared_now(&self) -> Vec<&str> {
        self.shared
            .iter()
            .filter(|s| s.revision == self.revision)
            .map(|s| s.ticket.as_str())
            .collect()
    }
}

// ─── Registering ────────────────────────────────────────────────────────────

/// What an agent registers: a new wireframe, or a new revision of `id`.
/// Unset fields keep what the record had.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<WireframeScreen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Ask a person to review it. Default true: a wireframe is drawn to be
    /// reviewed.
    #[serde(default = "yes")]
    pub submit: bool,
}

fn yes() -> bool {
    true
}

/// Apply `update` to `records`: a new record, or the one it names. Returns
/// the record as it now is.
///
/// A record is matched by `id`; with none, by its change when it has one
/// (a session waits on one wireframe per change), else a new one is made.
/// Anything registered on a wireframe after a review of its revision is the
/// next revision.
pub fn register(
    records: &mut Vec<WireframeRecord>,
    update: WireframeUpdate,
    made_by: Option<&str>,
    now: u64,
) -> Result<WireframeRecord, String> {
    for s in &update.screens {
        if s.name.trim().is_empty() {
            return Err("every screen needs a `name`".into());
        }
        if s.image.is_none() && s.source.is_none() && s.pen.is_none() {
            return Err(format!(
                "screen `{}` names no file: give its `image` (png), `source` (jsx) or `pen`",
                s.name
            ));
        }
    }
    let event = if update.submit {
        WireframeEvent::Submit
    } else {
        WireframeEvent::Save
    };
    let found = match &update.id {
        Some(id) => Some(
            records
                .iter()
                .position(|r| &r.id == id)
                .ok_or_else(|| format!("no wireframe `{id}` on this session"))?,
        ),
        None => records.iter().position(|r| {
            r.change.is_some()
                && r.change == update.change
                && (made_by.is_none() || r.made_by.as_deref() == made_by || r.made_by.is_none())
        }),
    };
    match found {
        Some(i) => {
            let record = &mut records[i];
            let status = record.status.after(event)?;
            let reviewed = record
                .feedback
                .last()
                .is_some_and(|f| f.revision == record.revision);
            if update.screens.is_empty() && record.screens.is_empty() && update.submit {
                return Err("nothing to review yet: register its `screens`".into());
            }
            // Screens are saved over the old files, so the paths alone do
            // not tell a revision: anything registered after a review is
            // the next one.
            if reviewed && (update.submit || !update.screens.is_empty()) {
                record.revision += 1;
            }
            if !update.screens.is_empty() {
                record.screens = update.screens;
            }
            if let Some(t) = update.title.filter(|t| !t.trim().is_empty()) {
                record.title = t;
            }
            if update.root.is_some() {
                record.root = update.root;
            }
            if update.change.is_some() {
                record.change = update.change;
            }
            for t in update.tasks {
                if !record.tasks.contains(&t) {
                    record.tasks.push(t);
                }
            }
            if update.notes.is_some() {
                record.notes = update.notes;
            }
            if record.made_by.is_none() {
                record.made_by = made_by.map(str::to_string);
            }
            record.status = status;
            record.updated_at = now;
            Ok(record.clone())
        }
        None => {
            if update.screens.is_empty() {
                return Err("register at least one screen".into());
            }
            let title = update
                .title
                .filter(|t| !t.trim().is_empty())
                .or_else(|| update.change.clone())
                .unwrap_or_else(|| "Wireframe".into());
            let record = WireframeRecord {
                id: new_id(records, now),
                title,
                status: WireframeStatus::Draft.after(event)?,
                revision: 1,
                screens: update.screens,
                root: update.root,
                change: update.change,
                tasks: update.tasks,
                made_by: made_by.map(str::to_string),
                notes: update.notes,
                created_at: now,
                updated_at: now,
                ..Default::default()
            };
            records.push(record.clone());
            Ok(record)
        }
    }
}

/// A placeholder for a wireframe someone was asked to draw: no screens yet.
pub fn placeholder(
    records: &mut Vec<WireframeRecord>,
    title: &str,
    change: Option<String>,
    tasks: Vec<String>,
    made_by: Option<String>,
    made_on: Option<String>,
    now: u64,
) -> WireframeRecord {
    if let Some(i) = records.iter().position(|r| {
        r.change.is_some() && r.change == change && r.status != WireframeStatus::Approved
    }) {
        let r = &mut records[i];
        if made_by.is_some() {
            r.made_by = made_by;
        }
        if made_on.is_some() {
            r.made_on = made_on;
        }
        r.updated_at = now;
        return r.clone();
    }
    let record = WireframeRecord {
        id: new_id(records, now),
        title: if title.trim().is_empty() {
            change.clone().unwrap_or_else(|| "Wireframe".into())
        } else {
            title.to_string()
        },
        status: WireframeStatus::Draft,
        revision: 1,
        change,
        tasks,
        made_by,
        made_on,
        created_at: now,
        updated_at: now,
        ..Default::default()
    };
    records.push(record.clone());
    record
}

fn new_id(records: &[WireframeRecord], now: u64) -> String {
    let mut n = now % 1_000_000;
    loop {
        let id = format!("wf-{n:06}");
        if !records.iter().any(|r| r.id == id) {
            return id;
        }
        n += 1;
    }
}

// ─── Reviewing ──────────────────────────────────────────────────────────────

/// Record a person's verdict on the record's current revision.
pub fn review(
    record: &mut WireframeRecord,
    verdict: ReviewVerdict,
    text: &str,
    screens: Vec<ScreenNote>,
    now: u64,
) -> Result<(), String> {
    let text = text.trim().to_string();
    let screens: Vec<ScreenNote> = screens
        .into_iter()
        .filter(|n| !n.text.trim().is_empty())
        .collect();
    if verdict == ReviewVerdict::RequestChanges && text.is_empty() && screens.is_empty() {
        return Err("say what to change".into());
    }
    // A placeholder for screens drawn on another machine is approved there,
    // and the approval relayed here; its screens arrive with the branch.
    if record.screens.is_empty() && record.made_on.is_none() {
        return Err("there is nothing to review yet: no screens were registered".into());
    }
    let event = match verdict {
        ReviewVerdict::Approve => WireframeEvent::Approve,
        ReviewVerdict::RequestChanges => WireframeEvent::RequestChanges,
    };
    record.status = record.status.after(event)?;
    record.feedback.push(WireframeFeedback {
        revision: record.revision,
        verdict,
        text,
        screens,
        at: now,
    });
    record.updated_at = now;
    Ok(())
}

/// Feedback as the agent reads it: the text, then one line per screen.
pub fn feedback_text(feedback: &WireframeFeedback) -> String {
    let mut out = feedback.text.clone();
    for n in &feedback.screens {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("- {}: {}", n.screen, n.text.trim()));
    }
    out
}

/// Parse a typed review: lines `screen: note` naming one of `screens` are
/// per-screen notes, everything else is the general text.
pub fn parse_feedback(typed: &str, screens: &[WireframeScreen]) -> (String, Vec<ScreenNote>) {
    let mut text = Vec::new();
    let mut notes = Vec::new();
    for line in typed.lines() {
        let bare = line.trim().trim_start_matches(['-', '*']).trim();
        if let Some((name, note)) = bare.split_once(':')
            && screens
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(name.trim()))
            && !note.trim().is_empty()
        {
            notes.push(ScreenNote {
                screen: name.trim().to_string(),
                text: note.trim().to_string(),
            });
        } else if !line.trim().is_empty() {
            text.push(line.trim().to_string());
        }
    }
    (text.join("\n"), notes)
}

// ─── Discovery ──────────────────────────────────────────────────────────────

/// The records to show for a session: its own, then a draft of the screens
/// okena found in the change's `design/` folder that no record covers.
///
/// A record "covers" a found screen when it has a screen of that name with
/// an image or source in the same folder. Found screens are how `/build`'s
/// wireframes, drawn before okena knew of them, still show and can be
/// reviewed: reviewing the draft adopts it into a record (`discovered_id`).
pub fn with_discovered(
    records: &[WireframeRecord],
    found: &[crate::agent_studio::Wireframe],
    design_root: Option<&str>,
    change: Option<&str>,
) -> Vec<WireframeRecord> {
    let mut out = records.to_vec();
    let (Some(root), Some(change)) = (design_root, change) else {
        return out;
    };
    let covered = |screen: &str| {
        records.iter().any(|r| {
            r.screens.iter().any(|s| {
                s.name == screen
                    || [&s.image, &s.source]
                        .iter()
                        .filter_map(|p| p.as_deref())
                        .any(|p| {
                            p.ends_with(&format!("/{screen}.png")) || p == format!("{screen}.png")
                        })
            })
        })
    };
    let screens: Vec<WireframeScreen> = found
        .iter()
        .filter(|w| !covered(&w.screen))
        .map(|w| WireframeScreen {
            name: w.screen.clone(),
            image: w.png.clone(),
            source: w.jsx.clone(),
            size: w.size,
            modified_ms: w.modified_ms,
            ..Default::default()
        })
        .collect();
    if screens.is_empty() || records.iter().any(|r| r.id == discovered_id(change)) {
        return out;
    }
    out.push(WireframeRecord {
        id: discovered_id(change),
        title: format!("{change} · design/"),
        status: WireframeStatus::Draft,
        revision: 1,
        screens,
        root: Some(root.to_string()),
        change: Some(change.to_string()),
        discovered: true,
        ..Default::default()
    });
    out
}

/// Turn a found draft into a record to keep: no longer discovered.
pub fn adopt(mut draft: WireframeRecord, now: u64) -> WireframeRecord {
    draft.discovered = false;
    draft.status = WireframeStatus::InReview;
    draft.created_at = now;
    draft.updated_at = now;
    draft
}

// ─── Detection ──────────────────────────────────────────────────────────────

/// What okena can see about a session to tell whether its work is a UI
/// change.
#[derive(Clone, Debug, Default)]
pub struct Signals<'a> {
    /// The change's own decision (`SpecLink::wireframe`).
    pub spec_wants: Option<bool>,
    /// Labels of its tickets.
    pub labels: Vec<&'a str>,
    /// Ticket titles and the session's goal.
    pub texts: Vec<&'a str>,
    /// Files it changed, relative to their checkout.
    pub changed: Vec<&'a str>,
    /// Screens already in the change's `design/` folder.
    pub design_screens: usize,
}

/// Whether a session likely needs a wireframe, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detection {
    pub needed: bool,
    pub score: u32,
    pub reasons: Vec<String>,
}

/// Labels that mark a ticket as UI work.
const UI_LABELS: &[&str] = &[
    "frontend",
    "front-end",
    "ui",
    "ux",
    "design",
    "web",
    "webapp",
    "mobile",
    "ios",
    "android",
    "screen",
    "wireframe",
];

/// Words in a title that mark UI work. Matched as whole words.
const UI_WORDS: &[&str] = &[
    "ui",
    "ux",
    "frontend",
    "front-end",
    "screen",
    "screens",
    "page",
    "pages",
    "dialog",
    "modal",
    "form",
    "button",
    "layout",
    "dashboard",
    "wireframe",
    "mockup",
    "design",
    "redesign",
    "sidebar",
    "navbar",
    "view",
    "component",
    "onboarding",
    "settings page",
];

/// Paths that are UI code.
fn is_ui_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let ext = p.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(
        ext,
        "tsx" | "jsx" | "vue" | "svelte" | "css" | "scss" | "html"
    ) {
        return true;
    }
    [
        "frontend/",
        "web/",
        "client/",
        "apps/web/",
        "app/components/",
        "src/components/",
        "src/pages/",
        "src/views/",
        "ui/",
    ]
    .iter()
    .any(|prefix| p.starts_with(prefix) || p.contains(&format!("/{prefix}")))
}

fn words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Score the signals. The change's own decision settles it either way; the
/// rest add up: a UI label 3, a UI word in a title or the goal 2, UI files
/// changed 2, screens already designed 3. Needed from 3.
pub fn detect(signals: &Signals<'_>) -> Detection {
    match signals.spec_wants {
        Some(true) => {
            return Detection {
                needed: true,
                score: 10,
                reasons: vec!["the change says it wants a wireframe".into()],
            };
        }
        Some(false) => {
            return Detection {
                needed: false,
                score: 0,
                reasons: vec!["the change says it needs no wireframe".into()],
            };
        }
        None => {}
    }
    let mut d = Detection::default();
    if let Some(label) = signals
        .labels
        .iter()
        .find(|l| UI_LABELS.contains(&l.to_ascii_lowercase().as_str()))
    {
        d.score += 3;
        d.reasons.push(format!("labelled `{label}`"));
    }
    let mut word_hit = None;
    for text in &signals.texts {
        let ws = words(text);
        if let Some(w) = UI_WORDS.iter().find(|w| ws.iter().any(|x| x == *w)) {
            word_hit = Some(w.to_string());
            break;
        }
    }
    if let Some(w) = word_hit {
        d.score += 2;
        d.reasons.push(format!("the work mentions \"{w}\""));
    }
    let ui_files = signals.changed.iter().filter(|p| is_ui_path(p)).count();
    if ui_files > 0 {
        d.score += 2;
        d.reasons.push(format!(
            "{ui_files} UI file{} changed",
            if ui_files == 1 { "" } else { "s" }
        ));
    }
    if signals.design_screens > 0 {
        d.score += 3;
        d.reasons.push("the change has screens in design/".into());
    }
    d.needed = d.score >= 3;
    d
}

/// Which "create" button a surface shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateOffer {
    /// A wireframe exists (or is being drawn): none.
    None,
    /// Likely needed and missing: a prominent **Create wireframe**, with why.
    Suggested(Vec<String>),
    /// Not detected: a quiet **+ Wireframe** for doing it anyway.
    Manual,
}

/// The button for a session with `records` (discovered ones included) and
/// `detection`. A closed session offers nothing.
pub fn offer(records: &[WireframeRecord], detection: &Detection, closed: bool) -> CreateOffer {
    if closed || !records.is_empty() {
        return CreateOffer::None;
    }
    if detection.needed {
        CreateOffer::Suggested(detection.reasons.clone())
    } else {
        CreateOffer::Manual
    }
}

// ─── Gating ─────────────────────────────────────────────────────────────────

/// Whether UI work may go ahead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Open,
    /// Waiting, and on what, in words.
    Waiting(String),
}

impl Gate {
    pub fn is_open(&self) -> bool {
        matches!(self, Gate::Open)
    }
}

/// The gate for work that `wanted` a wireframe, over the records on it.
/// Open when none is wanted or one is approved.
pub fn gate(wanted: bool, records: &[&WireframeRecord]) -> Gate {
    if !wanted
        || records
            .iter()
            .any(|r| r.status == WireframeStatus::Approved)
    {
        return Gate::Open;
    }
    let why = if records
        .iter()
        .any(|r| r.status == WireframeStatus::InReview)
    {
        "waiting on wireframe review"
    } else if records
        .iter()
        .any(|r| r.status == WireframeStatus::ChangesRequested)
    {
        "waiting on the wireframe's revision"
    } else if records.iter().any(|r| !r.screens.is_empty()) {
        "waiting on the wireframe to be submitted"
    } else if records.is_empty() {
        "waiting on a wireframe (none yet)"
    } else {
        "waiting on the wireframe being drawn"
    };
    Gate::Waiting(why.into())
}

/// What needs a person, for the studio and the panel: the first wireframe in
/// review, as a line.
pub fn attention(records: &[WireframeRecord]) -> Option<(String, String)> {
    records.iter().find(|r| r.status.wants_review()).map(|r| {
        (
            r.id.clone(),
            format!("Wireframe to review: {} (rev {})", r.title, r.revision),
        )
    })
}

// ─── Linear ─────────────────────────────────────────────────────────────────

/// The comment okena posts on a ticket: title, revision and status, each
/// screen's image, and where it came from.
pub fn linear_comment(record: &WireframeRecord, images: &[(String, String)], from: &str) -> String {
    let mut out = format!(
        "**Wireframe: {}** · revision {} · {}\n",
        record.title,
        record.revision,
        record.status.label()
    );
    if let Some(change) = &record.change {
        out.push_str(&format!("\nOpenSpec change `{change}`"));
        if let Some(b) = &record.branch {
            out.push_str(&format!(" · branch `{b}`"));
        }
        out.push('\n');
    }
    if let Some(n) = record.notes.as_deref().filter(|n| !n.trim().is_empty()) {
        out.push_str(&format!("\n{}\n", n.trim()));
    }
    for (screen, url) in images {
        out.push_str(&format!("\n**{screen}**\n\n![{screen}]({url})\n"));
    }
    if let Some(f) = record.open_feedback() {
        out.push_str(&format!("\nChanges asked for:\n\n{}\n", feedback_text(f)));
    }
    out.push_str(&format!("\n_Shared from okena · {from}_"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(name: &str) -> WireframeScreen {
        WireframeScreen {
            name: name.into(),
            image: Some(format!("{name}.png")),
            source: Some(format!("{name}.jsx")),
            ..Default::default()
        }
    }

    fn update(screens: &[&str]) -> WireframeUpdate {
        WireframeUpdate {
            title: Some("Login".into()),
            screens: screens.iter().map(|s| screen(s)).collect(),
            change: Some("add-login".into()),
            submit: true,
            ..Default::default()
        }
    }

    #[test]
    fn the_state_machine_allows_what_the_review_loop_does() {
        use WireframeEvent as E;
        use WireframeStatus as S;
        assert_eq!(S::Draft.after(E::Submit), Ok(S::InReview));
        assert_eq!(S::Draft.after(E::Save), Ok(S::Draft));
        assert_eq!(S::InReview.after(E::Approve), Ok(S::Approved));
        assert_eq!(
            S::InReview.after(E::RequestChanges),
            Ok(S::ChangesRequested)
        );
        assert_eq!(S::ChangesRequested.after(E::Submit), Ok(S::InReview));
        assert_eq!(
            S::Approved.after(E::RequestChanges),
            Ok(S::ChangesRequested)
        );
        assert_eq!(S::Approved.after(E::Submit), Ok(S::InReview));
        assert!(S::Approved.after(E::Approve).is_err());
        assert!(S::Approved.after(E::Save).is_err());
    }

    #[test]
    fn a_registration_makes_a_record_in_review() {
        let mut records = Vec::new();
        let r = register(&mut records, update(&["login"]), Some("s2"), 1000).unwrap();
        assert_eq!(r.status, WireframeStatus::InReview);
        assert_eq!(r.revision, 1);
        assert_eq!(r.made_by.as_deref(), Some("s2"));
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn new_screens_after_a_review_are_the_next_revision() {
        let mut records = Vec::new();
        let r = register(&mut records, update(&["login"]), None, 1).unwrap();
        // Before any review, a re-register replaces the screens in place.
        register(&mut records, update(&["login", "reset"]), None, 2).unwrap();
        assert_eq!(records[0].revision, 1);
        review(
            &mut records[0],
            ReviewVerdict::RequestChanges,
            "Bigger button",
            vec![],
            3,
        )
        .unwrap();
        assert_eq!(records[0].status, WireframeStatus::ChangesRequested);
        let mut next = update(&["login"]);
        next.id = Some(r.id.clone());
        let r2 = register(&mut records, next, None, 4).unwrap();
        assert_eq!(r2.revision, 2);
        assert_eq!(r2.status, WireframeStatus::InReview);
        assert_eq!(records.len(), 1, "matched by id, not a new one");
    }

    #[test]
    fn a_registration_without_an_id_finds_the_changes_wireframe() {
        let mut records = Vec::new();
        placeholder(
            &mut records,
            "Login",
            Some("add-login".into()),
            vec![],
            Some("s2".into()),
            None,
            1,
        );
        let r = register(&mut records, update(&["login"]), Some("s2"), 2).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(r.status, WireframeStatus::InReview);
    }

    #[test]
    fn a_registration_is_refused_when_it_says_nothing() {
        let mut records = Vec::new();
        assert!(register(&mut records, WireframeUpdate::default(), None, 1).is_err());
        let mut bad = update(&["x"]);
        bad.screens[0].image = None;
        bad.screens[0].source = None;
        assert!(register(&mut records, bad, None, 1).is_err());
        let mut unknown = update(&["x"]);
        unknown.id = Some("nope".into());
        assert!(register(&mut records, unknown, None, 1).is_err());
    }

    #[test]
    fn a_review_records_feedback_and_needs_words_to_ask_for_changes() {
        let mut records = Vec::new();
        register(&mut records, update(&["login"]), None, 1).unwrap();
        let r = &mut records[0];
        assert!(review(r, ReviewVerdict::RequestChanges, "  ", vec![], 2).is_err());
        review(
            r,
            ReviewVerdict::RequestChanges,
            "",
            vec![ScreenNote {
                screen: "login".into(),
                text: "no logo".into(),
            }],
            2,
        )
        .unwrap();
        assert_eq!(
            feedback_text(r.open_feedback().unwrap()),
            "- login: no logo"
        );
        review(r, ReviewVerdict::Approve, "", vec![], 3).unwrap();
        assert_eq!(r.status, WireframeStatus::Approved);
        assert!(r.open_feedback().is_none());
        assert!(review(r, ReviewVerdict::Approve, "", vec![], 4).is_err());
    }

    #[test]
    fn typed_feedback_splits_into_screen_notes() {
        let screens = vec![screen("login"), screen("reset")];
        let (text, notes) = parse_feedback(
            "Make it calmer.\n- login: drop the logo\nreset: one field\nratio: 2",
            &screens,
        );
        assert_eq!(text, "Make it calmer.\nratio: 2");
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].screen, "login");
        assert_eq!(notes[1].text, "one field");
    }

    #[test]
    fn found_screens_no_record_covers_become_a_draft() {
        let found = crate::agent_studio::wireframes_from_listing([
            ("login.png".to_string(), 10, 5),
            ("login.jsx".to_string(), 1, 1),
            ("reset.png".to_string(), 3, 3),
        ]);
        let all = with_discovered(&[], &found, Some("/r/design"), Some("add-login"));
        assert_eq!(all.len(), 1);
        assert!(all[0].discovered);
        assert_eq!(all[0].id, "change:add-login");
        assert_eq!(all[0].screens.len(), 2);
        assert_eq!(all[0].screens[0].size, 10);

        let mut records = Vec::new();
        register(&mut records, update(&["login", "reset"]), None, 1).unwrap();
        assert_eq!(
            with_discovered(&records, &found, Some("/r/design"), Some("add-login")).len(),
            1,
            "a record that has the screens covers them"
        );
        assert_eq!(with_discovered(&[], &found, None, Some("x")).len(), 0);
        let adopted = adopt(all[0].clone(), 9);
        assert!(!adopted.discovered);
        assert_eq!(adopted.status, WireframeStatus::InReview);
    }

    #[test]
    fn the_changes_decision_settles_detection() {
        let yes = detect(&Signals {
            spec_wants: Some(true),
            ..Default::default()
        });
        assert!(yes.needed);
        let no = detect(&Signals {
            spec_wants: Some(false),
            labels: vec!["frontend"],
            ..Default::default()
        });
        assert!(!no.needed);
    }

    #[test]
    fn labels_words_and_files_add_up() {
        let label = detect(&Signals {
            labels: vec!["Frontend"],
            ..Default::default()
        });
        assert!(label.needed);
        assert_eq!(label.reasons, vec!["labelled `Frontend`".to_string()]);

        let word_only = detect(&Signals {
            texts: vec!["Add a settings page"],
            ..Default::default()
        });
        assert!(!word_only.needed, "one weak signal is not enough");
        let word_and_files = detect(&Signals {
            texts: vec!["Add a settings page"],
            changed: vec!["web/src/Settings.tsx", "server/api.py"],
            ..Default::default()
        });
        assert!(word_and_files.needed);
        assert_eq!(word_and_files.score, 4);

        let backend = detect(&Signals {
            texts: vec!["Speed up the export query"],
            changed: vec!["server/export.py"],
            ..Default::default()
        });
        assert!(!backend.needed);
        // "review" contains "view" but is not the word.
        assert!(
            !detect(&Signals {
                texts: vec!["review the PR"],
                ..Default::default()
            })
            .reasons
            .iter()
            .any(|r| r.contains("view"))
        );
    }

    #[test]
    fn the_button_follows_detection_and_existing_wireframes() {
        let needed = Detection {
            needed: true,
            score: 3,
            reasons: vec!["labelled `ui`".into()],
        };
        assert_eq!(
            offer(&[], &needed, false),
            CreateOffer::Suggested(vec!["labelled `ui`".into()])
        );
        assert_eq!(
            offer(&[], &Detection::default(), false),
            CreateOffer::Manual
        );
        assert_eq!(offer(&[], &needed, true), CreateOffer::None);
        let mut records = Vec::new();
        register(&mut records, update(&["a"]), None, 1).unwrap();
        assert_eq!(offer(&records, &needed, false), CreateOffer::None);
    }

    #[test]
    fn the_gate_opens_on_approval_and_says_what_it_waits_on() {
        assert_eq!(gate(false, &[]), Gate::Open);
        assert_eq!(
            gate(true, &[]),
            Gate::Waiting("waiting on a wireframe (none yet)".into())
        );
        let mut records = Vec::new();
        register(&mut records, update(&["a"]), None, 1).unwrap();
        assert_eq!(
            gate(true, &records.iter().collect::<Vec<_>>()),
            Gate::Waiting("waiting on wireframe review".into())
        );
        review(&mut records[0], ReviewVerdict::Approve, "", vec![], 2).unwrap();
        assert!(gate(true, &records.iter().collect::<Vec<_>>()).is_open());
    }

    #[test]
    fn attention_names_the_wireframe_in_review() {
        let mut records = Vec::new();
        assert!(attention(&records).is_none());
        register(&mut records, update(&["a"]), None, 1).unwrap();
        let (id, line) = attention(&records).unwrap();
        assert_eq!(id, records[0].id);
        assert_eq!(line, "Wireframe to review: Login (rev 1)");
    }

    #[test]
    fn the_linear_comment_carries_images_status_and_origin() {
        let mut records = Vec::new();
        register(&mut records, update(&["login"]), None, 1).unwrap();
        let body = linear_comment(
            &records[0],
            &[("login".into(), "https://uploads.example.com/a.png".into())],
            "session Add login",
        );
        assert!(body.starts_with("**Wireframe: Login** · revision 1 · in review"));
        assert!(body.contains("OpenSpec change `add-login`"));
        assert!(body.contains("![login](https://uploads.example.com/a.png)"));
        assert!(body.ends_with("_Shared from okena · session Add login_"));
    }

    #[test]
    fn screens_go_to_the_changes_design_folder() {
        assert_eq!(
            design_dir(Some("add-login")),
            "openspec/changes/add-login/design"
        );
        assert_eq!(design_dir(None), "design");
        assert_eq!(design_dir(Some(" ")), "design");
    }

    #[test]
    fn a_record_reads_back_from_older_json() {
        let r: WireframeRecord = serde_json::from_str(r#"{"id":"wf-1","title":"x"}"#).unwrap();
        assert_eq!(r.status, WireframeStatus::Draft);
        assert_eq!(r.revision, 1);
    }
}
