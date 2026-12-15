//! okena's MCP server — stdio JSON-RPC, for agents okena is running.
//!
//! Transport choice: stdio rather than HTTP. Agents already know how to launch
//! a stdio MCP server from their own config, and stdio lets this reuse the
//! CLI's existing daemon auth wholesale instead of implementing MCP's
//! streamable-HTTP transport and a second authentication path.
//!
//! Identity is implicit and that is the point: the server reads
//! `$OKENA_TERMINAL_ID` from its own environment, which okena sets on every PTY
//! it spawns. An agent therefore cannot report against a session other than the
//! one it is running in — there is no session parameter to forge. A server
//! launched outside an okena terminal has no identity and refuses the tools
//! that write.
//!
//! Wire up with, in the worktree the agent runs in:
//!
//! ```json
//! { "mcpServers": { "okena": { "command": "okena", "args": ["mcp"] } } }
//! ```

use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// MCP revision this server implements.
const PROTOCOL_VERSION: &str = "2024-11-05";

/// JSON-RPC error codes used here (per the spec's reserved range).
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Run the server until stdin closes.
pub fn run() -> i32 {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            // stdin closed or went away mid-read: the agent is gone.
            Err(_) => break,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let request: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                // Parse errors carry no id, so there is nothing to respond to;
                // log to stderr, which is not part of the protocol stream.
                eprintln!("okena mcp: could not parse request: {e}");
                continue;
            }
        };

        // A notification has no `id` and takes no response — replying to one
        // corrupts the stream.
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let method = request.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = request.get("params").cloned().unwrap_or(Value::Null);

        let response = match dispatch(method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": err }),
        };

        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
    0
}

fn rpc_error(code: i64, message: impl Into<String>) -> Value {
    json!({ "code": code, "message": message.into() })
}

fn dispatch(method: &str, params: &Value) -> Result<Value, Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "okena", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(params),
        other => Err(rpc_error(
            METHOD_NOT_FOUND,
            format!("unknown method: {other}"),
        )),
    }
}

fn tool_definitions() -> Value {
    let mut tools = json!([
        {
            "name": "okena_extension_tools",
            "description":
                "When an okena extension started this session (e.g. from a row of \
                 its table), list what that extension lets you do: its queries and \
                 the actions agents may run, with their inputs, and the item the \
                 session is about. Fails for sessions no extension started.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "okena_extension_query",
            "description":
                "Ask the extension that started this session a question by query \
                 id (from okena_extension_tools), e.g. re-read the item you are \
                 working on. Returns the extension's JSON answer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The query's id." },
                    "args": { "type": "object", "description": "The query's parameters, by key." }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_extension_action",
            "description":
                "Run an action of the extension that started this session, by \
                 action id (from okena_extension_tools), on the items (row ids) \
                 given. Only actions the extension lets agents run. An action \
                 marked destructive waits until the user confirms it in okena, \
                 and fails if they decline.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "description": "The action's id." },
                    "items": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ids of the rows or items it runs on."
                    },
                    "inputs": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "The action's form values, by input key."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_whoami",
            "description":
                "Identify the okena session this agent is running in: terminal, \
                 project, path, and the task it was started for (if any). Call \
                 this first — the other tools act on this session.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "okena_list_projects",
            "description":
                "List okena's projects with their paths, branches and worktrees, \
                 including the other worktrees created for the same task. Each \
                 has a `kind`: `repo` is a project work can be started in \
                 (`okena_start_work`), `worktree` a checkout cut from one, \
                 `session` an agent's session.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "okena_report_status",
            "description":
                "Report what this agent is doing and whether it needs the user. \
                 Shown on the agent's panel in okena, and used to flag agents \
                 that are waiting on someone. Replaces the previous report. \
                 Call it whenever you stop to wait: with `needs_input` and a \
                 `question` when you need a decision, or `ready_for_review` when \
                 work is done and you are waiting to be told what next. Offer \
                 the likely next steps as `suggestions` — for finished changes, \
                 typically committing and opening a pull request — so the user \
                 can pick one instead of typing it. Report `working` when you \
                 carry on.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "description": "Short status line." },
                    "state": {
                        "type": "string",
                        "enum": ["working", "needs_input", "ready_for_review", "blocked", "done"],
                        "description":
                            "Why you are where you are. Anything but `working` or \
                             `done` flags you as waiting on the user."
                    },
                    "question": {
                        "type": "string",
                        "description": "What you need decided, when `needs_input`."
                    },
                    "suggestions": {
                        "type": "array",
                        "description":
                            "Next steps the user can send you with one click. The \
                             instruction is typed into your prompt verbatim.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string", "description": "Short button text." },
                                "instruction": {
                                    "type": "string",
                                    "description": "The exact message you will receive."
                                }
                            },
                            "required": ["label", "instruction"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["status"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_report_spec",
            "description":
                "Say which OpenSpec change this session works on and where it \
                 stands. okena shows the change on this session's panel and on \
                 every session working on it (sub-agents included), reads its \
                 tasks.md progress and its Linear tickets, and flags the change \
                 when a ticket needs a person or it is ready to test. Send only \
                 what changed; the rest is kept. Call it as soon as you pick or \
                 learn the change id, again when the Linear project and tickets \
                 exist, and when the phase moves.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "change": {
                        "type": "string",
                        "description": "The change id: its directory under openspec/changes/."
                    },
                    "root": {
                        "type": "string",
                        "description": "Absolute path of the repository holding openspec/, when it is not this session's directory."
                    },
                    "title": { "type": "string", "description": "The change's title." },
                    "group": {
                        "type": "integer",
                        "description": "The task group (`## N.` in tasks.md) this session builds."
                    },
                    "ticket": { "type": "string", "description": "That group's ticket key, e.g. ENG-123." },
                    "linear_project": { "type": "string", "description": "The change's Linear project URL." },
                    "verify_ticket": { "type": "string", "description": "The Verify ticket's key." },
                    "phase": {
                        "type": "string",
                        "enum": ["shaping", "building", "testing", "done"],
                        "description":
                            "shaping: interview and change; building: tickets dispatched; \
                             testing: built, the Verify ticket waits for a person; done: archived."
                    },
                    "wireframe": {
                        "type": "boolean",
                        "description":
                            "Whether the change wants a wireframe reviewed before its UI is built \
                             (the /build interview's \"Wireframe?\" decision). While true and no \
                             wireframe is approved, okena holds the change's project run back."
                    },
                    "session": {
                        "type": "string",
                        "description":
                            "Another session's id, to link that session instead of this one: \
                             when your brief asks you to turn a session's work into a spec or a task."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_list_subtasks",
            "description":
                "List the sub-tasks of a task — every child, including ones \
                 assigned to somebody else. Defaults to this session's own task. \
                 Call before creating children so you do not duplicate one that \
                 already exists.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description":
                            "Provider id of the parent. Defaults to this session's task."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_list_containers",
            "description":
                "List the teams or projects a new top-level task can be filed in, \
                 on this session's task provider.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "okena_create_task",
            "description":
                "File a task on this session's task provider (Linear, Azure \
                 DevOps). Top-level with `container`, or a child with `parent`. \
                 Without either, the task goes in your only team — or, when you \
                 have several, the result lists them and asks which: pick one \
                 and call again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short imperative title." },
                    "description": {
                        "type": "string",
                        "description": "Markdown: why it matters and what \"done\" means."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["epic", "feature", "story", "task", "defect"],
                        "description": "Where it sits in the breakdown. Defaults to task."
                    },
                    "container": {
                        "type": "string",
                        "description":
                            "Team or project for a top-level task: its id, key \
                             (`QBL`) or name. Ignored with `parent`."
                    },
                    "parent": {
                        "type": "string",
                        "description":
                            "Id or key of the parent, to file a child in the \
                             parent's team."
                    }
                },
                "required": ["title"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_get_task",
            "description":
                "Read a task with its description and state. Defaults to this \
                 session's own task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description":
                            "Id or key (`QBL-371`, `#42`). Defaults to this session's task."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_update_task",
            "description":
                "Change a task's title or description. Fields you leave out are \
                 left as they are; the description you pass replaces the whole \
                 description, so read it first with `okena_get_task`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Id or key. Defaults to this session's task."
                    },
                    "title": { "type": "string", "description": "New title." },
                    "description": {
                        "type": "string",
                        "description": "New description, in Markdown. Empty clears it."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_set_task_state",
            "description":
                "Move a task to a state. The provider picks its own column in \
                 that category, and the result shows which.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Id or key. Defaults to this session's task."
                    },
                    "state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"]
                    }
                },
                "required": ["state"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_comment_task",
            "description":
                "Comment on a task — progress, a decision, a question for whoever \
                 reads it next.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Id or key. Defaults to this session's task."
                    },
                    "body": { "type": "string", "description": "The comment, in Markdown." }
                },
                "required": ["body"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_create_subtask",
            "description":
                "Create a sub-task under a task, in the same team as its parent. \
                 Use this to break work down: one call per child. Prefer several \
                 small children over one large one, and say in the description \
                 what \"done\" means for that child. Same as `okena_create_task` \
                 with `parent` defaulting to this session's task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short imperative title." },
                    "description": {
                        "type": "string",
                        "description":
                            "What the child covers and what finishing it means."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["epic", "feature", "story", "task", "defect"],
                        "description":
                            "Where it sits in the breakdown. Defaults to task. A \
                             child is normally narrower than its parent: a feature \
                             under an epic, a story under a feature."
                    },
                    "parent": {
                        "type": "string",
                        "description":
                            "Id or key of the parent. Defaults to this session's task."
                    }
                },
                "required": ["title"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_move_to_space",
            "description":
                "Move an agent session to another okena space, with every agent \
                 listed under it. Only when the user asks for it: a space is \
                 theirs to arrange. Defaults to this session. Nothing stops — \
                 the agents keep running and from then on read the new space's \
                 task connection and filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": {
                        "type": "string",
                        "description": "The space to move to, by name or id."
                    },
                    "project_id": {
                        "type": "string",
                        "description":
                            "The agent session to move. Defaults to this session."
                    }
                },
                "required": ["space"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_start_work",
            "description":
                "Start an agent on one or more tasks, each in worktrees of its own. \
                 Use this after deciding how the work splits: one call per \
                 group of tasks that can be built and tested together. Every \
                 task in the group gets its own worktree in each of `projects`, \
                 on its own branch, and the agent is told which worktree is in \
                 which project and whose. The agent is listed under you. \
                 It either starts or fails: on an error nothing is left \
                 behind, and the message says what to change. A task an agent \
                 is already working on is not started a second time.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description":
                            "Provider ids or keys of the tasks in this group. The \
                             session is named after the first."
                    },
                    "projects": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description":
                            "The projects this group's work belongs in, each by \
                             name, id or path — the `repo` entries of \
                             `okena_list_projects`. Where the tasks' changes go, \
                             not where you run: work out which project each task \
                             is about first. Name several when one task needs \
                             changes in more than one. May be left out only when \
                             you work in exactly one project yourself."
                    },
                    "note": {
                        "type": "string",
                        "description":
                            "What this group is for, and what the neighbouring \
                             groups are handling, so the agent does not go looking \
                             for work that is somebody else's."
                    },
                    "agent": {
                        "type": "string",
                        "description":
                            "The agent CLI to launch: `claude`, `copilot`, \
                             `codex` or `opencode`. Not a model or a role. Leave it out to run \
                             the one okena is configured with."
                    }
                },
                "required": ["tasks"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_register_asset",
            "description":
                "Record something this agent produced — a pull request, branch or \
                 document — against its session. Appends; call once per asset. \
                 Branches and pull requests of the task's worktrees are detected \
                 without this; registering one anyway (by `url`, or by `branch` \
                 and `project`) gives it your title.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["pull_request", "branch", "document", "other"],
                        "description": "What kind of thing was produced."
                    },
                    "title": { "type": "string", "description": "Human-readable label." },
                    "url": { "type": "string", "description": "Link to it, when there is one." },
                    "project": {
                        "type": "string",
                        "description":
                            "Repo it landed in, when the agent spans several projects."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Branch it is on, when it is on one."
                    }
                },
                "required": ["kind", "title"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_context_search",
            "description":
                "Search the context this session may use: project map entries (areas, \
                 concepts, exposed and consumed interfaces, CI, infrastructure), OpenSpec \
                 specs and changes, knowledge docs, skills and agents — from this \
                 session's projects and the knowledge stores they follow. Returns each \
                 item's kind, title, description, owner and absolute `path`; read one \
                 with `okena_context_read`. An empty query lists what is used most.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Words to match against titles, map ids and paths."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Most items to return. Defaults to 50."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_context_read",
            "description":
                "Read one context file by the absolute `path` okena_context_search \
                 returned. A change's path is its folder: read a file inside it, such as \
                 its proposal.md. Only files under this session's projects' roots and \
                 the stores they follow can be read; anything else is refused.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute path, as okena_context_search returned it."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_plan",
            "description":
                "Plan how you will verify your work, before you run anything: submit \
                 the ordered steps of this session's test run, each with a title and \
                 what passing it proves. okena shows the plan on your agent panel, in \
                 its Testing tab, as soon as you send it, then every step as it \
                 advances, so plan first and report as you go. Until a step starts you \
                 can call this again to replace the plan. Once one has started it is \
                 rejected, so the steps already run keep their results — finish the \
                 run with `okena_test_run_finish` and plan a new one instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "description": "The plan, in the order you will run it.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {
                                    "type": "string",
                                    "description": "What you will do: \"Run the auth test suite\"."
                                },
                                "proves": {
                                    "type": "string",
                                    "description":
                                        "What passing it shows: \"Expired tokens are refused\"."
                                }
                            },
                            "required": ["title", "proves"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["steps"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_step_start",
            "description":
                "Mark a step of your test run as running, just before you run it, so \
                 whoever is watching sees which step is live. Steps are numbered from \
                 1, in plan order. Starting a step that already has a result runs it \
                 again and clears that result — use it to re-verify after a fix.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "step": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The step's number in the plan, from 1."
                    }
                },
                "required": ["step"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_step_result",
            "description":
                "Record a step's outcome once it has run: `passed`, `failed` or \
                 `skipped`, with a one-line `reason`. For a failure the reason is shown \
                 in place of a bare red mark, so say what went wrong, specifically. \
                 Attach evidence whenever you have it — the last lines of the output \
                 that decided the step, a URL you checked, a screenshot's path. A \
                 result without evidence is a claim; with it, the user can check.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "step": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The step's number in the plan, from 1."
                    },
                    "outcome": {
                        "type": "string",
                        "enum": ["passed", "failed", "skipped"]
                    },
                    "reason": {
                        "type": "string",
                        "description":
                            "One line: why it passed, what failed, or why it was skipped."
                    },
                    "log_tail": {
                        "type": "string",
                        "description":
                            "The last lines of the output that decided the step — not the \
                             whole log."
                    },
                    "url": {
                        "type": "string",
                        "description": "A page or CI run that shows the result."
                    },
                    "screenshot_path": {
                        "type": "string",
                        "description": "Absolute path of a screenshot you took."
                    }
                },
                "required": ["step", "outcome", "reason"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_run_finish",
            "description":
                "Close this session's test run with an overall verdict — `passed`, \
                 `failed`, or `inconclusive` when the run could not settle it — and a \
                 short summary. Steps you never reached are marked skipped. Call it when \
                 you are done verifying, including when you stop early; an \
                 `okena_test_plan` after it starts a fresh run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "verdict": {
                        "type": "string",
                        "enum": ["passed", "failed", "inconclusive"]
                    },
                    "summary": {
                        "type": "string",
                        "description": "What the run established, in a sentence or two."
                    }
                },
                "required": ["verdict"],
                "additionalProperties": false
            }
        }
    ]);
    // Apart, so neither `json!` grows past the macro recursion limit.
    if let (Some(all), Value::Array(more)) = (tools.as_array_mut(), session_tool_definitions()) {
        all.extend(more);
    }
    if let (Some(all), Value::Array(more)) = (tools.as_array_mut(), test_env_tool_definitions()) {
        all.extend(more);
    }
    if let (Some(all), Value::Array(more)) = (tools.as_array_mut(), wireframe_tool_definitions()) {
        all.extend(more);
    }
    tools
}

