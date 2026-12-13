// What the Agents list and the session panel know about agent sessions.
//
// Pure functions over the state snapshot. They mirror the desktop's rules so
// the two clients cannot disagree: `agent_role` and `agent_links::session_repos`
// (okena-state), `agent_order` / `agent_tree` (okena-state), `card_state`
// (okena-views-sidebar) and `agent_resume::resumable` (okena-app-core). What an
// agent is doing is decided by the daemon (`agent_activity`); nothing here
// second-guesses it.

import type {
  AgentActivity,
  AgentLifecycle,
  AgentStatus,
  ApiLayoutNode,
  ApiProject,
  ShellType,
  StateResponse,
  TaskRef,
} from "../api/types";
import { collectTerminalIds } from "./layout";
import { activeSpaceId, inSpace } from "./sidebar";

// ── What a session is ───────────────────────────────────────────────────────

export type AgentRole = "implement" | "task" | "spec" | "knowledge" | "scan" | "custom";

export const ROLE_BADGE: Record<AgentRole, string> = {
  implement: "build",
  task: "task",
  spec: "spec",
  knowledge: "docs",
  scan: "scan",
  custom: "agent",
};

/**
 * What an agent session was started to do, or `null` for a plain project.
 * Order matters: the narrower markers are checked first.
 */
export function agentRole(p: ApiProject): AgentRole | null {
  switch (p.agent_purpose?.kind) {
    case "spec_draft":
    case "spec_edit":
      return "spec";
    case "knowledge_draft":
    case "knowledge_edit":
    case "freeform_draft":
    case "freeform_edit":
      return "knowledge";
  }
  if (p.spec_change != null) return "spec";
  if (p.knowledge_root != null) return "knowledge";
  if (p.project_scan != null) return "scan";
  if (p.task_draft != null) return "task";
  if (p.custom_session != null) return p.task_ref ? "task" : "custom";
  return p.task_ref && !p.worktree_info ? "implement" : null;
}

export function isAgentSession(p: ApiProject): boolean {
  return agentRole(p) !== null;
}

export function isOrchestrator(p: ApiProject): boolean {
  return p.agent_purpose?.kind === "orchestrator";
}

export function isClosed(p: ApiProject): boolean {
  return p.closed_at != null;
}

/** Every task a session was started for: its own, then the others it covers. */
export function linkedTasks(p: ApiProject): TaskRef[] {
  return [...(p.task_ref ? [p.task_ref] : []), ...(p.also_tasks ?? [])];
}

/** The title a session's card shows: the ticket's when the session is named by its key. */
export function sessionTitle(p: ApiProject): string {
  if (p.task_ref && p.name === p.task_ref.display_key && p.task_ref.title) return p.task_ref.title;
  return p.name;
}

/** What the session is about, when its title does not already say it. */
export function sessionGoal(p: ApiProject): string | null {
  const goal = p.custom_session ?? p.task_draft ?? null;
  if (!goal || goal.trim() === "" || goal.trim() === p.name.trim()) return null;
  return goal;
}

// ── What its agent is doing ─────────────────────────────────────────────────

export const ACTIVITY_LABEL: Record<AgentActivity, string> = {
  working: "working",
  waiting: "waiting",
  needs_input: "needs input",
  ready_for_review: "ready for review",
  blocked: "blocked",
  done: "done",
  stopped: "stopped",
  unknown: "needs attention",
};

export function wantsAttention(activity: AgentActivity): boolean {
  return (
    activity === "needs_input" ||
    activity === "ready_for_review" ||
    activity === "blocked" ||
    activity === "unknown"
  );
}

/** The daemon's terminal registry as a set, or `null` from a daemon that does not send it. */
export function liveTerminals(workspace: StateResponse | null): Set<string> | null {
  return workspace?.live_terminal_ids ? new Set(workspace.live_terminal_ids) : null;
}

/**
 * A session's state: stopped when nothing runs in it, otherwise what the
 * daemon says. A running agent the daemon has not described shows as working.
 */
export function sessionActivity(p: ApiProject, live: Set<string> | null): AgentActivity {
  const running = collectTerminalIds(p.layout).filter((id) => !live || live.has(id));
  if (running.length === 0) return "stopped";
  for (const id of running) {
    const activity = p.agent_activity?.[id];
    if (activity) return normalizeActivity(activity);
  }
  return "working";
}

const KNOWN_ACTIVITIES = new Set<string>(Object.keys(ACTIVITY_LABEL));

