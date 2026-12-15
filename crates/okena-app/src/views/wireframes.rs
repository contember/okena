//! What the panel and the studio do with a session's wireframes: review,
//! create, share and open them. Both send the same actions to the session's
//! daemon (`docs/reference/wireframes.md`); this holds the sending, the
//! devbox relay and the toasts, so the two views only draw.

use crate::views::agent_session::{OLDER_DAEMON, is_older_daemon};
use crate::views::panels::toast::ToastManager;
use gpui::*;
use okena_core::api::ActionRequest;
use okena_core::wireframe::{
    CreateMode, RelayRequest, ReviewVerdict, WireframeRecord, WireframeRelay, parse_feedback,
};
use okena_transport::remote_action::RemoteActionClient;
use serde_json::Value;

/// What the desktop calls itself when it draws for a session on another
/// machine.
pub(crate) const THIS_MACHINE: &str = "the desktop";

/// What an error says, with an older daemon's refusal put plainly.
fn plain(e: String) -> String {
    if is_older_daemon(&e) {
        OLDER_DAEMON.to_string()
    } else {
        e
    }
}

async fn post(client: RemoteActionClient, request: ActionRequest) -> Result<Value, String> {
    crate::blocking::unblock(move || client.post_action(request))
        .await
        .map(Option::unwrap_or_default)
        .map_err(plain)
}

/// Run `request` on `client`, toast its outcome (`done` turns the answer into
/// the message), then `after`.
fn send(
    client: RemoteActionClient,
    request: ActionRequest,
    done: impl FnOnce(&Value) -> String + 'static,
    after: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let result = post(client, request).await;
        cx.update(|cx| {
            match result {
                Ok(v) => ToastManager::success(done(&v), cx),
                Err(e) => ToastManager::error(e, cx),
            }
            after(cx);
        });
    })
    .detach();
}

fn told(v: &Value) -> usize {
    v.get("told")
        .and_then(|t| t.as_array())
        .map_or(0, |t| t.len())
}

/// Approve `record`, or ask for changes with what the person typed (lines
/// starting `screen:` are notes on that screen). A wireframe drawn here for a
/// session on another machine is approved there too, so its agent pulls the
/// screens.
pub(crate) fn review(
    client: &RemoteActionClient,
    owner: String,
    record: &WireframeRecord,
    approve: bool,
    typed: &str,
    after: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    let (text, screens) = parse_feedback(typed, &record.screens);
    let verdict = if approve {
        ReviewVerdict::Approve
    } else {
        ReviewVerdict::RequestChanges
    };
    let request = ActionRequest::WireframeReview {
        project_id: owner,
        wireframe_id: record.id.clone(),
        verdict,
        text,
        screens,
    };
    let relay = record.relay.clone().filter(|_| approve);
    let remote = relay
        .as_ref()
        .map(|r| crate::views::host_route::client_for_host(client, &r.connection_id, cx));
    let title = record.title.clone();
    let client = client.clone();
    cx.spawn(async move |cx| {
        let result = post(client, request).await;
        let relayed = match (&result, relay, remote) {
            (Ok(_), Some(r), Some(Ok(remote))) => Some(
                post(
                    remote,
                    ActionRequest::WireframeReview {
                        project_id: r.project_id,
                        wireframe_id: r.wireframe_id,
                        verdict: ReviewVerdict::Approve,
                        text: String::new(),
                        screens: Vec::new(),
                    },
                )
                .await
                .map(|_| ()),
            ),
            (Ok(_), Some(_), Some(Err(e))) => Some(Err(e)),
            _ => None,
        };
        cx.update(|cx| {
            match result {
                Ok(v) => {
                    let mut text = if approve {
                        format!("Approved {title}")
                    } else {
                        format!("Asked for changes to {title}")
                    };
                    if told(&v) == 0 {
                        text.push_str("; no agent was running to tell");
                    }
                    if let Some(shared) = v.get("shared").and_then(|s| s.as_array())
                        && !shared.is_empty()
                    {
                        text.push_str(&format!("; posted on {} ticket(s)", shared.len()));
                    }
                    ToastManager::success(text, cx);
                }
                Err(e) => ToastManager::error(e, cx),
            }
            if let Some(Err(e)) = relayed {
                ToastManager::error(
                    format!("Approved here, but the session it was drawn for was not told: {e}"),
                    cx,
                );
            }
            after(cx);
        });
    })
    .detach();
}