/// Wireframes: screens drawn for a UI change and reviewed by a person in
/// okena before the UI is built. `docs/reference/wireframes.md`.
fn wireframe_tool_definitions() -> Value {
    json!([
        {
            "name": "okena_wireframe_register",
            "description":
                "Register a wireframe you drew — one or more screens, each a PNG and the \
                 `.jsx` (or OpenPencil `.pen`) it came from — so a person reviews it in \
                 okena. It shows on the session's panel and studio with Approve and \
                 Request changes, and okena tells you the verdict. Without `id` it is a \
                 new wireframe (or the one okena asked you to draw for this change); with \
                 `id` it is the next revision of that one. Do not build the UI until it \
                 is approved.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The wireframe to revise, as okena returned it." },
                    "title": { "type": "string", "description": "What it shows, e.g. \"Login and password reset\"." },
                    "root": {
                        "type": "string",
                        "description": "Absolute folder the screens' paths are relative to: the change's design/ folder."
                    },
                    "change": { "type": "string", "description": "The OpenSpec change it belongs to." },
                    "tasks": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ticket keys it belongs to (shared there with Add to Linear)."
                    },
                    "screens": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string", "description": "File-name-like: login, settings-billing." },
                                "title": { "type": "string" },
                                "image": { "type": "string", "description": "The PNG, relative to root." },
                                "source": { "type": "string", "description": "The .jsx it was rendered from." },
                                "pen": { "type": "string", "description": "An OpenPencil document (.pen)." }
                            },
                            "required": ["name"],
                            "additionalProperties": false
                        }
                    },
                    "notes": { "type": "string", "description": "Anything the reviewer should know." },
                    "submit": {
                        "type": "boolean",
                        "description": "Ask for a review now (default true). false keeps it a draft."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_wireframe_status",
            "description":
                "The wireframes this session waits on or draws: status (draft, in_review, \
                 changes_requested, approved), revision, screens and every review's \
                 feedback. Read it after okena tells you about a review, or to check \
                 whether you may build the UI.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }
    ])
}

/// Test environments: a dev server (or preview deployment) of this session's
/// checkout that a person opens to try the change.
/// `docs/reference/test-environments.md`.
fn test_env_tool_definitions() -> Value {
    json!([
        {
            "name": "okena_test_env_start",
            "description":
                "Start a test environment of this session's checkout so a person can try \
                 your change, and get its URL to tell them. Okena runs what the checkout's \
                 okena.yaml `test_env:` says (else what its detection session found) on \
                 ports of its own; when it does not know yet, it opens its own detection \
                 session and starts the environment once that is done (state \
                 `waiting_for_agent`). The links also show in the session panel. \
                 `backend` picks `local` (run the backend too) or a shared backend such as \
                 `dev` or `staging` (frontend only); `target: preview` asks GitHub for a \
                 preview deployment instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "backend": {
                        "type": "string",
                        "description": "`local`, or a shared backend named in test_env (e.g. dev, staging). Default: the repository's default."
                    },
                    "target": {
                        "type": "string",
                        "enum": ["machine", "preview"],
                        "description": "`machine` (default): on the machine running this session. `preview`: a preview deployment."
                    },
                    "checkout": {
                        "type": "string",
                        "description": "Which checkout, by project id or name, when the session has several."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_env_report",
            "description":
                "Tell okena where you started a server yourself, so the person sees a \
                 one-click row in the session panel. Call it once per address (the web \
                 app, the API). Use the URL a browser opens.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http(s) URL to open." },
                    "role": {
                        "type": "string",
                        "description": "What it is: `web` (default), `api`, `preview`, or a word of yours."
                    },
                    "label": { "type": "string", "description": "Short row label, e.g. `Web`, `API`, `Storybook`. Default from role." },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Short words shown beside it, e.g. the backend it talks to: `dev`, `staging`, `local`."
                    },
                    "description": { "type": "string", "description": "One line shown when the row is hovered." },
                    "checkout": { "type": "string", "description": "Which checkout, when the session has several." }
                },
                "required": ["url"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_env_status",
            "description":
                "This session's test environments, their links and services' state, and \
                 what each checkout offers (backends, preview). `refresh` re-reads \
                 preview addresses from GitHub.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "refresh": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_env_propose",
            "description":
                "For okena's test-env detection session: hand okena the repository's \
                 `test_env:` YAML (the block, or a whole okena.yaml). okena checks it and \
                 plans every mode, and answers with every problem found, or keeps it for \
                 the repository. Verify each mode with okena_test_env_start / _status / \
                 _stop, then call again with `done: true` (config may be left out) to \
                 finish; environments waiting on the detection then start.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "config": { "type": "string", "description": "The test_env YAML." },
                    "done": { "type": "boolean", "description": "Detection is finished." },
                    "verified": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "The modes (backends: local, dev, staging) you started and saw healthy."
                    },
                    "notes": {
                        "type": "string",
                        "description": "What a person must do once (a login, a file to create), or what you left out."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_test_env_stop",
            "description": "Stop this session's test environment. A preview stays deployed. `remove` also takes it off the session's panel (for one whose process is gone).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["machine", "preview"] },
                    "checkout": { "type": "string" },
                    "remove": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// The tools for seeing and steering other sessions. Any session may read;
/// the rest are the orchestrator's, as far as its mode allows, which the
/// daemon checks.
fn session_tool_definitions() -> Value {
    json!([
        {
            "name": "okena_list_sessions",
            "description":
                "List the agent sessions on this machine: id, name, project, branch, \
                 task, what the agent is doing (`activity`), what it last reported \
                 (`state`, `status`, `question`), its pull requests and its loop. \
                 Open sessions only unless `include_closed`. Any session may call it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_closed": {
                        "type": "boolean",
                        "description": "Also list closed sessions."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "okena_read_session",
            "description":
                "One session in full: what okena_list_sessions shows, plus its path, \
                 worktrees, suggested next steps, pending wake and the last lines of \
                 its agent's screen. Any session may call it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": SESSION_ARG },
                    "lines": {
                        "type": "integer",
                        "description": "Screen lines to return (default 60, at most 200)."
                    }
                },
                "required": ["session"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_message_session",
            "description":
                "Type a message into another session's agent and submit it, as if the \
                 person had. Be specific: the PR, the failing check, what to do and \
                 where to stop. For the sessions you started (and the ones they \
                 started); the orchestrator, with autonomy `nudge`, for any session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": SESSION_ARG },
                    "text": { "type": "string", "description": "The message." }
                },
                "required": ["session", "text"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_wake_me",
            "description":
                "Set your own wake-up: okena sends you `[okena] Wake: <reason>` once \
                 the time has come and you are idle. One per session; a new one \
                 replaces the old. Kept across restarts. Use it to watch anything, \
                 never a shell loop. Orchestrator only; needs autonomy `nudge`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "in_minutes": {
                        "type": "number",
                        "description": "Minutes from now, 1 to 1440."
                    },
                    "at": {
                        "type": "string",
                        "description": "Or a time, RFC 3339 (`2026-12-03T14:00:00Z`)."
                    },
                    "reason": {
                        "type": "string",
                        "description":
                            "What to check, what done looks like and what comes next, \
                             written for yourself reading it cold."
                    }
                },
                "required": ["reason"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_notify",
            "description":
                "Notify the person: a notification on every okena client they have \
                 open, and a Slack message when Slack is set up. For something that \
                 needs them or a thing they asked you to watch that finished, not for \
                 progress. Orchestrator only; needs autonomy `nudge`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "What happened, under 60 characters."
                    },
                    "text": {
                        "type": "string",
                        "description": "What they need to know or decide."
                    }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_answer_question",
            "description":
                "Answer a session that is waiting on a question (its `activity` or \
                 `state` is `needs_input`). Refused when it is not waiting. For the \
                 sessions you started (and the ones they started); the orchestrator, \
                 with autonomy `act`, for any session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": SESSION_ARG },
                    "answer": { "type": "string", "description": "The answer, as you would type it." }
                },
                "required": ["session", "answer"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_stop_session",
            "description":
                "Stop a session's agent, keeping its pane so it can be resumed; with \
                 `close` also move it to the Agents history. Orchestrator only; needs \
                 autonomy `act`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": SESSION_ARG },
                    "close": { "type": "boolean", "description": "Close it as well." }
                },
                "required": ["session"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_start_session",
            "description":
                "Start a real agent session in a project, shown in the sidebar like any \
                 other. With `branch`, on a new worktree of that branch (made from the \
                 branch when it exists). The `goal` is its opening prompt: write it so \
                 it stands alone. Orchestrator only; needs autonomy `act`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Name, id or path of a `repo` from okena_list_projects."
                    },
                    "goal": { "type": "string", "description": "What the session is to do." },
                    "branch": {
                        "type": "string",
                        "description": "Work on this branch in a worktree of its own."
                    },
                    "name": { "type": "string", "description": "Short name for the session." },
                    "model": { "type": "string", "description": "Model for its agent." }
                },
                "required": ["project", "goal"],
                "additionalProperties": false
            }
        },
        {
            "name": "okena_loop_session",
            "description":
                "Loop a session: okena wakes its agent whenever its pull request has \
                 something new for it (CI failed, review threads, conflicts) until the \
                 PR is `reviewed` (approved, green, no open threads) or `merged`. \
                 `off` stops the loop. Orchestrator only; needs autonomy `act`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": SESSION_ARG },
                    "goal": {
                        "type": "string",
                        "enum": ["reviewed", "merged", "off"],
                        "description": "Left out: the machine's default goal."
                    }
                },
                "required": ["session"],
                "additionalProperties": false
            }
        }
    ])
}