/** A value from a newer daemon reads as `unknown`, like serde's `other`. */
function normalizeActivity(activity: string): AgentActivity {
  return KNOWN_ACTIVITIES.has(activity) ? (activity as AgentActivity) : "unknown";
}

/** The session's agent pane: where its agent runs, or would once started. */
export function agentPane(
  layout: ApiLayoutNode | null,
): Extract<ApiLayoutNode, { type: "terminal" }> | null {
  if (!layout) return null;
  if (layout.type === "terminal") return layout.agent ? layout : null;
  for (const child of layout.children) {
    const found = agentPane(child);
    if (found) return found;
  }
  return null;
}

/** The lowercase command name of `path`, without directory or `.exe`. */
export function commandName(path: string): string {
  const base = (path.split(/[/\\]/).pop() ?? path).toLowerCase();
  return base.endsWith(".exe") ? base.slice(0, -4) : base;
}

/** The agent command a session launches ("claude"), or `null` for a plain shell. */
export function agentCommand(p: ApiProject): string | null {
  const shell = p.default_shell;
  return shell?.type === "Custom" ? commandName(shell.path) : null;
}

function sessionIdOf(args: readonly string[]): string | null {
  const at = args.indexOf("--session-id");
  return at >= 0 && at + 1 < args.length ? args[at + 1] : null;
}

/** The OpenCode session a launch named (`--session ses_…`), like the daemon's `opencode::session_in`. */
function openCodeSessionOf(args: readonly string[]): string | null {
  for (let i = 0; i + 1 < args.length; i++) {
    if ((args[i] === "--session" || args[i] === "-s") && /^ses_[A-Za-z0-9]{1,64}$/.test(args[i + 1])) {
      return args[i + 1];
    }
  }
  return null;
}

/**
 * Whether a session's conversation can be resumed. A conversation okena named
 * at launch always can; one resumed as "the latest in this directory" only
 * when no other session shares the directory.
 */
export function resumable(p: ApiProject, projects: readonly ApiProject[]): boolean {
  const shell: ShellType | null | undefined = p.default_shell;
  if (shell?.type !== "Custom") return false;
  const program = commandName(shell.path);
  if (program !== "claude" && program !== "copilot" && program !== "opencode") return false;
  if (program === "claude" && sessionIdOf(shell.args ?? []) !== null) return true;
  if (program === "opencode" && openCodeSessionOf(shell.args ?? []) !== null) return true;
  const path = trimSlash(p.path);
  return !projects.some(
    (other) => other.id !== p.id && isAgentSession(other) && trimSlash(other.path) === path,
  );
}

function trimSlash(path: string): string {
  return path.replace(/\/+$/, "");
}

// ── Where it works ──────────────────────────────────────────────────────────

function isRepo(p: ApiProject): boolean {
  return !p.worktree_info && agentRole(p) === null;
}

/** The worktrees working on any of a session's tasks. */
export function sessionWorktrees(session: ApiProject, projects: readonly ApiProject[]): ApiProject[] {
  const tasks = new Set(linkedTasks(session).map((t) => t.id.external_id));
  if (tasks.size === 0) return [];
  return projects.filter(
    (p) =>
      p.id !== session.id &&
      p.worktree_info != null &&
      linkedTasks(p).some((t) => tasks.has(t.id.external_id)),
  );
}

/**
 * The repos a session works in, the one it is most about first: the repos of
 * the worktrees on its tasks, then the repos it was given, and failing both
 * the repo whose checkout it runs in.
 */
export function sessionRepos(session: ApiProject, projects: readonly ApiProject[]): ApiProject[] {
  const byId = new Map(projects.map((p) => [p.id, p]));
  const repos: ApiProject[] = [];
  const add = (id: string | undefined) => {
    const repo = id ? byId.get(id) : undefined;
    if (repo && isRepo(repo) && !repos.includes(repo)) repos.push(repo);
  };
  for (const worktree of sessionWorktrees(session, projects)) {
    add(worktree.worktree_info?.parent_project_id);
  }
  for (const id of session.repo_ids ?? []) add(id);
  if (repos.length === 0) {
    const path = trimSlash(session.path);
    const home = projects.find(
      (p) =>
        p.id !== session.id &&
        trimSlash(p.path) === path &&
        (p.worktree_info != null || isRepo(p)),
    );
    add(home?.worktree_info ? home.worktree_info.parent_project_id : home?.id);
  }
  return repos;
}

// ── The Agents list ─────────────────────────────────────────────────────────

export type AgentSort = "activity" | "name";

