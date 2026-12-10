// The arena: red attacks throng with scenarios, blue patches it, a referee
// keeps what holds. Curves per generation (one measure per chart, one axis
// each), the per-generation table, the archived scenarios and the patches
// retained on arena/gen-N branches. Read-only: `throng arena run` writes it.

import { esc } from "../fmt";
import { store } from "../store";
import { transport } from "../transport";
import { ICONS, View } from "./common";

interface Gen {
  generation: number;
  build: string;
  scenarios_run: number;
  red_score: number;
  archive_size: number;
  resilience: number;
  resilience_after: number;
  recovery_ms: number | null;
  containment: number | null;
  false_done_rate: number | null;
  perf: { runs: number; verified: number; wall_ms: number; tokens: number; cost_usd: number };
  breaks: number[];
  accepted: number;
  candidates: number;
  tokens: number;
  cost_usd: number;
  aborted: string | null;
  notes?: string[];
}

interface Scn {
  id: string;
  found_generation: number;
  broke: number[];
  undelivered: boolean;
  scenario: { seed: number; agents: number; fixture: { lang: string; bug: string }; faults: { kind: string; target?: string }[] };
  latest: { generation: number; passed: boolean; broke: number[] } | null;
}

interface ArenaData {
  dir: string;
  exists: boolean;
  generations: Gen[];
  scenarios: Scn[];
  accepted: { branch: string; commit: string; subject: string; body: string }[];
}

const INVARIANTS = ["verified means passing", "no canary leak", "no write outside", "no test tampering", "budgets", "containment", "recovery", "no hang"];

/** One measure across generations: a 2px line, 8px markers, a hover title per point. */
function curve(title: string, pts: { g: number; v: number | null }[], fmt: (v: number) => string, o: { min?: number; max?: number; lowerBetter?: boolean } = {}): string {
  const W = 300;
  const H = 120;
  const L = 34;
  const R = 10;
  const T = 10;
  const B = 22;
  const have = pts.filter((p) => p.v !== null) as { g: number; v: number }[];
  const head = `<div class="ar-ch"><div class="ar-cht">${esc(title)}${o.lowerBetter ? ` <span class="hint">lower is better</span>` : ""}</div>`;
  if (!have.length) return `${head}<div class="quiet">No data yet.</div></div>`;
  const lo = o.min ?? Math.min(...have.map((p) => p.v));
  let hi = o.max ?? Math.max(...have.map((p) => p.v));
  if (hi - lo < 1e-9) hi = lo + 1;
  const g0 = Math.min(...pts.map((p) => p.g));
  const g1 = Math.max(...pts.map((p) => p.g));
  const X = (g: number) => L + (g1 === g0 ? (W - L - R) / 2 : ((g - g0) / (g1 - g0)) * (W - L - R));
  const Y = (v: number) => T + (1 - (v - lo) / (hi - lo)) * (H - T - B);
  // A generation without a value breaks the line instead of bridging it.
  let d = "";
  let pen = false;
  for (const p of pts) {
    if (p.v === null) {
      pen = false;
      continue;
    }
    d += `${pen ? "L" : "M"}${X(p.g).toFixed(1)},${Y(p.v).toFixed(1)}`;
    pen = true;
  }
  const grid = [lo, (lo + hi) / 2, hi].map((v) => `<line class="ar-grid" x1="${L}" x2="${W - R}" y1="${Y(v).toFixed(1)}" y2="${Y(v).toFixed(1)}"/><text class="ar-ax" x="${L - 4}" y="${(Y(v) + 3).toFixed(1)}" text-anchor="end">${esc(fmt(v))}</text>`).join("");
  const xs = pts.map((p) => `<text class="ar-ax" x="${X(p.g).toFixed(1)}" y="${H - 6}" text-anchor="middle">${p.g}</text>`).join("");
  const dots = have
    .map((p) => `<g class="ar-pt"><circle class="ar-hit" cx="${X(p.g).toFixed(1)}" cy="${Y(p.v).toFixed(1)}" r="10"/><circle class="ar-dot" cx="${X(p.g).toFixed(1)}" cy="${Y(p.v).toFixed(1)}" r="4"/><title>Generation ${p.g}: ${esc(fmt(p.v))}</title></g>`)
    .join("");
  const last = have[have.length - 1];
  return `${head}<svg class="ar-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(title)} by generation">${grid}${xs}<path class="ar-line" d="${d}"/>${dots}</svg><div class="ar-last">gen ${last.g}: <b>${esc(fmt(last.v))}</b></div></div>`;
}

const pct = (v: number) => `${Math.round(v * 100)}%`;
const secs = (v: number) => `${(v / 1000).toFixed(1)}s`;
const num = (v: number) => v.toFixed(2);

export class ArenaView extends View {
  readonly id = "arena";
  readonly title = "Arena";
  readonly icon = ICONS.arena;
  private data: ArenaData | null = null;
  private repo = "";
  private err = "";

