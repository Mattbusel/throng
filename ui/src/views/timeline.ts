// Execution timeline: one lane per agent, its states over time, a tick for
// every tool call (coloured by kind) and a bar for every check. The top rail is
// the model's token rate. Ctrl+wheel zooms, drag pans, click follows an agent.

import { clamp, esc } from "../fmt";
import { fmtT, niceTime } from "../charts";
import { isActive, store, toolKind, type AgentModel, type ToolKind } from "../store";
import { theme } from "../theme";
import type { AgentState } from "../types";
import { ICONS, View } from "./common";

const TOOL_VAR: Record<ToolKind, string> = { read: "--faint", search: "--cool", edit: "--warm", check: "--violet", talk: "--muted", other: "--muted" };

export class TimelineView extends View {
  readonly id = "timeline";
  readonly title = "Timeline";
  readonly icon = ICONS.timeline;
  private canvas: HTMLCanvasElement;
  private g: CanvasRenderingContext2D;
  private w = 1;
  private h = 1;
  private dpr = 1;
  private rows: AgentModel[] = [];
  private rowH = 14;
  private top = 74;
  private left = 92;
  private scroll = 0;
  private hx = -1;
  private hy = -1;
  private live = true;
  private v0 = 0;
  private v1 = 1;
  private raf = 0;