export interface AgentRow {
  project: ApiProject;
  role: AgentRole;
  activity: AgentActivity;
  orchestrator: boolean;
  /** Its group is in the pinned tier. Sub-agents share their parent's. */
  pinned: boolean;
  repos: ApiProject[];
  /** The sessions it started, or that work on its ticket's children. */
  children: AgentRow[];
}

export interface AgentBucket {
  /** The repo heading; `null` for sessions tied to no repo. */
  repo: ApiProject | null;
  name: string;
  /** Top-level agents: the orchestrator, then pinned, then the sort. */
  rows: AgentRow[];
  /** Whether any agent in it, sub-agents included, wants you. */
  attention: boolean;
}

/** A pane that reports an agent status and belongs to no agent session. */
export interface LooseAgentPane {
  project: ApiProject;
  terminalId: string;
  name: string;
  status: AgentStatus;
}

export interface AgentsModel {
  /** Orchestrators tied to no repo: above every heading. */
  top: AgentRow[];
  /** No orchestrator session is open: offer to start one. */
  orchestratorMissing: boolean;
  buckets: AgentBucket[];
  /** Closed sessions, most recently closed first. */
  closed: ApiProject[];
  loosePanes: LooseAgentPane[];
  /** Every live row that wants attention, sub-agents included, in list order. */
  attention: AgentRow[];
}

const LIFECYCLE_PRIORITY: Record<AgentLifecycle, number> = {
  blocked: 4,
  error: 3,
  done: 2,
  working: 1,
  idle: 0,
  unknown: 0,
};

function flatten(rows: readonly AgentRow[]): AgentRow[] {
  return rows.flatMap((row) => [row, ...flatten(row.children)]);
}

export function rowWantsAttention(row: AgentRow): boolean {
  return flatten([row]).some((r) => wantsAttention(r.activity));
}

/** "2 sub-agents · 1 need you" */
export function subtreeSummary(row: AgentRow): string {
  const all = flatten(row.children);
  const waiting = all.filter((r) => wantsAttention(r.activity)).length;
  const noun = all.length === 1 ? "sub-agent" : "sub-agents";
  return waiting === 0 ? `${all.length} ${noun}` : `${all.length} ${noun} · ${waiting} need you`;
}

