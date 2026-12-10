// The activity stream: every agent's reasoning as it streams, its tool calls
// with results, check results from the engine, and swarm events, in one
// timeline. Rendered incrementally so token streams stay cheap.

import { esc, fmtInt, h, plural } from "../fmt";
import { prose, store, toolKind, toolPath, type StreamEntry } from "../store";
import { theme } from "../theme";
import { checkLine, ICONS, miniDiff, time, unitTable, View } from "./common";

type Filter = "all" | "reason" | "tools" | "checks" | "events";
const FILTERS: [Filter, string][] = [
  ["all", "All"],
  ["reason", "Reasoning"],
  ["tools", "Tools"],
  ["checks", "Checks"],
  ["events", "Events"],
];

function matches(e: StreamEntry, f: Filter): boolean {
  switch (f) {
    case "all":
      return true;
    case "reason":
      return e.kind === "text";
    case "tools":
      return e.kind === "tool";
    case "checks":
      return e.kind === "check" || e.kind === "done";
    case "events":
      return e.kind !== "text" && e.kind !== "tool";
  }
}

/** A list of stream entries bound to a scrolling element. */
export class StreamList {
  private rendered = new Map<number, { el: HTMLElement; rev: number }>();
  private key = "";
  private stick = true;
  onJump: (stuck: boolean) => void = () => {};

  constructor(
    readonly el: HTMLElement,
    private opts: { compact?: boolean; agent?: () => string | null; filter?: () => Filter; max?: number } = {},
  ) {
    el.addEventListener("scroll", () => {
      const s = el.scrollTop + el.clientHeight >= el.scrollHeight - 40;
      if (s !== this.stick) {
        this.stick = s;
        this.onJump(s);
      }
    });
    el.addEventListener("click", (ev) => {
      const t = ev.target as HTMLElement;
      const who = t.closest("[data-agent]") as HTMLElement | null;
      if (who && !this.opts.agent?.()) {
        store.select(who.dataset.agent!);
        return;
      }
      const fold = t.closest(".fold") as HTMLElement | null;
      if (fold && !t.closest("pre, a, button")) fold.classList.toggle("open");
      const say = t.closest(".say") as HTMLElement | null;
      if (say) say.classList.toggle("full");
    });
  }

  toBottom() {
    this.stick = true;
    this.el.scrollTop = this.el.scrollHeight;
    this.onJump(true);
  }

  render() {
    const f = this.opts.filter?.() ?? "all";
    const only = this.opts.agent?.() ?? null;
    const key = `${f}|${only}|${store.run?.id}`;
    if (key !== this.key) {
      this.key = key;
      this.rendered.clear();
      this.el.innerHTML = "";
    }
    const max = this.opts.max ?? 500;
    const list: StreamEntry[] = [];
    for (let i = store.stream.length - 1; i >= 0 && list.length < max; i--) {
      const e = store.stream[i];
      if (only && e.agent !== only) continue;
      if (!matches(e, f)) continue;
      if (this.opts.compact && (e.kind === "spawn" || (e.kind === "tool" && toolKind(e.tool!.name) === "read"))) continue;
      list.push(e);
    }
    list.reverse();
    if (!list.length) {
      if (!this.el.querySelector(".quiet"))
        this.el.innerHTML = `<div class="quiet">${only ? "Nothing from this agent yet." : store.run ? "Waiting for the first agent to speak." : "Start a swarm and every agent's reasoning, tool calls and test results stream here."}</div>`;
      return;
    }
    this.el.querySelector(".quiet")?.remove();
    const keep = new Set(list.map((e) => e.id));
    for (const [id, r] of this.rendered) {
      if (!keep.has(id)) {
        r.el.remove();
        this.rendered.delete(id);
      }
    }
    let prev: string | null = null;
    const frag = document.createDocumentFragment();
    let appended = false;
    for (const e of list) {
      const r = this.rendered.get(e.id);
      const cont = !only && prev !== null && e.agent === prev && e.kind !== "sys" && e.kind !== "merge";
      prev = e.agent;
      if (r) {
        if (r.rev !== e.rev) {
          const n = this.entry(e, cont);
          r.el.replaceWith(n);
          r.el = n;
          r.rev = e.rev;
        }
        continue;
      }
      const n = this.entry(e, cont);
      n.classList.add("born");
      this.rendered.set(e.id, { el: n, rev: e.rev });
      frag.appendChild(n);
      appended = true;
    }
    if (appended) this.el.appendChild(frag);
    if (this.stick) this.el.scrollTop = this.el.scrollHeight;
  }

