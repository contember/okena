//! Moving an agent session to another machine: both ends.
//!
//! The sender (`agent_handover`) stops the agent, pushes a snapshot of the
//! checkout to a hidden ref on the repository's remote, uploads the
//! conversation to the receiver over its remote API and asks it to take over
//! (`agent_handover_receive`). The receiver fetches the snapshot, settles the
//! branch, and hands the workspace part (`agent_handover_attach`) to its own
//! command loop. Every git and HTTP call goes to the blocking pool. See
//! `docs/reference/handover.md`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use okena_core::api::{ActionRequest, CommandResult};
use okena_core::handover::{
    HandoverAgent, HandoverBundle, HandoverRepo, HandoverSession, repo_identity, safe_relative,
    snapshot_ref, upload_dir,
};
use okena_remote_server::bridge::{BridgeMessage, BridgeSender, RemoteCommand};
use okena_terminal::shell_config::ShellType;
use okena_transport::remote_action::RemoteActionClient;
use okena_workspace::state::Workspace;
use parking_lot::Mutex;
use tokio::sync::oneshot;

/// Bytes per upload request, under the remote API's 1 MB body limit once
/// base64 and JSON are added.
const CHUNK: usize = 512 * 1024;

struct Context {
    workspace: Arc<Mutex<Workspace>>,
    bridge: BridgeSender,
}

static CONTEXT: OnceLock<Context> = OnceLock::new();

pub fn init(workspace: Arc<Mutex<Workspace>>, bridge: BridgeSender) {
    let _ = CONTEXT.set(Context { workspace, bridge });
}

/// Answer one of the handover actions.
pub async fn handle(action: ActionRequest) -> Result<serde_json::Value, String> {
    let ctx = CONTEXT
        .get()
        .ok_or("this daemon does not take handovers yet")?;
    match action {
        ActionRequest::AgentHandover { project_id, to } => send(ctx, project_id, to).await,
        ActionRequest::AgentHandoverUpload {
            transfer,
            name,
            data,
            append,
        } => blocking(move || upload(&transfer, &name, &data, append)).await,
        ActionRequest::AgentHandoverReceive { bundle } => receive(ctx, bundle).await,
        _ => Err("not a handover action".into()),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("handover task failed: {e}"))?
}

