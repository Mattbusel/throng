// What swarms learned about this project (lessons with measured effect) and
// the tools agents asked for. Lessons are shown to some agents and withheld
// from others at random; the bar is the measured change in success rate.

import { esc } from "../fmt";
import { store } from "../store";
import { host, transport } from "../transport";
import type { KnowledgeView as K, ToolRequest } from "../types";
import { ICONS, View } from "./common";

export class KnowledgeView extends View {
  readonly id = "knowledge";
  readonly title = "Knowledge";
  readonly icon = ICONS.knowledge;

  constructor() {
    super("knowledge-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Knowledge</span><span class="hint">what swarms learned about this project, measured</span></div><div class="kn-body scroll"><div id="klessons"></div><div id="ktools"></div></div>`;
    store.on(["knowledge", "tools", "run"], () => this.mark());
  }

  protected onShow(on: boolean) {
    if (on) {
      void store.loadKnowledge();
      void store.loadTools();
    }
  }

  render() {
    this.el.querySelector("#klessons")!.innerHTML = this.lessons(store.knowledge);
    this.el.querySelector("#ktools")!.innerHTML = this.tools(store.toolReqs);
    const f = this.el.querySelector<HTMLButtonElement>("#kforget");
    if (f)
      // Two clicks instead of confirm(): VS Code webviews block dialogs.
      f.onclick = async () => {
        const repo = store.run?.repo;
        if (!repo) return;
        if (f.dataset.armed !== "1") {
          f.dataset.armed = "1";
          f.textContent = "Click again to forget everything";
          window.setTimeout(() => {
            f.dataset.armed = "";
            f.textContent = "Forget this project";
          }, 4000);
          return;
        }
        await transport.call("forget", { repo });
        void store.loadKnowledge();
      };
    this.el.querySelectorAll<HTMLButtonElement>("[data-copy]").forEach(
      (b) =>
        (b.onclick = () => {
          host.copy(b.dataset.copy ?? "");
          b.textContent = "Copied";
        }),
    );
    this.el.querySelectorAll<HTMLButtonElement>("[data-tstatus]").forEach(
      (b) =>
        (b.onclick = async () => {
          await transport.call("tool_request", { id: b.dataset.tid, status: b.dataset.tstatus });
          void store.loadTools();
        }),
    );
  }

  private lessons(k: K | null): string {
    if (!k) return store.run?.repo ? `<div class="quiet">Loading…</div>` : `<div class="quiet">Start a swarm on a project and what the agents learn about it appears here.</div>`;
    const live = k.lessons.filter((l) => !l.retired);
    const rate = k.agents ? Math.round((100 * k.verified) / k.agents) : 0;
    const lesson = (l: K["lessons"][number]) => {
      const n = l.shown + l.held;
      const measured = n >= 4;
      const pct = Math.round(l.effect * 100);
      const w = Math.min(50, Math.abs(pct) / 2);
      const bar = measured
        ? `<span class="eff ${pct >= 0 ? "pos" : "neg"}"><i style="${pct >= 0 ? `left:50%;width:${w}%` : `right:50%;width:${w}%`}"></i></span><b class="${pct > 4 ? "pos" : pct < -4 ? "neg" : ""}">${pct > 0 ? "+" : ""}${pct}%</b>`
        : `<span class="new">new</span>`;
      return `<div class="lesson ${l.retired ? "retired" : ""}"><div class="lt">${esc(l.text)}</div><div class="lm">${bar}<span>${measured ? `shown ${l.shown_ok}/${l.shown} ok · withheld ${l.held_ok}/${l.held} ok` : `n=${n}`}</span><span>· ${esc(l.source)}${l.echoes ? ` · echoed ${l.echoes}x` : ""}</span></div></div>`;
    };
    const breaks = Object.entries(k.breaks ?? {}).slice(0, 10);
    return `<div class="strip">
        <div class="ro"><div class="rl">Agents worked here</div><div class="rv">${k.agents}</div></div>
        <div class="ro"><div class="rl">Verified</div><div class="rv">${rate}%</div></div>
        <div class="ro"><div class="rl">Lessons</div><div class="rv">${live.length}</div></div>
        <div class="ro"><div class="rl">Rounds</div><div class="rv">${k.cycles}</div></div></div>
      <div class="ksec">Lessons</div>
      ${live.map(lesson).join("") || `<div class="quiet">No lessons yet. Agents write them as they finish; Make better adds more after every round.</div>`}
      ${breaks.length ? `<div class="ksec">Fragile files</div>${breaks.map(([f, t]) => `<div class="frag"><code>${esc(f)}</code> broke ${Object.keys(t).slice(0, 4).map(esc).join(", ")}</div>`).join("")}` : ""}
      ${k.attempts.length ? `<div class="ksec">Recent attempts</div>${k.attempts.slice(0, 25).map((a) => `<div class="att ${a.outcome === "verified" ? "ok" : a.outcome === "failed" ? "bad" : ""}"><span>${esc(a.outcome)}</span> <b>${esc(a.agent)}</b> ${esc(a.reason || a.task).slice(0, 220)}</div>`).join("")}` : ""}
      <div class="kfoot"><code>${esc(k.dir)}</code><button class="ghost small" id="kforget">Forget this project</button></div>`;
  }

  private tools(reqs: ToolRequest[]): string {
    if (!reqs.length) return "";
    const row = (r: ToolRequest) => `<div class="treq ${r.status}">
      <div class="tr1"><b>${esc(r.name)}</b><span class="tst">${r.status === "open" ? "wanted" : r.status}</span><span class="votes">${r.asked_by.length} vote${r.asked_by.length === 1 ? "" : "s"}</span></div>
      ${r.reasons.slice(0, 3).map((w) => `<div class="why">${esc(w)}</div>`).join("")}
      ${r.install && r.status === "open" ? `<div class="inst"><code>${esc(r.install)}</code><button class="ghost small" data-copy="${esc(r.install)}">Copy</button></div>` : ""}
      ${r.status === "open" ? `<div class="tbtns"><button class="ghost small" data-tstatus="installed" data-tid="${esc(r.id)}">I installed it</button><button class="ghost small" data-tstatus="dismissed" data-tid="${esc(r.id)}">Dismiss</button></div>` : ""}
    </div>`;
    return `<div class="ksec">Tools agents asked for</div><p class="kexp">throng never installs anything itself. Install what you want; agents notice when it shows up on your PATH.</p>${reqs.map(row).join("")}`;
  }
}
