// Core Lanes: one row per logical processor, fastest first, over a rolling
// window. Every engine job paints the lanes it was pinned to, so you can watch
// a blocking check take the P-cores while speculative pre-checks sit on the
// E-cores, and see cache hits land on the rail above without touching a core.

import type { EngineEvent, Priority, Topology } from "./types";
import { theme } from "./theme";

interface Seg {
  job: number;
  t0: number;
  t1: number | null;
}

interface JobInfo {
  agent: string;
  profile: string;
  priority: Priority;
  end?: "ok" | "fail" | "cancelled";
  phase?: string;
}

interface Mark {
  t: number;
  kind: "hit" | "coalesced" | "promoted";
  label: string;
}

const WINDOW_MS = 40_000;

function hash(n: number): number {
  let x = n * 2654435761;
  x ^= x >>> 15;
  return (x >>> 0) / 4294967295;
}

export class Lanes {
  private g: CanvasRenderingContext2D;
  private order: number[] = [];
  private label = new Map<number, string>();
  private perf = new Map<number, boolean>();
  private segs = new Map<number, Seg[]>();
  private cur = new Map<number, number>();
  private jobs = new Map<number, JobInfo>();
  private marks: Mark[] = [];
  private ends: { t: number; lanes: number[]; end: JobInfo["end"] }[] = [];
  private w = 1;
  private h = 1;
  private dpr = 1;
  private hoverY = -1;
  private hoverX = -1;
  private visible = true;
  /** Share of lanes busy right now; read by the resources view. */
  busy = 0;