async fn local(ctx: &Context, request: ActionRequest) -> Result<Option<serde_json::Value>, String> {
    let (reply, answer) = oneshot::channel();
    ctx.bridge
        .send(BridgeMessage {
            command: RemoteCommand::Action(request),
            reply: Some(reply),
        })
        .await
        .map_err(|_| "the daemon is shutting down".to_string())?;
    match answer
        .await
        .map_err(|_| "no answer from the daemon".to_string())?
    {
        CommandResult::Ok(value) => Ok(value),
        CommandResult::Err(e) => Err(e),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

// ── Sending ──────────────────────────────────────────────────────────────────

/// What the sender reads off the session before touching anything.
struct Leaving {
    root: String,
    program: String,
    conversation: String,
    model: Option<String>,
    session: HandoverSession,
}

fn leaving(ws: &Workspace, project_id: &str) -> Result<Leaving, String> {
    let p = ws
        .project(project_id)
        .ok_or_else(|| format!("project not found: {project_id}"))?;
    if !p.is_any_agent_session() {
        return Err("only an agent session can be moved".into());
    }
    if p.connection_id.is_some() {
        return Err("this session already runs on another machine".into());
    }
    let Some(ShellType::Custom { path, args }) = &p.default_shell else {
        return Err("this session was not started with an agent".into());
    };
    let program = program(path);
    if program != "claude" {
        return Err(format!(
            "only Claude sessions can be moved for now; this one runs {program}"
        ));
    }
    let conversation = args
        .windows(2)
        .find(|w| w[0] == "--session-id")
        .map(|w| w[1].clone())
        .ok_or("this session was started before okena named conversations, so there is no telling which conversation to move")?;
    Ok(Leaving {
        root: p.path.clone(),
        program,
        conversation,
        model: okena_core::agent_model::model_in(path, args),
        session: HandoverSession {
            name: p.name.clone(),
            task_ref: p.task_ref.clone(),
            also_tasks: p.also_tasks.clone(),
            custom_session: p.custom_session.clone(),
            purpose: p.agent_purpose.clone(),
            state: p.agent.clone(),
        },
    })
}

fn program(command: &str) -> String {
    Path::new(command)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// The client for the remote connection named or numbered `to`.
fn connection(to: &str) -> Result<RemoteActionClient, String> {
    let settings = okena_workspace::settings::load_settings();
    let to = to.trim();
    let config = settings
        .remote_connections
        .iter()
        .find(|c| c.id == to || c.name.eq_ignore_ascii_case(to))
        .cloned()
        .ok_or_else(|| {
            let known: Vec<&str> = settings
                .remote_connections
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            format!(
                "no remote connection {to:?} (known: {})",
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            )
        })?;
    let token = config
        .effective_auth_token()
        .ok_or_else(|| format!("{} is not paired", config.name))?;
    Ok(RemoteActionClient::new(config, token))
}

async fn send(ctx: &Context, project_id: String, to: String) -> Result<serde_json::Value, String> {
    let leaving = leaving(&ctx.workspace.lock(), &project_id)?;
    let client = blocking({
        let to = to.clone();
        move || connection(&to)
    })
    .await?;
    let transfer = uuid::Uuid::new_v4().to_string();

    // Everything that can be checked without stopping the agent, first.
    let root = PathBuf::from(&leaving.root);
    let checkout = blocking({
        let root = root.clone();
        move || checkout(&root)
    })
    .await?;
    let files = blocking({
        let root = leaving.root.clone();
        let conversation = leaving.conversation.clone();
        move || conversation_files(&root, &conversation)
    })
    .await?;
    blocking({
        let client = client.clone();
        let transfer = transfer.clone();
        move || {
            client
                .post_action(ActionRequest::AgentHandoverUpload {
                    transfer,
                    name: "probe".into(),
                    data: String::new(),
                    append: false,
                })
                .map(|_| ())
                .map_err(|e| {
                    format!(
                        "{} cannot take it ({e}); is it on an okena that takes handovers?",
                        client.connection_name()
                    )
                })
        }
    })
    .await?;

    // From here the agent is stopped; any failure resumes it here.
    local(
        ctx,
        ActionRequest::AgentStop {
            project_id: project_id.clone(),
        },
    )
    .await?;
    // Let the agent's last writes reach its transcript.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let outcome = carry(ctx, &client, &transfer, &leaving, checkout, files).await;
    let pushed_from = root.clone();
    let reference = snapshot_ref(&transfer);
    let _ = blocking(move || {
        git(
            &pushed_from,
            &["push", "--no-verify", "origin", "--delete", &reference],
        )
        .map(|_| ())
    })
    .await;
    match outcome {
        Ok(arrived) => {
            // The receiver claims the session's tickets there; this
            // machine's claim goes without freeing them.
            crate::claims::hand_over(&project_id).await;
            if let Err(e) = local(ctx, ActionRequest::AgentClose { project_id }).await {
                log::warn!("[handover] moved, but closing the session here failed: {e}");
            }
            let mut arrived = arrived;
            if let Some(o) = arrived.as_object_mut() {
                o.insert("to".into(), client.connection_name().into());
                o.insert("connection_id".into(), client.connection_id().into());
            }
            Ok(arrived)
        }
        Err(e) => {
            if let Err(again) = local(ctx, ActionRequest::AgentRestart { project_id }).await {
                log::warn!("[handover] could not resume the agent here: {again}");
            }
            Err(format!("the session stays here: {e}"))
        }
    }
}

/// Snapshot, upload, ask the receiver to take over.
async fn carry(
    ctx: &Context,
    client: &RemoteActionClient,
    transfer: &str,
    leaving: &Leaving,
    checkout: Checkout,
    files: Vec<(String, PathBuf)>,
) -> Result<serde_json::Value, String> {
    let _ = ctx;
    let repo = blocking({
        let transfer = transfer.to_string();
        move || snapshot(&checkout, &transfer)
    })
    .await?;
    let names: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
    blocking({
        let client = client.clone();
        let transfer = transfer.to_string();
        move || upload_all(&client, &transfer, &files)
    })
    .await?;
    let bundle = HandoverBundle {
        transfer: transfer.to_string(),
        from: okena_core::handover::machine_name(),
        session: leaving.session.clone(),
        agent: HandoverAgent {
            program: leaving.program.clone(),
            conversation: leaving.conversation.clone(),
            model: leaving.model.clone(),
        },
        repo,
        old_root: leaving.root.clone(),
        files: names,
    };
    let client = client.clone();
    blocking(move || client.post_action(ActionRequest::AgentHandoverReceive { bundle }))
        .await?
        .ok_or_else(|| "the other machine answered nothing".to_string())
}

/// The checkout a session runs in.
struct Checkout {
    top: PathBuf,
    subdir: String,
    branch: Option<String>,
    remote_url: String,
}

fn checkout(root: &Path) -> Result<Checkout, String> {
    let top = git(root, &["rev-parse", "--show-toplevel"]).map_err(|_| {
        format!(
            "{} is not a git checkout, so there is nothing to carry the work in",
            root.display()
        )
    })?;
    let top = PathBuf::from(top);
    let subdir = git(root, &["rev-parse", "--show-prefix"])?
        .trim_end_matches('/')
        .to_string();
    let branch = git(root, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .filter(|b| !b.is_empty());
    let remote_url = git(root, &["remote", "get-url", "origin"])
        .map_err(|_| "the checkout has no origin remote to carry the work through".to_string())?;
    Ok(Checkout {
        top,
        subdir,
        branch,
        remote_url,
    })
}

/// Commit the working tree — untracked files too — on top of HEAD without
/// touching the checkout or its index, and push it to the transfer's ref.
fn snapshot(checkout: &Checkout, transfer: &str) -> Result<HandoverRepo, String> {
    let top = &checkout.top;
    let head = git(top, &["rev-parse", "HEAD"])?;
    let index = std::env::temp_dir().join(format!("okena-handover-{transfer}.index"));
    let index_env = [("GIT_INDEX_FILE", index.to_string_lossy().into_owned())];
    let tree = (|| {
        git_env(top, &["read-tree", "HEAD"], &index_env)?;
        git_env(top, &["add", "-A"], &index_env)?;
        git_env(top, &["write-tree"], &index_env)
    })();
    let _ = std::fs::remove_file(&index);
    let tree = tree?;
    let head_tree = git(top, &["rev-parse", "HEAD^{tree}"])?;
    let snapshot = if tree == head_tree {
        None
    } else {
        let who = [
            ("GIT_AUTHOR_NAME", "okena handover".to_string()),
            ("GIT_AUTHOR_EMAIL", "okena@localhost".to_string()),
            ("GIT_COMMITTER_NAME", "okena handover".to_string()),
            ("GIT_COMMITTER_EMAIL", "okena@localhost".to_string()),
        ];
        Some(git_env(
            top,
            &[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "okena handover: uncommitted changes",
            ],
            &who,
        )?)
    };
    let tip = snapshot.clone().unwrap_or_else(|| head.clone());
    let refspec = format!("{tip}:{}", snapshot_ref(transfer));
    git(top, &["push", "--no-verify", "origin", &refspec])
        .map_err(|e| format!("could not push the snapshot: {e}"))?;
    Ok(HandoverRepo {
        remote_url: checkout.remote_url.clone(),
        branch: checkout.branch.clone(),
        head,
        snapshot,
        subdir: checkout.subdir.clone(),
    })
}

/// The conversation's files: `<id>.jsonl`, then everything under `<id>/`,
/// named relative to the directory they sit in.
fn conversation_files(root: &str, conversation: &str) -> Result<Vec<(String, PathBuf)>, String> {
    let home = okena_core::handover::claude_home().ok_or("no home directory")?;
    let projects = home.join("projects");
    let transcript = format!("{conversation}.jsonl");
    let expected = projects
        .join(okena_core::handover::claude_project_dir(root))
        .join(&transcript);
    let dir = if expected.is_file() {
        expected.parent().map(Path::to_path_buf)
    } else {
        std::fs::read_dir(&projects)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|d| d.join(&transcript).is_file())
    }
    .ok_or("the agent has no conversation on disk yet; let it answer once before moving it")?;
    let mut files = vec![(transcript.clone(), dir.join(&transcript))];
    let side = dir.join(conversation);
    let mut stack = vec![side.clone()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(&dir) {
                let name = rel.to_string_lossy().replace('\\', "/");
                if safe_relative(&name) {
                    files.push((name, path));
                }
            }
        }
    }
    Ok(files)
}

fn upload_all(
    client: &RemoteActionClient,
    transfer: &str,
    files: &[(String, PathBuf)],
) -> Result<(), String> {
    for (name, path) in files {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut chunks: Vec<&[u8]> = bytes.chunks(CHUNK).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        for (i, chunk) in chunks.into_iter().enumerate() {
            client
                .post_action(ActionRequest::AgentHandoverUpload {
                    transfer: transfer.to_string(),
                    name: name.clone(),
                    data: base64::engine::general_purpose::STANDARD.encode(chunk),
                    append: i > 0,
                })
                .map_err(|e| format!("uploading {name}: {e}"))?;
        }
    }
    Ok(())
}

// ── Receiving ────────────────────────────────────────────────────────────────

fn upload(
    transfer: &str,
    name: &str,
    data: &str,
    append: bool,
) -> Result<serde_json::Value, String> {
    if uuid::Uuid::parse_str(transfer).is_err() {
        return Err("a transfer is named by a UUID".into());
    }
    if !safe_relative(name) {
        return Err(format!("refused a file named {name}"));
    }
    let dir = upload_dir(transfer).ok_or("no profile to upload into")?;
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("not base64: {e}"))?;
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "written": bytes.len() }))
}

