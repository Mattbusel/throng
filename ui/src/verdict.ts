// The turn verdict every throng surface shows the same way (schema
// throng.verdict/1, sent on the `session.turn` end event). Pure functions, so
// the rules are tested without a page (test/verdict.test.mjs):
// "Verified by your tests" appears only for a `verified_change`, and never
// when the only evidence was the agent's own test run, replayed
// (`checks.source` agent_replay): that one says "your agent's test run".

import type { CheckBrief } from "./types";

export type Outcome = "verified_change" | "not_verified" | "unchecked_change" | "no_change" | "answered" | "error";

export interface Verdict {
  schema: string;
  /** A newer throng may add outcomes: unknown ones are never "verified". */
  outcome: Outcome | string;
  exit_code: number;
  note?: string | null;
  files_changed?: string[];
  checks?: { command: string; ran: boolean; passed: number; failed: number; source?: string };
}

/** Did a check pass outright: every unit passed (earlier failures count too)? */
export const checkPasses = (c: CheckBrief | null | undefined): boolean => !!c && c.ok && c.units.length > 0 && c.units.every((u) => u.ok);

/**
 * Is a finished turn's change verified? The verdict decides. Without one (an
 * older throng) only a legacy `verified` flag whose check passed outright counts.
 */
export function turnVerified(v: Verdict | null | undefined, legacy: { verified: boolean | null; check: CheckBrief | null } | null): boolean | null {
  if (v) return v.outcome === "verified_change";
  if (!legacy || legacy.verified === null) return null;
  return legacy.verified === true && checkPasses(legacy.check);
}

export interface Badge {
  cls: "ok" | "bad" | "none" | "wait";
  text: string;
}

/** The badge on a turn's changes. `source` is the verdict's `checks.source`. */
export function changesBadge(verified: boolean | null, outcome: string | null, check: CheckBrief | null, editing: boolean, source: string | null = null): Badge {
  if (verified === true && (outcome === null || outcome === "verified_change")) return { cls: "ok", text: source === "agent_replay" ? "Verified by your agent's test run" : "Verified by your tests" };
  if (outcome === "unchecked_change") return { cls: "none", text: "No check ran" };
  if (verified === false || outcome === "not_verified") return { cls: "bad", text: check && !checkPasses(check) ? "Tests fail" : "Not verified" };
  if (editing) return { cls: "wait", text: "Editing" };
  return { cls: "none", text: "Not verified" };
}
