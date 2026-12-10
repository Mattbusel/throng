// The casual path: one goal and one of three modes becomes a full `start`
// request. Shared by the UI (browser, desktop) and the VS Code extension, which
// bundles this file, so both build the same swarm from the same words.

export type Mode = "fix" | "build" | "review";

export interface ModeRequest {
  mode: Mode;
  goal: string;
  agents?: number;
  budget_usd?: number;
  repo?: string;
  provider?: string;
  model?: string;
  rounds?: number;
}

export interface ModeDefaults {
  repo?: string;
  provider?: string;
  model?: string;
  agents?: number;
  budget_usd?: number;
}

export const MODES: { id: Mode; label: string; hint: string; empty: string }[] = [
  { id: "fix", label: "Fix", hint: "Agents attack the problem in parallel. The first change your tests pass wins.", empty: "Empty goal: find and fix real bugs, missing tests and error handling." },
  { id: "build", label: "Build", hint: "A planner splits the feature into parts. Agents build them in parallel with tests; only verified parts are kept.", empty: "Empty goal: build the features this project's users would want next." },
  { id: "review", label: "Review", hint: "Agents read the code for real bugs and risky changes, prove each one with a failing test, and fix what they prove.", empty: "Empty goal: review the whole repository." },
];

export interface StartArgs {
  repo: string;
  goal: string;
  pattern: string;
  agents: number;
  provider: string;
  model?: string;
  base_url?: string;
  rounds?: number;
  ambition?: string;
  budget_usd?: number;
  num_ctx?: number;
}

/** Build the `start` arguments for a mode. Keys never travel here. */
export function startArgs(req: ModeRequest, d: ModeDefaults): StartArgs {
  const goal = req.goal.trim();
  const repo = (req.repo ?? d.repo ?? "").trim();
  if (!repo) throw new Error("Pick a repository first.");
  const base = {
    repo,
    agents: Math.max(1, Math.round(req.agents ?? d.agents ?? 8)),
    provider: req.provider ?? d.provider ?? "ollama",
    model: (req.model ?? d.model) || undefined,
    budget_usd: req.budget_usd ?? d.budget_usd ?? undefined,
  };
  switch (req.mode) {
    case "fix":
      return goal
        ? { ...base, pattern: "fanout", goal: `${goal}\n\nFix it in the code and keep every existing test passing. Add a test that fails before your fix and passes after it.` }
        : { ...base, pattern: "improve", ambition: "fix", rounds: req.rounds ?? 2, goal: "" };
    case "build":
      return { ...base, pattern: "improve", ambition: "grow", rounds: req.rounds ?? 2, goal: goal ? `Build this: ${goal}\n\nShip it with tests that exercise it. Keep every existing test passing.` : "" };
    case "review":
      return {
        ...base,
        pattern: "fanout",
        goal: `Review ${goal || "this repository"} for real bugs: wrong results, panics or crashes on bad input, broken error handling, races. For each bug you find, first write a test that fails because of it, then fix the code so the test passes. Do not change behaviour you cannot prove is wrong. In your summary, list every finding with file and line, fixed or not.`,
      };
  }
}
