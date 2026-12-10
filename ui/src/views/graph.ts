// The task graph: goal, rounds, planners, work items, agents, merges and the
// result as one left-to-right graph that grows as the swarm runs. Nodes update
// in place (no rebuild), so flowing edges keep moving. Click an agent to
// inspect it; drag to pan, Ctrl+wheel to zoom, double-click to fit.

import { esc, fmtInt } from "../fmt";
import { isActive, store, type AgentModel } from "../store";
import { theme } from "../theme";
import { ICONS, View } from "./common";

const NS = "http://www.w3.org/2000/svg";

type Col = "goal" | "plan" | "task" | "agent" | "merge" | "learn" | "result";
const COLS: Col[] = ["goal", "plan", "task", "agent", "merge", "learn", "result"];
const WIDTH: Record<Col, number> = { goal: 230, plan: 170, task: 250, agent: 204, merge: 160, learn: 160, result: 220 };
const GAP = 56;
const ROW = 30;

interface GNode {
  id: string;
  col: Col;
  y: number;
  h: number;
  kind: Col;
  label: string;
  sub: string;
  state: string;
  agent?: string;
}

interface GEdge {
  id: string;
  from: string;
  to: string;
  cls: string;
}

export class GraphView extends View {
  readonly id = "graph";
  readonly title = "Graph";
  readonly icon = ICONS.graph;
  private svg: SVGSVGElement;
  private root: SVGGElement;
  private edgesG: SVGGElement;
  private nodesG: SVGGElement;
  private nodes = new Map<string, SVGGElement>();
  private edges = new Map<string, SVGPathElement>();
  private tx = 30;
  private ty = 30;
  private k = 1;
  private fitted = false;
  private size = { w: 0, h: 0 };
  private last = 0;
  private hoverAgent: string | null = null;