async fn receive(ctx: &Context, bundle: HandoverBundle) -> Result<serde_json::Value, String> {
    if uuid::Uuid::parse_str(&bundle.transfer).is_err() {
        return Err("a transfer is named by a UUID".into());
    }
    let candidates: Vec<(String, String)> = {
        let ws = ctx.workspace.lock();
        ws.projects()
            .iter()
            .filter(|p| {
                !p.is_any_agent_session() && p.worktree_info.is_none() && p.connection_id.is_none()
            })
            .map(|p| (p.id.clone(), p.path.clone()))
            .collect()
    };
    let wanted = repo_identity(&bundle.repo.remote_url);
    let (repo_project_id, repo_path) = blocking(move || {
        candidates
            .into_iter()
            .find(|(_, path)| {
                git(Path::new(path), &["remote", "get-url", "origin"])
                    .is_ok_and(|url| repo_identity(&url) == wanted)
            })
            .ok_or_else(|| format!("no project here is a clone of {wanted}; add one first"))
    })
    .await?;
    let local_ref = snapshot_ref(&bundle.transfer);
    let branch = blocking({
        let bundle = bundle.clone();
        let local_ref = local_ref.clone();
        move || settle_branch(Path::new(&repo_path), &bundle, &local_ref).map(|b| (b, repo_path))
    })
    .await;
    let (branch, repo_path) = branch?;
    let session = bundle.session.clone();
    let attached = local(
        ctx,
        ActionRequest::AgentHandoverAttach {
            bundle,
            repo_project_id,
            branch: branch.clone(),
        },
    )
    .await;
    // Work on tickets is claimed here now (`docs/reference/handover.md`).
    if let Ok(Some(reply)) = &attached
        && let Some(id) = reply["project_id"].as_str()
        && session.purpose == Some(okena_core::harness::AgentPurpose::Work)
    {
        let tasks: Vec<_> = session
            .task_ref
            .iter()
            .chain(&session.also_tasks)
            .cloned()
            .collect();
        crate::claims::arrive(
            tasks,
            id.to_string(),
            session.name.clone(),
            repo_path.clone(),
            branch,
        )
        .await;
    }
    let _ =
        blocking(move || git(Path::new(&repo_path), &["update-ref", "-d", &local_ref]).map(|_| ()))
            .await;
    attached?.ok_or_else(|| "the session was not created".to_string())
}

