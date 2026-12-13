import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useAction } from "../../hooks/useAction";
import { useCoarsePointer } from "../../hooks/useCoarsePointer";
import { useApp } from "../../state/store";
import { isAgentSession } from "../../utils/agents";
import { activeSpaceId, inSpace } from "../../utils/sidebar";
import { PRIMARY_BUTTON_CLASS, SECONDARY_BUTTON_CLASS, TEXT_INPUT_CLASS } from "../claudeStyles";
import { SECTION_LABEL_CLASS } from "./agentStyles";

/** `value` is what `agent_command` is sent as; `undefined` leaves the choice to the daemon's settings. */
const AGENTS: { key: string; label: string; value: string | undefined; accent: string }[] = [
  { key: "default", label: "Default", value: undefined, accent: "var(--ok-text-secondary)" },
  { key: "claude", label: "Claude", value: "claude", accent: "#D97757" },
  { key: "codex", label: "Codex", value: "codex", accent: "#10A37F" },
  { key: "copilot", label: "Copilot", value: "copilot", accent: "#8B7CF6" },
  { key: "opencode", label: "OpenCode", value: "opencode", accent: "#4F8EF7" },
  { key: "shell", label: "Plain shell", value: "", accent: "var(--ok-text-muted)" },
];

/** Start a free-form agent session: a goal, the projects it works in, and which agent runs it. */
export function NewAgentDialogHost() {
  const { state } = useApp();
  return state.newAgentDialogOpen ? <NewAgentDialog /> : null;
}