/// How the session tools name a session.
const SESSION_ARG: &str =
    "The session's id (from okena_list_sessions), its name, its task key or its branch.";

/// Wrap a payload in MCP's tool-result envelope.
///
/// Content is JSON rendered as text: models read it reliably and it keeps the
/// structure intact, which a prose summary would lose.
fn tool_result(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({ "content": [{ "type": "text", "text": text }] })
}

/// Report a tool-level failure.
///
/// MCP distinguishes protocol errors from tool errors: a tool that fails should
/// return `isError` so the model can read the reason and adjust, rather than a
/// JSON-RPC error which it never sees.
fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true
    })
}

fn call_tool(params: &Value) -> Result<Value, Value> {
    let name = params
        .get("name")
        .and_then(|n| n.as_str())
        .ok_or_else(|| rpc_error(INVALID_PARAMS, "missing tool name"))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let outcome = match name {
        "okena_whoami" => whoami(),
        "okena_list_projects" => list_projects(),
        "okena_report_status" => report_status(&args),
        "okena_report_spec" => report_spec(&args),
        "okena_list_subtasks" => list_subtasks(&args),
        "okena_list_containers" => list_containers(),
        "okena_create_task" => create_task(&args),
        "okena_create_subtask" => create_subtask(&args),
        "okena_get_task" => get_task(&args),
        "okena_update_task" => update_task(&args),
        "okena_set_task_state" => set_task_state(&args),
        "okena_comment_task" => comment_task(&args),
        "okena_start_work" => start_work(&args),
        "okena_move_to_space" => move_to_space(&args),
        "okena_register_asset" => register_asset(&args),
        "okena_context_search" => context_search(&args),
        "okena_context_read" => context_read(&args),
        "okena_test_plan" => test_plan(&args),
        "okena_test_step_start" => test_step_start(&args),
        "okena_test_step_result" => test_step_result(&args),
        "okena_test_run_finish" => test_run_finish(&args),
        "okena_test_env_start" => test_env_tool("test_env_start", &args),
        "okena_test_env_report" => test_env_tool("test_env_report", &args),
        "okena_test_env_status" => test_env_tool("test_env_status", &args),
        "okena_test_env_stop" => test_env_tool("test_env_stop", &args),
        "okena_test_env_propose" => test_env_tool("test_env_propose", &args),
        "okena_wireframe_register" => wireframe_register(&args),
        "okena_wireframe_status" => wireframe_status(),
        "okena_extension_tools" => extension_tools(),
        "okena_extension_query" => extension_query(&args),
        "okena_extension_action" => extension_action(&args),
        "okena_list_sessions"
        | "okena_read_session"
        | "okena_message_session"
        | "okena_wake_me"
        | "okena_notify"
        | "okena_answer_question"
        | "okena_stop_session"
        | "okena_start_session"
        | "okena_loop_session" => orchestrator_tool(name, &args),
        other => {
            return Err(rpc_error(
                METHOD_NOT_FOUND,
                format!("unknown tool: {other}"),
            ));
        }
    };

    Ok(match outcome {
        Ok(value) => tool_result(&value),
        Err(message) => tool_error(message),
    })
}

// ─── Orchestrator ────────────────────────────────────────────────────────────

/// The daemon action for a session tool, sent as this server's terminal.
///
/// The daemon, not this server, decides whether the caller may use the tool:
/// it knows which session is the orchestrator and what its mode is.
fn orchestrator_body(name: &str, args: &Value, terminal_id: &str) -> Value {
    json!({
        "action": "orchestrator_tool",
        "terminal_id": terminal_id,
        "tool": name,
        "args": args,
    })
}

fn orchestrator_tool(name: &str, args: &Value) -> Result<Value, String> {
    let terminal_id = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&orchestrator_body(name, args, &terminal_id))
}

// ─── Session identity ────────────────────────────────────────────────────────

/// This agent's session: the terminal it runs in and the project that owns it.
struct Session {
    terminal_id: String,
    project: okena_core::api::ApiProject,
}

fn current_session() -> Result<Session, String> {
    let terminal_id = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;

    let token = super::ensure_token()?;
    let state = super::commands::fetch_state(&token)?;
    let project = state
        .projects
        .into_iter()
        .find(|p| {
            p.layout
                .as_ref()
                .is_some_and(|l| layout_has_terminal(l, &terminal_id))
                || p.terminal_names.contains_key(&terminal_id)
        })
        .ok_or_else(|| format!("No okena project owns terminal {terminal_id}."))?;

    Ok(Session {
        terminal_id,
        project,
    })
}

/// The terminal this server speaks for, from `$OKENA_TERMINAL_ID`. Without one
/// there is no session, and every tool that writes refuses.
fn session_terminal(env: Option<String>) -> Result<String, String> {
    env.filter(|id| !id.trim().is_empty()).ok_or_else(|| {
        "Not running inside an okena terminal (OKENA_TERMINAL_ID is unset), so there is \
         no session to act on."
            .to_string()
    })
}

/// Whether `layout` contains `terminal_id`.
fn layout_has_terminal(layout: &okena_core::api::ApiLayoutNode, terminal_id: &str) -> bool {
    use okena_core::api::ApiLayoutNode as N;
    match layout {
        N::Terminal {
            terminal_id: id, ..
        } => id.as_deref() == Some(terminal_id),
        N::Split { children, .. } | N::Tabs { children, .. } => {
            children.iter().any(|c| layout_has_terminal(c, terminal_id))
        }
    }
}

// ─── Tools ───────────────────────────────────────────────────────────────────

fn whoami() -> Result<Value, String> {
    let session = current_session()?;
    Ok(json!({
        "terminal_id": session.terminal_id,
        "project_id": session.project.id,
        "project_name": session.project.name,
        "project_path": session.project.path,
        "branch": session.project.git_status.as_ref().and_then(|g| g.branch.clone()),
        "task": session.project.task_ref,
        "also_tasks": session.project.also_tasks,
        "agent": session.project.agent,
    }))
}

fn list_projects() -> Result<Value, String> {
    let token = super::ensure_token()?;
    let state = super::commands::fetch_state(&token)?;
    let projects: Vec<Value> = state
        .projects
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "path": p.path,
                "branch": p.git_status.as_ref().and_then(|g| g.branch.clone()),
                "kind": project_kind(p),
                "is_worktree": p.worktree_info.is_some(),
                "worktree_ids": p.worktree_ids,
                "task": p.task_ref,
                "also_tasks": p.also_tasks,
            })
        })
        .collect();
    Ok(json!({ "projects": projects }))
}

fn report_status(args: &Value) -> Result<Value, String> {
    let status = args
        .get("status")
        .and_then(|s| s.as_str())
        .ok_or("`status` is required")?
        .to_string();
    let session = current_session()?;
    let token = super::ensure_token()?;

    let mut body = json!({
        "action": "agent_report_status",
        "project_id": session.project.id,
        "status": status,
        "state": args.get("state"),
        "question": args.get("question"),
        "suggestions": args.get("suggestions").cloned().unwrap_or_else(|| json!([])),
        // The daemon keeps a pane agent's report for its pane, not the session.
        "terminal_id": session.terminal_id,
    });
    if let Err(e) = super::api_action(&token, &body.to_string()) {
        // A daemon from before pane agents refuses the field: report as the
        // session, as it always did.
        if !e.contains("unknown field `terminal_id`") {
            return Err(e);
        }
        if let Some(map) = body.as_object_mut() {
            map.remove("terminal_id");
        }
        super::api_action(&token, &body.to_string())?;
    }
    Ok(json!({ "ok": true, "project_id": session.project.id }))
}

/// Tell okena which OpenSpec change this session is on. Only the fields
/// given are sent, so the daemon keeps the rest.
fn report_spec(args: &Value) -> Result<Value, String> {
    let spec = spec_args(args)?;
    let project_id = match str_arg(args, "session") {
        Some(id) => id.to_string(),
        None => current_session()?.project.id,
    };
    action(&json!({
        "action": "agent_report_spec",
        "project_id": project_id,
        "spec": spec,
    }))
}

/// The `okena_report_spec` arguments as a `SpecLink`, checked.
fn spec_args(args: &Value) -> Result<Value, String> {
    let mut spec = serde_json::Map::new();
    for key in ["change", "root", "title", "ticket", "linear_project", "verify_ticket"] {
        if let Some(v) = args.get(key) {
            let v = v.as_str().ok_or(format!("`{key}` must be a string"))?;
            spec.insert(key.into(), json!(v.trim()));
        }
    }
    if let Some(g) = args.get("group") {
        let g = g.as_u64().ok_or("`group` must be a positive number")?;
        spec.insert("group".into(), json!(g));
    }
    if let Some(w) = args.get("wireframe") {
        let w = w.as_bool().ok_or("`wireframe` must be true or false")?;
        spec.insert("wireframe".into(), json!(w));
    }
    if let Some(p) = args.get("phase") {
        let phase = p
            .as_str()
            .and_then(okena_core::spec_work::SpecPhase::from_id)
            .ok_or("`phase` must be shaping, building, testing or done")?;
        spec.insert("phase".into(), json!(phase));
    }
    if spec.is_empty() {
        return Err("say at least one thing: `change`, `phase`, `ticket`…".into());
    }
    Ok(Value::Object(spec))
}

/// Move a session to another space: this one unless `project_id` names
/// another. The daemon resolves the space by id or name.
fn move_to_space(args: &Value) -> Result<Value, String> {
    let space = str_arg(args, "space").ok_or("`space` is required")?;
    let project_id = match str_arg(args, "project_id") {
        Some(id) => id.to_string(),
        None => current_session()?.project.id,
    };
    action(&json!({
        "action": "agent_move_to_space",
        "project_id": project_id,
        "space": space,
    }))
}