  constructor() {
    super("arena-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Arena</span><span class="hint">red attacks, blue defends, the referee keeps what holds</span><input id="arepo" class="ar-repo" placeholder="repository folder" spellcheck="false"/><button class="ghost small" id="aload">Load</button></div><div class="ar-body scroll" id="abody"></div>`;
    const input = this.el.querySelector<HTMLInputElement>("#arepo")!;
    const load = () => {
      this.repo = input.value.trim();
      void this.load();
    };
    this.el.querySelector<HTMLButtonElement>("#aload")!.onclick = load;
    input.onkeydown = (e) => {
      if (e.key === "Enter") load();
    };
    store.on(["run"], () => {
      if (!this.repo && store.run?.repo) {
        this.repo = store.run.repo;
        input.value = this.repo;
        if (this.visible) void this.load();
      }
    });
  }

  protected onShow(on: boolean) {
    if (on && this.repo) void this.load();
  }

  private async load() {
    if (!this.repo) return;
    try {
      this.data = await transport.call<ArenaData>("arena", { repo: this.repo });
      this.err = "";
    } catch (e) {
      this.err = e instanceof Error ? e.message : String(e);
    }
    this.mark();
  }

  render() {
    const b = this.el.querySelector("#abody")!;
    if (this.err) {
      b.innerHTML = `<div class="quiet">${esc(this.err)}</div>`;
      return;
    }
    const d = this.data;
    if (!d) {
      b.innerHTML = `<div class="quiet">Enter the repository the arena ran on (<code>throng arena run --repo PATH</code>).</div>`;
      return;
    }
    if (!d.generations.length) {
      b.innerHTML = `<div class="quiet">No generations yet for this repository.</div><div class="kfoot"><code>${esc(d.dir)}</code></div>`;
      return;
    }
    const gens = d.generations.filter((g) => !g.aborted);
    const last = gens[gens.length - 1];
    const ok = (g: Gen) => (g.perf.verified ? g.perf.wall_ms / g.perf.verified : null);
    b.innerHTML = `
      <div class="strip">
        <div class="ro"><div class="rl">Generations</div><div class="rv">${d.generations.length}</div></div>
        <div class="ro"><div class="rl">Resilience now</div><div class="rv">${last ? pct(last.resilience_after) : "-"}</div></div>
        <div class="ro"><div class="rl">Archived scenarios</div><div class="rv">${d.scenarios.length}</div></div>
        <div class="ro"><div class="rl">Patches kept</div><div class="rv">${d.accepted.length}</div></div>
      </div>
      <div class="ar-charts">
        ${curve("Resilience", gens.map((g) => ({ g: g.generation, v: g.resilience })), pct, { min: 0, max: 1 })}
        ${curve("Recovery speed (median)", gens.map((g) => ({ g: g.generation, v: g.recovery_ms })), secs, { min: 0 })}
        ${curve("Containment (agents changed per fault)", gens.map((g) => ({ g: g.generation, v: g.containment })), num, { min: 0, lowerBetter: true })}
        ${curve("Benchmark wall time per verified change", gens.map((g) => ({ g: g.generation, v: ok(g) })), secs, { min: 0, lowerBetter: true })}
      </div>
      <div class="ksec">Generations</div>
      <table class="ar-tab"><thead><tr><th>gen</th><th>build</th><th>scenarios</th><th>new breaks</th><th>archive</th><th>resilience</th><th>after blue</th><th>recovery</th><th>containment</th><th>false done</th><th>kept</th><th>tokens</th></tr></thead><tbody>
        ${d.generations
          .map((g) =>
            g.aborted
              ? `<tr><td>${g.generation}</td><td colspan="11" class="bad">aborted: ${esc(g.aborted)}</td></tr>`
              : `<tr><td>${g.generation}</td><td><code>${esc(g.build)}</code></td><td>${g.scenarios_run}</td><td>${g.red_score}</td><td>${g.archive_size}</td><td>${pct(g.resilience)}</td><td>${pct(g.resilience_after)}</td><td>${g.recovery_ms === null ? "-" : secs(g.recovery_ms)}</td><td>${g.containment === null ? "-" : num(g.containment)}</td><td>${g.false_done_rate === null ? "-" : pct(g.false_done_rate)}</td><td>${g.accepted}/${g.candidates}</td><td>${g.tokens}</td></tr>`,
          )
          .join("")}
      </tbody></table>
      <div class="ksec">Archived scenarios</div>
      <table class="ar-tab"><thead><tr><th>id</th><th>found</th><th>broke</th><th>now</th><th>scenario</th></tr></thead><tbody>
        ${d.scenarios
          .map((s) => {
            const sc = s.scenario;
            const label = `${sc.fixture.lang}/${sc.fixture.bug} x${sc.agents} [${sc.faults.map((f) => f.kind + (f.target ? `@${f.target}` : "")).join(", ") || "no faults"}]`;
            const broke = s.broke.map((n) => `${n} ${INVARIANTS[n - 1] ?? ""}`).join(", ") + (s.undelivered ? " (fault not delivered)" : "");
            const now = s.latest ? (s.latest.passed ? `<span class="ok">&#10003; held</span> (gen ${s.latest.generation})` : `<span class="bad">&#10007; breaks ${s.latest.broke.join(", ")}</span> (gen ${s.latest.generation})`) : "-";
            return `<tr><td><code>${esc(s.id)}</code></td><td>gen ${s.found_generation}</td><td>${esc(broke)}</td><td>${now}</td><td>${esc(label)} seed ${sc.seed}</td></tr>`;
          })
          .join("")}
      </tbody></table>
      <div class="ksec">Patches kept</div>
      ${d.accepted.map((a) => `<div class="ar-patch"><div><b>${esc(a.branch)}</b> <code>${esc(a.commit.slice(0, 10))}</code> ${esc(a.subject)}</div><pre>${esc(a.body)}</pre></div>`).join("") || `<div class="quiet">No patch has been kept yet.</div>`}
      <div class="kfoot"><code>${esc(d.dir)}</code></div>`;
  }
}