/// Fetch the snapshot and point a branch at its commit: the sender's branch
/// when it is new here or only behind, else a branch of its own.
fn settle_branch(repo: &Path, bundle: &HandoverBundle, local_ref: &str) -> Result<String, String> {
    let r = &bundle.repo;
    let refspec = format!("+{local_ref}:{local_ref}");
    git(repo, &["fetch", "--no-tags", "origin", &refspec])
        .map_err(|e| format!("could not fetch the snapshot: {e}"))?;
    let fetched = git(repo, &["rev-parse", local_ref])?;
    let tip = r.snapshot.as_deref().unwrap_or(&r.head);
    if fetched != tip {
        return Err("the snapshot fetched is not the one sent".into());
    }
    let short = &bundle.transfer[..8];
    let wanted = r
        .branch
        .clone()
        .unwrap_or_else(|| format!("handover/{short}"));
    let in_use = git(repo, &["worktree", "list", "--porcelain"])
        .map(|list| {
            list.lines()
                .any(|l| l == format!("branch refs/heads/{wanted}"))
        })
        .unwrap_or(true);
    let existing = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{wanted}"),
        ],
    )
    .ok();
    // A branch checked out here (even unborn) is someone's; one that has
    // commits the sender's lacks would lose them.
    let usable = !in_use
        && match existing.as_deref() {
            None => true,
            Some(at) => {
                at == r.head || git(repo, &["merge-base", "--is-ancestor", at, &r.head]).is_ok()
            }
        };
    let branch = if usable {
        wanted
    } else {
        format!("{wanted}-handover-{short}")
    };
    git(repo, &["branch", "-f", &branch, &r.head])?;
    Ok(branch)
}

// ── git ──────────────────────────────────────────────────────────────────────

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_env(dir, args, &[])
}