/// The task this session was started for, or an explicit one.
///
/// Defaulting to the session's own task is what makes the breakdown tools
/// usable without the agent having to discover an id first — it is already
/// working on exactly one task.
fn target_task(args: &Value) -> Result<(String, String), String> {
    if let Some(explicit) = args
        .get("parent")
        .or_else(|| args.get("task"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let provider = session_provider(&current_session()?)?;
        return Ok((provider, explicit.to_string()));
    }
    let session = current_session()?;
    let task = session.project.task_ref.as_ref().ok_or(
        "this session is not linked to a task — pass `parent` to say which task to work under",
    )?;
    Ok((task.id.provider.clone(), task.id.external_id.clone()))
}

/// The provider a session's tasks live on: its own task's, or else the one the
/// harness is set to.
fn session_provider(session: &Session) -> Result<String, String> {
    match session.project.task_ref.as_ref() {
        Some(t) => Ok(t.id.provider.clone()),
        None => active_provider(),
    }
}

/// A non-blank string argument.
fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Run a daemon action and hand back its result as JSON, so a tool returns
/// structure the agent can read rather than a string of escaped JSON.
fn action(body: &Value) -> Result<Value, String> {
    let token = super::ensure_token()?;
    let response = super::api_action(&token, &body.to_string())?;
    Ok(serde_json::from_str(&response).unwrap_or(Value::String(response)))
}

/// The daemon's settings, as JSON.
fn daemon_settings() -> Result<Value, String> {
    let token = super::ensure_token()?;
    let response = super::api_action(&token, &json!({ "action": "get_settings" }).to_string())?;
    serde_json::from_str(&response).map_err(|e| format!("could not read settings: {e}"))
}

/// The task backend connection this agent's work belongs to.
///
/// The session's *own* space, not the one showing: an agent started in Client A
/// keeps filing into Client A's backend while you look at Default. Outside a
/// session (an `okena mcp` run with no terminal) it falls back to the space
/// showing, which is what a person at the keyboard means.
fn active_provider() -> Result<String, String> {
    let settings = daemon_settings()?;
    let space = current_session()
        .ok()
        .map(|s| s.project.space_id)
        .filter(|s| !s.trim().is_empty());
    Ok(connection_from_settings(&settings, space.as_deref()))
}

/// The hard task scope of the space an agent's work belongs to, as JSON.
///
/// Sent with the calls that read a list, so an agent sees exactly the tasks its
/// space sees — the same scope the Tasks view is held to.
fn active_scope() -> Value {
    let Ok(settings) = daemon_settings() else {
        return json!({});
    };
    let space = current_session()
        .ok()
        .map(|s| s.project.space_id)
        .filter(|s| !s.trim().is_empty());
    scope_from_settings(&settings, space.as_deref())
}

/// The space `space_id` names, or the one showing when it names none.
fn space_from_settings<'a>(settings: &'a Value, space_id: Option<&str>) -> Option<&'a Value> {
    let spaces = settings.get("spaces")?.as_array()?;
    let wanted = space_id
        .map(str::to_string)
        .or_else(|| {
            settings
                .get("active_space")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "default".to_string());
    spaces
        .iter()
        .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(wanted.as_str()))
        // A space id the settings no longer hold (it was deleted under a
        // running agent) reads as the first space, which is always Default.
        .or_else(|| spaces.first())
}

/// The connection a space reads.
///
/// Falls back through: the space's own, the legacy `harness.task_provider` a
/// daemon from before spaces still sends, then Linear — the only provider such
/// a daemon ever had.
fn connection_from_settings(settings: &Value, space_id: Option<&str>) -> String {
    space_from_settings(settings, space_id)
        .and_then(|s| s.get("connection"))
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .or_else(|| {
            settings
                .get("harness")
                .and_then(|h| h.get("task_provider"))
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "linear".to_string())
}

/// A space's saved filters, as the `scope` a task action takes. `{}` — the
/// unscoped scope — for a space that filters nothing or a daemon that has none.
fn scope_from_settings(settings: &Value, space_id: Option<&str>) -> Value {
    space_from_settings(settings, space_id)
        .and_then(|s| s.get("tasks"))
        .cloned()
        .unwrap_or_else(|| json!({}))
}

fn list_subtasks(args: &Value) -> Result<Value, String> {
    let (provider, task) = target_task(args)?;
    let token = super::ensure_token()?;
    let response = super::api_action(
        &token,
        &json!({
            "action": "task_children",
            "provider": provider,
            "task_external_id": task,
        })
        .to_string(),
    )?;
    Ok(json!({ "parent": task, "children": response }))
}

/// Start one agent on a group of sub-tasks.
///
/// The group is the point: a coordinating agent decides that two tasks cannot
/// be tested apart and hands both to one agent. okena gives each of them
/// worktrees of its own on its own branch, names the session after the first,
/// links it to all of them, and tells the agent which worktree is whose.
///
/// The new session is recorded as started by this one, which makes the start
/// all or nothing on the daemon's side: see `TaskStartWork::started_by`.
fn start_work(args: &Value) -> Result<Value, String> {
    let tasks = string_list(args, "tasks");
    let (primary, rest) = tasks
        .split_first()
        .ok_or("`tasks` needs at least one sub-task key")?;

    let session = current_session()?;
    let provider = session_provider(&session)?;
    let token = super::ensure_token()?;
    let state = super::commands::fetch_state(&token)?;
    let project_ids = start_projects(
        &string_list(args, "projects"),
        &session.project,
        &state.projects,
    )?;

    let request = start_request(args, &provider, &tasks, &project_ids, &session.project.id);
    let started = action(&request).map_err(|e| start_error(&e, &state.projects))?;
    Ok(json!({ "started": started, "task": primary, "also": rest }))
}

/// The start the daemon is asked for: `tasks` in `project_ids`, made by the
/// session `started_by`.
fn start_request(
    args: &Value,
    provider: &str,
    tasks: &[String],
    project_ids: &[String],
    started_by: &str,
) -> Value {
    json!({
        "action": "task_start_work",
        "provider": provider,
        "task_external_id": tasks.first(),
        "project_ids": project_ids,
        "agent_command": str_arg(args, "agent"),
        // Only what the agent itself wrote. That the group also covers other
        // sub-tasks is okena's to say, in its `group-note` partial.
        "note": str_arg(args, "note"),
        "also": tasks.get(1..).unwrap_or_default(),
        "started_by": started_by,
    })
}

/// A list-of-strings argument, without blanks.
fn string_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// What a project is to an agent choosing where work goes.
fn project_kind(p: &okena_core::api::ApiProject) -> &'static str {
    if p.worktree_info.is_some() {
        "worktree"
    } else if p.task_ref.is_some()
        || p.agent_purpose.is_some()
        || p.custom_session.is_some()
        || p.spec_change.is_some()
        || p.knowledge_root.is_some()
        || p.project_scan.is_some()
        || p.task_draft.is_some()
    {
        "session"
    } else {
        "repo"
    }
}

/// The projects work can be started in, as `name (path)`, for an error to list.
fn startable_projects(projects: &[okena_core::api::ApiProject]) -> String {
    let listed: Vec<String> = projects
        .iter()
        .filter(|p| project_kind(p) == "repo")
        .map(|p| format!("{} ({})", p.name, p.path))
        .collect();
    if listed.is_empty() {
        "okena has no projects yet".to_string()
    } else {
        format!("Projects okena has: {}", listed.join(", "))
    }
}

/// The ids of the projects a start works in.
///
/// The ones `asked` for, each by id, name or path. A coordinator runs wherever
/// it was started, which says nothing about where a task's changes belong, so
/// its own projects are only the answer when there is exactly one — handing
/// every sub-agent a worktree in all of them was never what was meant.
fn start_projects(
    asked: &[String],
    session: &okena_core::api::ApiProject,
    projects: &[okena_core::api::ApiProject],
) -> Result<Vec<String>, String> {
    if asked.is_empty() {
        return match repo_ids_of(session, projects) {
            Ok(ids) if ids.len() == 1 => Ok(ids),
            Ok(ids) => {
                let names: Vec<&str> = ids
                    .iter()
                    .map(|id| {
                        projects
                            .iter()
                            .find(|p| &p.id == id)
                            .map_or(id.as_str(), |p| p.name.as_str())
                    })
                    .collect();
                Err(format!(
                    "this session works in several projects ({}). Pass `projects` to say \
                     which of them this group's work belongs in. {}",
                    names.join(", "),
                    startable_projects(projects)
                ))
            }
            Err(e) => Err(format!(
                "{e}. Pass `projects` to say where this group's work belongs. {}",
                startable_projects(projects)
            )),
        };
    }
    let mut ids: Vec<String> = Vec::new();
    for name in asked {
        let found = find_project(name, projects).ok_or_else(|| {
            format!(
                "okena has no project `{name}`. {}",
                startable_projects(projects)
            )
        })?;
        if !ids.contains(&found.id) {
            ids.push(found.id.clone());
        }
    }
    Ok(ids)
}

/// The project `name` means: an id, else a name, else a path. A repository
/// wins over a worktree or a session that happens to share the name.
fn find_project<'a>(
    name: &str,
    projects: &'a [okena_core::api::ApiProject],
) -> Option<&'a okena_core::api::ApiProject> {
    let path = name.trim_end_matches('/');
    let matches = |p: &&okena_core::api::ApiProject| {
        p.name.eq_ignore_ascii_case(name) || p.path.trim_end_matches('/') == path
    };
    projects
        .iter()
        .find(|p| p.id == name)
        .or_else(|| {
            projects
                .iter()
                .filter(|p| project_kind(p) == "repo")
                .find(matches)
        })
        .or_else(|| projects.iter().find(matches))
}

