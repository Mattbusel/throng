// The one obvious input: type a goal, pick Fix, Build or Review, press Enter.
// Everything else (agents, budget, model, repository) sits behind one Options
// button, filled from the host's defaults (VS Code settings, or what you used
// last in a browser).

import { esc, h } from "./fmt";
import { MODES, type Mode } from "./modes";
import { store } from "./store";
import { host, transport } from "./transport";
import { ICONS } from "./views/common";

const PROVIDERS: [string, string][] = [
  ["claude-code", "Claude plan"],
  ["codex", "ChatGPT plan"],
  ["ollama", "Ollama"],
  ["anthropic", "Anthropic"],
  ["openai", "OpenAI"],
  ["openrouter", "OpenRouter"],
  ["gemini", "Gemini"],
  ["lmstudio", "LM Studio"],
  ["openai-compatible", "OpenAI-compatible"],
];

export class Composer {
  readonly el: HTMLFormElement;
  private mode: Mode = "fix";
  private ta: HTMLTextAreaElement;
  private busy = false;
  onStarted: (id: string) => void = () => {};
  onError: (msg: string) => void = () => {};

  constructor(private compact = false) {
    try {
      const m = localStorage.getItem("throng.mode") as Mode | null;
      if (m && MODES.some((x) => x.id === m)) this.mode = m;
    } catch {
      /* private mode */
    }
    this.el = h<HTMLFormElement>(`<form class="composer${compact ? " compact" : ""}" autocomplete="off">
      <div class="cm-in"><span class="cm-k">${ICONS.bolt}</span><textarea rows="1" spellcheck="false" placeholder="What should the swarm do?"></textarea><button type="submit" class="go" title="Run (Enter)"><span>Run</span>${ICONS.enter}</button></div>
      <div class="cm-bar"><div class="seg modes" role="radiogroup">${MODES.map((m) => `<button type="button" role="radio" data-m="${m.id}">${m.label}</button>`).join("")}</div>
        <span class="cm-hint"></span><span class="grow"></span><button type="button" class="chip cm-opt" title="Options"></button></div>
      <div class="cm-opts" hidden></div><div class="cm-err" hidden></div></form>`);
    this.ta = this.el.querySelector("textarea")!;
    this.ta.addEventListener("input", () => this.grow());
    this.ta.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        this.el.requestSubmit();
      } else if (e.key === "Escape") {
        this.ta.blur();
      } else if (e.altKey && ["1", "2", "3"].includes(e.key)) {
        e.preventDefault();
        this.setMode(MODES[Number(e.key) - 1].id);
      }
    });
    this.el.querySelectorAll<HTMLButtonElement>(".modes button").forEach((b) => (b.onclick = () => this.setMode(b.dataset.m as Mode)));
    this.el.querySelector<HTMLButtonElement>(".cm-opt")!.onclick = () => this.toggleOpts();
    this.el.onsubmit = (e) => {
      e.preventDefault();
      void this.submit();
    };
    this.setMode(this.mode);
    this.refreshChip();
    host.onMessage((m) => {
      if (m.action === "defaults") this.refreshChip();
      if (m.action === "compose") {
        if (m.mode && MODES.some((x) => x.id === m.mode)) this.setMode(m.mode as Mode);
        if (m.goal !== undefined) {
          this.ta.value = m.goal;
          this.grow();
        }
        this.focus();
        if (m.submit) this.el.requestSubmit();
      }
    });
  }

  focus() {
    this.ta.focus();
    this.ta.setSelectionRange(this.ta.value.length, this.ta.value.length);
  }

  setGoal(goal: string, mode?: Mode) {
    if (mode) this.setMode(mode);
    this.ta.value = goal;
    this.grow();
  }

  private grow() {
    this.ta.style.height = "auto";
    this.ta.style.height = `${Math.min(this.compact ? 160 : 140, this.ta.scrollHeight)}px`;
  }

  setMode(m: Mode) {
    this.mode = m;
    try {
      localStorage.setItem("throng.mode", m);
    } catch {
      /* private mode */
    }
    this.el.querySelectorAll<HTMLButtonElement>(".modes button").forEach((b) => {
      b.classList.toggle("on", b.dataset.m === m);
      b.setAttribute("aria-checked", String(b.dataset.m === m));
    });
    const def = MODES.find((x) => x.id === m)!;
    this.el.querySelector(".cm-hint")!.textContent = this.compact ? "" : def.hint;
    this.ta.placeholder = m === "fix" ? "Describe the bug, or leave empty to find and fix real bugs" : m === "build" ? "Describe the feature to build" : "What to review (a file, a module), or leave empty for the whole repo";
    this.el.dataset.mode = m;
  }

  refreshChip() {
    if (transport.kind === "demo") {
      this.el.querySelector(".cm-opt")!.innerHTML = `<span>demo: a recorded swarm, replayed</span>${ICONS.gear}`;
      return;
    }
    const d = host.defaults();
    const agents = d.agents ?? 8;
    const model = d.model || (d.provider === "ollama" || !d.provider ? store.env?.ollama.models[0] : "") || store.env?.default_models[d.provider ?? "ollama"] || "default model";
    const repo = d.repo ? d.repo.replace(/[\\/]+$/, "").split(/[\\/]/).pop() : "";
    this.el.querySelector(".cm-opt")!.innerHTML = `${repo ? `${ICONS.folder}<span>${esc(repo)}</span><i></i>` : ""}<span>${agents} agents</span><i></i><span>${esc(d.provider ?? "ollama")}/${esc(model)}</span>${d.budget_usd ? `<i></i><span>$${d.budget_usd} cap</span>` : ""}${ICONS.gear}`;
  }

  private toggleOpts() {
    const box = this.el.querySelector<HTMLElement>(".cm-opts")!;
    if (!box.hidden) {
      box.hidden = true;
      return;
    }
    const d = host.defaults();
    const vs = host.kind === "vscode";
    const agents = d.agents ?? 8;
    const toPos = (n: number) => Math.round((Math.log(Math.max(1, n)) / Math.log(1000)) * 100);
    const fromPos = (v: number) => Math.max(1, Math.round(Math.pow(1000, v / 100)));
    box.innerHTML = `
      <label class="f">Agents <b class="ag-v">${agents}</b><input type="range" class="ag" min="0" max="100" value="${toPos(agents)}"><small>1 to 1000. More agents try more approaches at once; the engine shares builds between them.</small></label>
      <label class="f">Spend cap (USD) <input type="number" class="bud" min="0" step="0.5" placeholder="no cap" value="${d.budget_usd ?? ""}"><small>The swarm stops when it is reached. Local models cost nothing.</small></label>
      ${
        vs
          ? `<div class="f">Model <span class="mv">${esc(d.provider ?? "ollama")}/${esc(d.model || "default")}</span><button type="button" class="ghost small set">Change in settings</button><small>Keys live in VS Code's secret storage and reach throng only through its environment.</small></div>`
          : `<div class="f">Provider<div class="seg prov">${PROVIDERS.map(([k, n]) => `<button type="button" data-p="${k}" class="${(d.provider ?? "ollama") === k ? "on" : ""}">${n}</button>`).join("")}</div></div>
             <label class="f">Model <input class="mdl" list="cm-models" placeholder="${esc(store.env?.default_models[d.provider ?? "ollama"] ?? "")}" value="${esc(d.model ?? "")}"><datalist id="cm-models"></datalist></label>
             <label class="f">Repository <span class="row"><input class="repo" placeholder="C:\\path\\to\\repo" value="${esc(d.repo ?? "")}">${host.kind === "tauri" ? `<button type="button" class="ghost small pick">Browse</button>` : ""}</span></label>
             <label class="f key" hidden>API key <input class="k" type="password" placeholder="kept in memory for this session"></label>`
      }`;
    box.hidden = false;
    const ag = box.querySelector<HTMLInputElement>(".ag")!;
    ag.oninput = () => (box.querySelector(".ag-v")!.textContent = String(fromPos(Number(ag.value))));
    const save = () => {
      const patch: Record<string, unknown> = { agents: fromPos(Number(ag.value)) };
      const bud = box.querySelector<HTMLInputElement>(".bud")!.value.trim();
      patch.budget_usd = bud ? Number(bud) : undefined;
      if (!vs) {
        patch.model = box.querySelector<HTMLInputElement>(".mdl")!.value.trim() || undefined;
        patch.repo = box.querySelector<HTMLInputElement>(".repo")!.value.trim() || undefined;
        patch.provider = box.querySelector<HTMLButtonElement>(".prov button.on")?.dataset.p ?? "ollama";
      }
      setDefaults(patch);
      this.refreshChip();
    };
    box.addEventListener("input", save);
    box.addEventListener("change", save);
    box.querySelector<HTMLButtonElement>(".set")?.addEventListener("click", () => host.openSettings());
    box.querySelector<HTMLButtonElement>(".pick")?.addEventListener("click", async () => {
      const p = await host.pickFolder();
      if (p) {
        box.querySelector<HTMLInputElement>(".repo")!.value = p;
        save();
      }
    });
    const listModels = async (p: string) => {
      const needsKey = p !== "ollama" && p !== "lmstudio" && p !== "claude-code" && p !== "codex" && !(p === "anthropic" ? store.env?.keys.anthropic : p === "openai" ? store.env?.keys.openai : false);
      const keyBox = box.querySelector<HTMLElement>(".key");
      if (keyBox) keyBox.hidden = !needsKey;
      let models: string[] = p === "ollama" ? (store.env?.ollama.models ?? []) : [];
      if (!models.length) models = await transport.call<string[]>("models", { kind: p }).catch(() => []);
      const dl = box.querySelector("#cm-models");
      if (dl) dl.innerHTML = models.map((m) => `<option value="${esc(m)}">`).join("");
    };
    box.querySelectorAll<HTMLButtonElement>(".prov button").forEach(
      (b) =>
        (b.onclick = () => {
          box.querySelectorAll(".prov button").forEach((x) => x.classList.toggle("on", x === b));
          save();
          void listModels(b.dataset.p!);
        }),
    );
    if (!vs) void listModels(d.provider ?? "ollama");
    box.querySelector<HTMLInputElement>(".k")?.addEventListener("change", (e) => {
      const key = (e.target as HTMLInputElement).value.trim();
      if (key) void transport.call("set_key", { kind: host.defaults().provider ?? "ollama", key });
    });
  }

  private async submit() {
    if (this.busy) return;
    const goal = this.ta.value.trim();
    const err = this.el.querySelector<HTMLElement>(".cm-err")!;
    err.hidden = true;
    this.busy = true;
    this.el.classList.add("busy");
    const go = this.el.querySelector<HTMLButtonElement>(".go")!;
    go.disabled = true;
    try {
      // First run outside VS Code: ask for the repository instead of failing.
      if (!host.defaults().repo && host.kind === "tauri") {
        const p = await host.pickFolder();
        if (p) setDefaults({ repo: p });
      } else if (!host.defaults().repo && host.kind === "browser") {
        if (this.el.querySelector<HTMLElement>(".cm-opts")!.hidden) this.toggleOpts();
        this.el.querySelector<HTMLInputElement>(".cm-opts .repo")?.focus();
        throw new Error("Which repository? Enter its path in Options, then press Enter again.");
      }
      const d = host.defaults();
      let model = d.model;
      // Ollama with no model chosen: use one that is installed rather than a default that is not.
      if ((d.provider ?? "ollama") === "ollama" && !model && store.env?.ollama.models.length && !store.env.ollama.models.includes(store.env.default_models.ollama)) model = store.env.ollama.models[0];
      const r = await host.start({ mode: this.mode, goal, agents: d.agents, budget_usd: d.budget_usd, model });
      this.ta.value = "";
      this.grow();
      this.el.querySelector<HTMLElement>(".cm-opts")!.hidden = true;
      this.onStarted(r.id);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      err.textContent = msg;
      err.hidden = false;
      this.onError(msg);
    } finally {
      this.busy = false;
      this.el.classList.remove("busy");
      go.disabled = false;
    }
  }
}

function setDefaults(patch: Record<string, unknown>) {
  try {
    const cur = JSON.parse(localStorage.getItem("throng.compose") ?? "{}") as Record<string, unknown>;
    localStorage.setItem("throng.compose", JSON.stringify({ ...cur, ...patch }));
  } catch {
    /* private mode */
  }
  if (host.kind === "vscode") void transport.call("host:overrides", patch);
}
