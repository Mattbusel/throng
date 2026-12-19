// Diff review: the verified change (or any agent's edits) per file, side by
// side or unified, with the engine's verdict on top and Apply / Copy / Open in
// the editor. Nothing touches your files until you press Apply.

import { esc, fmtInt, fmtMs, plural } from "../fmt";
import { parsePatch, splitRows, type DiffLine, type FileDiff } from "../patch";
import { store } from "../store";
import { host } from "../transport";
import type { CheckBrief, SwarmResult } from "../types";
import { checkPasses } from "../verdict";
import { ICONS, View } from "./common";

type Layout = "split" | "unified";

const KW = /\b(fn|let|mut|pub|use|mod|impl|struct|enum|trait|match|if|else|for|while|loop|return|in|as|const|static|self|Self|crate|super|where|async|await|move|ref|type|true|false|None|Some|Ok|Err|function|var|export|import|from|class|interface|extends|new|def|lambda|yield|null|undefined|package|func|go|defer)\b/g;

/** Tiny highlighter: strings, comments, keywords, numbers. Escapes as it goes. */
function hl(s: string): string {
  const out: string[] = [];
  const re = /(\/\/.*$|#(?!\[).*$|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)'|\b\d[\d_.]*\b)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(s))) {
    out.push(esc(s.slice(last, m.index)).replace(KW, '<i class="k">$1</i>'));
    const tok = m[0];
    const cls = tok.startsWith("//") || tok.startsWith("#") ? "c" : tok.startsWith('"') || tok.startsWith("'") ? "s" : "n";
    out.push(`<i class="${cls}">${esc(tok)}</i>`);
    last = m.index + tok.length;
  }
  out.push(esc(s.slice(last)).replace(KW, '<i class="k">$1</i>'));
  return out.join("");
}

export function verdict(v: CheckBrief | null | undefined, r?: SwarmResult | null): string {
  if (!v) return `<div class="verdict none"><span class="vb">${ICONS.x}</span><div><b>Not verified</b><span>No check ran on this change.</span></div></div>`;
  const passed = v.units.reduce((a, u) => a + u.passed, 0);
  const failed = v.units.reduce((a, u) => a + u.failed, 0);
  const cached = v.units.filter((u) => u.cached).length;
  // Verified only when every test passed on the change, earlier failures included.
  const ok = checkPasses(v);
  return `<div class="verdict ${ok ? "ok" : "bad"}"><span class="vb">${ok ? ICONS.check : ICONS.x}</span><div><b>${ok ? "Verified by your tests" : "Your tests fail on this change"}</b><span>${esc(v.profile)} · ${passed} passed${failed ? ` · ${failed} failed` : ""} · ${v.units.length} unit${v.units.length === 1 ? "" : "s"}${cached ? `, ${cached} from cache` : ""} · ${fmtMs(v.wait_ms)}${r ? ` · ${r.verified_agents} of ${r.agents} agents verified${r.winner ? ` · winner ${esc(r.winner)}` : ""}` : ""}</span></div></div>`;
}

export class ChangesView extends View {
  readonly id = "changes";
  readonly title = "Changes";
  readonly icon = ICONS.diff;
  private layout: Layout = "split";
  private source = "final";
  private file = 0;
  private files: FileDiff[] = [];
  private patch = "";
  private key = "";