/// A failed start as the agent should read it: the daemon's own words rather
/// than the HTTP envelope they came in, and the projects there are to choose
/// from when the answer is to name different ones.
fn start_error(error: &str, projects: &[okena_core::api::ApiProject]) -> String {
    let message = error
        .find('{')
        .and_then(|at| serde_json::from_str::<Value>(&error[at..]).ok())
        .and_then(|body| {
            body.get("error")
                .and_then(|e| e.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| error.to_string());
    if message.contains("`projects`") || message.starts_with("project not found") {
        format!("{message}. {}", startable_projects(projects))
    } else {
        message
    }
}

/// Which repos `session` works in, among `projects`.
///
/// The repos it was given, when it keeps them: a coordinator over picked tasks
/// has no worktree to say. Otherwise the repos its worktrees were cut from —
/// the worktrees of every task it covers, since each has its own.
fn repo_ids_of(
    session: &okena_core::api::ApiProject,
    projects: &[okena_core::api::ApiProject],
) -> Result<Vec<String>, String> {
    if !session.repo_ids.is_empty() {
        return Ok(session.repo_ids.clone());
    }
    if session.task_ref.is_none() {
        return Err(
            "this session is not linked to a task, so okena cannot tell which repos a \
             sub-agent should work in"
                .to_string(),
        );
    }
    let covered: Vec<&str> = session
        .task_ref
        .iter()
        .chain(&session.also_tasks)
        .map(|t| t.id.external_id.as_str())
        .collect();
    let mut unique: Vec<String> = Vec::new();
    for p in projects {
        let covers = p
            .task_ref
            .as_ref()
            .is_some_and(|t| covered.contains(&t.id.external_id.as_str()));
        if let Some(w) = p.worktree_info.as_ref().filter(|_| covers)
            && !unique.contains(&w.parent_project_id)
        {
            unique.push(w.parent_project_id.clone());
        }
    }
    if unique.is_empty() {
        return Err(
            "this session has no worktrees, so okena cannot tell which repos a \
             sub-agent should work in"
                .to_string(),
        );
    }
    Ok(unique)
}

#[cfg(test)]
mod repo_ids_tests {
    use super::{project_kind, repo_ids_of, start_error, start_projects, start_request};
    use okena_core::api::ApiProject;
    use serde_json::json;

    fn task(id: &str) -> serde_json::Value {
        json!({
            "id": { "provider": "linear", "external_id": id },
            "display_key": id.to_uppercase(), "title": "t", "url": "http://x",
        })
    }

    fn project(extra: serde_json::Value) -> ApiProject {
        let mut base = json!({
            "id": "p", "name": "p", "path": "/p", "show_in_overview": true,
            "layout": null, "terminal_names": {},
        });
        for (k, v) in extra.as_object().expect("an object") {
            base[k] = v.clone();
        }
        serde_json::from_value(base).expect("an ApiProject")
    }

    fn worktree(id: &str, repo: &str, task_id: &str) -> ApiProject {
        project(json!({
            "id": id,
            "worktree_info": { "parent_project_id": repo, "branch_name": "b" },
            "task_ref": task(task_id),
        }))
    }

    #[test]
    fn a_coordinator_with_no_worktree_uses_the_repos_it_was_given() {
        let coordinator = project(json!({
            "id": "c1", "task_ref": task("u1"), "repo_ids": ["okena", "web"],
        }));
        assert_eq!(
            repo_ids_of(&coordinator, std::slice::from_ref(&coordinator)).unwrap(),
            ["okena", "web"]
        );
    }

    #[test]
    fn a_session_on_several_tasks_finds_repos_through_every_tasks_worktrees() {
        let session = project(json!({
            "id": "s1", "task_ref": task("u1"), "also_tasks": [task("u2")],
        }));
        let projects = [
            session.clone(),
            worktree("wt1", "okena", "u1"),
            worktree("wt2", "web", "u2"),
            worktree("wt3", "okena", "u2"),
            worktree("other", "infra", "u9"),
        ];
        assert_eq!(repo_ids_of(&session, &projects).unwrap(), ["okena", "web"]);
    }

    #[test]
    fn a_session_with_nothing_to_go_on_says_so() {
        let unlinked = project(json!({ "id": "s1" }));
        assert!(
            repo_ids_of(&unlinked, &[])
                .unwrap_err()
                .contains("not linked")
        );
        let bare = project(json!({ "id": "s1", "task_ref": task("u1") }));
        assert!(repo_ids_of(&bare, &[]).unwrap_err().contains("no worktrees"));
    }

    // ---- where `okena_start_work` starts (QBL-439) ----

    fn repo(id: &str, path: &str) -> ApiProject {
        project(json!({ "id": id, "name": id, "path": path }))
    }

    /// Three repositories, a coordinator started in a plain `Default`
    /// directory, and a worktree and session of an agent it started earlier.
    fn workspace() -> Vec<ApiProject> {
        vec![
            repo("Default", "/home/me"),
            repo("okena", "/p/okena"),
            repo("web", "/p/web"),
            repo("infra", "/p/infra"),
            project(json!({
                "id": "coord", "name": "QBL-1", "path": "/home/me",
                "task_ref": task("u1"), "repo_ids": ["Default"],
            })),
            project(json!({
                "id": "wt9", "name": "web", "path": "/p/web-wt/b",
                "worktree_info": { "parent_project_id": "web", "branch_name": "b" },
                "task_ref": task("u9"),
            })),
            project(json!({
                "id": "s9", "name": "okena", "path": "/p/web-wt/b", "task_ref": task("u9"),
            })),
        ]
    }

    fn asked(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_project_is_a_repo_a_worktree_or_a_session() {
        let all = workspace();
        let kinds: Vec<&str> = all.iter().map(project_kind).collect();
        assert_eq!(
            kinds,
            [
                "repo", "repo", "repo", "repo", "session", "worktree", "session"
            ]
        );
    }

    #[test]
    fn the_projects_asked_for_are_where_the_work_starts_not_where_the_coordinator_runs() {
        let all = workspace();
        let coordinator = &all[4];
        // By name, by path (with a trailing slash), by id — and in any case.
        assert_eq!(
            start_projects(&asked(&["OKENA", "/p/infra/"]), coordinator, &all).unwrap(),
            ["okena", "infra"]
        );
        // One task in two projects; naming one twice does not double it.
        assert_eq!(
            start_projects(&asked(&["web", "okena", "/p/web"]), coordinator, &all).unwrap(),
            ["web", "okena"]
        );
    }

    #[test]
    fn a_repository_wins_over_a_worktree_or_session_of_the_same_name() {
        // `web` is also a worktree's name, and `okena` a session's.
        let mut all = workspace();
        all.reverse();
        let coordinator = all[2].clone();
        assert_eq!(
            start_projects(&asked(&["web", "okena"]), &coordinator, &all).unwrap(),
            ["web", "okena"]
        );
    }

    #[test]
    fn a_project_okena_does_not_have_is_refused_with_the_ones_it_has() {
        let all = workspace();
        let e = start_projects(&asked(&["okena", "nope"]), &all[4], &all).unwrap_err();
        assert_eq!(
            e,
            "okena has no project `nope`. Projects okena has: Default (/home/me), \
             okena (/p/okena), web (/p/web), infra (/p/infra)"
        );
    }

    #[test]
    fn with_no_projects_named_a_session_in_one_project_starts_there() {
        let all = workspace();
        assert_eq!(start_projects(&[], &all[4], &all).unwrap(), ["Default"]);
    }

    #[test]
    fn with_no_projects_named_a_session_in_several_is_asked_which() {
        // Starting in all of them gave every sub-agent a worktree in every
        // project the coordinator was given.
        let mut all = workspace();
        all[4].repo_ids = vec!["okena".into(), "web".into()];
        let e = start_projects(&[], &all[4], &all).unwrap_err();
        assert!(
            e.starts_with("this session works in several projects (okena, web). Pass `projects`"),
            "{e}"
        );
        assert!(e.contains("infra (/p/infra)"), "{e}");
    }

    #[test]
    fn a_session_with_no_project_of_its_own_can_still_start_work_by_naming_one() {
        // A free-form session started at the projects root: linked to nothing.
        let all = workspace();
        let loose = project(json!({ "id": "free", "custom_session": "coordinate" }));
        assert_eq!(
            start_projects(&asked(&["web"]), &loose, &all).unwrap(),
            ["web"]
        );
        let e = start_projects(&[], &loose, &all).unwrap_err();
        assert!(e.contains("Pass `projects`"), "{e}");
        assert!(e.contains("okena (/p/okena)"), "{e}");
    }

    #[test]
    fn a_start_is_sent_as_the_asking_sessions_own() {
        use okena_core::api::ActionRequest;
        let request = start_request(
            &json!({ "tasks": ["QBL-2", "QBL-3"], "note": " both touch the sidebar ", "agent": "" }),
            "linear",
            &asked(&["QBL-2", "QBL-3"]),
            &asked(&["okena", "web"]),
            "coord",
        );
        let ActionRequest::TaskStartWork {
            task_external_id,
            also,
            project_ids,
            started_by,
            note,
            agent_command,
            coordinate,
            hand_picked,
            ..
        } = serde_json::from_value(request).expect("the daemon reads it")
        else {
            panic!("expected a start");
        };
        assert_eq!(task_external_id, "QBL-2");
        assert_eq!(also, ["QBL-3"]);
        assert_eq!(project_ids, ["okena", "web"]);
        // What makes the new session the coordinator's, and the start strict.
        assert_eq!(started_by.as_deref(), Some("coord"));
        assert_eq!(note.as_deref(), Some("both touch the sidebar"));
        // A blank `agent` is no choice: the configured one runs.
        assert_eq!(agent_command, None);
        assert!(!coordinate && !hand_picked);
    }

    #[test]
    fn the_start_tool_takes_projects() {
        let tools = super::tool_definitions();
        let start = tools
            .as_array()
            .expect("a list of tools")
            .iter()
            .find(|t| t["name"] == "okena_start_work")
            .expect("the start tool");
        let props = &start["inputSchema"]["properties"];
        assert_eq!(props["projects"]["type"], "array");
        assert_eq!(props["projects"]["items"]["type"], "string");
        // Still only the tasks are required: a session in one project needs
        // name none.
        assert_eq!(start["inputSchema"]["required"], json!(["tasks"]));
    }

    #[test]
    fn a_failed_start_reads_as_the_daemons_words_with_the_projects_to_choose_from() {
        let all = workspace();
        let refused = start_error(
            "Server returned 400 Bad Request: {\"error\":\"QBL-1 was not started: `Default` \
             (/home/me) is not a git repository, so no worktree can be cut in it. Pass the \
             repositories this work belongs in as `projects`\"}",
            &all,
        );
        assert_eq!(
            refused,
            "QBL-1 was not started: `Default` (/home/me) is not a git repository, so no \
             worktree can be cut in it. Pass the repositories this work belongs in as \
             `projects`. Projects okena has: Default (/home/me), okena (/p/okena), \
             web (/p/web), infra (/p/infra)"
        );
        // Nothing to do with projects: the daemon's words and no more.
        assert_eq!(
            start_error(
                "Server returned 400 Bad Request: {\"error\":\"QBL-1 already has an agent\"}",
                &all
            ),
            "QBL-1 already has an agent"
        );
        // Not the daemon's JSON at all: passed through.
        assert_eq!(
            start_error("Request failed: timed out", &all),
            "Request failed: timed out"
        );
    }
}

fn list_containers() -> Result<Value, String> {
    let provider = session_provider(&current_session()?)?;
    let containers = fetch_containers(&provider)?;
    Ok(json!({ "provider": provider, "containers": containers }))
}

fn fetch_containers(provider: &str) -> Result<Vec<Value>, String> {
    // Scoped, so a filtered space offers the teams it can actually see.
    let response = action(&json!({
        "action": "task_containers",
        "provider": provider,
        "scope": active_scope(),
    }))?;
    Ok(response
        .get("containers")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default())
}

/// Which container a new top-level task goes in, or the choice to put back
/// to the agent.
///
/// Matched against whatever the agent is likely to have been told: the id, the
/// key (`QBL`), the name, or the `Name (KEY)` form the task-create brief uses.
/// With nothing asked for, a single container is not a choice. Otherwise the
/// options go back as a normal result — the agent has to decide, not recover.
fn pick_container(asked: Option<&str>, containers: &[Value]) -> Result<String, Value> {
    let field = |c: &Value, k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let Some(asked) = asked else {
        return match containers {
            [only] => Ok(field(only, "id")),
            _ => Err(json!({
                "needs_choice": "Which team or project should this go in? Call again with one of \
                                 these as `container`.",
                "options": containers,
            })),
        };
    };
    let found = containers.iter().find(|c| {
        let (id, name, key) = (field(c, "id"), field(c, "name"), field(c, "key"));
        id == asked
            || name.eq_ignore_ascii_case(asked)
            || (!key.is_empty()
                && (key.eq_ignore_ascii_case(asked)
                    || format!("{name} ({key})").eq_ignore_ascii_case(asked)))
    });
    match found {
        Some(c) => Ok(field(c, "id")),
        None => Err(json!({
            "needs_choice": format!(
                "No team or project matches `{asked}`. Call again with one of these as `container`."
            ),
            "options": containers,
        })),
    }
}

/// File a task: top-level in a team or project, or a child of another.
fn create_task(args: &Value) -> Result<Value, String> {
    file_task(args, false)
}

/// `okena_create_task` with `parent` defaulting to this session's task, as
/// briefs written before top-level tasks existed expect.
fn create_subtask(args: &Value) -> Result<Value, String> {
    file_task(args, true)
}

fn file_task(args: &Value, parent_defaults_to_session: bool) -> Result<Value, String> {
    let title = str_arg(args, "title")
        .ok_or("`title` is required")?
        .to_string();
    let session = current_session()?;
    let provider = session_provider(&session)?;
    let parent = match str_arg(args, "parent") {
        Some(parent) => Some(parent.to_string()),
        None if parent_defaults_to_session => Some(
            session
                .project
                .task_ref
                .as_ref()
                .map(|t| t.id.external_id.clone())
                .ok_or(
                    "this session is not linked to a task — pass `parent` to say which task \
                     to work under",
                )?,
        ),
        None => None,
    };

    // A child goes where its parent is; only a top-level task needs a place.
    let container = if parent.is_some() {
        None
    } else {
        let containers = fetch_containers(&provider)?;
        if containers.is_empty() {
            return Err(format!(
                "{provider} lists no teams or projects you can file a task in"
            ));
        }
        match pick_container(str_arg(args, "container"), &containers) {
            Ok(id) => Some(id),
            Err(choice) => return Ok(choice),
        }
    };

    let created = action(&task_create_body(
        &provider,
        &title,
        args,
        parent.as_deref(),
        container.as_deref(),
        &session.project.id,
    ))?;
    // A choice the provider needs made is the answer, not a created task.
    if created.get("needs_choice").is_some() {
        return Ok(created);
    }
    // The alias answers in the shape briefs were written against: the created
    // task as a JSON string.
    let created = if parent_defaults_to_session {
        Value::String(created.to_string())
    } else {
        created
    };
    Ok(json!({ "created": created, "parent": parent }))
}

/// The daemon action that files a task. `project_id` is the filing session, so
/// okena records the task as something that session produced.
fn task_create_body(
    provider: &str,
    title: &str,
    args: &Value,
    parent: Option<&str>,
    container: Option<&str>,
    project_id: &str,
) -> Value {
    json!({
        "action": "task_create",
        "provider": provider,
        "title": title,
        "description": args.get("description").and_then(|d| d.as_str()).unwrap_or(""),
        "kind": args.get("kind").and_then(|k| k.as_str()).unwrap_or("task"),
        "parent_external_id": parent,
        "container_id": container,
        "project_id": project_id,
    })
}

fn get_task(args: &Value) -> Result<Value, String> {
    let (provider, task) = target_task(args)?;
    let found = action(&json!({
        "action": "task_get",
        "provider": provider,
        "task_external_id": task,
    }))?;
    Ok(json!({ "task": found }))
}

fn update_task(args: &Value) -> Result<Value, String> {
    let title = args.get("title").and_then(|t| t.as_str());
    let description = args.get("description").and_then(|d| d.as_str());
    if title.is_none() && description.is_none() {
        return Err("pass `title`, `description` or both — there is nothing to change".into());
    }
    let (provider, task) = target_task(args)?;
    let updated = action(&json!({
        "action": "task_update",
        "provider": provider,
        "task_external_id": task,
        "title": title,
        "description": description,
    }))?;
    Ok(json!({ "task": updated }))
}

fn set_task_state(args: &Value) -> Result<Value, String> {
    let state = parse_state(str_arg(args, "state").ok_or("`state` is required")?)?;
    let (provider, task) = target_task(args)?;
    let moved = action(&json!({
        "action": "task_set_state",
        "provider": provider,
        "task_external_id": task,
        "state": state,
    }))?;
    Ok(json!({ "task": moved }))
}

fn comment_task(args: &Value) -> Result<Value, String> {
    let body = str_arg(args, "body")
        .ok_or("`body` is required")?
        .to_string();
    let (provider, task) = target_task(args)?;
    action(&json!({
        "action": "task_comment",
        "provider": provider,
        "task_external_id": task,
        "body": body,
    }))
}

/// The states an agent can move a task to: okena's normalized categories, since
/// a team's own column names are its business.
const TASK_STATES: &[&str] = &[
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
];

/// A state as an agent wrote it — `In Progress`, `in-review` and `cancelled`
/// all mean what they say.
fn parse_state(raw: &str) -> Result<&'static str, String> {
    let mut normalized = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    if normalized == "cancelled" {
        normalized = "canceled".into();
    }
    TASK_STATES
        .iter()
        .copied()
        .find(|s| *s == normalized)
        .ok_or_else(|| {
            format!(
                "unknown state `{raw}` — use one of: {}",
                TASK_STATES.join(", ")
            )
        })
}

/// Whether a daemon refused an action for carrying `field`, which it predates.
fn rejects_field(error: &str, field: &str) -> bool {
    error.contains(&format!("unknown field `{field}`"))
}

fn register_asset(args: &Value) -> Result<Value, String> {
    let kind = args
        .get("kind")
        .and_then(|k| k.as_str())
        .ok_or("`kind` is required")?
        .to_string();
    let title = args
        .get("title")
        .and_then(|t| t.as_str())
        .ok_or("`title` is required")?
        .to_string();
    let session = current_session()?;
    let token = super::ensure_token()?;

    let mut body = json!({
        "action": "agent_register_asset",
        "project_id": session.project.id,
        "kind": kind,
        "title": title,
    });
    for key in ["url", "project", "branch"] {
        if let Some(v) = args
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            body[key] = json!(v);
        }
    }

    let response = match super::api_action(&token, &body.to_string()) {
        // A daemon from before `branch` refuses the whole action over it. One
        // still running after a self-update should not lose the asset.
        Err(error) if body.get("branch").is_some() && rejects_field(&error, "branch") => {
            if let Some(fields) = body.as_object_mut() {
                fields.remove("branch");
            }
            super::api_action(&token, &body.to_string())?
        }
        other => other?,
    };
    Ok(json!({ "ok": true, "response": response }))
}

// ─── Verification runs ───────────────────────────────────────────────────────
//
// Arguments are checked before the session is looked up, so a malformed call
// is told what is wrong without a round trip. The session still gates every
// write: none of these posts anything without one.

/// A test-run action for the session: `fields` plus who is reporting.
fn run_body(action: &str, session: (&str, &str), fields: Value) -> Value {
    let mut body = fields;
    body["action"] = json!(action);
    body["project_id"] = json!(session.0);
    body["terminal_id"] = json!(session.1);
    body
}

/// A step number as an agent sent it: a whole number from 1.
fn step_arg(args: &Value) -> Result<u64, String> {
    args.get("step")
        .and_then(|v| v.as_u64())
        .filter(|n| *n >= 1)
        .ok_or_else(|| "`step` is required: the step's number in the plan, from 1".to_string())
}

fn plan_fields(args: &Value) -> Result<Value, String> {
    let steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or("`steps` is required: the plan, as a list of { title, proves }")?;
    let steps = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let title =
                str_arg(step, "title").ok_or_else(|| format!("step {} needs a `title`", i + 1))?;
            Ok(json!({ "title": title, "proves": str_arg(step, "proves").unwrap_or("") }))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(json!({ "steps": steps }))
}

fn step_start_fields(args: &Value) -> Result<Value, String> {
    Ok(json!({ "step": step_arg(args)? }))
}

fn step_result_fields(args: &Value) -> Result<Value, String> {
    let step = step_arg(args)?;
    let outcome = str_arg(args, "outcome")
        .map(str::to_ascii_lowercase)
        .filter(|o| ["passed", "failed", "skipped"].contains(&o.as_str()))
        .ok_or("`outcome` is required: passed, failed or skipped")?;
    let reason = str_arg(args, "reason")
        .ok_or("`reason` is required: one line on why — for a failure, what went wrong")?;
    let mut evidence = json!({});
    for key in ["log_tail", "url", "screenshot_path"] {
        if let Some(value) = str_arg(args, key) {
            evidence[key] = json!(value);
        }
    }
    Ok(json!({ "step": step, "outcome": outcome, "reason": reason, "evidence": evidence }))
}

fn run_finish_fields(args: &Value) -> Result<Value, String> {
    let verdict = str_arg(args, "verdict")
        .map(str::to_ascii_lowercase)
        .filter(|v| ["passed", "failed", "inconclusive"].contains(&v.as_str()))
        .ok_or("`verdict` is required: passed, failed or inconclusive")?;
    Ok(json!({ "verdict": verdict, "summary": str_arg(args, "summary") }))
}

/// Post a test-run action for this session.
fn report_run(action_name: &str, fields: Value) -> Result<Value, String> {
    let session = current_session()?;
    let reply = action(&run_body(
        action_name,
        (&session.project.id, &session.terminal_id),
        fields,
    ))?;
    Ok(json!({ "ok": true, "result": reply }))
}

fn test_plan(args: &Value) -> Result<Value, String> {
    report_run("agent_test_plan", plan_fields(args)?)
}

fn test_step_start(args: &Value) -> Result<Value, String> {
    report_run("agent_test_step_start", step_start_fields(args)?)
}

fn test_step_result(args: &Value) -> Result<Value, String> {
    report_run("agent_test_step_result", step_result_fields(args)?)
}

fn test_run_finish(args: &Value) -> Result<Value, String> {
    report_run("agent_test_run_finish", run_finish_fields(args)?)
}

// ─── Test environments ───────────────────────────────────────────────────────

/// The daemon action behind a test-env tool, for the session `project_id`.
/// Arguments are checked first, so a malformed call is told what is wrong
/// without a round trip.
fn test_env_body(action: &str, args: &Value, project_id: &str) -> Result<Value, String> {
    let mut body = json!({ "action": action, "project_id": project_id });
    if let Some(checkout) = str_arg(args, "checkout") {
        body["checkout_id"] = json!(checkout);
    }
    match action {
        "test_env_start" | "test_env_stop" => {
            let target = str_arg(args, "target").unwrap_or("machine");
            if !["machine", "preview"].contains(&target) {
                return Err("`target` is machine or preview".to_string());
            }
            body["target"] = json!(target);
            if action == "test_env_stop" && args.get("remove").and_then(|v| v.as_bool()) == Some(true) {
                body["remove"] = json!(true);
            }
            if action == "test_env_start"
                && let Some(backend) = str_arg(args, "backend")
            {
                body["backend"] = json!(backend);
            }
        }
        "test_env_report" => {
            let url = str_arg(args, "url").ok_or("`url` is required: the address to open")?;
            body["url"] = json!(url);
            for key in ["label", "role", "description"] {
                if let Some(value) = str_arg(args, key) {
                    body[key] = json!(value);
                }
            }
            if let Some(tags) = args.get("tags") {
                let tags: Vec<String> = serde_json::from_value(tags.clone())
                    .map_err(|_| "`tags` is a list of strings".to_string())?;
                body["tags"] = json!(tags);
            }
        }
        "test_env_propose" => {
            let config = str_arg(args, "config");
            let done = args.get("done").and_then(Value::as_bool).unwrap_or(false);
            if config.is_none() && !done {
                return Err("`config` is required unless `done` is true".to_string());
            }
            if let Some(config) = config {
                body["config"] = json!(config);
            }
            body["done"] = json!(done);
            if let Some(verified) = args.get("verified") {
                let verified: Vec<String> = serde_json::from_value(verified.clone())
                    .map_err(|_| "`verified` is a list of mode names".to_string())?;
                body["verified"] = json!(verified);
            }
            if let Some(notes) = str_arg(args, "notes") {
                body["notes"] = json!(notes);
            }
        }
        "test_env_status" => {
            body["refresh"] = json!(args.get("refresh").and_then(Value::as_bool).unwrap_or(false));
        }
        other => return Err(format!("unknown test-env action {other}")),
    }
    Ok(body)
}

// ─── Wireframes ──────────────────────────────────────────────────────────────

/// The `wireframe_register` action for session `project_id`, checked first
/// so a malformed call is told what is wrong without a round trip.
fn wireframe_register_body(args: &Value, project_id: &str) -> Result<Value, String> {
    let mut update: okena_core::wireframe::WireframeUpdate =
        serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
    if update.id.is_none() && update.screens.is_empty() {
        return Err("give the `screens` you drew (name and image/source/pen each)".into());
    }
    if let Some(root) = &update.root
        && !std::path::Path::new(root).is_absolute()
    {
        return Err("`root` must be an absolute path".into());
    }
    update.title = update.title.map(|t| t.trim().to_string());
    Ok(json!({
        "action": "wireframe_register",
        "project_id": project_id,
        "wireframe": update,
    }))
}

fn wireframe_register(args: &Value) -> Result<Value, String> {
    let session = current_session()?;
    action(&wireframe_register_body(args, &session.project.id)?)
}

fn wireframe_status() -> Result<Value, String> {
    let session = current_session()?;
    action(&json!({ "action": "wireframe_status", "project_id": session.project.id }))
}

#[cfg(test)]
mod wireframe_tests {
    use super::*;

    #[test]
    fn a_registration_becomes_the_daemon_action() {
        let body = wireframe_register_body(
            &json!({
                "title": "Login",
                "root": "/r/openspec/changes/add-login/design",
                "change": "add-login",
                "screens": [{ "name": "login", "image": "login.png", "source": "login.jsx" }]
            }),
            "s1",
        )
        .unwrap();
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).unwrap();
        let okena_core::api::ActionRequest::WireframeRegister {
            project_id,
            wireframe,
        } = action
        else {
            panic!("not a register");
        };
        assert_eq!(project_id, "s1");
        assert!(wireframe.submit, "submitting is the default");
        assert_eq!(wireframe.screens[0].source.as_deref(), Some("login.jsx"));
    }

    #[test]
    fn a_registration_is_checked_before_it_is_sent() {
        assert!(wireframe_register_body(&json!({}), "s1").is_err());
        assert!(
            wireframe_register_body(
                &json!({ "root": "design", "screens": [{ "name": "a", "image": "a.png" }] }),
                "s1"
            )
            .is_err()
        );
        assert!(wireframe_register_body(&json!({ "screens": "x" }), "s1").is_err());
        assert!(wireframe_register_body(&json!({ "id": "wf-1", "submit": true }), "s1").is_ok());
    }

    #[test]
    fn report_spec_carries_the_wireframe_decision() {
        let spec = spec_args(&json!({ "wireframe": true })).unwrap();
        assert_eq!(spec["wireframe"], true);
        assert!(spec_args(&json!({ "wireframe": "yes" })).is_err());
    }
}

