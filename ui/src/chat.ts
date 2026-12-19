// The chat: a conversation with the lead agent. Streamed answers, compact tool
// rows, inline diffs with the engine's verdict and Apply / Discard per change
// set, the lead's todo list, questions as buttons, the apply mode (Shift+Tab),
// @file mentions, slash commands, Esc to interrupt, context and cost readouts,
// and past chats to resume. A swarm the lead starts shows inline with a live
// field and opens Field, Graph, Timeline or Changes from the message.

import { Field } from "./field";
import { esc, fmtInt, fmtMs, fmtUsd, h, plural } from "./fmt";
import { markdown } from "./md";
import { CHAT_MODES, nextMode, session, sessionModel, setRepo, type ChatMode, type FileChange, type Item, type SessionMeta } from "./session";
import { store, toolKind } from "./store";
import { host, transport } from "./transport";
import { changesBadge } from "./verdict";
import { checkLine, ICONS, miniDiff, unitTable, View } from "./views/common";
import { bindField } from "./views/fieldview";

export interface ChatOptions {
  compact: boolean;
  /** Open a swarm view (full layout: switch the rail; sidebar: open the panel). */
  openView: (view: string) => void;
  toast: (msg: string, bad?: boolean) => void;
}

interface Slash {
  cmd: string;
  args?: string;
  help: string;
  run: (arg: string) => unknown;
}

/** A unified diff without its file header lines. */
const bodyOf = (d: string) =>
  d
    .split("\n")
    .filter((l) => !l.startsWith("--- ") && !l.startsWith("+++ "))
    .join("\n");

/** Tools the log shows another way: the plan list, the question card, the swarm card. */
const HIDDEN_TOOLS = new Set(["todo", "ask_user", "swarm"]);

const EXAMPLES = ["Find why the tests fail and fix it", "Add a --json flag to the CLI and test it", "Explain how a request flows through this repo"];

const CI = {
  chat: `<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 4.2c0-.9.7-1.7 1.7-1.7h7.6c.9 0 1.7.8 1.7 1.7v5.1c0 .9-.8 1.7-1.7 1.7H7.2L4.4 13.2V11h-.2c-1 0-1.7-.8-1.7-1.7z"/></svg>`,
  history: `<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.6 8a5.4 5.4 0 1 0 1.6-3.8"/><path d="M2.4 2.6v2.6H5M8 5.2V8l2 1.4"/></svg>`,
  plus: `<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" aria-hidden="true"><path d="M8 3v10M3 8h10"/></svg>`,
  send: `<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 13V3M3.8 7.2 8 3l4.2 4.2"/></svg>`,
  chev: `<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 4 4 4-4 4"/></svg>`,
};

const ago = (ms: number) => {
  const s = Math.max(0, (Date.now() - ms) / 1000);
  return s < 60 ? "just now" : s < 3600 ? `${Math.floor(s / 60)} min ago` : s < 86400 ? `${Math.floor(s / 3600)} h ago` : new Date(ms).toLocaleDateString([], { month: "short", day: "numeric" });
};

export class Chat {
  readonly el: HTMLElement;
  private log: HTMLElement;
  private scroller: HTMLElement;
  private ta: HTMLTextAreaElement;
  private pop: HTMLElement;
  private rendered = new Map<number, { el: HTMLElement; sig: string }>();
  private open = new Set<string>();
  private popItems: { label: string; hint: string; apply: () => void }[] = [];
  private popSel = 0;
  private popKind: "slash" | "file" | null = null;
  private fileTimer = 0;
  private fieldWrap: HTMLElement | null = null;
  private field: Field | null = null;
  private slashes: Slash[];
  private stick = true;
  private visible = true;