  constructor() {
    super("timeline-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Timeline</span><span class="legend" id="tleg"></span><span class="grow"></span><span class="hint">Ctrl+wheel zoom · drag pan</span><button class="ghost small on" id="tlive">Live</button></div><div class="tl-wrap"><canvas id="tlc"></canvas></div>`;
    this.canvas = this.el.querySelector("#tlc")!;
    this.g = this.canvas.getContext("2d")!;
    const leg = this.el.querySelector("#tleg")!;
    leg.innerHTML = (["read", "search", "edit", "check"] as ToolKind[]).map((k) => `<span><i class="tick" style="background:var(${TOOL_VAR[k]})"></i>${k}</span>`).join("") + `<span><i class="bar ok"></i>check passed</span><span><i class="bar bad"></i>check failed</span>`;
    new ResizeObserver(() => this.resize()).observe(this.canvas.parentElement!);
    const liveBtn = this.el.querySelector<HTMLButtonElement>("#tlive")!;
    liveBtn.onclick = () => {
      this.live = true;
      liveBtn.classList.add("on");
    };
    const stopLive = () => {
      this.live = false;
      liveBtn.classList.remove("on");
    };
    this.canvas.addEventListener("pointermove", (e) => {
      this.hx = e.offsetX;
      this.hy = e.offsetY;
      const r = this.rowAt(e.offsetY);
      this.canvas.style.cursor = drag ? "grabbing" : r >= 0 ? "pointer" : "default";
      if (drag) {
        const dt = ((e.clientX - drag.x) / (this.w - this.left - 16)) * (drag.v1 - drag.v0);
        this.v0 = drag.v0 - dt;
        this.v1 = drag.v1 - dt;
        if (Math.abs(e.clientX - drag.x) > 3) drag.moved = true;
      }
    });
    this.canvas.addEventListener("pointerleave", () => (this.hx = this.hy = -1));
    let drag: { x: number; v0: number; v1: number; moved: boolean } | null = null;
    this.canvas.addEventListener("pointerdown", (e) => {
      drag = { x: e.clientX, v0: this.v0, v1: this.v1, moved: false };
      this.canvas.setPointerCapture(e.pointerId);
    });
    this.canvas.addEventListener("pointerup", (e) => {
      if (drag?.moved) stopLive();
      else {
        const r = this.rowAt(e.offsetY);
        if (r >= 0) store.select(this.rows[r].id);
      }
      drag = null;
    });
    this.canvas.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        if (e.ctrlKey || e.metaKey) {
          stopLive();
          const f = clamp((e.offsetX - this.left) / (this.w - this.left - 16), 0, 1);
          const at = this.v0 + f * (this.v1 - this.v0);
          const k = Math.exp(e.deltaY * 0.0015);
          const span = clamp((this.v1 - this.v0) * k, 2000, 6 * 3600_000);
          this.v0 = at - f * span;
          this.v1 = this.v0 + span;
        } else {
          const max = Math.max(0, this.rows.length * this.rowH - (this.h - this.top - 8));
          this.scroll = clamp(this.scroll + e.deltaY, 0, max);
        }
      },
      { passive: false },
    );
  }

  protected onShow(on: boolean) {
    cancelAnimationFrame(this.raf);
    if (on) {
      this.resize();
      const loop = () => {
        this.draw();
        this.raf = requestAnimationFrame(loop);
      };
      this.raf = requestAnimationFrame(loop);
    }
  }

  render() {
    /* drawn every frame while visible */
  }

  private resize() {
    const r = this.canvas.parentElement!.getBoundingClientRect();
    if (r.width < 2) return;
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.w = r.width;
    this.h = r.height;
    this.canvas.width = Math.round(this.w * this.dpr);
    this.canvas.height = Math.round(this.h * this.dpr);
    this.canvas.style.width = `${this.w}px`;
    this.canvas.style.height = `${this.h}px`;
  }

  private rowAt(y: number): number {
    if (y < this.top) return -1;
    const r = Math.floor((y - this.top + this.scroll) / this.rowH);
    return r >= 0 && r < this.rows.length ? r : -1;
  }

  private draw() {
    const g = this.g;
    const { w, h } = this;
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.clearRect(0, 0, w, h);
    const ink = theme.light ? "20,24,32" : "255,255,255";
    const muted = theme.v("--muted");
    const text = theme.v("--text");
    const run = store.run;
    const now = store.clock();
    this.rows = store.list().sort((a, b) => roleRank(a) - roleRank(b) || a.idx - b.idx);
    const n = this.rows.length;
    if (!run) {
      g.fillStyle = muted;
      g.font = "13px 'Geist Variable', system-ui, sans-serif";
      g.fillText("Each agent gets a lane here: its states over time, a tick for every tool call and a bar for every check.", 24, 40);
      return;
    }
    const t0 = run.t0;
    const tEnd = run.t1 ?? now;
    if (this.live) {
      this.v0 = t0;
      this.v1 = Math.max(t0 + 10_000, tEnd + (run.t1 ? 0 : 2000));
    }
    const avail = h - this.top - 10;
    this.rowH = n ? clamp(Math.floor(avail / n), 5, 26) : 20;
    const labels = this.rowH >= 11;
    this.left = labels ? 92 : 16;
    const plotW = w - this.left - 16;
    const span = this.v1 - this.v0;
    const X = (t: number) => this.left + ((t - this.v0) / span) * plotW;

    // time grid and labels
    g.font = "500 9.5px 'Geist Mono Variable', ui-monospace, monospace";
    g.textBaseline = "middle";
    const step = niceTime(span / Math.max(3, plotW / 110));
    const first = Math.ceil((this.v0 - t0) / step) * step;
    for (let t = first; t0 + t <= this.v1; t += step) {
      const x = Math.round(X(t0 + t)) + 0.5;
      g.fillStyle = `rgba(${ink},0.06)`;
      g.fillRect(x, 14, 1, h - 14);
      g.fillStyle = muted;
      g.fillText(fmtT(t), x + 4, 8);
    }

    // token-rate rail
    const railTop = 20;
    const railH = 34;
    g.fillStyle = `rgba(${ink},0.025)`;
    g.fillRect(this.left, railTop, plotW, railH);
    const pts = store.series.filter((p) => p.t >= this.v0 - 2000 && p.t <= this.v1 + 2000);
    if (pts.length > 1) {
      const max = Math.max(1, ...pts.map((p) => p.tps));
      const cool = theme.rgb("--cool");
      g.beginPath();
      g.moveTo(X(pts[0].t), railTop + railH);
      for (const p of pts) g.lineTo(X(p.t), railTop + railH - (p.tps / max) * (railH - 4));
      g.lineTo(X(pts[pts.length - 1].t), railTop + railH);
      g.closePath();
      g.fillStyle = `rgba(${cool.map((v) => Math.round(v * 255)).join(",")},0.18)`;
      g.fill();
      g.beginPath();
      pts.forEach((p, i) => (i ? g.lineTo : g.moveTo).call(g, X(p.t), railTop + railH - (p.tps / max) * (railH - 4)));
      g.strokeStyle = `rgba(${cool.map((v) => Math.round(v * 255)).join(",")},0.9)`;
      g.lineWidth = 1.2;
      g.stroke();
      g.fillStyle = muted;
      g.fillText(`${Math.round(max)} tok/s`, this.left + 4, railTop + 8);
    }
    g.fillStyle = muted;
    if (labels) g.fillText("model", 12, railTop + railH / 2);
    // round markers
    for (const r of store.rounds) {
      const x = X(r.t);
      if (x < this.left || x > w) continue;
      g.fillStyle = theme.v("--violet");
      g.fillRect(Math.round(x), railTop, 1.5, h - railTop);
      g.fillText(`round ${r.n}`, x + 4, railTop + railH + 8);
    }

    g.save();
    g.beginPath();
    g.rect(0, this.top - 2, w, h - this.top + 2);
    g.clip();
    const gap = this.rowH >= 9 ? 3 : 1;
    const hoverRow = this.rowAt(this.hy);
    for (let i = 0; i < n; i++) {
      const y = this.top + i * this.rowH - this.scroll;
      if (y + this.rowH < this.top - 2 || y > h) continue;
      const a = this.rows[i];
      const bh = this.rowH - gap;
      if (i === hoverRow || a.id === store.selected) {
        g.fillStyle = `rgba(${ink},${a.id === store.selected ? 0.08 : 0.04})`;
        g.fillRect(0, y - gap / 2, w, this.rowH);
      }
      for (let s = 0; s < a.segs.length; s++) {
        const seg = a.segs[s];
        const end = s + 1 < a.segs.length ? a.segs[s + 1].t0 : (a.t1 ?? run.t1 ?? now);
        if (end < this.v0 || seg.t0 > this.v1) continue;
        const x0 = X(Math.max(seg.t0, this.v0));
        const x1 = Math.max(x0 + 1, X(Math.min(end, this.v1)));
        // Model time is a thin band; tool and check bursts fill the lane; idle is a hairline.
        const quiet = seg.state === "queued" || seg.state === "done" || seg.state === "stopped";
        const hh = quiet ? Math.max(1, bh * 0.12) : seg.state === "thinking" ? Math.max(2, bh * 0.36) : bh;
        g.fillStyle = theme.stateCss(seg.state, quiet ? 0.5 : seg.state === "thinking" ? 0.7 : 0.9);
        g.beginPath();
        g.roundRect(x0, y + (bh - hh) / 2, Math.max(seg.state === "thinking" || quiet ? 0 : 2, x1 - x0), hh, Math.min(3, hh / 2));
        g.fill();
      }
      if (bh >= 7) {
        for (const c of a.calls) {
          if (c.t < this.v0 || c.t > this.v1) continue;
          g.fillStyle = theme.v(TOOL_VAR[toolKind(c.name)]);
          const x = Math.round(X(c.t));
          g.fillRect(x - 1, y + bh * 0.12, 2.5, bh * 0.76);
          if (c.ok === false) {
            g.fillStyle = theme.v("--bad");
            g.fillRect(x - 1, y + bh * 0.12, 2.5, 2.5);
          }
        }
      }
      for (const c of a.checks) {
        if (c.t < this.v0 || c.t > this.v1) continue;
        g.fillStyle = theme.v(c.ok ? "--ok" : "--bad");
        g.fillRect(Math.round(X(c.t)) - 1, y - 1, 2.5, bh + 2);
      }
      if (a.t1 && a.t1 >= this.v0 && a.t1 <= this.v1 && bh >= 6) {
        g.fillStyle = theme.stateCss(a.state);
        g.beginPath();
        g.arc(X(a.t1), y + bh / 2, Math.min(4, bh / 2.2), 0, Math.PI * 2);
        g.fill();
      }
      if (labels) {
        g.fillStyle = theme.stateCss(a.state);
        g.beginPath();
        g.arc(14, y + bh / 2, 3, 0, Math.PI * 2);
        g.fill();
        g.fillStyle = a.id === store.selected ? text : muted;
        g.font = `${a.id === store.selected ? 600 : 500} 10px 'Geist Mono Variable', ui-monospace, monospace`;
        g.fillText(a.id, 24, y + bh / 2);
      }
    }
    g.restore();

    // now line
    if (!run.t1) {
      const x = X(now);
      g.fillStyle = theme.v("--accent");
      g.fillRect(Math.round(x), 14, 1.5, h - 14);
    }
    // crosshair and readout
    if (this.hx > this.left && this.hy > railTop) {
      const t = this.v0 + ((this.hx - this.left) / plotW) * span;
      g.fillStyle = `rgba(${ink},0.25)`;
      g.fillRect(Math.round(this.hx), 14, 1, h - 14);
      let label = fmtT(t - t0);
      if (hoverRow >= 0) {
        const a = this.rows[hoverRow];
        let st: AgentState = a.segs[0]?.state ?? "queued";
        for (const s of a.segs) if (s.t0 <= t) st = s.state;
        const near = a.calls.reduce<{ d: number; name: string } | null>((best, c) => {
          const d = Math.abs(X(c.t) - this.hx);
          return d < 6 && (!best || d < best.d) ? { d, name: c.name } : best;
        }, null);
        label = `${a.id} · ${st}${near ? ` · ${near.name}` : ""} · ${fmtT(t - t0)}${a.task && !isActive(st) ? "" : ""}`;
      }
      g.font = "500 11px 'Geist Variable', system-ui, sans-serif";
      const tw = g.measureText(label).width;
      const bx = Math.min(this.hx + 12, w - tw - 22);
      const by = clamp(this.hy - 28, this.top, h - 26);
      g.fillStyle = theme.light ? "rgba(255,255,255,0.97)" : "rgba(16,18,22,0.95)";
      g.strokeStyle = theme.v("--line-2");
      g.beginPath();
      g.roundRect(bx, by, tw + 16, 22, 5);
      g.fill();
      g.stroke();
      g.fillStyle = text;
      g.fillText(label, bx + 8, by + 11.5);
    }
    void esc;
  }
}

function roleRank(a: AgentModel): number {
  return a.role === "planner" ? 0 : a.role === "reflector" ? 2 : 1;
}
