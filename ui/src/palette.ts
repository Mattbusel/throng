// Command bar (Ctrl+K or /) and single-key shortcuts. main.ts registers the
// commands; the bar also lists agents and past runs, so anything is a few keys away.

export interface Command {
  id: string;
  title: string;
  group: string;
  hint?: string;
  keys?: string;
  when?: () => boolean;
  run: () => void | Promise<void>;
}

type Source = () => Command[] | Promise<Command[]>;

const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

/** Subsequence match; lower is better, -1 is no match. Word starts and runs score best. */
function score(q: string, text: string): number {
  if (!q) return 0;
  const t = text.toLowerCase();
  const direct = t.indexOf(q);
  if (direct >= 0) return direct === 0 || /\W/.test(t[direct - 1]) ? direct * 0.01 : 1 + direct * 0.01;
  let i = 0;
  let gaps = 0;
  let last = -1;
  for (const ch of q) {
    const j = t.indexOf(ch, i);
    if (j < 0) return -1;
    if (last >= 0) gaps += j - last - 1;
    last = j;
    i = j + 1;
  }
  return 10 + gaps;
}

export class Palette {
  private el: HTMLElement;
  private input!: HTMLInputElement;
  private list!: HTMLElement;
  private items: Command[] = [];
  private shown: Command[] = [];
  private cur = 0;
  private sources: Source[] = [];
  private keys = new Map<string, () => void>();

  constructor(private commands: () => Command[]) {
    this.el = document.createElement("div");
    this.el.className = "pal-scrim";
    this.el.hidden = true;
    document.body.appendChild(this.el);
    this.el.addEventListener("mousedown", (e) => {
      if (e.target === this.el) this.close();
    });
    document.addEventListener("keydown", (e) => this.onKey(e), true);
  }

  get open(): boolean {
    return !this.el.hidden;
  }

  /** Extra rows (agents, past runs) fetched each time the bar opens. */
  addSource(s: Source) {
    this.sources.push(s);
  }

  /** A single-key shortcut, ignored while typing in a field. */
  bind(key: string, fn: () => void) {
    this.keys.set(key, fn);
  }

  async show(prefix = "") {
    this.el.hidden = false;
    this.el.innerHTML = `<div class="pal" role="dialog" aria-label="Command bar">
      <div class="pal-in"><span class="pal-k">›</span><input spellcheck="false" placeholder="Type a command, an agent, or a past run"><kbd>Esc</kbd></div>
      <div class="pal-list" role="listbox"></div>
      <div class="pal-foot"><span><kbd>↑</kbd><kbd>↓</kbd> move</span><span><kbd>Enter</kbd> run</span><span><kbd>?</kbd> all shortcuts</span></div>
    </div>`;
    this.input = this.el.querySelector("input")!;
    this.list = this.el.querySelector(".pal-list")!;
    this.input.value = prefix;
    this.input.oninput = () => {
      this.cur = 0;
      this.render();
    };
    this.list.addEventListener("mousemove", (e) => {
      const r = (e.target as HTMLElement).closest("[data-i]") as HTMLElement | null;
      if (r && Number(r.dataset.i) !== this.cur) {
        this.cur = Number(r.dataset.i);
        this.mark();
      }
    });
    this.list.addEventListener("click", (e) => {
      const r = (e.target as HTMLElement).closest("[data-i]") as HTMLElement | null;
      if (r) void this.run(Number(r.dataset.i));
    });
    this.input.focus();
    this.items = this.commands().filter((c) => !c.when || c.when());
    this.cur = 0;
    this.render();
    const extra = await Promise.all(this.sources.map(async (s) => {
      try {
        return await s();
      } catch {
        return [];
      }
    }));
    if (!this.open) return;
    this.items = this.items.concat(extra.flat());
    this.render();
  }

  close() {
    this.el.hidden = true;
    this.el.innerHTML = "";
  }

  help() {
    const rows = this.commands().filter((c) => c.keys);
    this.el.hidden = false;
    this.el.innerHTML = `<div class="pal help" role="dialog" aria-label="Keyboard shortcuts">
      <div class="pal-head"><span>Keyboard shortcuts</span><kbd>Esc</kbd></div>
      <div class="keys">
        <div><kbd>Ctrl</kbd><kbd>K</kbd> or <kbd>/</kbd><span>Command bar</span></div>
        ${rows.map((c) => `<div>${c.keys!.split(" ").map((k) => `<kbd>${esc(k)}</kbd>`).join("")}<span>${esc(c.title)}</span></div>`).join("")}
        <div><kbd>Esc</kbd><span>Close, or stop following an agent</span></div>
      </div>
    </div>`;
  }

  private render() {
    const q = this.input.value.trim().toLowerCase();
    const scored = this.items
      .map((c, i) => ({ c, i, s: score(q, `${c.title} ${c.hint ?? ""} ${c.group}`) }))
      .filter((x) => x.s >= 0);
    if (q) scored.sort((a, b) => a.s - b.s || a.i - b.i);
    this.shown = scored.slice(0, 60).map((x) => x.c);
    if (!this.shown.length) {
      this.list.innerHTML = `<div class="pal-none">Nothing matches “${esc(q)}”.</div>`;
      return;
    }
    let group = "";
    this.list.innerHTML = this.shown
      .map((c, i) => {
        const head = !q && c.group !== group ? `<div class="pal-g">${esc(c.group)}</div>` : "";
        group = c.group;
        return `${head}<div class="pal-r" data-i="${i}" role="option"><span class="t">${esc(c.title)}</span>${c.hint ? `<span class="h">${esc(c.hint)}</span>` : ""}${
          c.keys ? `<span class="ks">${c.keys.split(" ").map((k) => `<kbd>${esc(k)}</kbd>`).join("")}</span>` : ""
        }</div>`;
      })
      .join("");
    this.mark();
  }

  private mark() {
    this.list.querySelectorAll(".pal-r").forEach((r) => r.classList.toggle("on", Number((r as HTMLElement).dataset.i) === this.cur));
    this.list.querySelector(".pal-r.on")?.scrollIntoView({ block: "nearest" });
  }

  private async run(i: number) {
    const c = this.shown[i];
    if (!c) return;
    this.close();
    await c.run();
  }

  private onKey(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      if (this.open) this.close();
      else void this.show();
      return;
    }
    if (this.open) {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        this.close();
      } else if (this.list && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
        e.preventDefault();
        const n = this.shown.length;
        if (n) this.cur = (this.cur + (e.key === "ArrowDown" ? 1 : n - 1)) % n;
        this.mark();
      } else if (this.list && e.key === "Enter") {
        e.preventDefault();
        void this.run(this.cur);
      }
      return;
    }
    const t = e.target as HTMLElement;
    if (e.ctrlKey || e.metaKey || e.altKey || t.closest("input, textarea, select, [contenteditable]")) return;
    const scrim = document.getElementById("launch");
    if (scrim && !scrim.hidden) return;
    if (e.key === "/") {
      e.preventDefault();
      void this.show();
      return;
    }
    if (e.key === "?") {
      e.preventDefault();
      this.help();
      return;
    }
    const fn = this.keys.get(e.key.toLowerCase());
    if (fn) {
      e.preventDefault();
      fn();
    }
  }
}