  constructor(private o: ChatOptions) {
    const c = o.compact;
    this.el = h(`<section class="chat${c ? " compact" : ""}">
      <header class="ch-head">
        ${c ? `<span class="mark"></span><span class="word">throng</span>${transport.kind === "demo" ? `<span class="demo-badge">demo</span>` : ""}` : `<span class="ch-k">${CI.chat}</span>`}
        <button class="ghost ch-title" data-a="sessions" title="Earlier chats"><span class="t">New chat</span>${CI.chev}</button>
        <span class="grow"></span>
        <span class="ch-meter" title="Context used"></span>
        <span class="ch-cost" title="Spent in this chat"></span>
        <button class="ghost icon" data-a="sessions" title="Earlier chats (/resume)">${CI.history}</button>
        <button class="ghost icon" data-a="new" title="New chat (/new)">${CI.plus}</button>
        ${c ? `<button class="ghost icon" data-a="panel" title="Open the swarm views">${ICONS.expand}</button>` : ""}
      </header>
      <div class="ch-body">
        <div class="ch-scroll scroll"><div class="ch-empty"></div><div class="ch-log" role="log" aria-live="polite"></div></div>
        ${c ? "" : `<aside class="ch-side scroll"></aside>`}
      </div>
      <div class="ch-todos" hidden></div>
      <form class="ch-comp" autocomplete="off">
        <div class="ch-pop" role="listbox" hidden></div>
        <div class="ch-in"><textarea rows="1" spellcheck="false" placeholder="Ask throng. @ adds a file, / lists commands"></textarea>
          <button type="submit" class="ch-go" title="Send (Enter)">${CI.send}</button></div>
        <div class="ch-bar"><div class="seg ch-modes" role="radiogroup" title="Apply mode (Shift+Tab)">${CHAT_MODES.map((m) => `<button type="button" role="radio" data-m="${m.id}" title="${esc(m.hint)}">${m.label}</button>`).join("")}</div>
          <span class="ch-hint"></span><span class="grow"></span><button type="button" class="chip ch-model" title="The lead's model"></button></div>
      </form>
      <div class="ch-sessions" hidden></div>
    </section>`);
    this.log = this.el.querySelector(".ch-log")!;
    this.scroller = this.el.querySelector(".ch-scroll")!;
    this.ta = this.el.querySelector("textarea")!;
    this.pop = this.el.querySelector(".ch-pop")!;
    this.slashes = this.commands();

    this.scroller.addEventListener("scroll", () => {
      const s = this.scroller;
      this.stick = s.scrollHeight - s.scrollTop - s.clientHeight < 60;
    });
    this.el.querySelectorAll<HTMLButtonElement>("[data-a]").forEach((b) => (b.onclick = () => this.action(b.dataset.a!)));
    this.el.querySelectorAll<HTMLButtonElement>(".ch-modes button").forEach((b) => (b.onclick = () => void this.mode(b.dataset.m as ChatMode)));
    this.el.querySelector<HTMLButtonElement>(".ch-model")!.onclick = () => {
      if (host.kind === "vscode") host.openSettings();
      else this.setText("/model ");
    };
    const form = this.el.querySelector<HTMLFormElement>(".ch-comp")!;
    form.onsubmit = (e) => {
      e.preventDefault();
      if (session.running && !this.ta.value.trim()) void this.interrupt();
      else void this.submit();
    };
    this.ta.addEventListener("input", () => {
      this.grow();
      this.suggest();
    });
    this.ta.addEventListener("keydown", (e) => this.key(e));
    this.ta.addEventListener("blur", () => setTimeout(() => this.closePop(), 150));
    this.log.addEventListener("click", (e) => this.onLogClick(e));
    this.log.addEventListener("keydown", (e) => {
      const inp = (e.target as HTMLElement).closest<HTMLInputElement>("[data-askin]");
      if (inp && e.key === "Enter" && inp.value.trim()) {
        e.preventDefault();
        void session.answer(inp.dataset.askin!, inp.value.trim());
      }
    });
    document.addEventListener("keydown", (e) => {
      if (!this.visible || e.key !== "Escape" || e.defaultPrevented) return;
      if ((e.target as HTMLElement).closest?.("textarea, input")) return;
      if (!this.el.querySelector<HTMLElement>(".ch-sessions")!.hidden) return this.closeSessions();
      if (session.running) {
        e.preventDefault();
        void this.interrupt();
      }
    });

    session.on("items", () => this.renderItems());
    session.on(["status", "session", "running"], () => this.paintHead());
    session.on("todos", () => this.paintTodos());
    store.on(["agents", "run", "result"], () => this.paintSwarms());
    host.onMessage((m) => {
      if (m.action !== "chat") return;
      if (m.op === "new") void this.fresh();
      else if (m.op === "resume") void (m.id ? this.resume(m.id) : this.showSessions());
      else if (m.op === "sessions") void this.showSessions();
      else if (m.op === "focus") this.focus();
      else if (m.op === "mode" && m.mode) void this.mode(m.mode as ChatMode);
      else if (m.op === "interrupt") void this.interrupt();
      else if (m.op === "send" && m.text) {
        this.setText(m.text);
        void this.submit();
      }
    });
    this.paintHead();
    this.paintTodos();
    this.renderItems();
  }

  show(on: boolean) {
    this.visible = on;
    this.field?.show(on);
    if (on) this.scrollDown(true);
  }

  focus() {
    this.ta.focus();
    this.ta.setSelectionRange(this.ta.value.length, this.ta.value.length);
  }

  /** Repaint what depends on the environment (model names once `env` arrives). */
  refresh() {
    this.paintHead();
    if (!session.items.length) this.renderItems();
  }

  private setText(t: string) {
    this.ta.value = t;
    this.grow();
    this.focus();
  }

  private grow() {
    this.ta.style.height = "auto";
    this.ta.style.height = `${Math.min(this.o.compact ? 180 : 220, this.ta.scrollHeight)}px`;
  }

  private action(a: string) {
    if (a === "sessions") void this.showSessions();
    else if (a === "new") void this.fresh();
    else if (a === "panel") this.o.openView("field");
  }

  // ---------- head, meter, todos ----------

  private paintHead() {
    const st = session.status;
    const title = session.title || (session.id ? "Chat" : "New chat");
    this.el.querySelector(".ch-title .t")!.textContent = title;
    this.el.querySelector<HTMLElement>(".ch-title")!.title = title;
    const meter = this.el.querySelector<HTMLElement>(".ch-meter")!;
    const pct = st ? Math.max(0, Math.min(100, st.context_pct)) : 0;
    const r = 7;
    const len = 2 * Math.PI * r;
    meter.hidden = !st;
    meter.className = `ch-meter${pct >= 80 ? " hot" : pct >= 60 ? " warm" : ""}`;
    meter.innerHTML = `<svg viewBox="0 0 18 18" width="18" height="18"><circle cx="9" cy="9" r="${r}" class="bg"/><circle cx="9" cy="9" r="${r}" class="fg" stroke-dasharray="${((pct / 100) * len).toFixed(2)} ${len.toFixed(2)}" transform="rotate(-90 9 9)"/></svg><span>${Math.round(pct)}%</span>`;
    if (st) meter.title = `Context used: ${fmtInt(st.context_tokens)} of ${fmtInt(st.context_window)} tokens. /compact frees it.`;
    const cost = this.el.querySelector<HTMLElement>(".ch-cost")!;
    cost.hidden = !st;
    if (st) {
      const local = /^(ollama|lmstudio|mock)/.test(st.model);
      cost.innerHTML = `${st.cost_usd > 0 ? fmtUsd(st.cost_usd) : local ? "$0" : "$0.00"}${st.budget_usd ? `<i> of ${fmtUsd(st.budget_usd)}</i>` : ""}`;
      cost.title = `${local ? "Local model: no token cost." : "Spent in this chat, at provider list price."}${st.budget_usd ? ` Stops at ${fmtUsd(st.budget_usd)}.` : " /budget sets a cap."}`;
    }
    this.el.querySelectorAll<HTMLButtonElement>(".ch-modes button").forEach((b) => {
      const on = b.dataset.m === session.mode;
      b.classList.toggle("on", on);
      b.setAttribute("aria-checked", String(on));
    });
    this.el.dataset.mode = session.mode;
    const m = CHAT_MODES.find((x) => x.id === session.mode)!;
    this.el.querySelector(".ch-hint")!.innerHTML = this.o.compact ? `<kbd>⇧</kbd><kbd>Tab</kbd>` : `${esc(m.hint)} <kbd>⇧</kbd><kbd>Tab</kbd>`;
    const model = st?.model || session.model || sessionModel(host.defaults()) || `${host.defaults().provider ?? "ollama"}/default`;
    this.el.querySelector(".ch-model")!.innerHTML = `<span>${esc(model)}</span>`;
    const go = this.el.querySelector<HTMLButtonElement>(".ch-go")!;
    go.classList.toggle("stop", session.running);
    go.innerHTML = session.running ? ICONS.stop : CI.send;
    go.title = session.running ? "Interrupt (Esc)" : "Send (Enter)";
    this.el.classList.toggle("running", session.running);
    this.paintSide();
  }

