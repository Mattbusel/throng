// The full layout (desktop app, browser tab, VS Code panel): top bar with the
// run's readouts, a rail of views, the views themselves, the inspector, the
// composer docked under the views, and a status line of system telemetry.

import { ChatView } from "./chat";
import { Composer } from "./composer";
import { esc, fmtBytes, fmtClock, fmtInt, fmtPct, fmtUsd, plural } from "./fmt";
import { Inspector, stepAgent } from "./inspector";
import { Lanes } from "./lanes";
import { Palette, type Command } from "./palette";
import { session } from "./session";
import { isActive, store } from "./store";
import { theme } from "./theme";
import { host, sessionDemo, transport } from "./transport";
import type { PastRun, SwarmResult } from "./types";
import { ChangesView, setToast } from "./views/changes";
import { ICONS, type View } from "./views/common";
import { FieldView } from "./views/fieldview";
import { GraphView } from "./views/graph";
import { AgentsView, CostView, ResourcesView } from "./views/instruments";
import { KnowledgeView } from "./views/knowledge";
import { ArenaView } from "./views/arena";
import { StreamView } from "./views/stream";
import { TimelineView } from "./views/timeline";

/** Rail keys: 1 to 9, then 0. */
const keyOf = (i: number) => (i < 9 ? String(i + 1) : "0");