function NewAgentDialog() {
  const { state, dispatch } = useApp();
  const run = useAction();
  const coarse = useCoarsePointer();
  const [goal, setGoal] = useState("");
  const [name, setName] = useState("");
  const [agent, setAgent] = useState("default");
  const [model, setModel] = useState("");
  const [projectIds, setProjectIds] = useState<string[]>([]);
  const [starting, setStarting] = useState(false);
  const goalRef = useRef<HTMLTextAreaElement>(null);

  const close = () => dispatch({ type: "set_new_agent_dialog", open: false });

  // Repos of the active space: a session works in repos, not in worktrees or other sessions.
  const repos = useMemo(() => {
    const space = activeSpaceId(state.workspace);
    return (state.workspace?.projects ?? [])
      .filter((p) => inSpace(space, p.space_id) && !p.worktree_info && !isAgentSession(p))
      .sort((a, b) => a.name.localeCompare(b.name));
  }, [state.workspace]);

  useEffect(() => {
    if (!coarse) goalRef.current?.focus();
  }, [coarse]);

  const toggleProject = (id: string) =>
    setProjectIds((prev) => (prev.includes(id) ? prev.filter((other) => other !== id) : [...prev, id]));

  const chosen = AGENTS.find((option) => option.key === agent) ?? AGENTS[0];
  const canStart = goal.trim() !== "" && !starting;

  const start = async () => {
    if (!canStart) return;
    setStarting(true);
    const reply = (await run(
      {
        action: "agent_start_session",
        goal: goal.trim(),
        name: name.trim(),
        project_ids: projectIds,
        ...(chosen.value !== undefined ? { agent_command: chosen.value } : {}),
        ...(model.trim() && chosen.value !== "" ? { model: model.trim() } : {}),
      },
      "Starting the agent session",
    )) as { project_id?: string } | undefined;
    setStarting(false);
    if (reply === undefined) return;
    close();
    if (reply.project_id) {
      dispatch({ type: "set_sidebar_tab", tab: "agents" });
      dispatch({ type: "open_session", projectId: reply.project_id });
      dispatch({ type: "set_sidebar_open", open: false });
    }
  };

  return createPortal(
    <div
      className="fixed inset-0 z-[60] flex items-start justify-center bg-black/55 md:items-center md:p-6"
      onMouseDown={close}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="New agent session"
        className="flex max-h-full w-full flex-col bg-[var(--ok-panel)] text-[var(--ok-text)] md:max-w-[560px] md:rounded-[var(--ok-radius)] md:border md:border-[var(--ok-border)] md:shadow-2xl"
        onMouseDown={(event) => event.stopPropagation()}
        onKeyDown={(event) => {
          if (event.key === "Escape" && !event.nativeEvent.isComposing) {
            event.stopPropagation();
            close();
          }
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void start();
          }
        }}
      >
        <header className="flex flex-shrink-0 items-center border-b border-[var(--ok-border)] bg-[var(--ok-header)] px-3 py-2">
          <h2 className="flex-1 text-[13px] font-bold">New agent session</h2>
          <button className="icon-button h-8 w-8" aria-label="Close" onClick={close}>
            &#x2715;
          </button>
        </header>

        <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-3">
          <label className="flex flex-col gap-1">
            <span className={SECTION_LABEL_CLASS}>Goal</span>
            <textarea
              ref={goalRef}
              className={`${TEXT_INPUT_CLASS} min-h-[96px] resize-y`}
              value={goal}
              placeholder="What should the agent do?"
              onChange={(event) => setGoal(event.target.value)}
            />
          </label>

          <label className="flex flex-col gap-1">
            <span className={SECTION_LABEL_CLASS}>Name (optional)</span>
            <input
              className={TEXT_INPUT_CLASS}
              value={name}
              placeholder="Named after the goal when empty"
              onChange={(event) => setName(event.target.value)}
            />
          </label>

          <div className="flex flex-col gap-1">
            <span className={SECTION_LABEL_CLASS}>Projects</span>
            {repos.length === 0 ? (
              <span className="text-[11px] text-[var(--ok-text-muted)]">No projects in this space.</span>
            ) : (
              <div className="flex flex-wrap gap-1.5">
                {repos.map((repo) => {
                  const on = projectIds.includes(repo.id);
                  return (
                    <button
                      key={repo.id}
                      type="button"
                      aria-pressed={on}
                      title={repo.path}
                      className={`rounded-[3px] border px-2 py-1 text-[11px] pointer-coarse:min-h-8 ${
                        on
                          ? "border-[var(--ok-blue)] bg-[var(--ok-selection)] text-white"
                          : "border-[var(--ok-border)] text-[var(--ok-text-secondary)] hover:bg-[var(--ok-hover)]"
                      }`}
                      onClick={() => toggleProject(repo.id)}
                    >
                      {repo.name}
                    </button>
                  );
                })}
              </div>
            )}
            <span className="text-[10px] text-[var(--ok-text-muted)]">
              The repositories it works in, the one it is most about first. None: it runs in the agent root.
            </span>
          </div>

          <div className="flex flex-col gap-1">
            <span className={SECTION_LABEL_CLASS}>Agent</span>
            <div className="flex flex-wrap gap-1.5">
              {AGENTS.map((option) => (
                <button
                  key={option.key}
                  type="button"
                  aria-pressed={option.key === agent}
                  className={`inline-flex items-center gap-1.5 rounded-[3px] border px-2 py-1 text-[11px] pointer-coarse:min-h-8 ${
                    option.key === agent
                      ? "border-[var(--ok-blue)] bg-[var(--ok-selection)] text-white"
                      : "border-[var(--ok-border)] text-[var(--ok-text-secondary)] hover:bg-[var(--ok-hover)]"
                  }`}
                  onClick={() => setAgent(option.key)}
                >
                  <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: option.accent }} />
                  {option.label}
                </button>
              ))}
            </div>
            <span className="text-[10px] text-[var(--ok-text-muted)]">
              {chosen.value === undefined
                ? "The agent configured in Okena's settings."
                : chosen.value === ""
                  ? "No agent: the session opens on a shell in its directory."
                  : `Runs ${chosen.value} on the machine the daemon is on.`}
            </span>
          </div>

          {chosen.value !== "" && (
            <label className="flex flex-col gap-1">
              <span className={SECTION_LABEL_CLASS}>Model (optional)</span>
              <input
                className={TEXT_INPUT_CLASS}
                value={model}
                placeholder="The brief's default when empty, e.g. opus"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                onChange={(event) => setModel(event.target.value)}
              />
            </label>
          )}
        </div>

        <footer className="flex flex-shrink-0 items-center justify-end gap-2 border-t border-[var(--ok-border)] p-3">
          <button className={SECONDARY_BUTTON_CLASS} onClick={close}>
            Cancel
          </button>
          <button className={PRIMARY_BUTTON_CLASS} disabled={!canStart} onClick={() => void start()}>
            {starting ? "Starting…" : "Start agent"}
          </button>
        </footer>
      </div>
    </div>,
    document.body,
  );
}