/// Post `record` on its tickets.
pub(crate) fn share(
    client: &RemoteActionClient,
    owner: String,
    id: String,
    after: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    send(
        client.clone(),
        ActionRequest::WireframeShare {
            project_id: owner,
            wireframe_id: id,
        },
        |v| {
            let shared: Vec<&str> = v
                .get("shared")
                .and_then(|s| s.as_array())
                .map(|s| s.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            if shared.is_empty() {
                "Already on its tickets".to_string()
            } else {
                format!("Posted on {}", shared.join(", "))
            }
        },
        after,
        cx,
    );
}

/// Start a wireframe for session `session` (its daemon's id): its own agent
/// draws it, or a new agent in its group. `Elsewhere` draws it on this
/// desktop's daemon for a session on another machine.
pub(crate) fn create(
    client: &RemoteActionClient,
    session: String,
    mode: CreateMode,
    after: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    if mode == CreateMode::Elsewhere {
        relay(client, session, after, cx);
        return;
    }
    send(
        client.clone(),
        ActionRequest::WireframeCreate {
            project_id: session,
            mode,
            note: String::new(),
            machine: None,
            relay: None,
        },
        move |v| match mode {
            CreateMode::Agent if told(v) > 0 => "Asked the agent to draw a wireframe".into(),
            CreateMode::Agent => "Recorded; the agent was not told".into(),
            _ => "Started a wireframe agent".into(),
        },
        after,
        cx,
    );
}

/// Draw on this desktop for a session on another machine: record it there,
/// then start an agent in this machine's clone of the repository that
/// pushes the screens to the session's branch.
fn relay(
    client: &RemoteActionClient,
    session: String,
    after: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    let local = crate::views::host_route::client_for_host(
        client,
        okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
        cx,
    );
    let remote = client.clone();
    cx.spawn(async move |cx| {
        let result: Result<(), String> = async {
            let local = local?;
            let facts = post(
                remote.clone(),
                ActionRequest::WireframeCreate {
                    project_id: session.clone(),
                    mode: CreateMode::Elsewhere,
                    note: String::new(),
                    machine: Some(THIS_MACHINE.into()),
                    relay: None,
                },
            )
            .await?;
            let text = |k: &str| facts.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let wireframe_id = facts
                .get("wireframe")
                .and_then(|w| w.get("id"))
                .and_then(|v| v.as_str())
                .ok_or("the session's machine did not record the wireframe")?
                .to_string();
            let request = RelayRequest {
                target: WireframeRelay {
                    connection_id: remote.connection_id().to_string(),
                    project_id: session,
                    wireframe_id,
                },
                branch: text("branch").unwrap_or_default(),
                change: text("change"),
                design_dir: text("design_dir").unwrap_or_else(|| "design".into()),
                title: text("title").unwrap_or_else(|| "Wireframe".into()),
                tasks: facts
                    .get("tasks")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default(),
                machine: text("machine").unwrap_or_else(|| "the devbox".into()),
                repo: text("repo").ok_or("the session's repository has no origin to match")?,
                agent_command: text("agent_command"),
            };
            post(
                local,
                ActionRequest::WireframeCreate {
                    project_id: String::new(),
                    mode: CreateMode::NewAgent,
                    note: String::new(),
                    machine: None,
                    relay: Some(request),
                },
            )
            .await
            .map(|_| ())
        }
        .await;
        cx.update(|cx| {
            match result {
                Ok(()) => ToastManager::success(
                    "Started a wireframe agent here; it pushes the screens to the session's branch",
                    cx,
                ),
                Err(e) => ToastManager::error(e, cx),
            }
            after(cx);
        });
    })
    .detach();
}

/// Open `screen` of `record` in OpenPencil: its `.pen` is fetched from the
/// session's machine and opened here; with only a `.jsx`, the agent that drew
/// it is asked to render it there.
pub(crate) fn open_in_pencil(
    client: &RemoteActionClient,
    owner: String,
    record: &WireframeRecord,
    screen: &str,
    cx: &mut App,
) {
    let Some(s) = record.screen(screen) else {
        return;
    };
    let Some(pen) = s.pen.clone() else {
        send(
            client.clone(),
            ActionRequest::WireframeOpen {
                project_id: owner,
                wireframe_id: record.id.clone(),
                screen: screen.to_string(),
            },
            |_| "Asked the agent to open it in OpenPencil".into(),
            |_| {},
            cx,
        );
        return;
    };
    let Some((root, relative)) = locate(record.root.as_deref(), &pen) else {
        ToastManager::error("The wireframe says nowhere where its .pen is", cx);
        return;
    };
    let file_name = std::path::Path::new(&pen)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{screen}.pen"));
    let client = client.clone();
    cx.spawn(async move |cx| {
        let result = crate::blocking::unblock(move || -> Result<(), String> {
            use base64::Engine as _;
            let v = client
                .post_action(ActionRequest::ReadPathFileBytes {
                    root,
                    relative_path: relative,
                })
                .map_err(plain)?
                .ok_or("no file came back")?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(v.get("content_b64").and_then(|c| c.as_str()).unwrap_or(""))
                .map_err(|e| e.to_string())?;
            let dir = std::env::temp_dir().join("okena-wireframes");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = dir.join(file_name);
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
            open_pen(&path)
        })
        .await;
        cx.update(|cx| {
            if let Err(e) = result {
                ToastManager::error(format!("Could not open it in OpenPencil: {e}"), cx);
            }
        });
    })
    .detach();
}

/// Where a screen's file is, as the root and path `ReadPathFileBytes` takes.
pub(crate) fn locate(root: Option<&str>, file: &str) -> Option<(String, String)> {
    let path = std::path::Path::new(file);
    if path.is_absolute() || file.starts_with('/') {
        let parent = path.parent()?.to_string_lossy().into_owned();
        let name = path.file_name()?.to_string_lossy().into_owned();
        return Some((parent, name));
    }
    Some((root?.to_string(), file.to_string()))
}

#[cfg(target_os = "macos")]
fn open_pen(path: &std::path::Path) -> Result<(), String> {
    okena_core::process::spawn_and_reap(
        okena_core::process::command("open")
            .arg("-b")
            .arg(okena_core::wireframe::OPENPENCIL_BUNDLE_ID)
            .arg(path),
    )
    .map_err(|e| format!("{e} (is OpenPencil installed?)"))
}

#[cfg(target_os = "linux")]
fn open_pen(path: &std::path::Path) -> Result<(), String> {
    okena_core::process::spawn_and_reap(okena_core::process::command("xdg-open").arg(path))
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "windows")]
fn open_pen(path: &std::path::Path) -> Result<(), String> {
    okena_core::process::spawn_and_reap(
        okena_core::process::command("cmd")
            .args(["/C", "start", ""])
            .arg(path),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::locate;

    #[test]
    fn a_screen_file_is_read_from_its_root_or_its_own_folder() {
        assert_eq!(
            locate(Some("/r/design"), "login.png"),
            Some(("/r/design".into(), "login.png".into()))
        );
        assert_eq!(
            locate(None, "/tmp/wf/login.pen"),
            Some(("/tmp/wf".into(), "login.pen".into()))
        );
        assert_eq!(locate(None, "login.png"), None);
    }
}