  constructor() {
    super("changes-view");
    try {
      this.layout = (localStorage.getItem("throng.difflayout") as Layout) || "split";
    } catch {
      /* private mode */
    }
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Changes</span><select id="csrc" class="sel"></select><span class="grow"></span>
      <div class="seg" id="clay"><button data-l="split">Split</button><button data-l="unified">Unified</button></div>
      <button class="ghost small" id="ccopy">Copy patch</button><button class="ghost small" id="cnative" hidden>Open in editor</button><button class="primary small" id="capply">Apply</button></div>
      <div id="cverdict"></div><div class="cbody"><nav class="cfiles scroll" id="cfiles"></nav><div class="cdiff scroll" id="cdiff"></div></div>`;
    this.el.querySelectorAll<HTMLButtonElement>("#clay button").forEach((b) => {
      b.classList.toggle("on", b.dataset.l === this.layout);
      b.onclick = () => {
        this.layout = b.dataset.l as Layout;
        try {
          localStorage.setItem("throng.difflayout", this.layout);
        } catch {
          /* private mode */
        }
        this.el.querySelectorAll("#clay button").forEach((x) => x.classList.toggle("on", x === b));
        this.renderDiff();
      };
    });
    this.el.querySelector<HTMLSelectElement>("#csrc")!.onchange = (e) => {
      this.source = (e.target as HTMLSelectElement).value;
      this.file = 0;
      this.key = "";
      this.mark();
    };
    this.el.querySelector<HTMLElement>("#cfiles")!.onclick = (e) => {
      const b = (e.target as HTMLElement).closest("[data-i]") as HTMLElement | null;
      if (!b) return;
      this.file = Number(b.dataset.i);
      this.el.querySelectorAll("#cfiles [data-i]").forEach((x) => x.classList.toggle("on", x === b));
      this.renderDiff();
    };
    this.el.querySelector<HTMLButtonElement>("#ccopy")!.onclick = (e) => {
      host.copy(this.patch);
      (e.target as HTMLButtonElement).textContent = "Copied";
      window.setTimeout(() => ((e.target as HTMLButtonElement).textContent = "Copy patch"), 1500);
    };
    const native = this.el.querySelector<HTMLButtonElement>("#cnative")!;
    native.hidden = host.kind !== "vscode";
    native.onclick = () => host.openDiff(store.result?.id ?? null);
    this.el.querySelector<HTMLButtonElement>("#capply")!.onclick = () => void this.apply();
    store.on(["result", "agents"], () => this.mark());
  }

  /** Jump here showing one agent's edits. */
  showAgent(id: string) {
    this.source = `agent:${id}`;
    this.key = "";
    this.file = 0;
    this.mark();
  }

  private async apply() {
    const b = this.el.querySelector<HTMLButtonElement>("#capply")!;
    b.disabled = true;
    b.textContent = "Applying…";
    try {
      const files = await host.apply(store.result?.id ?? null);
      store.markApplied();
      toastFn(`Applied to ${plural(files.length, "file")}.`);
    } catch (e) {
      toastFn(e instanceof Error ? e.message : String(e), true);
    }
    this.mark();
  }

  render() {
    const sel = this.el.querySelector<HTMLSelectElement>("#csrc")!;
    const withEdits = store.list().filter((a) => a.edits.length);
    const result = store.past?.result ?? store.result;
    const opts = [`<option value="final">${result ? (store.past ? "Past run: final change" : result.verified?.ok ? "Verified change" : "Final change") : "Final change (when the swarm finishes)"}</option>`]
      .concat(withEdits.map((a) => `<option value="agent:${esc(a.id)}">${esc(a.id)} · ${plural(a.edits.length, "edit")} · ${esc(a.state)}</option>`))
      .join("");
    if (sel.innerHTML !== opts) sel.innerHTML = opts;
    sel.value = this.source;
    if (sel.value !== this.source) {
      this.source = "final";
      sel.value = "final";
    }
    let patch = "";
    let verdictHtml = "";
    const apply = this.el.querySelector<HTMLButtonElement>("#capply")!;
    if (this.source === "final") {
      patch = (store.past ? store.past.patch_text : store.patchText) ?? "";
      verdictHtml = result ? verdict(result.verified, result) : `<div class="verdict wait"><span class="vb">${ICONS.bolt}</span><div><b>${store.running ? "The swarm is still working" : "No change yet"}</b><span>${store.running ? "The verified change appears here when the swarm finishes. Pick an agent above to see its edits so far." : "Start a swarm to get a change to review."}</span></div></div>`;
      const ok = !!result?.verified?.ok && !!patch;
      apply.hidden = !!store.past;
      apply.disabled = !ok || !!result?.applied;
      apply.textContent = result?.applied ? "Applied" : ok ? "Apply to workspace" : "Not verified";
    } else {
      const a = store.agents.get(this.source.slice(6));
      patch = a ? a.edits.map((e) => (e.diff.startsWith("---") ? e.diff : `--- a/${e.path}\n+++ b/${e.path}\n${e.diff}`)).join("\n") : "";
      const last = a?.checks[a.checks.length - 1];
      verdictHtml = last ? verdict(last.brief) : `<div class="verdict none"><span class="vb">${ICONS.x}</span><div><b>${esc(a?.id ?? "")} has not run a check yet</b><span>Edits shown as the agent made them.</span></div></div>`;
      apply.hidden = true;
    }
    this.el.querySelector("#cverdict")!.innerHTML = verdictHtml;
    const key = `${this.source}|${patch.length}|${patch.slice(0, 80)}`;
    if (key === this.key) return;
    this.key = key;
    this.patch = patch;
    this.files = parsePatch(patch);
    if (this.file >= this.files.length) this.file = 0;
    const list = this.el.querySelector("#cfiles")!;
    list.innerHTML = this.files.length
      ? this.files
          .map(
            (f, i) =>
              `<button data-i="${i}" class="${i === this.file ? "on" : ""}"><span class="fs ${f.status}">${f.status === "added" ? "A" : f.status === "deleted" ? "D" : "M"}</span><span class="fp" title="${esc(f.path)}"><b>${esc(f.path.split("/").pop())}</b><small>${esc(f.path.split("/").slice(0, -1).join("/"))}</small></span><span class="fn"><i class="add">+${f.add}</i><i class="del">−${f.del}</i></span></button>`,
          )
          .join("") + `<div class="ctotal">${plural(this.files.length, "file")} · <i class="add">+${fmtInt(this.files.reduce((a, f) => a + f.add, 0))}</i> <i class="del">−${fmtInt(this.files.reduce((a, f) => a + f.del, 0))}</i></div>`
      : "";
    this.renderDiff();
  }

  private renderDiff() {
    const box = this.el.querySelector<HTMLElement>("#cdiff")!;
    if (!this.files.length) {
      box.innerHTML = `<div class="quiet">${this.patch ? "This change has no file hunks." : "No change to show."}</div>`;
      return;
    }
    // Every file stacked, like a review page; very large changes show the picked file only.
    const lines = this.files.reduce((n, f) => n + f.hunks.reduce((m, h) => m + h.lines.length, 0), 0);
    const all = this.files.length <= 60 && lines <= 6000;
    const list = all ? this.files : [this.files[this.file]];
    box.innerHTML = list.map((f) => this.fileHtml(f, this.files.indexOf(f))).join("");
    box.querySelectorAll<HTMLButtonElement>("[data-open]").forEach((b) => (b.onclick = () => host.openFile(b.dataset.open!)));
    if (all) {
      const target = box.querySelector<HTMLElement>(`[data-fi="${this.file}"]`);
      if (target && this.file > 0) box.scrollTop = target.offsetTop - 4;
      else box.scrollTop = 0;
    }
  }

  private fileHtml(f: FileDiff, i: number): string {
    const num = (l?: DiffLine, side?: "o" | "n") => (l ? (side === "o" ? l.o : l.n) ?? "" : "");
    let html = `<div class="dfile" data-fi="${i}"><div class="dhead"><b>${esc(f.path)}</b><span class="fs ${f.status}">${f.status}</span><span class="fn"><i class="add">+${f.add}</i> <i class="del">−${f.del}</i></span>${host.kind === "vscode" ? `<button class="ghost small" data-open="${esc(f.path)}">Open file</button>` : ""}</div>`;
    if (this.layout === "split") {
      html += `<table class="d split"><colgroup><col class="ln"><col><col class="ln"><col></colgroup>`;
      for (const r of splitRows(f)) {
        if (r.kind === "hunk") {
          html += `<tr class="hk"><td colspan="4">${esc(r.header)}</td></tr>`;
          continue;
        }
        const lc = r.kind === "ctx" ? "" : r.l ? "del" : "nil";
        const rc = r.kind === "ctx" ? "" : r.r ? "add" : "nil";
        html += `<tr><td class="ln ${lc}">${num(r.l, "o")}</td><td class="cd ${lc}">${r.l ? hl(r.l.s) : ""}</td><td class="ln ${rc}">${num(r.r, "n")}</td><td class="cd ${rc}">${r.r ? hl(r.r.s) : ""}</td></tr>`;
      }
    } else {
      html += `<table class="d unified"><colgroup><col class="ln"><col class="ln"><col></colgroup>`;
      for (const h of f.hunks) {
        html += `<tr class="hk"><td colspan="3">${esc(h.header)}</td></tr>`;
        for (const l of h.lines) {
          const c = l.t === "+" ? "add" : l.t === "-" ? "del" : "";
          html += `<tr><td class="ln ${c}">${l.o ?? ""}</td><td class="ln ${c}">${l.n ?? ""}</td><td class="cd ${c}"><span class="sg">${l.t === " " ? "" : l.t === "-" ? "−" : "+"}</span>${hl(l.s)}</td></tr>`;
        }
      }
    }
    return `${html}</table></div>`;
  }
}

let toastFn: (msg: string, bad?: boolean) => void = () => {};
export function setToast(fn: (msg: string, bad?: boolean) => void) {
  toastFn = fn;
}