  constructor() {
    super("graph-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Task graph</span><span class="hint" id="gsum"></span><span class="grow"></span><button class="ghost small" id="gfit">Fit</button></div><div class="graph-wrap"><svg class="graph" id="gsvg"></svg></div>`;
    this.svg = this.el.querySelector<SVGSVGElement>("#gsvg")!;
    this.root = document.createElementNS(NS, "g");
    this.edgesG = document.createElementNS(NS, "g");
    this.nodesG = document.createElementNS(NS, "g");
    this.root.append(this.edgesG, this.nodesG);
    this.svg.appendChild(this.root);
    this.el.querySelector<HTMLButtonElement>("#gfit")!.onclick = () => this.fit();
    this.svg.addEventListener("dblclick", () => this.fit());
    let drag: { x: number; y: number; tx: number; ty: number } | null = null;
    this.svg.addEventListener("pointerdown", (e) => {
      if ((e.target as Element).closest("[data-agent]")) return;
      drag = { x: e.clientX, y: e.clientY, tx: this.tx, ty: this.ty };
      this.svg.setPointerCapture(e.pointerId);
      this.svg.classList.add("dragging");
    });
    this.svg.addEventListener("pointermove", (e) => {
      if (!drag) return;
      this.tx = drag.tx + e.clientX - drag.x;
      this.ty = drag.ty + e.clientY - drag.y;
      this.fitted = true;
      this.apply();
    });
    const end = () => {
      drag = null;
      this.svg.classList.remove("dragging");
    };
    this.svg.addEventListener("pointerup", end);
    this.svg.addEventListener("pointercancel", end);
    this.svg.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        if (e.ctrlKey || e.metaKey) {
          const r = this.svg.getBoundingClientRect();
          const mx = e.clientX - r.left;
          const my = e.clientY - r.top;
          const k2 = Math.max(0.2, Math.min(2.5, this.k * Math.exp(-e.deltaY * 0.0015)));
          this.tx = mx - ((mx - this.tx) * k2) / this.k;
          this.ty = my - ((my - this.ty) * k2) / this.k;
          this.k = k2;
        } else {
          this.tx -= e.deltaX;
          this.ty -= e.deltaY;
        }
        this.fitted = true;
        this.apply();
      },
      { passive: false },
    );
    this.svg.addEventListener("click", (e) => {
      const a = (e.target as Element).closest("[data-agent]") as SVGGElement | null;
      if (a) store.select(a.dataset.agent!);
    });
    this.svg.addEventListener("pointerover", (e) => {
      const a = (e.target as Element).closest("[data-agent]") as SVGGElement | null;
      const id = a?.dataset.agent ?? null;
      if (id !== this.hoverAgent) {
        this.hoverAgent = id;
        this.highlight();
      }
    });
    store.on(["agents", "run", "result", "select"], () => this.mark());
    store.on("run", () => {
      if (!store.agents.size) {
        this.fitted = false;
        this.nodes.forEach((n) => n.remove());
        this.edges.forEach((n) => n.remove());
        this.nodes.clear();
        this.edges.clear();
      }
    });
    theme.onChange(() => this.mark());
  }

  protected onShow(on: boolean) {
    if (on) this.fitted = false;
  }

  render() {
    const now = performance.now();
    if (now - this.last < 200) {
      window.setTimeout(() => this.mark(), 220);
      return;
    }
    this.last = now;
    const { nodes, edges, w, h } = this.layout();
    this.size = { w, h };
    const sum = this.el.querySelector("#gsum")!;
    const c = store.counts();
    sum.textContent = store.run ? `${c.total} agents · ${c.alive} working · ${c.verified} verified · ${c.failed} failed` : "";
    if (!store.run) {
      this.nodesG.innerHTML = "";
      this.edgesG.innerHTML = "";
      this.nodes.clear();
      this.edges.clear();
      if (!this.svg.querySelector(".gempty")) {
        const t = document.createElementNS(NS, "text");
        t.setAttribute("class", "gempty");
        t.setAttribute("x", "40");
        t.setAttribute("y", "60");
        t.textContent = "The plan appears here as the swarm runs: goal, work items, agents, merges, result.";
        this.svg.appendChild(t);
      }
      return;
    }
    this.svg.querySelector(".gempty")?.remove();
    const xOf = this.columns(nodes);
    const pos = new Map<string, { x: number; y: number; w: number; h: number }>();
    const seen = new Set<string>();
    for (const n of nodes) {
      const x = xOf.get(n.col)!;
      const wd = WIDTH[n.col];
      pos.set(n.id, { x, y: n.y, w: wd, h: n.h });
      seen.add(n.id);
      let g = this.nodes.get(n.id);
      if (!g) {
        g = document.createElementNS(NS, "g");
        g.classList.add("gn", `gn-${n.kind}`, "born");
        if (n.agent) g.dataset.agent = n.agent;
        g.innerHTML = `<rect class="box" rx="7"/><circle class="dot" r="4"/><foreignObject class="fo"><div xmlns="http://www.w3.org/1999/xhtml" class="gl"><b></b><span></span></div></foreignObject>`;
        g.setAttribute("transform", `translate(${x},${n.y})`);
        this.nodesG.appendChild(g);
        this.nodes.set(n.id, g);
        window.setTimeout(() => g!.classList.remove("born"), 600);
      }
      g.setAttribute("transform", `translate(${x},${n.y})`);
      g.setAttribute("class", `gn gn-${n.kind} st-${n.state}${n.agent && n.agent === store.selected ? " sel" : ""}${g.classList.contains("born") ? " born" : ""}`);
      const rect = g.querySelector("rect")!;
      rect.setAttribute("width", String(wd));
      rect.setAttribute("height", String(n.h));
      const dot = g.querySelector("circle")!;
      dot.setAttribute("cx", "12");
      dot.setAttribute("cy", String(Math.min(n.h / 2, 13)));
      dot.style.fill = n.kind === "agent" || n.kind === "plan" || n.kind === "learn" ? theme.stateCss(n.state as never) : "";
      const fo = g.querySelector("foreignObject")!;
      const dotted = n.kind === "agent" || n.kind === "plan" || n.kind === "learn";
      fo.setAttribute("x", dotted ? "22" : "12");
      fo.setAttribute("y", "0");
      fo.setAttribute("width", String(wd - (dotted ? 28 : 20)));
      fo.setAttribute("height", String(n.h));
      const b = fo.querySelector("b")!;
      const s = fo.querySelector("span")!;
      if (b.textContent !== n.label) b.textContent = n.label;
      if (s.textContent !== n.sub) s.textContent = n.sub;
    }
    for (const [id, g] of this.nodes) {
      if (!seen.has(id)) {
        g.remove();
        this.nodes.delete(id);
      }
    }
    const seenE = new Set<string>();
    for (const e of edges) {
      const a = pos.get(e.from);
      const b = pos.get(e.to);
      if (!a || !b) continue;
      seenE.add(e.id);
      let p = this.edges.get(e.id);
      if (!p) {
        p = document.createElementNS(NS, "path");
        this.edgesG.appendChild(p);
        this.edges.set(e.id, p);
      }
      const x1 = a.x + a.w;
      const y1 = a.y + Math.min(a.h / 2, 13);
      const x2 = b.x;
      const y2 = b.y + Math.min(b.h / 2, 13);
      const mx = (x1 + x2) / 2;
      p.setAttribute("d", `M${x1},${y1} C${mx},${y1} ${mx},${y2} ${x2},${y2}`);
      p.setAttribute("class", `ge ${e.cls}`);
      p.dataset.from = e.from;
      p.dataset.to = e.to;
    }
    for (const [id, p] of this.edges) {
      if (!seenE.has(id)) {
        p.remove();
        this.edges.delete(id);
      }
    }
    if (!this.fitted) this.fit();
    else this.apply();
    this.highlight();
  }

  private columns(nodes: GNode[]): Map<Col, number> {
    const used = new Set(nodes.map((n) => n.col));
    const x = new Map<Col, number>();
    let cur = 0;
    for (const c of COLS) {
      if (!used.has(c)) continue;
      x.set(c, cur);
      cur += WIDTH[c] + GAP;
    }
    return x;
  }

  private fit() {
    const r = this.svg.getBoundingClientRect();
    if (!r.width || !this.size.w) return;
    const xs = this.columns([...this.nodes.keys()].map((id) => ({ col: this.colOf(id) }) as GNode));
    let w = 0;
    for (const [c, x] of xs) w = Math.max(w, x + WIDTH[c]);
    w = w || this.size.w;
    const k = Math.min(1.15, Math.max(0.25, Math.min((r.width - 48) / Math.max(w, 1), (r.height - 48) / Math.max(this.size.h, 1))));
    this.k = k;
    this.tx = (r.width - w * k) / 2;
    this.ty = Math.max(24, (r.height - this.size.h * k) / 2);
    this.fitted = true;
    this.apply();
  }

  private colOf(id: string): Col {
    const g = this.nodes.get(id);
    for (const c of COLS) if (g?.classList.contains(`gn-${c}`)) return c;
    return "agent";
  }

  private apply() {
    this.root.setAttribute("transform", `translate(${this.tx},${this.ty}) scale(${this.k})`);
  }

  /** Light up the path through the hovered or selected agent. */
  private highlight() {
    const id = this.hoverAgent ?? store.selected;
    const key = id ? `a:${id}` : null;
    const on = new Set<string>();
    if (key) {
      on.add(key);
      // walk edges backwards and forwards one hop each way, then back to the goal
      let frontier = [key];
      for (let i = 0; i < 6; i++) {
        const next: string[] = [];
        for (const p of this.edges.values()) if (frontier.includes(p.dataset.to!)) next.push(p.dataset.from!);
        next.forEach((n) => on.add(n));
        frontier = next;
      }
      for (const p of this.edges.values()) if (p.dataset.from === key) on.add(p.dataset.to!);
    }
    this.svg.classList.toggle("focus", !!key);
    for (const [nid, g] of this.nodes) g.classList.toggle("hot", on.has(nid));
    for (const p of this.edges.values()) p.classList.toggle("hot", on.has(p.dataset.from!) && on.has(p.dataset.to!));
  }

  private layout(): { nodes: GNode[]; edges: GEdge[]; w: number; h: number } {
    const run = store.run;
    const nodes: GNode[] = [];
    const edges: GEdge[] = [];
    if (!run) return { nodes, edges, w: 0, h: 0 };
    const agents = store.list();
    const result = store.result;
    const rounds = new Map<number, AgentModel[]>();
    for (const a of agents) {
      if (!rounds.has(a.round)) rounds.set(a.round, []);
      rounds.get(a.round)!.push(a);
    }
    const sorted = [...rounds.keys()].sort((a, b) => a - b);
    let y = 0;
    const goalId = "goal";
    let prevTail: string | null = null;
    const agentNode = (a: AgentModel, yy: number): GNode => ({
      id: `a:${a.id}`,
      col: a.role === "planner" ? "plan" : a.role === "reflector" ? "learn" : "agent",
      kind: a.role === "planner" ? "plan" : a.role === "reflector" ? "learn" : "agent",
      y: yy,
      h: 26,
      label: a.id,
      sub: a.state === "queued" ? "queued" : isActive(a.state) ? `${a.state} · step ${a.steps}` : `${a.state}${a.checks.length ? ` · ${a.checks.filter((c) => c.ok).length}/${a.checks.length} checks` : ""}${a.tokens ? ` · ${fmtInt(a.tokens)} tok` : ""}`,
      state: a.state,
      agent: a.id,
    });
    const edgeCls = (a: AgentModel) => (isActive(a.state) ? "live" : a.state === "verified" ? "ok" : a.state === "failed" ? "bad" : a.state === "queued" ? "idle" : "done");
    for (const r of sorted) {
      const list = rounds.get(r)!;
      const planners = list.filter((a) => a.role === "planner");
      const learners = list.filter((a) => a.role === "reflector");
      const workers = list.filter((a) => a.role !== "planner" && a.role !== "reflector");
      // Work items: distinct tasks. When every worker shares the goal (fan-out), skip the item column.
      const byTask = new Map<string, AgentModel[]>();
      for (const a of workers) {
        const k = a.task.trim() || run.goal;
        if (!byTask.has(k)) byTask.set(k, []);
        byTask.get(k)!.push(a);
      }
      const sameAsGoal = byTask.size === 1 && [...byTask.keys()][0].slice(0, 120) === run.goal.slice(0, 120);
      const bandTop = y;
      let ty = y;
      const taskIds: string[] = [];
      let ti = 0;
      for (const [task, all] of byTask) {
        const tid = `t:${r}:${ti++}`;
        // Big swarms: draw the agents that matter (working, verified) and fold the rest into one node.
        const CAP = 48;
        const ws = all.length > CAP ? all.filter((a) => isActive(a.state) || a.state === "verified").slice(0, CAP - 1) : all;
        const folded = all.length - ws.length;
        const hgt = Math.max(54, (ws.length + (folded ? 1 : 0)) * ROW - 4);
        if (!sameAsGoal) {
          const ver = all.filter((a) => a.state === "verified").length;
          const live = all.filter((a) => isActive(a.state)).length;
          nodes.push({ id: tid, col: "task", kind: "task", y: ty, h: hgt, label: task.split("\n")[0].slice(0, 160), sub: `${all.length} agent${all.length === 1 ? "" : "s"}${live ? ` · ${live} working` : ""}${ver ? ` · ${ver} verified` : ""}`, state: ver ? "verified" : live ? "thinking" : all.every((a) => a.state === "failed") ? "failed" : "queued" });
          taskIds.push(tid);
        }
        const from = sameAsGoal ? (planners[0] ? `a:${planners[0].id}` : goalId) : tid;
        ws.forEach((a, i) => {
          const n = agentNode(a, ty + i * ROW);
          nodes.push(n);
          edges.push({ id: `${from}>${n.id}`, from, to: n.id, cls: edgeCls(a) });
        });
        if (folded) {
          const rest = all.filter((a) => !ws.includes(a));
          const q = rest.filter((a) => a.state === "queued").length;
          const f = rest.filter((a) => a.state === "failed").length;
          const fid = `fold:${tid}`;
          nodes.push({ id: fid, col: "agent", kind: "agent", y: ty + ws.length * ROW, h: 26, label: `+${folded}`, sub: `${q} queued · ${f} failed · ${folded - q - f} other`, state: "queued" });
          edges.push({ id: `${from}>${fid}`, from, to: fid, cls: "idle" });
        }
        ty += hgt + 14;
      }
      const bandH = Math.max(ty - bandTop - 14, 54);
      planners.forEach((p, i) => {
        const n = agentNode(p, bandTop + i * ROW);
        n.sub = `round ${r || 1} plan · ${p.state}`;
        nodes.push(n);
        edges.push({ id: `${prevTail ?? goalId}>${n.id}`, from: prevTail ?? goalId, to: n.id, cls: edgeCls(p) });
        for (const t of taskIds) edges.push({ id: `${n.id}>${t}`, from: n.id, to: t, cls: "done" });
      });
      if (!planners.length) for (const t of taskIds) edges.push({ id: `${goalId}>${t}`, from: goalId, to: t, cls: "done" });
      // the merge (or winner pick) of this round
      const mid = `m:${r}`;
      const ver = workers.filter((a) => a.state === "verified");
      const finished = workers.length > 0 && workers.every((a) => a.state !== "queued" && !isActive(a.state));
      const merged = store.merges.length > 0;
      nodes.push({
        id: mid, col: "merge", kind: "merge", y: bandTop + bandH / 2 - 27, h: 54,
        label: run.pattern === "fanout" ? "Pick the winner" : "Verify and merge",
        sub: ver.length ? `${ver.length} verified${result?.winner ? ` · ${result.winner} won` : ""}` : finished ? "nothing verified" : "waiting for agents",
        state: ver.length ? "verified" : finished ? "failed" : merged ? "done" : "queued",
      });
      for (const a of workers) if (a.state === "verified" || isActive(a.state) || a.state === "checking") edges.push({ id: `a:${a.id}>${mid}`, from: `a:${a.id}`, to: mid, cls: a.state === "verified" ? "ok" : "live faint" });
      learners.forEach((l, i) => {
        const n = agentNode(l, bandTop + bandH / 2 - 13 + i * ROW);
        n.sub = `learn · ${l.state}`;
        nodes.push(n);
        edges.push({ id: `${mid}>${n.id}`, from: mid, to: n.id, cls: edgeCls(l) });
      });
      prevTail = learners.length ? `a:${learners[learners.length - 1].id}` : mid;
      y = bandTop + bandH + 40;
    }
    const totalH = Math.max(y - 40, 60);
    const goalH = 96;
    nodes.push({ id: goalId, col: "goal", kind: "goal", y: Math.max(0, totalH / 2 - goalH / 2), h: goalH, label: run.goal.split("\n")[0].slice(0, 220) || "(goal)", sub: `${run.pattern} · ${run.provider}/${run.model}`, state: store.running ? "thinking" : "done" });
    if (prevTail) {
      const st = result?.status ?? run.status;
      const ok = st === "verified";
      nodes.push({
        id: "result", col: "result", kind: "result", y: Math.max(0, totalH / 2 - 36), h: 72,
        label: result ? (ok ? "Verified change" : st) : store.running ? "Running" : st,
        sub: result ? `${result.verified_agents}/${result.agents} verified${result.verified ? ` · ${result.verified.units.reduce((a, u) => a + u.passed, 0)} tests pass` : ""}` : "",
        state: result ? (ok ? "verified" : "failed") : "queued",
      });
      edges.push({ id: `${prevTail}>result`, from: prevTail, to: "result", cls: result ? (ok ? "ok" : "bad") : "idle" });
    }
    let w = 0;
    for (const c of COLS) if (nodes.some((n) => n.col === c)) w += WIDTH[c] + GAP;
    return { nodes, edges, w: w - GAP, h: totalH };
  }
}

export const graphIcon = ICONS.graph;
export const _esc = esc;