fn test_env_tool(action_name: &str, args: &Value) -> Result<Value, String> {
    let session = current_session()?;
    let body = test_env_body(action_name, args, &session.project.id)?;
    action(&body)
}

#[cfg(test)]
mod test_env_tests {
    use super::*;

    #[test]
    fn a_start_names_the_session_its_target_and_backend() {
        let body = test_env_body(
            "test_env_start",
            &json!({"backend": "staging", "checkout": "web"}),
            "s1",
        )
        .unwrap();
        assert_eq!(
            body,
            json!({"action": "test_env_start", "project_id": "s1", "checkout_id": "web",
                   "target": "machine", "backend": "staging"})
        );
        // It decodes as the daemon's action.
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).unwrap();
        assert!(matches!(action, okena_core::api::ActionRequest::TestEnvStart { .. }));
    }

    #[test]
    fn a_bad_call_is_refused_before_anything_is_sent() {
        assert!(test_env_body("test_env_start", &json!({"target": "cloud"}), "s1").is_err());
        assert!(test_env_body("test_env_report", &json!({}), "s1").is_err());
        let report = test_env_body("test_env_report", &json!({"url": "http://x:1"}), "s1").unwrap();
        let action: okena_core::api::ActionRequest = serde_json::from_value(report).unwrap();
        assert!(matches!(action, okena_core::api::ActionRequest::TestEnvReport { .. }));
        let status = test_env_body("test_env_status", &json!({}), "s1").unwrap();
        assert_eq!(status["refresh"], json!(false));
        assert!(test_env_body("test_env_report", &json!({"url": "http://x:1", "tags": "dev"}), "s1").is_err());
        assert!(test_env_body("test_env_propose", &json!({}), "s1").is_err());
    }

    #[test]
    fn a_report_carries_its_role_tags_and_description() {
        let body = test_env_body(
            "test_env_report",
            &json!({"url": "http://x:1", "role": "api", "tags": ["staging"], "description": "d"}),
            "s1",
        )
        .unwrap();
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).unwrap();
        let okena_core::api::ActionRequest::TestEnvReport { role, tags, description, .. } = action
        else {
            panic!("a report");
        };
        assert_eq!(role.as_deref(), Some("api"));
        assert_eq!(tags, ["staging"]);
        assert_eq!(description.as_deref(), Some("d"));
    }

    #[test]
    fn a_proposal_carries_its_yaml_or_only_finishes() {
        let body = test_env_body(
            "test_env_propose",
            &json!({"config": "components: []", "verified": ["dev"]}),
            "d1",
        )
        .unwrap();
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).unwrap();
        assert!(matches!(
            action,
            okena_core::api::ActionRequest::TestEnvPropose { done: false, ref verified, .. }
                if verified == &["dev"]
        ));
        let body = test_env_body("test_env_propose", &json!({"done": true}), "d1").unwrap();
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).unwrap();
        assert!(matches!(
            action,
            okena_core::api::ActionRequest::TestEnvPropose { config: None, done: true, .. }
        ));
    }

    #[test]
    fn every_test_env_tool_is_listed() {
        let tools = tool_definitions();
        for name in [
            "okena_test_env_start",
            "okena_test_env_report",
            "okena_test_env_status",
            "okena_test_env_stop",
            "okena_test_env_propose",
        ] {
            assert!(
                tools.as_array().unwrap().iter().any(|t| t["name"] == name),
                "{name}"
            );
        }
    }
}