  private entry(e: StreamEntry, cont: boolean): HTMLElement {
    const a = e.agent ? store.agents.get(e.agent) : undefined;
    const c = a ? theme.stateCss(a.state) : "var(--muted)";
    // Always fill the who column, so entries without an agent keep the grid.
    const who = e.agent && !this.opts.agent?.() ? `<a class="who" data-agent="${esc(e.agent)}" style="--c:${c}">${esc(e.agent)}</a>` : `<span class="who cont"></span>`;
    const head = `<time>${time(e.t)}</time>${cont ? `<span class="who cont"></span>` : who}`;
    let body = "";
    switch (e.kind) {
      case "text": {
        const p = prose(e.text ?? "");
        if (!p && !e.open) return h(`<div class="se se-empty"></div>`);
        body = `<div class="say${e.open ? " live" : ""}">${esc(p) || "<i>thinking</i>"}${e.open ? `<span class="caret"></span>` : ""}</div>`;
        break;
      }
      case "tool": {
        const t = e.tool!;
        const st = t.ok === undefined ? "run" : t.ok ? "ok" : "bad";
        const k = toolKind(t.name);
        const path = toolPath(t.args, t.diff);
        const more = t.diff ? `<pre class="diff">${miniDiff(t.diff)}</pre>` : t.result ? `<pre>${esc(t.result.slice(0, 4000))}</pre>` : "";
        body = `<div class="call fold ${st}${t.diff ? " open" : ""}"><span class="tk tk-${k}">${esc(t.name)}</span><code class="arg">${esc(path)}</code><span class="st ${st}">${st === "run" ? `<i class="spin"></i>` : st === "ok" ? "ok" : "failed"}</span>${more ? `<div class="more">${more}</div>` : ""}</div>`;
        break;
      }
      case "check": {
        const ck = e.check!;
        body = `<div class="ckline ${ck.ok ? "ok" : "bad"} fold${ck.ok ? "" : " open"}"><span class="badge ${ck.ok ? "ok" : "bad"}">${ck.ok ? ICONS.check : ICONS.x}</span><span>${checkLine(ck)}</span><div class="more">${unitTable(ck)}</div></div>`;
        break;
      }
      case "spawn":
        body = `<div class="ev dim">joined: ${esc((e.text ?? "").split("\n")[0].slice(0, 220))}</div>`;
        break;
      case "done": {
        const files = a ? ` · ${plural(a.files, "file")} <i class="add">+${a.added}</i> <i class="del">−${a.removed}</i> · ${a.steps} steps${a.tokens ? ` · ${fmtInt(a.tokens)} tokens` : ""}` : "";
        body = `<div class="ev done ${e.level}"><b>${esc(e.state)}</b>${files}${e.text ? `<div class="sum">${esc(e.text.slice(0, 600))}</div>` : ""}</div>`;
        break;
      }
      case "state":
        body = `<div class="ev ${e.level}"><b>${esc(e.state)}</b> ${esc(e.text ?? "")}</div>`;
        break;
      case "learn":
        body = `<div class="ev learn"><b>learned</b> ${esc((e.text ?? "").split("\n")[0].slice(0, 300))}</div>`;
        break;
      case "guard":
        body = `<div class="ev warn"><b>guard stopped</b> <code>${esc((e.text ?? "").slice(0, 200))}</code></div>`;
        break;
      case "bus":
        body = `<div class="ev bus">${esc((e.text ?? "").slice(0, 300))}</div>`;
        break;
      case "request":
        body = `<div class="ev tool">${esc(e.text ?? "")}</div>`;
        break;
      case "merge":
      case "sys":
        body = `<div class="ev sys ${e.level}">${esc(e.text ?? "")}</div>`;
        break;
    }
    return h(`<div class="se se-${e.kind}${cont ? " cont" : ""}">${head}<div class="body">${body}</div></div>`);
  }
}

export class StreamView extends View {
  readonly id = "stream";
  readonly title = "Stream";
  readonly icon = ICONS.stream;
  private list: StreamList;
  private filter: Filter = "all";
  private follow = false;

  constructor() {
    super("stream-view");
    this.el.innerHTML = `<div class="vhead"><div class="seg chips" id="sf">${FILTERS.map(([k, n]) => `<button data-f="${k}" class="${k === "all" ? "on" : ""}">${n}</button>`).join("")}</div><label class="tog" id="sfollow" hidden><input type="checkbox"> only <b></b></label><span class="grow"></span><span class="hint" id="scount"></span></div>
      <div class="stream scroll" id="sl"></div><button class="jump" id="sj" hidden>Jump to live ↓</button>`;
    this.list = new StreamList(this.el.querySelector("#sl")!, { filter: () => this.filter, agent: () => (this.follow ? store.selected : null), max: 600 });
    const jump = this.el.querySelector<HTMLButtonElement>("#sj")!;
    this.list.onJump = (stuck) => (jump.hidden = stuck);
    jump.onclick = () => this.list.toBottom();
    this.el.querySelectorAll<HTMLButtonElement>("#sf button").forEach(
      (b) =>
        (b.onclick = () => {
          this.filter = b.dataset.f as Filter;
          this.el.querySelectorAll("#sf button").forEach((x) => x.classList.toggle("on", x === b));
          this.mark();
        }),
    );
    const fol = this.el.querySelector<HTMLLabelElement>("#sfollow")!;
    fol.querySelector("input")!.onchange = (ev) => {
      this.follow = (ev.target as HTMLInputElement).checked;
      this.mark();
    };
    store.on(["stream", "run"], () => this.mark());
    store.on("select", () => {
      fol.hidden = !store.selected;
      fol.querySelector("b")!.textContent = store.selected ?? "";
      if (!store.selected) this.follow = false;
      this.mark();
    });
  }

  render() {
    this.list.render();
    this.el.querySelector("#scount")!.textContent = store.stream.length ? `${store.stream.length} events` : "";
  }
}
