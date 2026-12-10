// Two more ways to look at a running swarm, next to the field:
//   Wall      one card per agent: state, task, current tool, the tail of what it is writing
//   Timeline  one row per agent: its states over time, with a tick for every check
// Both read a small per-agent record kept up to date from the event stream.

import { STATE_RGB } from "./field";
import type { AgentRow, AgentState } from "./types";

export interface Seg {
  state: AgentState;
  t0: number;
}

export interface Tracked {
  id: string;
  idx: number;
  role: string;
  task: string;
  state: AgentState;
  segs: Seg[];
  checks: { t: number; ok: boolean }[];
  calls: number[];
  tool: string;
  tail: string;
  steps: number;
  tokens: number;
  touched: number;
}

const ACTIVE: AgentState[] = ["thinking", "tool", "checking"];
const TAIL = 420;

const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const css = (s: AgentState, a = 1) => `rgba(${STATE_RGB[s].map((v) => Math.round(v * 255)).join(",")},${a})`;

/** Per-agent record for the current swarm. */
export class Tracker {
  agents = new Map<string, Tracked>();
  start = Date.now();
  end: number | null = null;
  version = 0;

  reset(start = Date.now()) {
    this.agents.clear();
    this.start = start;
    this.end = null;
    this.version++;
  }

  private get(id: string): Tracked {
    let a = this.agents.get(id);
    if (!a) {
      a = { id, idx: this.agents.size, role: "", task: "", state: "queued", segs: [{ state: "queued", t0: Date.now() }], checks: [], calls: [], tool: "", tail: "", steps: 0, tokens: 0, touched: Date.now() };
      this.agents.set(id, a);
    }
    return a;
  }

  /** Fill in agents from a snapshot without losing the history already tracked. */
  seed(rows: AgentRow[], started: number) {
    if (!this.agents.size && started) this.start = Math.min(this.start, started);
    for (const r of rows) {
      const a = this.get(r.id);
      a.idx = r.idx;
      a.role = r.role;
      a.task = r.task;
      a.steps = r.steps;
      a.tokens = r.tokens;
      if (!a.tool && r.last_tool) a.tool = r.last_tool;
      if (a.state !== r.state) this.state(r.id, r.state);
    }
    this.version++;
  }

  spawned(id: string, idx: number, role: string, task: string) {
    const a = this.get(id);
    a.idx = idx;
    a.role = role;
    a.task = task;
    this.version++;
  }

  state(id: string, s: AgentState) {
    const a = this.get(id);
    const now = Date.now();
    a.touched = now;
    if (a.state === s) return;
    a.state = s;
    a.segs.push({ state: s, t0: now });
    if (a.segs.length > 600) a.segs.splice(0, a.segs.length - 600);
    if (s !== "tool") a.tool = s === "thinking" ? a.tool : "";
    this.version++;
  }

  toolCall(id: string, name: string, args: string) {
    const a = this.get(id);
    a.tool = `${name} ${args}`.slice(0, 160);
    a.steps++;
    a.calls.push(Date.now());
    if (a.calls.length > 400) a.calls.splice(0, a.calls.length - 400);
    a.touched = Date.now();
    this.version++;
  }

  check(id: string, ok: boolean) {
    this.get(id).checks.push({ t: Date.now(), ok });
    this.version++;
  }

  text(id: string, t: string) {
    const a = this.get(id);
    a.tail = (a.tail + t).slice(-TAIL * 2);
    a.touched = Date.now();
    this.version++;
  }

  done(id: string, s: AgentState, steps: number, tokens: number) {
    const a = this.get(id);
    a.steps = steps;
    a.tokens = tokens;
    this.state(id, s);
  }

  finish(t = Date.now()) {
    this.end = t;
    this.version++;
  }

  list(): Tracked[] {
    return [...this.agents.values()].sort((a, b) => a.idx - b.idx);
  }
}