export function mountApp(root: HTMLElement) {
  root.innerHTML = `
  <div class="shell" id="shell">
    <header class="top">
      <div class="brand"><span class="mark"></span><span class="word">throng</span>${transport.kind === "demo" ? `<span class="demo-badge" title="A recorded swarm replayed in the page">demo</span>` : ""}</div>
      <div class="run"><span class="pill" id="status">idle</span><span class="goal" id="goal">No swarm running</span></div>
      <div class="tro" id="tro"></div>
      <div class="actions">
        <button class="ghost cmdk" id="cmdk" title="Command bar (Ctrl+K)">${ICONS.search}<span>Commands</span><kbd>Ctrl</kbd><kbd>K</kbd></button>
        <button class="ghost danger" id="stop" hidden>${ICONS.stop}<span>Stop</span></button>
        <button class="ghost icon" id="themeBtn" title="Light or dark (T)"></button>
      </div>
    </header>
    <nav class="rail" id="rail"></nav>
    <main class="main"><div class="views" id="views"></div><div class="dock" id="dock"></div></main>
    <div class="insp-host" id="insp"></div>
    <footer class="status" id="sb"></footer>
  </div>
  <div class="toast" id="toast" hidden></div>`;

  const lanesWrap = document.createElement("div");
  lanesWrap.className = "lanes-canvas";
  lanesWrap.innerHTML = `<canvas></canvas>`;
  // The lanes canvas needs a sized parent before it measures; the resources view adopts it.
  const lanes = new Lanes(lanesWrap.querySelector("canvas")!);
  lanes.show(false);
  store.onEngine((e) => lanes.onEvent(e));

  const fieldView = new FieldView();
  const changes = new ChangesView();
  const chatView = new ChatView((v) => setView(v), (m, bad) => toast(m, bad));
  const views: View[] = [chatView, fieldView, new StreamView(), new GraphView(), changes, new TimelineView(), new ResourcesView(lanes, lanesWrap), new CostView(), new AgentsView(), new KnowledgeView(), new ArenaView()];
  const viewsEl = document.getElementById("views")!;
  for (const v of views) viewsEl.appendChild(v.el);

  const rail = document.getElementById("rail")!;
  rail.innerHTML = views.map((v, i) => `<button data-v="${v.id}" title="${v.title} (${keyOf(i)})">${v.icon}<span>${v.title}</span><kbd>${keyOf(i)}</kbd></button>`).join("") + `<span class="grow"></span><button id="railInsp" title="Inspector (I)">${ICONS.panel}<span>Inspector</span><kbd>I</kbd></button>`;

  let current: View = fieldView;
  const setView = (id: string) => {
    const v = views.find((x) => x.id === id);
    if (!v) return;
    if (current !== v) current.show(false);
    current = v;
    v.show(true);
    shell.classList.toggle("chat-on", id === "chat");
    paintTop();
    rail.querySelectorAll<HTMLButtonElement>("[data-v]").forEach((b) => b.classList.toggle("on", b.dataset.v === id));
    try {
      localStorage.setItem("throng.view", id);
    } catch {
      /* private mode */
    }
  };
  rail.querySelectorAll<HTMLButtonElement>("[data-v]").forEach((b) => (b.onclick = () => setView(b.dataset.v!)));

  // inspector
  const insp = new Inspector();
  document.getElementById("insp")!.appendChild(insp.el);
  const shell = document.getElementById("shell")!;
  let inspOpen = true;
  try {
    inspOpen = localStorage.getItem("throng.insp") !== "0";
  } catch {
    /* private mode */
  }
  const setInsp = (on: boolean) => {
    inspOpen = on;
    shell.classList.toggle("no-insp", !on);
    insp.el.hidden = !on;
    document.getElementById("railInsp")!.classList.toggle("on", on);
    try {
      localStorage.setItem("throng.insp", on ? "1" : "0");
    } catch {
      /* private mode */
    }
    if (on) insp.render();
  };
  document.getElementById("railInsp")!.onclick = () => setInsp(!inspOpen);
  insp.onReview = () => setView("changes");
  insp.onAgentEdits = (id) => {
    changes.showAgent(id);
    setView("changes");
  };
  insp.onApply = () => void applyChange();
  fieldView.onReview = () => setView("changes");
  store.on("select", () => {
    if (store.selected && !inspOpen) setInsp(true);
    shell.classList.toggle("has-sel", !!store.selected);
  });

  // composer
  const composer = new Composer(false);
  document.getElementById("dock")!.appendChild(composer.el);
  composer.onStarted = () => {
    toast("Swarm starting. Agents appear in the field as they spawn.");
    if (current.id === "knowledge" || current.id === "changes") setView("field");
  };
  composer.onError = (m) => toast(m, true);

  // toasts
  const toastEl = document.getElementById("toast")!;
  let toastTimer = 0;
  function toast(msg: string, bad = false) {
    toastEl.textContent = msg;
    toastEl.className = `toast${bad ? " bad" : ""}`;
    toastEl.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => (toastEl.hidden = true), 5200);
  }
  setToast(toast);
  host.onMessage((m) => {
    if (m.action === "view") setView(m.view);
    else if (m.action === "select") store.select(m.agent);
    else if (m.action === "toast") toast(m.text, m.bad);
  });

  async function applyChange() {
    try {
      const files = await host.apply(store.result?.id ?? null);
      store.markApplied();
      toast(`Applied to ${plural(files.length, "file")}.`);
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), true);
    }
  }

  async function stopSwarm() {
    const b = document.getElementById("stop") as HTMLButtonElement;
    if (b.hidden || b.disabled) return;
    b.disabled = true;
    try {
      await transport.call("stop", { id: store.run?.id ?? null });
      toast("Stopping: agents finish their current step, then stop. Verified work is kept.");
    } catch (e) {
      b.disabled = false;
      toast(String(e instanceof Error ? e.message : e), true);
    }
  }
  document.getElementById("stop")!.onclick = () => void stopSwarm();

  // theme
  const themeBtn = document.getElementById("themeBtn")!;
  const paintTheme = () => (themeBtn.innerHTML = theme.light ? ICONS.moon : ICONS.sun);
  theme.onChange(paintTheme);
  paintTheme();
  themeBtn.onclick = () => theme.toggle();
  if (theme.vscode) themeBtn.hidden = true;

  // top bar and status line
  const status = document.getElementById("status")!;
  const goal = document.getElementById("goal")!;
  const tro = document.getElementById("tro")!;
  const sb = document.getElementById("sb")!;
  const prev = new Map<string, string>();
  const readout = (k: string, v: string, label: string, cls = "") => {
    const changed = prev.has(k) && prev.get(k) !== v;
    prev.set(k, v);
    return `<div class="t ${cls}${changed ? " flash" : ""}"><b>${v}</b><span>${label}</span></div>`;
  };
  const paintTop = () => {
    const run = store.run;
    // No swarm yet and the chat in front: the pill tells whether the lead is working.
    const st = run?.status ?? (current.id === "chat" ? (session.running ? "working" : "ready") : "idle");
    status.textContent = st;
    status.className = `pill ${st === "working" ? "running" : st.split(":")[0].replace(/\s+/g, "-")}`;
    goal.textContent = run ? run.goal.split("\n")[0] : current.id === "chat" ? session.title || "New chat" : "No swarm running";
    goal.title = run?.goal ?? "";
    const stop = document.getElementById("stop") as HTMLButtonElement;
    stop.hidden = !store.running;
    if (!store.running) stop.disabled = false;
    shell.classList.toggle("idle", !run);
    shell.classList.toggle("running", store.running);
    if (!run) {
      tro.innerHTML = "";
      return;
    }
    const c = store.counts();
    const sp = store.spend();
    const elapsed = (run.t1 ?? store.clock()) - run.t0;
    tro.innerHTML =
      readout("w", fmtInt(c.alive), "working", c.alive ? "live" : "") +
      readout("v", fmtInt(c.verified), "verified", c.verified ? "ok" : "") +
      readout("f", fmtInt(c.failed), "failed", c.failed ? "bad" : "") +
      readout("t", fmtClock(elapsed), "elapsed", "dim") +
      readout("s", sp.usd > 0 ? fmtUsd(sp.usd) : fmtInt(sp.tokens), sp.usd > 0 ? (sp.budgetUsd ? `of ${fmtUsd(sp.budgetUsd)}` : "spent") : "tokens", "dim");
  };
  const paintStatus = () => {
    const m = store.metrics;
    const env = store.env;
    const n = env?.topology.lanes.length ?? 0;
    const busy = Math.min(n, store.lanesBusy);
    const bars = n ? `<span class="lanebar" title="${busy} of ${n} CPU lanes hold an engine job">${Array.from({ length: Math.min(n, 32) }, (_, i) => `<i class="${i < Math.round((busy / n) * Math.min(n, 32)) ? "on" : ""}"></i>`).join("")}</span>` : "";
    const e = m?.engine;
    const hit = e && e.requests ? fmtPct((e.hits + e.coalesced) / e.requests) : "–";
    const conn = transport.kind === "demo" ? `<span class="conn demo"></span>demo replay` : m ? `<span class="conn live"></span>${transport.kind === "vscode" ? "connected" : "live"}` : `<span class="conn"></span>connecting`;
    sb.innerHTML = `<span class="sbi">${conn}</span><span class="sbi dim">throng ${esc(env?.version ?? "")}</span><span class="sep"></span>
      <span class="sbi">${bars}<span class="dim">lanes</span> ${busy}/${n}</span>
      <span class="sbi"><span class="dim">cache</span> ${hit}</span>
      <span class="sbi"><span class="dim">model</span> ${m ? `${fmtInt(m.llm.tokens_per_sec)} tok/s · ${m.llm.inflight} in flight` : "–"}</span>
      ${m?.mem ? `<span class="sbi"><span class="dim">RAM</span> ${fmtBytes(m.mem.total - m.mem.avail)} / ${fmtBytes(m.mem.total)}</span>` : ""}
      <span class="grow"></span>
      ${store.run ? `<span class="sbi dim">${esc(store.run.provider)}/${esc(store.run.model)}</span>` : env ? `<span class="sbi dim">Ollama ${env.ollama.reachable ? `ready · ${env.ollama.models.length} models` : "not running"}</span>` : ""}
      ${transport.kind === "demo" ? `<button class="ghost small" id="replay">Replay</button>` : ""}`;
    const rp = document.getElementById("replay");
    if (rp) rp.onclick = () => void host.start({ mode: "fix", goal: "" });
  };
  store.on(["run", "agents", "metrics", "result"], paintTop);
  session.on(["session", "running"], paintTop);
  store.on(["metrics", "engine", "run"], paintStatus);
  window.setInterval(paintTop, 1000);

  // the command bar
  const running = () => store.running;
  const follow = () => {
    const live = store.list().filter((a) => isActive(a.state));
    const pick = live.sort((a, b) => b.calls.length + b.streamed / 400 - (a.calls.length + a.streamed / 400))[0];
    if (pick) store.select(pick.id);
    else toast("No agent is working right now.");
  };
  const commands = (): Command[] => [
    { id: "compose", group: "Swarm", title: "New goal", hint: "focus the input", keys: "N", run: () => composer.focus() },
    { id: "fix", group: "Swarm", title: "Fix: find and fix real bugs", hint: "empty goal, Fix mode", run: () => (composer.setGoal("", "fix"), composer.focus()) },
    { id: "build", group: "Swarm", title: "Build a feature", run: () => (composer.setGoal("", "build"), composer.focus()) },
    { id: "review", group: "Swarm", title: "Review the repository", run: () => (composer.setGoal("", "review"), composer.focus()) },
    { id: "verify", group: "Swarm", title: "Verify the workspace", hint: "run your tests through the engine", run: verify },
    { id: "stop", group: "Swarm", title: "Stop the swarm", hint: "agents finish their step; verified work is kept", when: running, run: stopSwarm },
    { id: "apply", group: "Swarm", title: "Apply the verified change", when: () => !!store.result?.verified?.ok && !store.result.applied && !!store.patchText, run: applyChange },
    ...views.map((v, i) => ({ id: `view-${v.id}`, group: "View", title: v.title, keys: keyOf(i), run: () => setView(v.id) })),
    { id: "insp", group: "View", title: "Toggle the inspector", keys: "I", run: () => setInsp(!inspOpen) },
    { id: "theme", group: "View", title: "Light or dark", keys: "T", when: () => !theme.vscode, run: () => theme.toggle() },
    { id: "follow", group: "Agents", title: "Follow the busiest agent", keys: "F", when: () => store.agents.size > 0, run: follow },
    { id: "next", group: "Agents", title: "Next agent", keys: "J", when: () => store.agents.size > 0, run: () => stepAgent(1) },
    { id: "prev", group: "Agents", title: "Previous agent", keys: "K", when: () => store.agents.size > 0, run: () => stepAgent(-1) },
    { id: "help", group: "Help", title: "Keyboard shortcuts", keys: "?", run: () => palette.help() },
  ];
  const palette = new Palette(commands);
  palette.addSource(() => store.list().map((a) => ({ id: `agent:${a.id}`, group: "Agents in this swarm", title: a.id, hint: `${a.state} · ${a.task.slice(0, 80)}`, run: () => store.select(a.id) })));
  palette.addSource(async () =>
    (await transport.call<PastRun[]>("history", { limit: 30 })).map((r) => ({
      id: `run:${r.id}`,
      group: "Past runs",
      title: (r.goal ?? r.id).split("\n")[0].slice(0, 90),
      hint: `${r.status} · ${r.agents ?? "?"} agents · ${new Date(r.modified_ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}`,
      run: () => openPast(r.id),
    })),
  );
  for (const c of commands()) {
    if (!c.keys || c.keys === "?") continue;
    palette.bind(c.keys.toLowerCase(), () => {
      if (!c.when || c.when()) void c.run();
    });
  }
  document.getElementById("cmdk")!.onclick = () => void palette.show();
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !palette.open && !(e.target as HTMLElement).closest("textarea, input")) {
      if (store.selected) store.select(null);
    }
  });

  async function openPast(id: string) {
    if (id === store.run?.id) {
      store.showPast(null);
      return setView("changes");
    }
    try {
      const r = await transport.call<{ result: SwarmResult; patch_text: string | null }>("run_result", { id });
      store.showPast(r);
      setView("changes");
    } catch (e) {
      const msg = String(e instanceof Error ? e.message : e);
      toast(/no result/.test(msg) ? "That run stopped before it finished, so there is no result to show." : msg, true);
    }
  }

  async function verify() {
    toast("Running your tests through the engine…");
    try {
      const r = await host.verify();
      if (!r) return toast("Pick a repository first (Options in the composer).", true);
      const passed = r.units.reduce((a, u) => a + u.passed, 0);
      const failed = r.units.reduce((a, u) => a + u.failed, 0);
      toast(`${r.ok ? "Passed" : "Failed"}: ${passed} passed, ${failed} failed, ${r.units.filter((u) => u.cached).length}/${r.units.length} units from cache.`, !r.ok);
    } catch (e) {
      toast(String(e instanceof Error ? e.message : e), true);
    }
  }

  // boot
  // Chat first in the desktop app and a browser tab; in VS Code the panel is for the swarm views (the sidebar is the chat).
  let start = host.kind === "vscode" || (transport.kind === "demo" && !sessionDemo) ? "field" : "chat";
  try {
    start = new URLSearchParams(location.search).get("view") ?? localStorage.getItem("throng.view") ?? start;
  } catch {
    /* private mode */
  }
  setView(views.some((v) => v.id === start) ? start : "chat");
  setInsp(inspOpen);
  paintTop();
  paintStatus();
  store.start();
  session.start();
  const shared = host.defaults().session;
  if (shared) void session.attach(shared).catch(() => {});
  void store
    .boot()
    .then(() => {
      lanes.setTopology(store.env!.topology);
      composer.refreshChip();
      paintStatus();
    })
    .catch((e) => toast(`Could not reach throng: ${e instanceof Error ? e.message : e}`, true));
  if (!fieldView.field.supported) toast("WebGL2 is unavailable, so the swarm field is off. Every other view works.", true);

  const showKnowledge = (repo: string) => {
    void store.loadKnowledge(repo);
    setView("knowledge");
  };
  (window as unknown as { throng: unknown }).throng = { setView, select: (id: string | null) => store.select(id), store, session, chat: chatView.chat, composer, theme, toast, setInsp, showKnowledge };
}
