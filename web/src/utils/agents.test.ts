import { describe, expect, test } from "bun:test";
import type { ApiProject, StateResponse } from "../api/types";
import {
  agentRole,
  buildAgentsModel,
  resumable,
  sessionActivity,
  sessionRepos,
  subtreeSummary,
} from "./agents";
import { formatCost, formatTokens, safeHref } from "./format";
import { deriveSessionAssets } from "./sessionAssets";

function project(id: string, extra: Partial<ApiProject> = {}): ApiProject {
  return { id, name: id, path: `/p/${id}`, show_in_overview: true, layout: null, terminal_names: {}, ...extra };
}

function task(external: string, parent?: string) {
  return {
    id: { provider: "linear", external_id: external },
    display_key: external.toUpperCase(),
    title: `title of ${external}`,
    url: `https://linear.app/x/issue/${external}`,
    parent_id: parent,
  };
}

function pane(terminalId: string | null, agent = true) {
  return { type: "terminal" as const, terminal_id: terminalId, minimized: false, detached: false, agent };
}

function workspace(projects: ApiProject[], extra: Partial<StateResponse> = {}): StateResponse {
  return { state_version: 1, projects, focused_project_id: null, fullscreen_terminal: null, ...extra };
}

describe("agentRole", () => {
  test("a plain project and a task's worktree are not sessions", () => {
    expect(agentRole(project("repo"))).toBeNull();
    expect(
      agentRole(project("wt", { task_ref: task("a"), worktree_info: { parent_project_id: "repo" } })),
    ).toBeNull();
  });

  test("the narrower markers win", () => {
    expect(agentRole(project("s", { task_ref: task("a") }))).toBe("implement");
    expect(agentRole(project("s", { custom_session: "do it" }))).toBe("custom");
    expect(agentRole(project("s", { custom_session: "break down", task_ref: task("a") }))).toBe("task");
    expect(agentRole(project("s", { custom_session: "x", agent_purpose: { kind: "spec_edit", root: "r", path: "p" } }))).toBe("spec");
    expect(agentRole(project("s", { knowledge_root: "k" }))).toBe("knowledge");
  });
});

describe("sessionActivity", () => {
  const session = project("s", {
    custom_session: "g",
    layout: pane("t1"),
    agent_activity: { t1: "needs_input" },
  });

  test("nothing running is stopped, whatever the daemon last said", () => {
    expect(sessionActivity(session, new Set())).toBe("stopped");
    expect(sessionActivity(project("s", { layout: pane(null) }), null)).toBe("stopped");
  });

  test("a running agent shows what the daemon says, and working when it says nothing", () => {
    expect(sessionActivity(session, new Set(["t1"]))).toBe("needs_input");
    expect(sessionActivity({ ...session, agent_activity: {} }, new Set(["t1"]))).toBe("working");
  });

  test("a state from a newer daemon reads as unknown", () => {
    const newer = { ...session, agent_activity: { t1: "pondering" as never } };
    expect(sessionActivity(newer, null)).toBe("unknown");
  });
});

describe("resumable", () => {
  const claude = (args: string[]) => ({ type: "Custom" as const, path: "/usr/bin/claude", args });

  test("a conversation okena named is always resumable", () => {
    const a = project("a", { custom_session: "g", path: "/shared", default_shell: claude(["--session-id", "u"]) });
    const b = project("b", { custom_session: "g", path: "/shared" });
    expect(resumable(a, [a, b])).toBe(true);
  });

  test("an unnamed one only when the directory is its own", () => {
    const a = project("a", { custom_session: "g", path: "/shared/", default_shell: claude([]) });
    const b = project("b", { custom_session: "g", path: "/shared" });
    expect(resumable(a, [a])).toBe(true);
    expect(resumable(a, [a, b])).toBe(false);
  });

  test("an OpenCode session okena named is always resumable", () => {
    const opencode = (args: string[]) => ({ type: "Custom" as const, path: "/opt/homebrew/bin/opencode", args });
    const a = project("a", {
      custom_session: "g",
      path: "/shared",
      default_shell: opencode(["--session", "ses_d907ed477ffelCJALFVYoYh743", "--standalone"]),
    });
    const b = project("b", { custom_session: "g", path: "/shared" });
    expect(resumable(a, [a, b])).toBe(true);
    const unnamed = project("c", { custom_session: "g", path: "/shared", default_shell: opencode([]) });
    expect(resumable(unnamed, [unnamed, b])).toBe(false);
  });

  test("a plain shell or an agent okena cannot resume is not", () => {
    expect(resumable(project("a", { custom_session: "g" }), [])).toBe(false);
    const codex = project("a", { custom_session: "g", default_shell: { type: "Custom", path: "codex" } });
    expect(resumable(codex, [codex])).toBe(false);
  });
});

