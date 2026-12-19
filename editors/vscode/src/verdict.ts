// A turn's verdict in words for the extension's notices (no vscode import, so
// test/server.test.mjs checks the rules). The verdict decides: "verified by
// your tests" only for a verified_change; a turn without a verdict (an older
// throng) is never called verified.

/** A turn's verdict (schema throng.verdict/1, CLI 0.6+). */
export interface Verdict {
  outcome: "verified_change" | "not_verified" | "unchecked_change" | "no_change" | "answered" | "error";
  exit_code: number;
  note?: string;
  files_changed: string[];
}

/** The parts of a turn's legacy outcome the notices read. */
export interface TurnOutcomeLite {
  pending: string[];
  verified: boolean | null;
  applied: string[];
}

/** A verdict in words, e.g. "NOT verified: the check fails on the change: 1 test failing". */
export function verdictText(v: Verdict): string {
  const words: Record<Verdict["outcome"], string> = {
    verified_change: "verified by your tests",
    not_verified: "NOT verified",
    unchecked_change: "changed, but no check ran",
    no_change: "no change",
    answered: "answered",
    error: "error",
  };
  // A newer CLI may add outcomes: show their name as it is.
  return `${words[v.outcome] ?? v.outcome}${v.note ? `: ${v.note}` : ""}`;
}

/** Is the turn's change verified? Only the verdict says so. */
export const turnVerified = (v: Verdict | null | undefined): boolean => v?.outcome === "verified_change";

/**
 * The verified flag for the Review diff's tag ("verified", "tests fail", or
 * "not checked yet" for null): null when no check ran on the change or the CLI
 * sent no verdict, so a change no test judged is never tagged "tests fail".
 */
export const reviewVerified = (v: Verdict | null | undefined): boolean | null => (!v || v.outcome === "unchecked_change" ? null : turnVerified(v));

/**
 * The notice for a finished turn when the chat is closed, or null for none:
 * pending edits get an info notice, a turn that is not done a warning.
 */
export function turnEndNotice(o: TurnOutcomeLite | null | undefined, v: Verdict | null | undefined): { level: "info" | "warning"; text: string } | null {
  if (o?.pending.length) {
    const files = o.pending.length;
    const how = v ? `, ${verdictText(v)}` : "";
    return { level: "info", text: `throng: ${files} file${files === 1 ? "" : "s"} changed${how}. Nothing is written until you apply.` };
  }
  if (v && (v.outcome === "not_verified" || v.outcome === "unchecked_change" || v.outcome === "error")) return { level: "warning", text: `throng: ${verdictText(v)}` };
  return null;
}