  constructor(private canvas: HTMLCanvasElement) {
    this.g = canvas.getContext("2d")!;
    new ResizeObserver(() => this.resize()).observe(canvas.parentElement!);
    this.resize();
    canvas.addEventListener("pointermove", (e) => {
      this.hoverX = e.offsetX;
      this.hoverY = e.offsetY;
    });
    canvas.addEventListener("pointerleave", () => (this.hoverY = -1));
    const loop = () => {
      if (this.visible) this.draw();
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  show(on: boolean) {
    this.visible = on;
    if (on) this.resize();
  }

  get laneCount(): number {
    return this.order.length;
  }

  setTopology(t: Topology) {
    const byIndex = new Map(t.lanes.map((l) => [l.index, l]));
    this.order = t.fast_first.length ? t.fast_first.slice() : t.lanes.map((l) => l.index);
    let p = 0;
    let e = 0;
    for (const i of this.order) {
      const l = byIndex.get(i);
      const fast = l?.perf ?? true;
      this.perf.set(i, fast);
      this.label.set(i, `${fast ? "P" : "E"}${fast ? p++ : e++}${l?.sibling ? "ʹ" : ""}`);
      this.segs.set(i, []);
    }
  }

  private resize() {
    const r = this.canvas.parentElement!.getBoundingClientRect();
    if (r.width < 2) return;
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.w = Math.max(1, r.width);
    this.h = Math.max(1, r.height);
    this.canvas.width = Math.round(this.w * this.dpr);
    this.canvas.height = Math.round(this.h * this.dpr);
    this.canvas.style.width = `${this.w}px`;
    this.canvas.style.height = `${this.h}px`;
  }

  onEvent(e: EngineEvent) {
    const now = performance.now();
    switch (e.type) {
      case "job_queued":
        this.jobs.set(e.job, { agent: e.agent, profile: e.profile, priority: e.priority });
        break;
      case "promoted": {
        const j = this.jobs.get(e.job);
        if (j) j.priority = "Blocking";
        this.marks.push({ t: now, kind: "promoted", label: `#${e.job} promoted` });
        break;
      }
      case "job_phase": {
        const j = this.jobs.get(e.job);
        if (j) j.phase = e.phase;
        break;
      }
      case "lanes": {
        const next = new Map<number, number>();
        for (const [job, lanes] of e.map) for (const l of lanes) next.set(l, job);
        for (const lane of this.order) {
          const was = this.cur.get(lane);
          const is = next.get(lane);
          if (was === is) continue;
          const list = this.segs.get(lane)!;
          if (was !== undefined) {
            const s = list[list.length - 1];
            if (s && s.t1 === null) s.t1 = now;
          }
          if (is !== undefined) list.push({ job: is, t0: now, t1: null });
        }
        this.cur = next;
        this.busy = this.order.length ? next.size / this.order.length : 0;
        break;
      }
      case "job_finished": {
        const j = this.jobs.get(e.job);
        const end = e.cancelled ? "cancelled" : e.ok ? "ok" : "fail";
        if (j) j.end = end;
        const lanes: number[] = [];
        for (const [lane, job] of this.cur) {
          if (job !== e.job) continue;
          lanes.push(lane);
          const list = this.segs.get(lane)!;
          const s = list[list.length - 1];
          if (s && s.t1 === null) s.t1 = now;
        }
        for (const l of lanes) this.cur.delete(l);
        if (lanes.length) this.ends.push({ t: now, lanes, end });
        break;
      }
      case "cache_hit":
        this.marks.push({ t: now, kind: "hit", label: `${e.agent} hit, saved ${(e.saved_ms / 1000).toFixed(1)}s` });
        break;
      case "coalesced":
        this.marks.push({ t: now, kind: "coalesced", label: `${e.agent} joined #${e.job}` });
        break;
      default:
        break;
    }
  }

  private color(job: number, alpha: number): string {
    const j = this.jobs.get(job);
    const blocking = j?.priority !== "Speculative";
    const v = hash(job);
    const l = theme.light ? -14 : 0;
    if (blocking) return `hsla(${34 + v * 18}, 95%, ${60 + l + v * 10}%, ${alpha})`;
    return `hsla(${196 + v * 22}, 85%, ${58 + l + v * 8}%, ${alpha * 0.8})`;
  }

  private draw() {
    const g = this.g;
    const now = performance.now();
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.clearRect(0, 0, this.w, this.h);
    const n = this.order.length;
    if (n === 0) return;
    const gutter = 34;
    const rail = 16;
    const top = rail + 6;
    const rowH = Math.max(3, (this.h - top - 4) / n);
    const x0 = gutter;
    const span = this.w - gutter - 6;
    const tx = (t: number) => x0 + span * (1 - (now - t) / WINDOW_MS);
    const cutoff = now - WINDOW_MS;

    // second grid
    const ink = theme.light ? "20,24,32" : "255,255,255";
    g.strokeStyle = `rgba(${ink},0.06)`;
    g.lineWidth = 1;
    for (let s = 0; s <= WINDOW_MS / 1000; s += 5) {
      const x = Math.round(x0 + span * (1 - (s * 1000) / WINDOW_MS)) + 0.5;
      g.beginPath();
      g.moveTo(x, top);
      g.lineTo(x, this.h);
      g.stroke();
    }

    g.font = "500 9px 'Geist Mono Variable', ui-monospace, monospace";
    g.textBaseline = "middle";
    for (let r = 0; r < n; r++) {
      const lane = this.order[r];
      const y = top + r * rowH;
      const fast = this.perf.get(lane);
      g.fillStyle = r % 2 ? `rgba(${ink},0.012)` : `rgba(${ink},0.03)`;
      g.fillRect(x0, y, span, rowH - 1);
      if (rowH >= 8) {
        g.fillStyle = theme.light ? (fast ? "rgba(176,104,0,0.9)" : "rgba(30,100,190,0.8)") : fast ? "rgba(255,196,120,0.75)" : "rgba(120,190,255,0.6)";
        g.fillText(this.label.get(lane) ?? "", 4, y + rowH / 2);
      }
      const list = this.segs.get(lane)!;
      while (list.length && list[0].t1 !== null && list[0].t1 < cutoff) list.shift();
      for (const s of list) {
        const a = tx(Math.max(s.t0, cutoff));
        const b = tx(s.t1 ?? now);
        const live = s.t1 === null;
        g.fillStyle = this.color(s.job, live ? 0.95 : 0.5);
        g.fillRect(a, y + 1, Math.max(1, b - a), rowH - 3);
        if (live) {
          g.fillStyle = `rgba(${ink},0.8)`;
          g.fillRect(b - 1.5, y + 1, 1.5, rowH - 3);
        }
      }
    }

    // job ends: a tick across the lanes it held
    this.ends = this.ends.filter((e) => e.t > cutoff);
    for (const e of this.ends) {
      const x = tx(e.t);
      g.fillStyle = e.end === "ok" ? "rgba(80,225,160,0.9)" : e.end === "fail" ? "rgba(255,92,108,0.95)" : "rgba(150,150,160,0.7)";
      for (const l of e.lanes) {
        const r = this.order.indexOf(l);
        if (r < 0) continue;
        g.fillRect(x - 1, top + r * rowH, 2, rowH - 1);
      }
    }

    // cache rail
    g.fillStyle = `rgba(${ink},0.035)`;
    g.fillRect(x0, 2, span, rail);
    this.marks = this.marks.filter((m) => m.t > cutoff);
    for (const m of this.marks) {
      const x = tx(m.t);
      const age = (now - m.t) / 1000;
      const pop = Math.max(0, 1 - age * 2);
      g.fillStyle = m.kind === "hit" ? "rgba(80,225,160,0.95)" : m.kind === "coalesced" ? "rgba(115,215,255,0.95)" : "rgba(255,200,120,0.95)";
      const r = 3 + pop * 3;
      g.beginPath();
      g.moveTo(x, 10 - r);
      g.lineTo(x + r, 10);
      g.lineTo(x, 10 + r);
      g.lineTo(x - r, 10);
      g.closePath();
      g.fill();
    }
    g.fillStyle = "rgba(200,205,215,0.45)";
    g.fillText("cache", 2, 10);

    // hover readout
    if (this.hoverY >= 0) {
      let text = "";
      if (this.hoverY < top) {
        let best: Mark | null = null;
        let bd = 10;
        for (const m of this.marks) {
          const d = Math.abs(tx(m.t) - this.hoverX);
          if (d < bd) {
            bd = d;
            best = m;
          }
        }
        if (best) text = best.label;
      } else {
        const r = Math.floor((this.hoverY - top) / rowH);
        const lane = this.order[r];
        if (lane !== undefined) {
          const t = now - (1 - (this.hoverX - x0) / span) * WINDOW_MS;
          const s = this.segs.get(lane)!.find((s) => s.t0 <= t && (s.t1 ?? now) >= t);
          const j = s ? this.jobs.get(s.job) : undefined;
          text = s && j ? `${this.label.get(lane)}  #${s.job} ${j.agent} · ${j.profile} · ${j.priority.toLowerCase()}${j.phase ? ` · ${j.phase}` : ""}` : `${this.label.get(lane)} idle`;
        }
      }
      if (text) {
        g.font = "500 10px 'Geist Mono Variable', ui-monospace, monospace";
        const tw = g.measureText(text).width;
        const bx = Math.min(this.w - tw - 14, Math.max(4, this.hoverX + 12));
        const by = Math.min(this.h - 20, Math.max(2, this.hoverY - 24));
        g.fillStyle = theme.light ? "rgba(255,255,255,0.97)" : "rgba(14,15,18,0.94)";
        g.fillRect(bx, by, tw + 12, 18);
        g.fillStyle = theme.v("--text");
        g.fillText(text, bx + 6, by + 9);
      }
    }
  }
}