describe("sessionRepos", () => {
  const repo = project("repo");
  const other = project("other");

  test("the repos of the worktrees on its tasks come first, then the ones it was given", () => {
    const worktree = project("wt", { task_ref: task("a"), worktree_info: { parent_project_id: "repo" } });
    const session = project("s", { task_ref: task("a"), repo_ids: ["other", "repo"] });
    expect(sessionRepos(session, [repo, other, worktree, session]).map((p) => p.id)).toEqual(["repo", "other"]);
  });

  test("failing both, the checkout it runs in", () => {
    const session = project("s", { custom_session: "g", path: "/p/repo/" });
    expect(sessionRepos(session, [repo, session]).map((p) => p.id)).toEqual(["repo"]);
    const elsewhere = project("s", { custom_session: "g", path: "/nowhere" });
    expect(sessionRepos(elsewhere, [repo, elsewhere])).toEqual([]);
  });
});

describe("buildAgentsModel", () => {
  test("sessions sit under their project, sub-agents under who started them", () => {
    const repo = project("repo");
    const parent = project("parent", { custom_session: "g", repo_ids: ["repo"], last_activity_at: 5, layout: pane("t1") });
    const child = project("child", {
      custom_session: "g",
      started_by: "parent",
      last_activity_at: 9,
      layout: pane("t2"),
      agent_activity: { t2: "blocked" },
    });
    const loose = project("loose", { custom_session: "g", path: "/nowhere", last_activity_at: 7 });
    const model = buildAgentsModel(workspace([repo, parent, child, loose], { live_terminal_ids: ["t1", "t2"] }));

    expect(model.buckets.map((b) => b.name)).toEqual(["repo", "No project"]);
    expect(model.buckets[0].rows.map((r) => r.project.id)).toEqual(["parent"]);
    expect(model.buckets[0].rows[0].children.map((r) => r.project.id)).toEqual(["child"]);
    expect(model.buckets[0].attention).toBe(true);
    expect(subtreeSummary(model.buckets[0].rows[0])).toBe("1 sub-agent · 1 need you");
    expect(model.attention.map((r) => r.project.id)).toEqual(["child"]);
    expect(model.orchestratorMissing).toBe(true);
  });

  test("a child of the ticket's parent nests under that ticket's session", () => {
    const epic = project("epic", { task_ref: task("e") });
    const story = project("story", { task_ref: task("s", "e") });
    const model = buildAgentsModel(workspace([story, epic]));
    expect(model.buckets[0].rows.map((r) => r.project.id)).toEqual(["epic"]);
    expect(model.buckets[0].rows[0].children.map((r) => r.project.id)).toEqual(["story"]);
  });

  test("two sessions that name each other as starter are both still listed", () => {
    const a = project("a", { custom_session: "g", started_by: "b" });
    const b = project("b", { custom_session: "g", started_by: "a" });
    const listed = buildAgentsModel(workspace([a, b])).buckets.flatMap((bucket) => bucket.rows);
    expect(listed.map((r) => r.project.id).sort()).toEqual(["a", "b"]);
  });

  test("pinned groups come first in the arranged order, then the most recently active", () => {
    const sessions = [
      project("old", { custom_session: "g", last_activity_at: 1 }),
      project("new", { custom_session: "g", last_activity_at: 9 }),
      project("pin2", { custom_session: "g", pinned: true, last_activity_at: 8 }),
      project("pin1", { custom_session: "g", pinned: true, last_activity_at: 2 }),
    ];
    const model = buildAgentsModel(workspace(sessions, { project_order: ["pin1", "pin2"] }));
    expect(model.buckets[0].rows.map((r) => r.project.id)).toEqual(["pin1", "pin2", "new", "old"]);
    const byName = buildAgentsModel(workspace(sessions, { project_order: ["pin1", "pin2"] }), "name");
    expect(byName.buckets[0].rows.map((r) => r.project.id)).toEqual(["pin1", "pin2", "new", "old"]);
  });

  test("closed sessions are history, newest first, and other spaces are not listed", () => {
    const sessions = [
      project("c1", { custom_session: "g", closed_at: 10 }),
      project("c2", { custom_session: "g", closed_at: 20 }),
      project("away", { custom_session: "g", space_id: "work" }),
      project("here", { custom_session: "g" }),
    ];
    const model = buildAgentsModel(workspace(sessions, { active_space: "default" }));
    expect(model.closed.map((p) => p.id)).toEqual(["c2", "c1"]);
    expect(model.buckets.flatMap((b) => b.rows).map((r) => r.project.id)).toEqual(["here"]);
  });

  test("an orchestrator tied to no repo goes on top; one in a repo leads its section", () => {
    const repo = project("repo");
    const free = project("free", { custom_session: "o", path: "/x", agent_purpose: { kind: "orchestrator" } });
    const top = buildAgentsModel(workspace([repo, free]));
    expect(top.top.map((r) => r.project.id)).toEqual(["free"]);
    expect(top.orchestratorMissing).toBe(false);

    const homed = project("homed", { custom_session: "o", path: "/p/repo", agent_purpose: { kind: "orchestrator" } });
    const recent = project("recent", { custom_session: "g", repo_ids: ["repo"], last_activity_at: 99 });
    const led = buildAgentsModel(workspace([repo, recent, homed]));
    expect(led.buckets[0].rows.map((r) => r.project.id)).toEqual(["homed", "recent"]);
  });

  test("orchestrator placeholder is hidden when orchestrator_enabled is false", () => {
    const repo = project("repo");
    const disabled = buildAgentsModel(workspace([repo], { orchestrator_enabled: false }));
    expect(disabled.orchestratorMissing).toBe(false);
    const enabled = buildAgentsModel(workspace([repo], { orchestrator_enabled: true }));
    expect(enabled.orchestratorMissing).toBe(true);
  });

  test("panes reporting a status outside sessions are listed by attention", () => {
    const repo = project("repo", {
      terminal_names: { t1: "claude" },
      terminal_agent_status: { t1: { lifecycle: "working" }, t2: { lifecycle: "blocked", custom: "needs you" } },
    });
    const session = project("s", { custom_session: "g", terminal_agent_status: { t3: { lifecycle: "blocked" } } });
    const model = buildAgentsModel(workspace([repo, session]));
    expect(model.loosePanes.map((p) => p.terminalId)).toEqual(["t2", "t1"]);
    expect(model.loosePanes[1].name).toBe("claude");
  });
});