  private paintTodos() {
    const t = session.todos;
    const list = t.map((x) => `<li class="${x.status === "done" ? "done" : x.status === "in_progress" ? "doing" : ""}"><i></i><span>${esc(x.text)}</span></li>`).join("");
    if (this.o.compact) {
      const box = this.el.querySelector<HTMLElement>(".ch-todos")!;
      box.hidden = !t.length;
      if (!t.length) return;
      const done = t.filter((x) => x.status === "done").length;
      const cur = t.find((x) => x.status === "in_progress") ?? t.find((x) => x.status !== "done");
      const openList = this.open.has("todos");
      box.innerHTML = `<button class="td-head" data-t="1">${CI.chev}<b>Todo</b><span class="n">${done}/${t.length}</span><span class="cur">${esc(cur?.text ?? "all done")}</span></button>${openList ? `<ul class="todo">${list}</ul>` : ""}`;
      box.querySelector<HTMLButtonElement>(".td-head")!.onclick = () => {
        if (openList) this.open.delete("todos");
        else this.open.add("todos");
        this.paintTodos();
      };
      box.classList.toggle("open", openList);
    } else this.paintSide();
  }

  private paintSide() {
    const side = this.el.querySelector<HTMLElement>(".ch-side");
    if (!side) return;
    const st = session.status;
    const t = session.todos;
    const pending = [...session.items].reverse().find((x) => x.k === "changes" && x.state === "pending") as Extract<Item, { k: "changes" }> | undefined;
    const done = t.filter((x) => x.status === "done").length;
    side.innerHTML = `
      <div class="cs-sec"><div class="cs-k">Plan${t.length ? ` <b>${done}/${t.length}</b>` : ""}</div>${t.length ? `<ul class="todo">${t.map((x) => `<li class="${x.status === "done" ? "done" : x.status === "in_progress" ? "doing" : ""}"><i></i><span>${esc(x.text)}</span></li>`).join("")}</ul>` : `<p class="dim">The lead writes its plan here as a checklist when a task has steps.</p>`}</div>
      <div class="cs-sec"><div class="cs-k">Changes</div>${
        pending
          ? `<div class="cs-ch">${pending.files.map((f) => `<div class="cs-f"><span>${esc(f.path)}</span><i class="add">+${f.added}</i> <i class="del">−${f.removed}</i></div>`).join("")}</div><div class="btns">${host.kind === "vscode" ? `<button class="ghost small" data-side="review">Review</button>` : ""}<button class="primary small" data-side="apply">Apply</button><button class="ghost small" data-side="discard">Discard</button></div>`
          : `<p class="dim">${session.mode === "plan" ? "Plan mode is read-only." : session.mode === "verified" ? "Edits apply on their own once your tests pass." : "Edits wait here until you apply them."}</p>`
      }</div>
      <div class="cs-sec"><div class="cs-k">Session</div><dl class="cs-dl">
        <dt>mode</dt><dd>${esc(session.mode)}</dd>
        <dt>model</dt><dd>${esc(st?.model || session.model || sessionModel(host.defaults()) || "default")}</dd>
        <dt>context</dt><dd>${st ? `${fmtInt(st.context_tokens)} / ${fmtInt(st.context_window)}` : "–"}</dd>
        <dt>spent</dt><dd>${st ? fmtUsd(st.cost_usd) : "–"}${st?.budget_usd ? ` of ${fmtUsd(st.budget_usd)}` : ""}</dd>
        <dt>engine cache</dt><dd>${st ? `${Math.round(st.cache_hit_pct)}%` : "–"}</dd>
        ${st?.agents_running ? `<dt>agents</dt><dd>${st.agents_running} working</dd>` : ""}
      </dl>${session.repo || host.defaults().repo ? `<div class="cs-repo">${esc(session.repo || host.defaults().repo || "")}</div>` : ""}</div>`;
    side.querySelectorAll<HTMLButtonElement>("[data-side]").forEach((b) => (b.onclick = () => void this.changeAction(b.dataset.side!)));
  }

  // ---------- the log ----------

  private sig(it: Item): string {
    switch (it.k) {
      case "assistant":
        return `${it.text.length}${it.open}`;
      case "tool":
        return `${it.ok}${it.output.length}${it.diff?.length ?? -1}${this.open.has(`t${it.id}`)}`;
      case "changes":
        return `${it.state}${it.verified}${it.outcome}${it.files.length}${it.files.map((f) => f.diff.length).join(",")}${session.running}${[...this.open].filter((x) => x.startsWith(`c${it.id}`)).join()}`;
      case "check":
        return `${this.open.has(`k${it.id}`)}`;
      case "ask":
        return `${it.answer}`;
      case "swarm":
        return `${it.status}${it.t1}`;
      default:
        return "";
    }
  }