// ─── Launch context ──────────────────────────────────────────────────────────
//
// Both carry only the terminal, never a project list: the daemon works out the
// session's projects and the stores they follow from it, so an agent cannot
// widen its own scope by naming more.

/// The daemon action behind `okena_context_search`.
fn context_search_body(args: &Value, terminal_id: &str) -> Value {
    let mut body = json!({
        "action": "context_search",
        "query": str_arg(args, "query").unwrap_or_default(),
        "terminal_id": terminal_id,
    });
    if let Some(limit) = args.get("limit").and_then(|l| l.as_u64()) {
        body["limit"] = json!(limit.clamp(1, 100));
    }
    body
}

/// The daemon action behind `okena_context_read`.
fn context_read_body(args: &Value, terminal_id: &str) -> Result<Value, String> {
    let path = str_arg(args, "path")
        .ok_or("`path` is required — pass a `path` okena_context_search returned")?;
    Ok(json!({
        "action": "context_read",
        "terminal_id": terminal_id,
        "path": path,
    }))
}

fn context_search(args: &Value) -> Result<Value, String> {
    let terminal = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&context_search_body(args, &terminal))
}

fn context_read(args: &Value) -> Result<Value, String> {
    let terminal = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&context_read_body(args, &terminal)?)
}

// ─── Extensions ──────────────────────────────────────────────────────────────

fn extension_tools() -> Result<Value, String> {
    let terminal = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&json!({ "action": "extension_agent_tools", "terminal_id": terminal }))
}

/// The daemon action behind `okena_extension_query`.
fn extension_query_body(args: &Value, terminal_id: &str) -> Result<Value, String> {
    let query = str_arg(args, "query").ok_or("`query` is required — a query id from okena_extension_tools")?;
    Ok(json!({
        "action": "extension_agent_call",
        "terminal_id": terminal_id,
        "call": {
            "kind": "query",
            "query": query,
            "args": args.get("args").cloned().unwrap_or_else(|| json!({})),
        }
    }))
}

/// The daemon action behind `okena_extension_action`.
fn extension_action_body(args: &Value, terminal_id: &str) -> Result<Value, String> {
    let action_id = str_arg(args, "action").ok_or("`action` is required — an action id from okena_extension_tools")?;
    let items: Vec<String> = args
        .get("items")
        .and_then(|i| i.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let inputs: Vec<(String, String)> = args
        .get("inputs")
        .and_then(|i| i.as_object())
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string)))
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "action": "extension_agent_call",
        "terminal_id": terminal_id,
        "call": { "kind": "action", "action_id": action_id, "items": items, "inputs": inputs }
    }))
}

fn extension_query(args: &Value) -> Result<Value, String> {
    let terminal = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&extension_query_body(args, &terminal)?)
}

fn extension_action(args: &Value) -> Result<Value, String> {
    let terminal = session_terminal(std::env::var("OKENA_TERMINAL_ID").ok())?;
    action(&extension_action_body(args, &terminal)?)
}

#[cfg(test)]
mod tests {
    use super::{
        extension_action_body, extension_query_body,
        INVALID_PARAMS, METHOD_NOT_FOUND, PROTOCOL_VERSION, dispatch, layout_has_terminal,
        tool_definitions, tool_error, tool_result,
    };
    use okena_core::api::ApiLayoutNode;
    use okena_core::shell::ShellType;
    use serde_json::json;

    fn terminal(id: &str) -> ApiLayoutNode {
        ApiLayoutNode::Terminal {
            terminal_id: Some(id.to_string()),
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            cols: None,
            rows: None,
            agent: false,
            start_page: None,
        }
    }

    #[test]
    fn context_lookups_cross_as_the_sessions_terminal_and_nothing_wider() {
        use okena_core::api::ActionRequest;
        let search = super::context_search_body(
            &json!({ "query": " checkout ", "limit": 1000, "project_ids": ["other"] }),
            "term-1",
        );
        match serde_json::from_value(search).expect("a search the daemon accepts") {
            ActionRequest::ContextSearch {
                query,
                project_ids,
                terminal_id,
                limit,
            } => {
                assert_eq!(query, "checkout");
                // Scope comes from the terminal; a project list from the agent
                // is not passed on.
                assert!(project_ids.is_empty());
                assert_eq!(terminal_id.as_deref(), Some("term-1"));
                assert_eq!(limit, Some(100));
            }
            other => panic!("not a context search: {other:?}"),
        }

        let read = super::context_read_body(&json!({ "path": "/x/docs/a.md" }), "term-1")
            .expect("a path was given");
        assert!(matches!(
            serde_json::from_value(read).expect("a read the daemon accepts"),
            ActionRequest::ContextRead { ref terminal_id, ref path }
                if terminal_id == "term-1" && path == "/x/docs/a.md"
        ));
        assert!(super::context_read_body(&json!({}), "term-1").is_err());
    }

