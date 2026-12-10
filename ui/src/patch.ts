// Unified diff parsing and application. Pure functions with no DOM, shared
// with the VS Code extension (which bundles this file) so the diff view and the
// native diff editor agree on what a change contains.

export interface DiffLine {
  t: " " | "+" | "-";
  s: string;
  o?: number;
  n?: number;
}

export interface Hunk {
  header: string;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  lines: DiffLine[];
}

export interface FileDiff {
  path: string;
  oldPath: string;
  status: "modified" | "added" | "deleted";
  hunks: Hunk[];
  add: number;
  del: number;
}

const strip = (p: string) => p.replace(/^"|"$/g, "").replace(/^[ab]\//, "").replace(/\t.*$/, "").trim();

export function parsePatch(text: string): FileDiff[] {
  const files: FileDiff[] = [];
  let f: FileDiff | null = null;
  let h: Hunk | null = null;
  let o = 0;
  let n = 0;
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (l.startsWith("diff --git ")) {
      f = null;
      h = null;
      continue;
    }
    if (l.startsWith("--- ") && i + 1 < lines.length && lines[i + 1].startsWith("+++ ")) {
      const a = l.slice(4);
      const b = lines[i + 1].slice(4);
      i++;
      const added = a.startsWith("/dev/null");
      const deleted = b.startsWith("/dev/null");
      f = { oldPath: added ? "" : strip(a), path: deleted ? strip(a) : strip(b), status: added ? "added" : deleted ? "deleted" : "modified", hunks: [], add: 0, del: 0 };
      files.push(f);
      h = null;
      continue;
    }
    const m = l.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/);
    if (m && f) {
      h = { header: l, oldStart: Number(m[1]), oldLines: m[2] === undefined ? 1 : Number(m[2]), newStart: Number(m[3]), newLines: m[4] === undefined ? 1 : Number(m[4]), lines: [] };
      f.hunks.push(h);
      o = h.oldStart;
      n = h.newStart;
      continue;
    }
    if (!h || !f) continue;
    if (l.startsWith("\\")) continue; // "\ No newline at end of file"
    const t = l[0];
    if (t === "+") {
      h.lines.push({ t: "+", s: l.slice(1), n: n++ });
      f.add++;
    } else if (t === "-") {
      h.lines.push({ t: "-", s: l.slice(1), o: o++ });
      f.del++;
    } else if (t === " " || l === "") {
      // A blank line inside a hunk is a context line whose leading space was trimmed.
      if (l === "" && i === lines.length - 1) continue;
      h.lines.push({ t: " ", s: l.slice(1), o: o++, n: n++ });
    }
  }
  return files;
}

/** Apply one file's hunks to `base`. Hunks may have drifted: search near the
 *  stated line for the context. Returns null when a hunk cannot be placed. */
export function applyFile(base: string, f: FileDiff): string | null {
  if (f.status === "added") return f.hunks.flatMap((h) => h.lines.filter((l) => l.t !== "-").map((l) => l.s)).join("\n") + "\n";
  if (f.status === "deleted") return "";
  const eol = base.includes("\r\n") ? "\r\n" : "\n";
  const src = base.replace(/\r\n/g, "\n").split("\n");
  const out: string[] = [];
  let cur = 0;
  for (const h of f.hunks) {
    const old = h.lines.filter((l) => l.t !== "+").map((l) => l.s);
    const neu = h.lines.filter((l) => l.t !== "-").map((l) => l.s);
    const want = Math.max(0, h.oldStart - 1);
    let at = -1;
    for (let d = 0; d < 400 && at < 0; d++) {
      for (const p of d ? [want + d, want - d] : [want]) {
        if (p < cur || p + old.length > src.length) continue;
        if (old.every((s, k) => src[p + k].trimEnd() === s.trimEnd())) {
          at = p;
          break;
        }
      }
    }
    if (at < 0 && old.length === 0) at = Math.min(want, src.length);
    if (at < 0) return null;
    out.push(...src.slice(cur, at), ...neu);
    cur = at + old.length;
  }
  out.push(...src.slice(cur));
  return out.join(eol);
}

export interface Row {
  kind: "ctx" | "chg" | "hunk";
  l?: DiffLine;
  r?: DiffLine;
  header?: string;
}

/** Pair deletions with additions so a side-by-side view lines up. */
export function splitRows(f: FileDiff): Row[] {
  const rows: Row[] = [];
  for (const h of f.hunks) {
    rows.push({ kind: "hunk", header: h.header });
    let i = 0;
    const L = h.lines;
    while (i < L.length) {
      if (L[i].t === " ") {
        rows.push({ kind: "ctx", l: L[i], r: L[i] });
        i++;
        continue;
      }
      const dels: DiffLine[] = [];
      const adds: DiffLine[] = [];
      while (i < L.length && L[i].t === "-") dels.push(L[i++]);
      while (i < L.length && L[i].t === "+") adds.push(L[i++]);
      for (let k = 0; k < Math.max(dels.length, adds.length); k++) rows.push({ kind: "chg", l: dels[k], r: adds[k] });
    }
  }
  return rows;
}