describe("deriveSessionAssets", () => {
  const worktree = project("wt", {
    worktree_info: { parent_project_id: "repo", branch_name: "feat/x" },
    git_status: {
      branch: "feat/x",
      lines_added: 2,
      lines_removed: 0,
      pr_info: { url: "https://github.com/o/r/pull/7", state: "Open", number: 7 },
    },
  });

  test("a worktree's PR is one card, titled by the agent when it registered it", () => {
    const session = project("s", {
      task_ref: task("a"),
      agent: {
        assets: [{ kind: "pull_request", title: "Add x", url: "https://github.com/o/r/pull/7/" }],
        tracked_prs: [
          { project: "repo", repo_path: "/r", branch: "feat/x", number: 7, url: "https://github.com/o/r/pull/7", state: "Open" },
        ],
        pushed_branches: [{ project: "repo", repo_path: "/r", branch: "feat/x" }],
      },
    });
    const assets = deriveSessionAssets(session, [{ project: "repo", worktree }]);
    expect(assets).toHaveLength(1);
    expect(assets[0]).toMatchObject({ title: "Add x", registered: true, uncommitted: { added: 2, removed: 0 } });
  });

  test("a removed worktree's PR stays, only the newest per branch, and a bare pushed branch is its own card", () => {
    const session = project("s", {
      custom_session: "g",
      agent: {
        tracked_prs: [
          { project: "repo", repo_path: "/r", branch: "b", number: 1, url: "https://h/1", state: "Closed" },
          { project: "repo", repo_path: "/r", branch: "b", number: 2, url: "https://h/2", state: "Merged" },
        ],
        pushed_branches: [
          { project: "repo", repo_path: "/r", branch: "b" },
          { project: "repo", repo_path: "/r", branch: "wip" },
        ],
        assets: [{ kind: "document", title: "Notes", url: "https://docs/notes" }],
      },
    });
    const assets = deriveSessionAssets(session, []);
    expect(assets.map((a) => [a.kind, a.title])).toEqual([
      ["pull_request", "b"],
      ["branch", "wip"],
      ["document", "Notes"],
    ]);
    expect(assets[0].pr?.number).toBe(2);
  });
});

describe("format", () => {
  test("tokens", () => {
    expect(formatTokens(999)).toBe("999");
    expect(formatTokens(1500)).toBe("1.5k");
    expect(formatTokens(250_000)).toBe("250k");
    expect(formatTokens(30_895_535)).toBe("30.9M");
  });

  test("cost", () => {
    expect(formatCost(0.004)).toBe("<$0.01");
    expect(formatCost(8.4219)).toBe("$8.42");
  });

  test("only web links are followed", () => {
    expect(safeHref("https://x.dev/a")).toBe("https://x.dev/a");
    expect(safeHref("javascript:alert(1)")).toBeUndefined();
    expect(safeHref(undefined)).toBeUndefined();
  });
});