    #[test]
    fn the_context_tools_are_offered() {
        let defs = tool_definitions();
        let names: Vec<&str> = defs
            .as_array()
            .expect("tools")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"okena_context_search"), "{names:?}");
        assert!(names.contains(&"okena_context_read"), "{names:?}");
    }

    #[test]
    fn a_daemon_from_before_spaces_still_names_its_one_provider() {
        use super::connection_from_settings;
        assert_eq!(
            connection_from_settings(
                &json!({ "harness": { "task_provider": "azure_devops" } }),
                None
            ),
            "azure_devops"
        );
        // A daemon from before the setting only ever had Linear.
        assert_eq!(connection_from_settings(&json!({ "harness": {} }), None), "linear");
        assert_eq!(connection_from_settings(&json!({}), None), "linear");
    }

    fn two_spaces() -> serde_json::Value {
        json!({
            "active_space": "default",
            "spaces": [
                { "id": "default", "name": "Default", "connection": "linear" },
                { "id": "client-a", "name": "Client A", "connection": "linear-2",
                  "tasks": { "groups": { "project": ["alpha"] } } }
            ]
        })
    }

    #[test]
    fn an_agent_reads_its_own_spaces_connection_not_the_one_showing() {
        // The whole point of a per-session connection: Client A's agent keeps
        // filing into Client A's Linear account while you look at Default.
        use super::connection_from_settings;
        let settings = two_spaces();
        assert_eq!(
            connection_from_settings(&settings, Some("client-a")),
            "linear-2"
        );
        assert_eq!(connection_from_settings(&settings, Some("default")), "linear");
        // No session: the space showing is what a person at the keyboard means.
        assert_eq!(connection_from_settings(&settings, None), "linear");
    }

    #[test]
    fn an_agent_in_a_space_that_was_deleted_falls_back_to_default() {
        use super::connection_from_settings;
        assert_eq!(
            connection_from_settings(&two_spaces(), Some("gone")),
            "linear"
        );
    }

    #[test]
    fn a_space_naming_no_connection_falls_through_to_the_legacy_setting() {
        use super::connection_from_settings;
        let settings = json!({
            "harness": { "task_provider": "azure_devops" },
            "active_space": "default",
            "spaces": [{ "id": "default", "name": "Default" }]
        });
        assert_eq!(connection_from_settings(&settings, None), "azure_devops");
    }

    #[test]
    fn an_agents_list_calls_carry_its_spaces_filters() {
        use super::scope_from_settings;
        let settings = two_spaces();
        assert_eq!(
            scope_from_settings(&settings, Some("client-a")),
            json!({ "groups": { "project": ["alpha"] } })
        );
        // Default filters nothing, so its scope is the unscoped one.
        assert_eq!(scope_from_settings(&settings, Some("default")), json!({}));
        assert_eq!(scope_from_settings(&json!({}), None), json!({}));
    }

    #[test]
    fn a_container_is_found_by_whatever_the_agent_was_told() {
        use super::pick_container;
        let teams = [
            json!({ "id": "t1", "name": "Qblok", "key": "QBL" }),
            json!({ "id": "t2", "name": "Platform", "key": "PLT" }),
        ];
        for asked in ["t1", "QBL", "qbl", "Qblok", "Qblok (QBL)"] {
            assert_eq!(
                pick_container(Some(asked), &teams),
                Ok("t1".to_string()),
                "{asked}"
            );
        }
    }

    #[test]
    fn an_open_choice_comes_back_as_options_not_an_error() {
        use super::pick_container;
        let teams = [
            json!({ "id": "t1", "name": "Qblok", "key": "QBL" }),
            json!({ "id": "t2", "name": "Platform", "key": "PLT" }),
        ];
        for asked in [None, Some("Nope")] {
            let choice = pick_container(asked, &teams).expect_err("must ask");
            assert!(choice["needs_choice"].as_str().is_some(), "{choice}");
            assert_eq!(choice["options"].as_array().map(Vec::len), Some(2));
        }
        // One team is not a choice.
        assert_eq!(pick_container(None, &teams[..1]), Ok("t1".to_string()));
    }

    #[test]
    fn states_are_read_forgivingly_and_checked_before_any_call() {
        use super::parse_state;
        assert_eq!(parse_state("In Progress"), Ok("in_progress"));
        assert_eq!(parse_state("in-review"), Ok("in_review"));
        assert_eq!(parse_state("cancelled"), Ok("canceled"));
        assert!(parse_state("shipped").is_err());
    }

    #[test]
    fn a_filed_task_names_the_session_that_filed_it() {
        let body = super::task_create_body(
            "linear",
            "Split payments",
            &json!({ "kind": "story" }),
            Some("QBL-9"),
            None,
            "session-1",
        );
        assert_eq!(body["project_id"], "session-1");
        assert_eq!(body["parent_external_id"], "QBL-9");
        assert_eq!(body["kind"], "story");
        // And the daemon reads it as the action it names.
        let parsed: okena_core::api::ActionRequest =
            serde_json::from_value(body).expect("a TaskCreate the daemon accepts");
        assert!(matches!(
            parsed,
            okena_core::api::ActionRequest::TaskCreate { project_id: Some(ref p), .. }
                if p == "session-1"
        ));
    }

    #[test]
    fn outside_an_okena_terminal_there_is_no_session_to_write_for() {
        use super::session_terminal;
        assert!(session_terminal(None).is_err());
        assert!(session_terminal(Some("  ".into())).is_err());
        assert_eq!(session_terminal(Some("t1".into())), Ok("t1".to_string()));
    }

    /// Parse a tool's body as the daemon will.
    fn as_action(action: &str, fields: serde_json::Value) -> okena_core::api::ActionRequest {
        serde_json::from_value(super::run_body(action, ("session-1", "term-1"), fields))
            .expect("an action the daemon accepts")
    }

    #[test]
    fn a_plan_crosses_to_the_daemon_as_its_steps() {
        use okena_core::api::ActionRequest;
        let fields = super::plan_fields(&json!({ "steps": [
            { "title": "Build", "proves": "it compiles" },
            { "title": "Run e2e" },
        ]}))
        .expect("fields");
        match as_action("agent_test_plan", fields) {
            ActionRequest::AgentTestPlan {
                project_id,
                terminal_id,
                steps,
            } => {
                assert_eq!(
                    (project_id.as_str(), terminal_id.as_str()),
                    ("session-1", "term-1")
                );
                assert_eq!(steps.len(), 2);
                assert_eq!(steps[0].proves, "it compiles");
                assert_eq!(steps[1].proves, "");
            }
            other => panic!("expected a plan, got {other:?}"),
        }
        assert!(super::plan_fields(&json!({ "steps": [] })).is_err());
        let untitled = super::plan_fields(&json!({ "steps": [{ "proves": "x" }] }));
        assert!(untitled.is_err_and(|e| e.contains("step 1")));
    }

    #[test]
    fn a_step_result_carries_its_evidence_to_the_daemon() {
        use okena_core::api::{ActionRequest, VerificationStepState};
        let fields = super::step_result_fields(&json!({
            "step": 2,
            "outcome": "Failed",
            "reason": "login redirects forever",
            "log_tail": "302 /login",
            "screenshot_path": "/tmp/login.png",
            "url": "",
        }))
        .expect("fields");
        match as_action("agent_test_step_result", fields) {
            ActionRequest::AgentTestStepResult {
                step,
                outcome,
                reason,
                evidence,
                ..
            } => {
                assert_eq!(step, 2);
                assert_eq!(outcome, VerificationStepState::Failed);
                assert_eq!(reason, "login redirects forever");
                assert_eq!(evidence.log_tail.as_deref(), Some("302 /login"));
                assert_eq!(evidence.screenshot_path.as_deref(), Some("/tmp/login.png"));
                assert_eq!(evidence.url, None, "a blank url is no evidence");
            }
            other => panic!("expected a step result, got {other:?}"),
        }
    }

    #[test]
    fn malformed_run_reports_are_refused_before_any_call() {
        use super::{run_finish_fields, step_result_fields, step_start_fields};
        assert!(step_start_fields(&json!({ "step": 0 })).is_err());
        assert!(step_start_fields(&json!({ "step": "1" })).is_err());
        assert!(
            step_result_fields(&json!({ "step": 1, "outcome": "running", "reason": "x" })).is_err()
        );
        assert!(step_result_fields(&json!({ "step": 1, "outcome": "passed" })).is_err());
        assert!(run_finish_fields(&json!({ "verdict": "shipped" })).is_err());
    }

    #[test]
    fn a_start_and_a_finish_parse_as_the_daemon_reads_them() {
        use okena_core::api::{ActionRequest, VerificationVerdict};
        let start = super::step_start_fields(&json!({ "step": 1 })).expect("fields");
        assert!(matches!(
            as_action("agent_test_step_start", start),
            ActionRequest::AgentTestStepStart { step: 1, .. }
        ));
        let finish =
            super::run_finish_fields(&json!({ "verdict": "inconclusive" })).expect("fields");
        assert!(matches!(
            as_action("agent_test_run_finish", finish),
            ActionRequest::AgentTestRunFinish {
                verdict: VerificationVerdict::Inconclusive,
                summary: None,
                ..
            }
        ));
    }

    #[test]
    fn initialize_reports_protocol_and_tools_capability() {
        let r = dispatch("initialize", &json!({})).expect("initialize must succeed");
        assert_eq!(r["protocolVersion"], PROTOCOL_VERSION);
        assert!(r["capabilities"]["tools"].is_object());
        assert_eq!(r["serverInfo"]["name"], "okena");
    }

    #[test]
    fn unknown_method_is_a_protocol_error() {
        let e = dispatch("nope", &json!({})).expect_err("must reject");
        assert_eq!(e["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn tools_list_advertises_every_tool_with_a_schema() {
        let r = dispatch("tools/list", &json!({})).expect("tools/list must succeed");
        let tools = r["tools"].as_array().expect("array");

        // The exact set, not a count: a bare number says nothing about which
        // tool went missing, and adding one should be a deliberate edit here.
        let mut names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "okena_answer_question",
                "okena_comment_task",
                "okena_context_read",
                "okena_context_search",
                "okena_create_subtask",
                "okena_create_task",
                "okena_extension_action",
                "okena_extension_query",
                "okena_extension_tools",
                "okena_get_task",
                "okena_list_containers",
                "okena_list_projects",
                "okena_list_sessions",
                "okena_list_subtasks",
                "okena_loop_session",
                "okena_message_session",
                "okena_move_to_space",
                "okena_notify",
                "okena_read_session",
                "okena_register_asset",
                "okena_report_spec",
                "okena_report_status",
                "okena_set_task_state",
                "okena_start_session",
                "okena_start_work",
                "okena_stop_session",
                "okena_test_env_propose",
                "okena_test_env_report",
                "okena_test_env_start",
                "okena_test_env_status",
                "okena_test_env_stop",
                "okena_test_plan",
                "okena_test_run_finish",
                "okena_test_step_result",
                "okena_test_step_start",
                "okena_update_task",
                "okena_wake_me",
                "okena_whoami",
                "okena_wireframe_register",
                "okena_wireframe_status",
            ]
        );
        for t in tools {
            assert!(t["name"].as_str().is_some_and(|n| n.starts_with("okena_")));
            assert!(
                t["description"].as_str().is_some_and(|d| !d.is_empty()),
                "every tool needs a description — it is how the model chooses"
            );
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn spec_args_send_only_what_was_said() {
        let spec = super::spec_args(&json!({ "change": " add-x ", "phase": "Archived", "group": 2 }))
            .expect("valid");
        assert_eq!(spec, json!({ "change": "add-x", "phase": "done", "group": 2 }));
        // What the daemon receives is a SpecLink.
        let link: okena_core::spec_work::SpecLink = serde_json::from_value(spec).expect("link");
        assert_eq!(link.group, Some(2));
        assert!(super::spec_args(&json!({})).is_err());
        assert!(super::spec_args(&json!({ "phase": "later" })).is_err());
    }

    #[test]
    fn tool_call_without_a_name_is_invalid_params() {
        let e = dispatch("tools/call", &json!({})).expect_err("must reject");
        assert_eq!(e["code"], INVALID_PARAMS);
    }

    #[test]
    fn unknown_tool_is_rejected() {
        let e = dispatch("tools/call", &json!({ "name": "okena_nope" })).expect_err("must reject");
        assert_eq!(e["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn tool_failures_are_tool_errors_not_protocol_errors() {
        // A model never sees a JSON-RPC error, so a failing tool must come back
        // as a normal result carrying isError.
        let r = dispatch("tools/call", &json!({ "name": "okena_report_status" }))
            .expect("tool call itself succeeds");
        assert_eq!(r["isError"], true);
        assert!(
            r["content"][0]["text"]
                .as_str()
                .is_some_and(|t| t.contains("status")),
            "the reason must be readable by the model"
        );
    }

    #[test]
    fn results_render_json_as_text_content() {
        let r = tool_result(&json!({ "a": 1 }));
        let text = r["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("\"a\""));
        assert!(r.get("isError").is_none());
    }

    #[test]
    fn tool_error_marks_itself() {
        let e = tool_error("boom");
        assert_eq!(e["isError"], true);
        assert_eq!(e["content"][0]["text"], "boom");
    }

    #[test]
    fn finds_a_terminal_nested_in_splits_and_tabs() {
        let layout = ApiLayoutNode::Split {
            direction: okena_core::types::SplitDirection::Horizontal,
            sizes: vec![0.5, 0.5],
            children: vec![
                terminal("a"),
                ApiLayoutNode::Tabs {
                    children: vec![terminal("b"), terminal("target")],
                    active_tab: 0,
                },
            ],
        };
        assert!(layout_has_terminal(&layout, "target"));
        assert!(layout_has_terminal(&layout, "a"));
        assert!(!layout_has_terminal(&layout, "missing"));
    }

    #[test]
    fn a_session_tool_goes_to_the_daemon_as_this_terminal() {
        let body = super::orchestrator_body(
            "okena_message_session",
            &json!({ "session": "s1", "text": "rebase on main" }),
            "term-1",
        );
        match serde_json::from_value(body).expect("an action the daemon accepts") {
            okena_core::api::ActionRequest::OrchestratorTool {
                terminal_id,
                tool,
                args,
            } => {
                assert_eq!(terminal_id, "term-1");
                assert_eq!(tool, "okena_message_session");
                assert_eq!(args["text"], "rebase on main");
            }
            other => panic!("wrong action: {other:?}"),
        }
    }

    #[test]
    fn every_advertised_tool_is_dispatchable() {
        // A tool advertised but not handled would fail only at call time, in an
        // agent's session, with a confusing "unknown tool".
        for t in tool_definitions().as_array().expect("array") {
            let name = t["name"].as_str().expect("name");
            let r = dispatch("tools/call", &json!({ "name": name }));
            assert!(
                r.is_ok(),
                "advertised tool {name} was rejected as unknown by dispatch"
            );
        }
    }

    #[test]
    fn only_a_daemon_that_predates_the_field_is_retried_without_it() {
        // What an older daemon's axum body rejection surfaces as.
        let older = "Server returned 422 Unprocessable Entity: Failed to deserialize the JSON \
                     body into the target type: unknown field `branch`, expected one of `url`";
        assert!(super::rejects_field(older, "branch"));
        assert!(!super::rejects_field(older, "project"));
        assert!(!super::rejects_field("project not found: s1", "branch"));
    }

    #[test]
    fn extension_calls_parse_as_the_daemon_action() {
        let query = extension_query_body(&json!({ "query": "get_job", "args": { "id": "job-7" } }), "t1")
            .expect("query");
        let action: okena_core::api::ActionRequest = serde_json::from_value(query).expect("parses");
        assert!(matches!(
            action,
            okena_core::api::ActionRequest::ExtensionAgentCall { ref terminal_id, call: okena_core::extension::ExtAgentCall::Query { ref query, .. } }
                if terminal_id == "t1" && query == "get_job"
        ));

        let body = extension_action_body(
            &json!({ "action": "unblock", "items": ["job-7"], "inputs": { "reason": "stuck", "n": 2 } }),
            "t1",
        )
        .expect("action");
        let action: okena_core::api::ActionRequest = serde_json::from_value(body).expect("parses");
        let okena_core::api::ActionRequest::ExtensionAgentCall {
            call: okena_core::extension::ExtAgentCall::Action { action_id, items, inputs },
            ..
        } = action
        else {
            panic!("an action call")
        };
        assert_eq!(action_id, "unblock");
        assert_eq!(items, vec!["job-7".to_string()]);
        assert!(inputs.contains(&("reason".to_string(), "stuck".to_string())));
        assert!(inputs.contains(&("n".to_string(), "2".to_string())));

        assert!(extension_action_body(&json!({}), "t1").is_err());
    }
}