export function buildAgentsModel(workspace: StateResponse | null, sort: AgentSort = "activity"): AgentsModel {
  const empty: AgentsModel = {
    top: [],
    orchestratorMissing: false,
    buckets: [],
    closed: [],
    loosePanes: [],
    attention: [],
  };
  if (!workspace) return empty;

  const space = activeSpaceId(workspace);
  const all = workspace.projects;
  const inActive = all.filter((p) => inSpace(space, p.space_id));
  const live = liveTerminals(workspace);

  const sessions = inActive.filter(isAgentSession);
  const open = sessions.filter((p) => !isClosed(p));
  const closed = sessions
    .filter(isClosed)
    .sort((a, b) => (b.closed_at ?? 0) - (a.closed_at ?? 0) || a.name.localeCompare(b.name));

  // Sort first, nest after, so the chosen order survives inside each level.
  const sorted = [...open].sort(
    sort === "name"
      ? (a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase())
      : (a, b) => (b.last_activity_at ?? -1) - (a.last_activity_at ?? -1) || a.name.localeCompare(b.name),
  );

  const rowById = new Map<string, AgentRow>();
  for (const project of sorted) {
    rowById.set(project.id, {
      project,
      role: agentRole(project)!,
      activity: sessionActivity(project, live),
      orchestrator: isOrchestrator(project),
      pinned: false,
      repos: sessionRepos(project, all),
      children: [],
    });
  }

  // Who started whom, then the tickets' own hierarchy.
  const sessionForTask = new Map<string, string>();
  for (const p of sorted) {
    const task = p.task_ref?.id.external_id;
    if (task && !sessionForTask.has(task)) sessionForTask.set(task, p.id);
  }
  const parentOf = new Map<string, string>();
  for (const p of sorted) {
    const starter = p.started_by && rowById.has(p.started_by) ? p.started_by : undefined;
    const byTask = p.task_ref?.parent_id ? sessionForTask.get(p.task_ref.parent_id) : undefined;
    const parent = starter ?? byTask;
    if (parent && parent !== p.id) parentOf.set(p.id, parent);
  }
  // A cycle has no top: break it by treating a session as top-level once its
  // chain of parents comes back to it.
  const isTop = (id: string): boolean => {
    const seen = new Set<string>([id]);
    for (let at = parentOf.get(id); at; at = parentOf.get(at)) {
      if (seen.has(at)) return true;
      seen.add(at);
    }
    return !parentOf.has(id);
  };
  const tops: AgentRow[] = [];
  const placed = new Set<string>();
  for (const p of sorted) {
    if (isTop(p.id)) {
      tops.push(rowById.get(p.id)!);
      placed.add(p.id);
    }
  }
  for (const p of sorted) {
    if (placed.has(p.id)) continue;
    rowById.get(parentOf.get(p.id)!)!.children.push(rowById.get(p.id)!);
  }

  // Pinned groups first, in the order they were arranged (`project_order`).
  const order = workspace.project_order ?? [];
  const rank = (id: string) => {
    const at = order.indexOf(id);
    return at < 0 ? Number.MAX_SAFE_INTEGER : at;
  };
  const pinnedTops = tops.filter((row) => row.project.pinned).sort((a, b) => rank(a.project.id) - rank(b.project.id));
  for (const row of flatten(pinnedTops)) row.pinned = true;
  const ordered = [...pinnedTops, ...tops.filter((row) => !row.project.pinned)];

  const top: AgentRow[] = [];
  const buckets: AgentBucket[] = [];
  for (const row of ordered) {
    const repo = row.repos[0] ?? null;
    if (row.orchestrator && !repo) {
      top.push(row);
      continue;
    }
    let bucket = buckets.find((b) => (b.repo?.id ?? null) === (repo?.id ?? null));
    if (!bucket) {
      bucket = { repo, name: repo?.name ?? "No project", rows: [], attention: false };
      buckets.push(bucket);
    }
    bucket.attention ||= rowWantsAttention(row);
    bucket.rows.push(row);
  }
  for (const bucket of buckets) {
    // Its orchestrator leads the section; the sort is stable for the rest.
    bucket.rows.sort((a, b) => Number(b.orchestrator) - Number(a.orchestrator));
  }
  // Projects by name, sessions tied to no repo last.
  buckets.sort((a, b) => {
    if (!a.repo !== !b.repo) return a.repo ? -1 : 1;
    return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
  });

  const listed = [...top, ...buckets.flatMap((b) => b.rows)];
  return {
    top,
    orchestratorMissing: (workspace.orchestrator_enabled ?? true) && !open.some(isOrchestrator),
    buckets,
    closed,
    loosePanes: looseAgentPanes(inActive),
    attention: flatten(listed).filter((row) => wantsAttention(row.activity)),
  };
}

/**
 * Panes that report a status and belong to no agent session, sorted by
 * attention, then project, then terminal. The title is not a sort key, so rows
 * do not swap places while agents retitle their panes.
 */
function looseAgentPanes(projects: readonly ApiProject[]): LooseAgentPane[] {
  const panes: LooseAgentPane[] = [];
  for (const project of projects) {
    if (isAgentSession(project)) continue;
    for (const [terminalId, status] of Object.entries(project.terminal_agent_status ?? {})) {
      panes.push({
        project,
        terminalId,
        name: project.terminal_names[terminalId] ?? "Terminal",
        status,
      });
    }
  }
  return panes.sort(
    (a, b) =>
      (LIFECYCLE_PRIORITY[b.status.lifecycle] ?? 0) - (LIFECYCLE_PRIORITY[a.status.lifecycle] ?? 0) ||
      a.project.name.localeCompare(b.project.name) ||
      a.terminalId.localeCompare(b.terminalId),
  );
}

/** The sessions a session started, or that work on its ticket's children: direct ones only. */
export function subAgents(session: ApiProject, projects: readonly ApiProject[]): ApiProject[] {
  const task = session.task_ref?.id.external_id;
  return projects.filter(
    (p) =>
      p.id !== session.id &&
      isAgentSession(p) &&
      (p.started_by === session.id || (task != null && p.task_ref?.parent_id === task && !p.started_by)),
  );
}

/** The session that started this one, or works on its ticket's parent. */
export function parentAgent(session: ApiProject, projects: readonly ApiProject[]): ApiProject | null {
  if (session.started_by) {
    const starter = projects.find((p) => p.id === session.started_by && isAgentSession(p));
    if (starter) return starter;
  }
  const parentTask = session.task_ref?.parent_id;
  if (!parentTask) return null;
  return (
    projects.find(
      (p) => p.id !== session.id && isAgentSession(p) && p.task_ref?.id.external_id === parentTask,
    ) ?? null
  );
}