  private renderItems() {
    const items = session.items;
    const empty = this.el.querySelector<HTMLElement>(".ch-empty")!;
    empty.hidden = items.length > 0;
    if (!items.length) {
      this.log.innerHTML = "";
      this.rendered.clear();
      empty.innerHTML = this.welcome();
      empty.querySelectorAll<HTMLButtonElement>("[data-ex]").forEach((b) => (b.onclick = () => this.setText(b.dataset.ex!)));
      return;
    }
    const shown = items.filter((i) => !(i.k === "tool" && HIDDEN_TOOLS.has(i.name)));
    const keep = new Set(shown.map((i) => i.id));
    for (const [id, r] of this.rendered) {
      if (!keep.has(id)) {
        r.el.remove();
        this.rendered.delete(id);
      }
    }
    let prev: HTMLElement | null = null;
    for (const it of shown) {
      const sig = this.sig(it);
      let r = this.rendered.get(it.id);
      if (!r || r.sig !== sig) {
        const el = this.item(it);
        if (r) r.el.replaceWith(el);
        else if (prev) prev.after(el);
        else this.log.prepend(el);
        r = { el, sig };
        this.rendered.set(it.id, r);
      }
      prev = r.el;
    }
    this.paintSwarms();
    this.paintSide();
    this.scrollDown();
  }

  private scrollDown(force = false) {
    if (!force && !this.stick) return;
    requestAnimationFrame(() => (this.scroller.scrollTop = this.scroller.scrollHeight));
  }

  private welcome(): string {
    const repo = (host.defaults().repo ?? "").replace(/[\\/]+$/, "").split(/[\\/]/).pop();
    return `<div class="ch-hello"><h1>Ask for a change.<br><em>Get one your tests passed.</em></h1>
      <p>The lead reads ${repo ? `<b>${esc(repo)}</b>` : "your repo"}, edits a private copy and runs your real build and tests before you see a diff. For big or stubborn work it sends a swarm of agents and keeps what passes.</p>
      ${!repo && host.kind === "browser" ? `<p class="ch-norepo">No repository yet. Type <code>/repo</code> and its path first.</p>` : ""}
      <div class="ch-ex">${EXAMPLES.map((e) => `<button class="ghost" data-ex="${esc(e)}">${esc(e)}</button>`).join("")}</div>
      <ul class="ch-keys"><li><kbd>⇧</kbd><kbd>Tab</kbd> ask, verified or plan</li><li><kbd>@</kbd> add a file</li><li><kbd>/</kbd> commands</li><li><kbd>Esc</kbd> interrupt</li></ul></div>`;
  }

  private item(it: Item): HTMLElement {
    switch (it.k) {
      case "user":
        return h(`<div class="ci user"><div class="ub">${esc(it.text).replace(/(^|\s)@([\w./\\-]+)/g, '$1<span class="mention">@$2</span>')}</div></div>`);
      case "assistant":
        return h(`<div class="ci asst${it.open ? " open" : ""}"><div class="md">${markdown(it.text, { copy: true })}${it.open ? `<span class="caret"></span>` : ""}</div></div>`);
      case "tool": {
        const kind = it.name === "swarm" ? "talk" : it.name === "todo" ? "talk" : toolKind(it.name);
        const st = it.ok === null ? "run" : it.ok ? "ok" : "bad";
        const openT = this.open.has(`t${it.id}`);
        const stat = it.diff !== undefined ? `<span class="tdiff"><i class="add">+${it.added ?? 0}</i> <i class="del">−${it.removed ?? 0}</i></span>` : "";
        const body = !openT ? "" : it.diff ? `<pre class="diff tdiffs">${miniDiff(bodyOf(it.diff), 200)}</pre>` : `<pre class="tout">${esc(it.output || "(no output)")}</pre>`;
        return h(`<div class="ci tool ${st}${openT ? " expanded" : ""}"><button class="trow" data-tool="${it.id}"><i class="tk ${kind}"></i><span class="tl">${esc(it.label || it.name)}</span>${stat}<span class="tm">${it.ok === null ? "" : fmtMs(it.ms)}</span><span class="ts">${it.ok === null ? `<i class="spin"></i>` : it.ok ? ICONS.check : ICONS.x}</span></button>${body}</div>`);
      }
      case "changes":
        return this.changes(it);
      case "check":
        return h(`<div class="ci check ${it.check.ok ? "ok" : "bad"}"><div class="ckline" data-check="${it.id}"><span class="mk">${it.check.ok ? ICONS.check : ICONS.x}</span>${checkLine(it.check)}</div>${this.open.has(`k${it.id}`) ? unitTable(it.check) : ""}</div>`);
      case "ask":
        return this.ask(it);
      case "swarm":
        return this.swarmCard(it);
      case "notice":
        return h(`<div class="ci note ${esc(it.level)}">${esc(it.text)}</div>`);
      case "end": {
        const o = it.outcome;
        if (!o) return h(`<div class="ci end"></div>`);
        const bits = [plural(o.steps, "step")];
        if (o.cost_usd > 0) bits.push(fmtUsd(o.cost_usd));
        return h(`<div class="ci end"><span>${bits.join(" · ")}</span></div>`);
      }
    }
  }