fn git_env(dir: &Path, args: &[&str], env: &[(&str, String)]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for (k, v) in env {
        command.env(k, v);
    }
    let out = command.output().map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks out as stored whatever the machine's `core.autocrlf` (true on
    /// Windows runners), so the files read back are the bytes written.
    fn run(dir: &Path, args: &[&str]) -> String {
        let args: Vec<&str> = ["-c", "core.autocrlf=false"]
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        git(dir, &args).unwrap_or_else(|e| panic!("{e}"))
    }

    /// A repo with a bare origin, one commit, and a dirty working tree.
    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        run(
            tmp.path(),
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        run(&work, &["init", "-q", "-b", "feat/x"]);
        run(&work, &["config", "user.email", "t@t"]);
        run(&work, &["config", "user.name", "t"]);
        run(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        std::fs::write(work.join("a.txt"), "one\n").unwrap();
        std::fs::write(work.join("gone.txt"), "x\n").unwrap();
        run(&work, &["add", "."]);
        run(&work, &["commit", "-q", "-m", "init"]);
        (tmp, work)
    }

    #[test]
    fn a_snapshot_carries_changes_without_touching_the_checkout() {
        let (tmp, work) = setup();
        std::fs::write(work.join("a.txt"), "two\n").unwrap();
        std::fs::write(work.join("new.txt"), "fresh\n").unwrap();
        std::fs::remove_file(work.join("gone.txt")).unwrap();
        let status_before = run(&work, &["status", "--porcelain"]);
        let transfer = uuid::Uuid::new_v4().to_string();
        let c = checkout(&work).unwrap();
        assert_eq!(c.branch.as_deref(), Some("feat/x"));
        let repo = snapshot(&c, &transfer).unwrap();
        assert_eq!(run(&work, &["status", "--porcelain"]), status_before);
        let snap = repo.snapshot.clone().expect("dirty tree");

        // The other machine: a clone, the branch settled, the changes laid over.
        let other = tmp.path().join("other");
        run(
            tmp.path(),
            &[
                "clone",
                "-q",
                tmp.path().join("origin.git").to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        let bundle = HandoverBundle {
            transfer: transfer.clone(),
            from: "laptop".into(),
            session: HandoverSession::default(),
            agent: HandoverAgent {
                program: "claude".into(),
                conversation: "c".into(),
                model: None,
            },
            repo,
            old_root: work.to_string_lossy().into_owned(),
            files: vec![],
        };
        let branch = settle_branch(&other, &bundle, &snapshot_ref(&transfer)).unwrap();
        assert_eq!(branch, "feat/x");
        let wt = tmp.path().join("wt");
        run(
            &other,
            &["worktree", "add", "-q", wt.to_str().unwrap(), &branch],
        );
        run(
            &wt,
            &[
                "restore",
                &format!("--source={snap}"),
                "--worktree",
                "--",
                ".",
            ],
        );
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "two\n");
        assert_eq!(
            std::fs::read_to_string(wt.join("new.txt")).unwrap(),
            "fresh\n"
        );
        assert!(!wt.join("gone.txt").exists());
        // Uncommitted there too, not committed.
        assert_eq!(run(&wt, &["rev-parse", "HEAD"]), bundle.repo.head);
    }

    #[test]
    fn a_clean_checkout_pushes_its_head_and_no_snapshot() {
        let (_tmp, work) = setup();
        let transfer = uuid::Uuid::new_v4().to_string();
        let repo = snapshot(&checkout(&work).unwrap(), &transfer).unwrap();
        assert!(repo.snapshot.is_none());
    }

    #[test]
    fn a_branch_taken_here_gets_a_name_of_its_own() {
        let (tmp, work) = setup();
        let transfer = uuid::Uuid::new_v4().to_string();
        let repo = snapshot(&checkout(&work).unwrap(), &transfer).unwrap();
        let other = tmp.path().join("other");
        run(
            tmp.path(),
            &[
                "clone",
                "-q",
                tmp.path().join("origin.git").to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        // feat/x checked out in the clone already.
        run(&other, &["config", "user.email", "t@t"]);
        run(&other, &["config", "user.name", "t"]);
        run(&other, &["checkout", "-q", "-b", "feat/x"]);
        let bundle = HandoverBundle {
            transfer: transfer.clone(),
            from: "laptop".into(),
            session: HandoverSession::default(),
            agent: HandoverAgent {
                program: "claude".into(),
                conversation: "c".into(),
                model: None,
            },
            repo,
            old_root: String::new(),
            files: vec![],
        };
        let branch = settle_branch(&other, &bundle, &snapshot_ref(&transfer)).unwrap();
        assert_eq!(branch, format!("feat/x-handover-{}", &transfer[..8]));
    }
}