/** What the agent is saying, without the tool-call markup some models write inline. */
function prose(t: string): string {
  return t
    .replace(/^[^<]*?<\/tool>/, " ")
    .replace(/<tool\b[^>]*>[\s\S]*?(<\/tool>|$)/g, " ")
    .replace(/```(json|tool)?[\s\S]*?(```|$)/g, " ")
    .replace(/\{"(name|path|glob|profile|pattern|old|new)"[\s\S]*?(\}|$)/g, " ")
    .replace(/[#*`]+/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

// ---------- wall ----------

const WALL_MAX = 240;

export class Wall {
  private seen = -1;
  private timer = 0;
  onSelect: (id: string) => void = () => {};
  selected: string | null = null;

  constructor(private el: HTMLElement, private tr: Tracker) {
    el.addEventListener("click", (e) => {
      const c = (e.target as HTMLElement).closest("[data-agent]") as HTMLElement | null;
      if (c) this.onSelect(c.dataset.agent!);
    });
  }

  show(on: boolean) {
    this.el.hidden = !on;
    clearInterval(this.timer);
    if (on) {
      this.seen = -1;
      this.render();
      this.timer = window.setInterval(() => this.render(), 250);
    }
  }

  private render() {
    if (this.seen === this.tr.version) return;
    this.seen = this.tr.version;
    const all = this.tr.list();
    if (!all.length) {
      this.el.innerHTML = `<div class="wall-empty">Agents appear here as they start, each with what it is doing right now.</div>`;
      return;
    }
    // Working agents first, then the rest in spawn order; big swarms show the busiest.
    const rank = (a: Tracked) => (ACTIVE.includes(a.state) ? 0 : a.state === "queued" ? 2 : 1);
    const cards = all.slice().sort((a, b) => rank(a) - rank(b) || b.touched - a.touched || a.idx - b.idx);
    const shown = cards.slice(0, WALL_MAX);
    const stick = this.el.scrollTop;
    this.el.innerHTML = `<div class="wall-grid">${shown.map((a) => this.card(a)).join("")}</div>${
      cards.length > WALL_MAX ? `<div class="wall-more">Showing the ${WALL_MAX} most active of ${cards.length} agents.</div>` : ""
    }`;
    this.el.scrollTop = stick;
  }

  private card(a: Tracked): string {
    const tail = prose(a.tail).slice(-TAIL);
    const last = a.checks[a.checks.length - 1];
    const active = ACTIVE.includes(a.state);
    return `<div class="wcard ${active ? "live" : ""} ${a.id === this.selected ? "sel" : ""}" data-agent="${esc(a.id)}" style="--c:${css(a.state)}">
      <div class="w1"><b>${esc(a.id)}</b><span class="chip">${esc(a.state)}</span>${a.role ? `<span class="role">${esc(a.role)}</span>` : ""}${
        last ? `<span class="ck ${last.ok ? "ok" : "bad"}">${last.ok ? "✓" : "✗"} ${a.checks.length}</span>` : ""
      }</div>
      <div class="wt">${esc(a.task) || "<i>waiting for a task</i>"}</div>
      ${a.tool && (a.state === "tool" || a.state === "checking") ? `<div class="wtool">${esc(a.tool)}</div>` : ""}
      <div class="wtail">${tail ? esc(tail) : `<i>${active ? "…" : ""}</i>`}</div>
      <div class="wn"><span>${a.steps} step${a.steps === 1 ? "" : "s"}</span>${a.tokens ? `<span>${a.tokens >= 1000 ? `${(a.tokens / 1000).toFixed(1)}k` : a.tokens} tokens</span>` : ""}${
        a.checks.length ? `<span>${a.checks.length} check${a.checks.length === 1 ? "" : "s"}</span>` : ""
      }</div>
    </div>`;
  }
}

// ---------- timeline ----------

export class Timeline {
  private g: CanvasRenderingContext2D;
  private w = 1;
  private h = 1;
  private dpr = 1;
  private on = false;
  private rows: Tracked[] = [];
  private rowH = 10;
  private top = 34;
  private left = 64;
  private scroll = 0;
  private hoverRow = -1;
  private hoverX = -1;
  onSelect: (id: string) => void = () => {};
  selected: string | null = null;

  constructor(private canvas: HTMLCanvasElement, private tr: Tracker) {
    this.g = canvas.getContext("2d")!;
    new ResizeObserver(() => this.resize()).observe(canvas.parentElement!);
    canvas.addEventListener("pointermove", (e) => {
      this.hoverRow = this.rowAt(e.offsetY);
      this.hoverX = e.offsetX;
      canvas.style.cursor = this.hoverRow >= 0 ? "pointer" : "default";
    });
    canvas.addEventListener("pointerleave", () => (this.hoverRow = -1));
    canvas.addEventListener("click", (e) => {
      const r = this.rowAt(e.offsetY);
      if (r >= 0) this.onSelect(this.rows[r].id);
    });
    canvas.addEventListener("wheel", (e) => {
      const max = Math.max(0, this.rows.length * this.rowH - (this.h - this.top - 8));
      this.scroll = Math.max(0, Math.min(max, this.scroll + e.deltaY));
      e.preventDefault();
    }, { passive: false });
    const loop = () => {
      if (this.on) this.draw();
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  show(on: boolean) {
    this.on = on;
    this.canvas.parentElement!.hidden = !on;
    if (on) this.resize();
  }

  private rowAt(y: number): number {
    if (y < this.top) return -1;
    const r = Math.floor((y - this.top + this.scroll) / this.rowH);
    return r >= 0 && r < this.rows.length ? r : -1;
  }

  private resize() {
    const r = this.canvas.parentElement!.getBoundingClientRect();
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.w = Math.max(1, r.width);
    this.h = Math.max(1, r.height);
    this.canvas.width = Math.round(this.w * this.dpr);
    this.canvas.height = Math.round(this.h * this.dpr);
    this.canvas.style.width = `${this.w}px`;
    this.canvas.style.height = `${this.h}px`;
  }

  private draw() {
    const g = this.g;
    const { w, h } = this;
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.clearRect(0, 0, w, h);
    this.rows = this.tr.list();
    const n = this.rows.length;
    const avail = h - this.top - 12;
    this.rowH = n ? Math.max(4, Math.min(24, Math.floor(avail / n))) : 20;
    const labels = this.rowH >= 11;
    this.left = labels ? 64 : 14;
    const t0 = this.tr.start;
    const t1 = Math.max(t0 + 5000, this.tr.end ?? Date.now());
    const span = t1 - t0;
    const plotW = w - this.left - 18;
    const X = (t: number) => this.left + ((t - t0) / span) * plotW;

    // time axis
    g.font = "500 9px 'Martian Mono Variable', monospace";
    g.textBaseline = "middle";
    const step = niceStep(span / 8);
    for (let t = 0; t <= span; t += step) {
      const x = X(t0 + t);
      g.fillStyle = "rgba(255,255,255,0.05)";
      g.fillRect(Math.round(x), this.top - 6, 1, h - this.top);
      g.fillStyle = "rgba(139,144,154,0.8)";
      g.fillText(fmtT(t), x + 3, this.top - 14);
    }
    if (!n) {
      g.fillStyle = "rgba(139,144,154,0.9)";
      g.font = "14px 'Hanken Grotesk Variable', sans-serif";
      g.fillText("Each agent gets a row here: its states over time, with a tick for every check it ran.", this.left, this.top + 30);
      return;
    }

    g.save();
    g.beginPath();
    g.rect(0, this.top - 2, w, h - this.top + 2);
    g.clip();
    const gap = this.rowH >= 8 ? 2 : 1;
    for (let i = 0; i < n; i++) {
      const y = this.top + i * this.rowH - this.scroll;
      if (y + this.rowH < this.top - 2 || y > h) continue;
      const a = this.rows[i];
      const bh = this.rowH - gap;
      if (i === this.hoverRow || a.id === this.selected) {
        g.fillStyle = a.id === this.selected ? "rgba(255,255,255,0.08)" : "rgba(255,255,255,0.04)";
        g.fillRect(0, y - 1, w, this.rowH);
      }
      for (let s = 0; s < a.segs.length; s++) {
        const seg = a.segs[s];
        const end = s + 1 < a.segs.length ? a.segs[s + 1].t0 : (this.tr.end ?? Date.now());
        const x0 = X(Math.max(seg.t0, t0));
        const x1 = Math.max(x0 + 1, X(end));
        const quiet = seg.state === "queued" || seg.state === "done" || seg.state === "stopped";
        g.fillStyle = css(seg.state, quiet ? 0.28 : seg.state === "thinking" ? 0.42 : 0.9);
        g.fillRect(x0, y, x1 - x0, bh);
      }
      if (bh >= 6) {
        g.fillStyle = "rgba(255,180,84,0.95)";
        for (const t of a.calls) g.fillRect(Math.round(X(t)) - 1, y + bh - 3, 3, 3);
      }
      for (const c of a.checks) {
        const x = X(c.t);
        g.fillStyle = c.ok ? "#4ee0a0" : "#ff5d6c";
        g.fillRect(Math.round(x) - 1, y - 1, 2, bh + 2);
      }
      if (labels) {
        g.fillStyle = a.id === this.selected ? "#e8e6e1" : "rgba(139,144,154,0.95)";
        g.font = "500 10px 'Martian Mono Variable', monospace";
        g.fillText(a.id, 12, y + bh / 2);
      }
    }
    g.restore();

    // "now" line and hover readout
    if (!this.tr.end) {
      const x = X(Date.now());
      g.fillStyle = "rgba(255,255,255,0.35)";
      g.fillRect(Math.round(x), this.top - 6, 1, h - this.top);
    }
    if (this.hoverRow >= 0 && this.hoverX > this.left) {
      const a = this.rows[this.hoverRow];
      const t = t0 + ((this.hoverX - this.left) / plotW) * span;
      let st: AgentState = a.segs[0]?.state ?? "queued";
      for (const s of a.segs) if (s.t0 <= t) st = s.state;
      const label = `${a.id} · ${st} at ${fmtT(t - t0)}${a.task ? ` · ${a.task.slice(0, 70)}` : ""}`;
      g.font = "500 11px 'Hanken Grotesk Variable', sans-serif";
      const tw = g.measureText(label).width;
      const y = this.top + this.hoverRow * this.rowH - this.scroll;
      const bx = Math.min(this.hoverX + 12, w - tw - 20);
      const by = Math.max(this.top, Math.min(h - 26, y - 24));
      g.fillStyle = "rgba(16,18,22,0.95)";
      g.strokeStyle = "rgba(255,255,255,0.14)";
      g.beginPath();
      g.roundRect(bx, by, tw + 16, 22, 5);
      g.fill();
      g.stroke();
      g.fillStyle = "#e8e6e1";
      g.fillText(label, bx + 8, by + 11);
    }
  }
}

function niceStep(raw: number): number {
  const steps = [1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000];
  return steps.find((s) => s >= raw) ?? 7_200_000;
}

function fmtT(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m${s % 60 ? ` ${s % 60}s` : ""}`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}