  private changes(it: Extract<Item, { k: "changes" }>): HTMLElement {
    const add = it.files.reduce((a, f) => a + f.added, 0);
    const del = it.files.reduce((a, f) => a + f.removed, 0);
    const paths = new Map<string, FileChange[]>();
    for (const f of it.files) paths.set(f.path, [...(paths.get(f.path) ?? []), f]);
    const checking = it.state === "editing" && session.running;
    const b = changesBadge(it.verified, it.outcome, it.check, checking, it.checkSource ?? null);
    const icon = b.cls === "ok" ? ICONS.check : b.cls === "bad" ? ICONS.x : b.cls === "wait" ? `<i class="spin"></i>` : "";
    const badge = `<span class="vbadge ${b.cls}"${it.note ? ` title="${esc(it.note)}"` : ""}>${icon}${esc(b.text)}</span>`;
    const state = it.state === "applied" ? `<span class="cstate ok">${ICONS.check}Applied</span>` : it.state === "discarded" ? `<span class="cstate">Discarded</span>` : it.state === "carried" ? `<span class="cstate">Still unapplied: included in the newer changes below</span>` : "";
    const live = it.state === "pending";
    const files = [...paths.entries()]
      .map(([p, fs], i) => {
        const key = `c${it.id}:${p}`;
        const isOpen = this.open.has(key) || (!this.open.has(`${key}:closed`) && i === 0 && it.files.length <= 3 && fs.reduce((a, f) => a + f.added + f.removed, 0) <= 40);
        const a = fs.reduce((s, f) => s + f.added, 0);
        const d = fs.reduce((s, f) => s + f.removed, 0);
        return `<div class="cf${isOpen ? " open" : ""}"><button class="cf-h" data-file="${esc(key)}">${CI.chev}<b>${esc(p)}</b><span class="n"><i class="add">+${a}</i> <i class="del">−${d}</i></span>${host.kind === "vscode" ? `<span class="cf-open" data-openfile="${esc(p)}" title="Open the file">open</span>` : ""}</button>${isOpen ? `<pre class="diff">${fs.map((f) => miniDiff(bodyOf(f.diff), 240)).join("")}</pre>` : ""}</div>`;
      })
      .join("");
    const ck = it.check ? `<div class="cck">${checkLine(it.check)}</div>` : "";
    return h(`<div class="ci changes st-${it.state}${it.verified ? " ok" : ""}"><div class="cc-h"><b>Changes</b>${it.source === "swarm" ? `<span class="ctag">with swarm work</span>` : ""}<span class="n">${plural(paths.size, "file")} <i class="add">+${add}</i> <i class="del">−${del}</i></span>${badge}<span class="grow"></span>${state}</div>${ck}<div class="cfs">${files}</div>${
      live
        ? `<div class="btns">${host.kind === "vscode" ? `<button class="ghost small" data-ch="review">Review in editor</button>` : ""}<button class="primary small" data-ch="apply">${it.verified ? "Apply" : "Apply anyway"}</button><button class="ghost small" data-ch="discard">Discard</button></div>`
        : ""
    }</div>`);
  }

  private ask(it: Extract<Item, { k: "ask" }>): HTMLElement {
    if (it.permission) {
      const done = it.answer !== null;
      const said = it.answer === "y" ? "Allowed once" : it.answer === "a" ? "Allowed for this chat" : "Denied";
      return h(`<div class="ci ask perm${done ? " done" : ""}"><div class="aq"><span class="ak">${esc(it.permission)}</span><code>${esc(it.question)}</code></div>${
        done ? `<div class="aa">${said}</div>` : `<div class="btns"><button class="primary small" data-ans="y" data-ask="${esc(it.ask)}">Allow once</button><button class="ghost small" data-ans="a" data-ask="${esc(it.ask)}">Always in this chat</button><button class="ghost small" data-ans="n" data-ask="${esc(it.ask)}">Deny</button></div>`
      }</div>`);
    }
    const done = it.answer !== null;
    return h(`<div class="ci ask${done ? " done" : ""}"><div class="aq">${markdown(it.question)}</div>${
      done
        ? `<div class="aa">${esc(it.answer)}</div>`
        : `<div class="aopts">${it.options.map((o) => `<button class="ghost" data-ans="${esc(o)}" data-ask="${esc(it.ask)}">${esc(o)}</button>`).join("")}</div><div class="aother"><input placeholder="${it.options.length ? "Or type another answer" : "Your answer"}" data-askin="${esc(it.ask)}"><button class="ghost small" data-anstxt="${esc(it.ask)}">Answer</button></div>`
    }</div>`);
  }

  private swarmCard(it: Extract<Item, { k: "swarm" }>): HTMLElement {
    const el = h(`<div class="ci swarm ${it.status === "running" ? "live" : ""}" data-swarm="${esc(it.swarm)}"><div class="sw-h"><span class="pill ${esc(it.status.split(":")[0].replace(/\s+/g, "-"))}">${esc(it.status)}</span><b>Swarm</b><span class="dim">${esc(it.pattern.toLowerCase())} · ${plural(it.agents, "agent")}</span></div>
      <div class="sw-goal">${esc(it.goal)}</div>
      <div class="sw-body"><div class="sw-field"></div><div class="sw-counts"></div></div>
      ${it.summary ? `<div class="sw-sum">${esc(it.summary.split("\n")[0])}</div>` : ""}
      <div class="sw-views">${["field", "graph", "timeline", "changes"].map((v) => `<button class="ghost small" data-view="${v}">${v[0].toUpperCase()}${v.slice(1)}</button>`).join("")}</div></div>`);
    return el;
  }

  /** Live counts on swarm cards, and the one live field in the newest card. */
  private paintSwarms() {
    const cards = [...this.log.querySelectorAll<HTMLElement>(".ci.swarm")];
    if (!cards.length) return;
    const runId = store.run?.id;
    for (const card of cards) {
      const sid = card.dataset.swarm;
      const counts = card.querySelector<HTMLElement>(".sw-counts")!;
      if (sid !== runId) {
        counts.innerHTML = "";
        continue;
      }
      const c = store.counts();
      const el = (store.run?.t1 ?? store.clock()) - (store.run?.t0 ?? store.clock());
      counts.innerHTML = `<span><b class="live">${c.alive}</b> working</span><span><b class="ok">${c.verified}</b> verified</span><span><b class="bad">${c.failed}</b> failed</span><span class="dim">${fmtMs(el)}</span>`;
    }
    const newest = cards[cards.length - 1];
    if (newest.dataset.swarm !== runId) return;
    if (!this.fieldWrap) {
      this.fieldWrap = h(`<div class="sw-canvas"><canvas class="fc"></canvas><canvas class="fu"></canvas></div>`);
      newest.querySelector(".sw-field")!.appendChild(this.fieldWrap);
      this.field = new Field(this.fieldWrap.querySelector(".fc")!, this.fieldWrap.querySelector(".fu")!);
      this.field.compact = true;
      bindField(this.field);
      this.field.onSelect = (id) => {
        store.select(id);
        if (id) this.o.openView("field");
      };
    } else if (this.fieldWrap.parentElement?.closest(".ci.swarm") !== newest) {
      newest.querySelector(".sw-field")!.appendChild(this.fieldWrap);
    }
  }

