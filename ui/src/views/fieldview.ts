// The signature view: the Swarm Field, with the welcome when nothing runs and a
// banner when a change is ready to review.

import { Field } from "../field";
import { esc, plural } from "../fmt";
import { isActive, prose, store } from "../store";
import { theme } from "../theme";
import { STATE_BY_CODE, type AgentState } from "../types";
import { diffStat, ICONS, View } from "./common";

const SHOWN: AgentState[] = ["queued", "thinking", "tool", "checking", "verified", "failed", "blocked"];

/** Wire a Field to the store: frames, flights, idle, memory, hover text. */
export function bindField(field: Field) {
  store.onFieldFrame((f) => {
    field.setAgents(f.ids);
    field.setStates(f.states);
    field.setActivity(f.activity);
  });
  store.onFly((agent, kind) => field.fly(agent, kind));
  const sync = () => {
    field.setIdle(!store.run);
    if (!store.running) {
      // Finished or attached late: draw from the model instead of live frames.
      const list = store.list();
      field.setAgents(list.map((a) => a.id));
      field.setStates(list.map((a) => String.fromCharCode(48 + Math.max(0, STATE_BY_CODE.indexOf(a.state)))).join(""));
    }
  };
  store.on(["run", "agents"], sync);
  store.on("metrics", () => (field.jobs = store.metrics?.jobs_running ?? 0));
  store.on("knowledge", () => field.setMemory(store.knowledge?.lessons.filter((l) => !l.retired).length ?? 0));
  store.on("select", () => field.select(store.selected));
  field.onSelect = (id) => store.select(id);
  field.label = (id) => {
    const a = store.agents.get(id);
    if (!a) return "";
    const tool = a.lastTool.split(" ")[0];
    if (a.state === "tool" || a.state === "checking") return a.lastTool;
    if (a.state === "thinking") return `step ${a.steps}${tool ? ` · ${tool}` : ""}`;
    if (a.state === "verified" || a.state === "done") return a.files ? `${a.files} files +${a.added} −${a.removed}` : a.state;
    if (a.state === "failed") return `failed · ${a.checks.length} checks`;
    return a.state;
  };
  field.describe = (id) => {
    const a = store.agents.get(id);
    if (!a) return "";
    if (a.state === "tool" || a.state === "checking") return a.lastTool;
    if (isActive(a.state)) return prose(a.tail).split("\n").filter(Boolean).pop()?.slice(-80) ?? a.task;
    return a.summary || a.task;
  };
  sync();
}

export class FieldView extends View {
  readonly id = "field";
  readonly title = "Field";
  readonly icon = ICONS.field;
  readonly field: Field;
  onReview: () => void = () => {};

  constructor() {
    super("field-view");
    this.el.innerHTML = `<canvas class="fc"></canvas><canvas class="fu"></canvas>
      <div class="hero" id="hero">
        <h1>A swarm of agents,<br><em>one engine underneath.</em></h1>
        <p>Type a goal below. throng sends agents at it in parallel, runs every attempt through your real build and tests, and hands you only the change that passed.</p>
        <ul class="hero-points"><li><b>Your keys or local models.</b> No token markup.</li><li><b>One shared engine.</b> Twenty agents do not cost twenty cold builds.</li><li><b>Nothing changes</b> in your files until you apply.</li></ul>
      </div>
      <div class="legend" id="flegend"></div>
      <button class="fbanner" id="fbanner" hidden></button>`;
    this.field = new Field(this.el.querySelector(".fc")!, this.el.querySelector(".fu")!);
    bindField(this.field);
    this.el.querySelector<HTMLButtonElement>("#fbanner")!.onclick = () => this.onReview();
    store.on(["run", "result", "agents"], () => this.mark());
    theme.onChange(() => this.mark());
  }

  protected onShow(on: boolean) {
    this.field.show(on);
  }

  render() {
    const idle = !store.run;
    this.el.querySelector<HTMLElement>("#hero")!.hidden = !idle;
    this.el.classList.toggle("idle", idle);
    const counts = new Map<AgentState, number>();
    for (const a of store.agents.values()) counts.set(a.state, (counts.get(a.state) ?? 0) + 1);
    this.el.querySelector("#flegend")!.innerHTML = idle
      ? ""
      : SHOWN.map((s) => `<span class="${counts.get(s) ? "" : "zero"}"><i style="background:${theme.stateCss(s)}"></i>${s}<b>${counts.get(s) ?? 0}</b></span>`).join("");
    const banner = this.el.querySelector<HTMLButtonElement>("#fbanner")!;
    const r = store.result;
    if (r && !store.running) {
      const ds = store.patchText ? diffStat(store.patchText) : null;
      const ok = !!r.verified?.ok && !!ds;
      banner.hidden = false;
      banner.className = `fbanner ${ok ? "ok" : "none"}`;
      banner.innerHTML = ok
        ? `<span class="vb">${ICONS.check}</span><span><b>Verified change ready</b> ${plural(ds!.files, "file")} <i class="add">+${ds!.add}</i> <i class="del">−${ds!.del}</i>${r.winner ? ` · from ${esc(r.winner)}` : ""}${r.applied ? " · applied" : ""}</span><span class="go">Review →</span>`
        : `<span class="vb">${ICONS.x}</span><span><b>${esc(r.status)}</b> ${esc(r.summary.split("\n")[0]).slice(0, 120)}</span><span class="go">Details →</span>`;
    } else banner.hidden = true;
  }
}