  private async onLogClick(e: MouseEvent) {
    const t = e.target as HTMLElement;
    const copy = t.closest<HTMLElement>("[data-copy]");
    if (copy) {
      host.copy(copy.closest(".mdcode")?.querySelector("pre")?.textContent ?? "");
      copy.textContent = "Copied";
      return;
    }
    const tool = t.closest<HTMLElement>("[data-tool]");
    if (tool) return this.toggle(`t${tool.dataset.tool}`);
    const ck = t.closest<HTMLElement>("[data-check]");
    if (ck) return this.toggle(`k${ck.dataset.check}`);
    const of = t.closest<HTMLElement>("[data-openfile]");
    if (of) {
      e.stopPropagation();
      host.openFile(of.dataset.openfile!);
      return;
    }
    const file = t.closest<HTMLElement>("[data-file]");
    if (file) {
      const k = file.dataset.file!;
      const isOpen = file.parentElement!.classList.contains("open");
      this.open.delete(k);
      this.open.delete(`${k}:closed`);
      this.open.add(isOpen ? `${k}:closed` : k);
      this.rerender();
      return;
    }
    const ch = t.closest<HTMLElement>("[data-ch]");
    if (ch) return this.changeAction(ch.dataset.ch!);
    const ans = t.closest<HTMLElement>("[data-ans]");
    if (ans) return session.answer(ans.dataset.ask!, ans.dataset.ans!);
    const txt = t.closest<HTMLElement>("[data-anstxt]");
    if (txt) {
      const inp = this.log.querySelector<HTMLInputElement>(`[data-askin="${CSS.escape(txt.dataset.anstxt!)}"]`);
      if (inp?.value.trim()) return session.answer(txt.dataset.anstxt!, inp.value.trim());
      return;
    }
    const view = t.closest<HTMLElement>("[data-view]");
    if (view) {
      const card = view.closest<HTMLElement>(".ci.swarm");
      if (card?.dataset.swarm !== store.run?.id) this.o.toast("That swarm is no longer loaded; the views show the latest one.");
      this.o.openView(view.dataset.view!);
    }
  }

  private toggle(k: string) {
    if (this.open.has(k)) this.open.delete(k);
    else this.open.add(k);
    this.rerender();
  }

  private rerender() {
    for (const r of this.rendered.values()) r.sig = "";
    this.renderItems();
  }

  private async changeAction(a: string) {
    try {
      if (a === "review") {
        const set = [...session.items].reverse().find((x) => x.k === "changes" && x.state === "pending") as Extract<Item, { k: "changes" }> | undefined;
        if (!set) return this.o.toast("No unapplied edits.");
        if (session.id && host.openSessionDiff(session.id, set.verified)) return;
        for (const f of set.files) {
          this.open.add(`c${set.id}:${f.path}`);
          this.open.delete(`c${set.id}:${f.path}:closed`);
        }
        this.rerender();
        this.rendered.get(set.id)?.el.scrollIntoView({ block: "start", behavior: "smooth" });
      } else if (a === "apply") {
        const files = await session.apply();
        this.o.toast(files.length ? `Applied to ${plural(files.length, "file")}.` : "Nothing to apply.");
      } else if (a === "discard") {
        await session.discard();
      }
    } catch (e) {
      this.o.toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  // ---------- composer ----------

  private key(e: KeyboardEvent) {
    if (!this.pop.hidden && this.popItems.length) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        this.popSel = (this.popSel + (e.key === "ArrowDown" ? 1 : -1) + this.popItems.length) % this.popItems.length;
        this.paintPop();
        return;
      }
      if (e.key === "Tab" && !e.shiftKey) {
        e.preventDefault();
        this.popItems[this.popSel]?.apply();
        return;
      }
      if (e.key === "Enter" && !e.shiftKey) {
        const typed = this.ta.value.trim();
        const exact = this.popKind === "slash" && this.slashes.some((s) => `/${s.cmd}` === typed.split(/\s/)[0] && typed.includes(" "));
        if (!exact) {
          e.preventDefault();
          this.popItems[this.popSel]?.apply();
          return;
        }
      }
      if (e.key === "Escape") {
        e.preventDefault();
        this.closePop();
        return;
      }
    }
    if (e.key === "Tab" && e.shiftKey) {
      e.preventDefault();
      void this.mode(nextMode(session.mode));
      return;
    }
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      void this.submit();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      if (session.running) void this.interrupt();
      else this.ta.blur();
    }
  }

  private async mode(m: ChatMode) {
    try {
      await session.setMode(m);
    } catch (e) {
      this.o.toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  private async interrupt() {
    try {
      await session.interrupt();
      this.o.toast("Interrupting: the lead stops after the current step.");
    } catch (e) {
      this.o.toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  private async submit() {
    const text = this.ta.value.trim();
    if (!text) return;
    this.closePop();
    if (text.startsWith("/")) {
      const [cmd, ...rest] = text.slice(1).split(/\s+/);
      const s = this.slashes.find((x) => x.cmd === cmd.toLowerCase());
      if (s) {
        this.ta.value = "";
        this.grow();
        try {
          await s.run(rest.join(" ").trim());
        } catch (e) {
          this.o.toast(e instanceof Error ? e.message : String(e), true);
        }
        return;
      }
    }
    if (session.running) {
      this.o.toast("The lead is still working. Esc interrupts it.", true);
      return;
    }
    this.ta.value = "";
    this.grow();
    this.stick = true;
    try {
      await session.send(text);
    } catch (e) {
      this.ta.value = text;
      this.grow();
      this.o.toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  private commands(): Slash[] {
    const toast = this.o.toast;
    return [
      { cmd: "new", help: "Start a new chat", run: () => this.fresh() },
      { cmd: "resume", help: "Open an earlier chat", run: () => this.showSessions() },
      {
        cmd: "mode",
        args: "ask|verified|plan",
        help: "How edits reach your files (Shift+Tab)",
        run: (a) => {
          const m = CHAT_MODES.find((x) => x.id === a.toLowerCase());
          return this.mode(m ? m.id : nextMode(session.mode));
        },
      },
      { cmd: "plan", help: "Plan mode: read-only", run: () => this.mode("plan") },
      { cmd: "apply", help: "Write the unapplied edits to your files", run: () => this.changeAction("apply") },
      { cmd: "discard", help: "Drop the unapplied edits", run: () => this.changeAction("discard") },
      { cmd: "undo", help: "Undo the last apply", run: async () => toast(`Undone: ${(await session.undo()).join(", ") || "nothing"}.`) },
      {
        cmd: "diff",
        help: "Review the unapplied edits",
        run: () => this.changeAction("review"),
      },
      {
        cmd: "verify",
        help: "Run your build and tests on this chat's files",
        run: async () => {
          toast("Running your tests through the engine…");
          const c = await session.verify();
          toast(`${c.ok ? "Passed" : "Failed"}: ${c.summary || c.outcome}`, !c.ok);
        },
      },
      {
        cmd: "swarm",
        args: "<goal>",
        help: "Send a swarm of agents at a goal",
        run: (a) => {
          if (!a) return toast("Say what the swarm should do: /swarm make the failing tests pass", true);
          return session.swarm(a);
        },
      },
      {
        cmd: "compact",
        args: "[focus]",
        help: "Summarize older turns to free context",
        run: async (a) => {
          const r = await session.compact(a || undefined);
          toast(`Compacted: about ${fmtInt(r.before)} to ${fmtInt(r.after)} tokens.`);
        },
      },
      { cmd: "clear", help: "Empty the conversation (edits stay)", run: () => session.clear() },
      { cmd: "model", args: "<provider/model>", help: "Change the lead's model", run: async (a) => (a ? toast(`Lead: ${await session.setModel(a)}`) : toast("Give a model: /model anthropic/claude-sonnet-5", true)) },
      {
        cmd: "budget",
        args: "<usd>",
        help: "Cap this chat's spend",
        run: async (a) => {
          const v = a ? Number(a.replace(/^\$/, "")) : NaN;
          await session.setBudget(Number.isFinite(v) && v > 0 ? v : null);
          toast(Number.isFinite(v) && v > 0 ? `Budget set: ${fmtUsd(v)}.` : "Budget removed.");
        },
      },
      { cmd: "views", help: "Open the swarm views", run: () => this.o.openView("field") },
      ...(host.kind === "vscode"
        ? []
        : [
            {
              cmd: "repo",
              args: "<path>",
              help: "The repository new chats work on",
              run: async (a: string) => {
                const p = a.trim() || (host.kind === "tauri" ? ((await host.pickFolder()) ?? "") : "");
                if (!p) return toast(`Repository: ${host.defaults().repo ?? "not set"}. Change it with /repo <path>.`);
                setRepo(p);
                if (session.id && !session.running) await session.fresh();
                this.refresh();
                toast(`Repository: ${p}. New chats work there.`);
              },
            },
          ]),
      { cmd: "help", help: "Commands and keys", run: () => this.setText("/") },
    ];
  }

  // ---------- popups: slash commands and @files ----------

  private suggest() {
    const v = this.ta.value;
    const pos = this.ta.selectionStart ?? v.length;
    if (/^\/\S*$/.test(v.slice(0, pos)) && !v.slice(0, pos).includes(" ")) {
      const q = v.slice(1, pos).toLowerCase();
      this.popKind = "slash";
      this.popItems = this.slashes
        .filter((s) => s.cmd.startsWith(q))
        .map((s) => ({
          label: `/${s.cmd}${s.args ? ` <i>${esc(s.args)}</i>` : ""}`,
          hint: s.help,
          apply: () => {
            this.ta.value = `/${s.cmd}${s.args ? " " : ""}`;
            this.closePop();
            if (!s.args || s.args.startsWith("[")) void this.submit();
            else this.focus();
          },
        }));
      this.popSel = 0;
      return this.paintPop();
    }
    const m = v.slice(0, pos).match(/(^|\s)@([^\s@]*)$/);
    if (m) {
      const q = m[2];
      clearTimeout(this.fileTimer);
      this.fileTimer = window.setTimeout(async () => {
        const files = await session.files(q);
        if (this.ta.value.slice(0, this.ta.selectionStart ?? 0).match(/(^|\s)@([^\s@]*)$/)?.[2] !== q) return;
        this.popKind = "file";
        this.popItems = files.slice(0, 12).map((f) => ({
          label: esc(f).replace(new RegExp(`(${q.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`, "i"), "<b>$1</b>"),
          hint: "",
          apply: () => {
            const p = this.ta.selectionStart ?? this.ta.value.length;
            const before = this.ta.value.slice(0, p).replace(/@([^\s@]*)$/, `@${f} `);
            this.ta.value = before + this.ta.value.slice(p);
            this.ta.setSelectionRange(before.length, before.length);
            this.closePop();
            this.ta.focus();
          },
        }));
        this.popSel = 0;
        this.paintPop(files.length ? "" : q ? `No file matches “${q}”.` : "");
      }, 90);
      return;
    }
    this.closePop();
  }

  private paintPop(emptyText = "") {
    if (!this.popItems.length && !emptyText) return this.closePop();
    this.pop.hidden = false;
    this.pop.className = `ch-pop ${this.popKind ?? ""}`;
    this.pop.innerHTML = this.popItems.length
      ? this.popItems.map((p, i) => `<div class="pi${i === this.popSel ? " on" : ""}" role="option" data-pi="${i}"><span class="pl">${p.label}</span>${p.hint ? `<span class="ph">${esc(p.hint)}</span>` : ""}</div>`).join("")
      : `<div class="pe">${esc(emptyText)}</div>`;
    this.pop.querySelectorAll<HTMLElement>("[data-pi]").forEach((el) => {
      el.onmousedown = (ev) => {
        ev.preventDefault();
        this.popItems[Number(el.dataset.pi)]?.apply();
      };
    });
    this.pop.querySelector(".pi.on")?.scrollIntoView({ block: "nearest" });
  }

  private closePop() {
    this.pop.hidden = true;
    this.popItems = [];
    this.popKind = null;
  }

  // ---------- sessions ----------

  private async fresh() {
    this.closeSessions();
    await session.fresh();
    this.rendered.clear();
    this.log.innerHTML = "";
    this.fieldWrap?.remove();
    this.renderItems();
    this.focus();
  }

  private async resume(id: string) {
    this.closeSessions();
    try {
      this.rendered.clear();
      this.log.innerHTML = "";
      this.fieldWrap?.remove();
      await session.resume(id);
      this.scrollDown(true);
    } catch (e) {
      this.o.toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  private closeSessions() {
    this.el.querySelector<HTMLElement>(".ch-sessions")!.hidden = true;
  }

  private async showSessions() {
    const box = this.el.querySelector<HTMLElement>(".ch-sessions")!;
    if (!box.hidden) return this.closeSessions();
    box.hidden = false;
    box.innerHTML = `<div class="ss-h"><b>Chats</b><span class="grow"></span><button class="ghost small" data-ss="new">${CI.plus}New chat</button><button class="ghost icon" data-ss="close" title="Close (Esc)">${ICONS.x}</button></div><div class="ss-list scroll"><p class="dim">Loading…</p></div>`;
    box.querySelector<HTMLButtonElement>('[data-ss="new"]')!.onclick = () => void this.fresh();
    box.querySelector<HTMLButtonElement>('[data-ss="close"]')!.onclick = () => this.closeSessions();
    const list: SessionMeta[] = await session.list();
    const ul = box.querySelector(".ss-list")!;
    ul.innerHTML = list.length
      ? list
          .map(
            (s) =>
              `<button class="ss-i${s.id === session.id ? " on" : ""}" data-sid="${esc(s.id)}"><b>${esc(s.title || "Untitled chat")}</b><span>${ago(s.modified_ms)} · ${plural(s.messages, "message")} · ${esc(s.model)}</span></button>`,
          )
          .join("")
      : `<p class="dim">No earlier chats on this repository.</p>`;
    ul.querySelectorAll<HTMLButtonElement>("[data-sid]").forEach((b) => (b.onclick = () => void this.resume(b.dataset.sid!)));
  }
}

/** The chat as the first view of the full layout (desktop app, browser tab, VS Code panel). */
export class ChatView extends View {
  readonly id = "chat";
  readonly title = "Chat";
  readonly icon = CI.chat;
  readonly chat: Chat;

  constructor(openView: (v: string) => void, toast: (m: string, bad?: boolean) => void) {
    super("chat-view");
    this.chat = new Chat({ compact: false, openView, toast });
    this.el.appendChild(this.chat.el);
  }

  protected onShow(on: boolean) {
    this.chat.show(on);
    if (on) setTimeout(() => this.chat.focus(), 50);
  }

  render() {}
}

/** The VS Code sidebar (and `?mode=compact` in a browser): the chat alone. */
export function mountChat(root: HTMLElement) {
  root.innerHTML = `<div class="cshell chat-shell"><div class="cinstall" id="cinstall" hidden></div><div id="chatHost"></div></div><div class="toast" id="toast" hidden></div>`;
  const toastEl = document.getElementById("toast")!;
  let tt = 0;
  const toast = (msg: string, bad = false) => {
    toastEl.textContent = msg;
    toastEl.className = `toast${bad ? " bad" : ""}`;
    toastEl.hidden = false;
    clearTimeout(tt);
    tt = window.setTimeout(() => (toastEl.hidden = true), 5000);
  };
  host.onMessage((m) => {
    if (m.action === "toast") toast(m.text, m.bad);
  });
  const chat = new Chat({
    compact: true,
    toast,
    openView: (v) => {
      if (host.openPanel(v)) return;
      // A browser tab on the chat-only layout: go to the full layout on that view.
      const q = new URLSearchParams(location.search);
      q.delete("mode");
      q.set("view", v);
      location.search = q.toString();
    },
  });
  document.getElementById("chatHost")!.appendChild(chat.el);

  const showInstall = (msg: string) => {
    const box = document.getElementById("cinstall")!;
    const cmd = (msg.match(/`([^`]+)`/) ?? [])[1] ?? "";
    box.hidden = false;
    box.innerHTML = `<div class="ik">throng is not installed</div><p>The extension runs the throng binary on this machine. Install it with one command:</p>${cmd ? `<pre class="cmd">${esc(cmd)}</pre>` : ""}
      <div class="btns"><button class="primary" data-i="install">Install in a terminal</button><button class="ghost" data-i="copy">Copy</button><button class="ghost" data-i="locate">Locate binary…</button><button class="ghost" data-i="demo">Watch the demo</button></div>`;
    box.querySelectorAll<HTMLButtonElement>("[data-i]").forEach(
      (b) =>
        (b.onclick = () => {
          const a = b.dataset.i!;
          if (a === "copy") {
            host.copy(cmd);
            b.textContent = "Copied";
          } else void transport.call(`host:${a}`, {});
        }),
    );
  };

  store.start();
  session.start();
  const shared = host.defaults().session;
  if (shared) void session.attach(shared).catch(() => {});
  void store
    .boot()
    .then(() => {
      document.getElementById("cinstall")!.hidden = true;
      chat.refresh();
    })
    .catch((e) => {
      const msg = e instanceof Error ? e.message : String(e);
      if (/not installed|install throng|not found at/i.test(msg)) showInstall(msg);
      else toast(`Could not reach throng: ${msg}`, true);
    });
  chat.show(true);
  (window as unknown as { throng: unknown }).throng = { store, session, chat };
  return chat;
}
