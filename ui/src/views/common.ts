// Pieces every view shares: the base class (render only when visible and
// something changed), icons, check lines and diff rendering.

import { esc, fmtMs, rafThrottle } from "../fmt";
import type { CheckBrief } from "../types";

export abstract class View {
  abstract readonly id: string;
  abstract readonly title: string;
  abstract readonly icon: string;
  readonly el: HTMLElement;
  visible = false;
  protected dirty = true;
  private sched = rafThrottle(() => {
    if (this.visible && this.dirty) {
      this.dirty = false;
      this.render();
    }
  });

  constructor(cls: string) {
    this.el = document.createElement("section");
    this.el.className = `view ${cls}`;
    this.el.hidden = true;
  }

  mark() {
    this.dirty = true;
    this.sched();
  }

  show(on: boolean) {
    this.visible = on;
    this.el.hidden = !on;
    if (on) {
      this.el.classList.remove("enter");
      void this.el.offsetWidth;
      this.el.classList.add("enter");
      this.mark();
    }
    this.onShow(on);
  }

  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  protected onShow(_on: boolean) {}

  abstract render(): void;
}

const svg = (body: string) => `<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;

export const ICONS = {
  field: svg(`<circle cx="8" cy="8" r="1.6"/><circle cx="8" cy="8" r="6.2" stroke-dasharray="1 2.2"/><circle cx="12.2" cy="5.2" r=".9" fill="currentColor"/><circle cx="4.6" cy="10.8" r=".9" fill="currentColor"/><circle cx="10.4" cy="11.6" r=".9" fill="currentColor"/><circle cx="5" cy="4.6" r=".9" fill="currentColor"/>`),
  stream: svg(`<path d="M2.5 3.5h7M2.5 6.5h11M2.5 9.5h9M2.5 12.5h5"/><circle cx="13" cy="12.5" r="1" fill="currentColor"/>`),
  graph: svg(`<circle cx="3" cy="8" r="1.6"/><circle cx="8" cy="3.6" r="1.6"/><circle cx="8" cy="12.4" r="1.6"/><circle cx="13" cy="8" r="1.6"/><path d="M4.4 7.2 6.6 4.4M4.4 8.8l2.2 2.8M9.4 4.4l2.2 2.8M9.4 11.6l2.2-2.8"/>`),
  diff: svg(`<path d="M3 2.5h6.5L13 6v7.5H3z"/><path d="M6 7h4M8 5v4M6 11h4"/>`),
  timeline: svg(`<path d="M2 3.5h6M5 6.5h8M2 9.5h4M7 12.5h6"/><path d="M1.5 1.5v13" stroke-opacity=".5"/>`),
  resources: svg(`<rect x="4" y="4" width="8" height="8" rx="1.2"/><path d="M6.5 6.5h3v3h-3zM6 1.8v2.2M10 1.8v2.2M6 12v2.2M10 12v2.2M1.8 6h2.2M1.8 10h2.2M12 6h2.2M12 10h2.2"/>`),
  cost: svg(`<circle cx="8" cy="8" r="6"/><path d="M10 5.8c-.5-.6-1.2-.9-2-.9-1.2 0-2 .6-2 1.5 0 2 4 1 4 3.1 0 .9-.9 1.6-2.1 1.6-.9 0-1.6-.3-2.1-1M8 3.6v1.3M8 11.1v1.3"/>`),
  agents: svg(`<path d="M2 13.5h12"/><path d="M3.5 13.5V9M6.5 13.5V5.5M9.5 13.5V7.5M12.5 13.5V3"/>`),
  knowledge: svg(`<path d="M8 3.5c-1.4-1-3.3-1.4-5.5-1v10c2.2-.4 4.1 0 5.5 1 1.4-1 3.3-1.4 5.5-1v-10c-2.2-.4-4.1 0-5.5 1zM8 3.5v10"/>`),
  stop: svg(`<rect x="4" y="4" width="8" height="8" rx="1.5"/>`),
  arena: svg(`<path d="M3 13 10.5 5.5M10.5 5.5l1-3 2 2-3 1M13 13 5.5 5.5M5.5 5.5l-1-3-2 2 3 1"/>`),
  play: svg(`<path d="M5 3.5v9l7-4.5z"/>`),
  sun: svg(`<circle cx="8" cy="8" r="2.8"/><path d="M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1 1M11.6 11.6l1 1M3.4 12.6l1-1M11.6 4.4l1-1"/>`),
  moon: svg(`<path d="M13 9.6A5.5 5.5 0 0 1 6.4 3a5.5 5.5 0 1 0 6.6 6.6z"/>`),
  panel: svg(`<rect x="2" y="3" width="12" height="10" rx="1.5"/><path d="M10 3v10"/>`),
  expand: svg(`<path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5 9 7M2.5 13.5 7 9"/>`),
  check: svg(`<path d="m3.5 8.5 3 3 6-7"/>`),
  x: svg(`<path d="m4 4 8 8M12 4l-8 8"/>`),
  enter: svg(`<path d="M13 3.5v4.5a2 2 0 0 1-2 2H3.5"/><path d="m6 7.5-2.5 2.5L6 12.5"/>`),
  gear: svg(`<circle cx="8" cy="8" r="2.2"/><path d="M8 1.8v1.6M8 12.6v1.6M1.8 8h1.6M12.6 8h1.6M3.6 3.6l1.1 1.1M11.3 11.3l1.1 1.1M3.6 12.4l1.1-1.1M11.3 4.7l1.1-1.1"/>`),
  search: svg(`<circle cx="7" cy="7" r="4.2"/><path d="m10.2 10.2 3.3 3.3"/>`),
  folder: svg(`<path d="M2 4.5c0-.6.4-1 1-1h3l1.5 1.5H13c.6 0 1 .4 1 1V12c0 .6-.4 1-1 1H3c-.6 0-1-.4-1-1z"/>`),
  bolt: svg(`<path d="M9 1.8 3.8 9h4l-1 5.2L12.2 7h-4z"/>`),
};

export function checkLine(c: CheckBrief): string {
  const passed = c.units.reduce((a, u) => a + u.passed, 0);
  const failed = c.units.reduce((a, u) => a + u.failed, 0);
  const cached = c.units.filter((u) => u.cached).length;
  return `<b>${c.ok ? "passed" : "failed"}</b> ${esc(c.profile)} · ${passed} ok${failed ? `, <b class="bad">${failed} failing</b>` : ""}${cached ? ` · ${cached}/${c.units.length} from cache` : ""} · ${esc(c.outcome)} · ${fmtMs(c.wait_ms)}`;
}

export function unitTable(c: CheckBrief): string {
  return `<table class="units">${c.units
    .map(
      (u) =>
        `<tr class="${u.ok ? "ok" : "bad"}"><td class="mk">${u.ok ? "✓" : "✗"}</td><td>${esc(u.unit)}</td><td class="n">${u.passed}${u.failed ? `/<b>${u.failed}</b>` : ""}</td><td class="src">${u.cached ? `cache${u.ran_for ? ` · ${esc(u.ran_for)}` : ""}` : "ran"}</td></tr>${
          !u.ok && u.failing.length ? `<tr class="fails"><td></td><td colspan="3">${u.failing.slice(0, 8).map((f) => `<code>${esc(f)}</code>`).join(" ")}</td></tr>` : ""
        }${!u.ok && u.output_tail ? `<tr class="tail"><td colspan="4"><pre>${esc(u.output_tail)}</pre></td></tr>` : ""}${
          u.flaky.length ? `<tr class="flaky"><td colspan="4">flaky, passed on re-run: ${esc(u.flaky.join(", "))}</td></tr>` : ""
        }`,
    )
    .join("")}</table>`;
}

/** A unified diff as coloured lines (for small inline diffs). */
export function miniDiff(d: string, max = 160): string {
  return d
    .split("\n")
    .slice(0, max)
    .map((l) => `<span class="dl ${l.startsWith("+") && !l.startsWith("+++") ? "add" : l.startsWith("-") && !l.startsWith("---") ? "del" : l.startsWith("@@") ? "hunk" : ""}">${esc(l) || " "}</span>`)
    .join("");
}

export function diffStat(d: string): { files: number; add: number; del: number } {
  let add = 0;
  let del = 0;
  const files = new Set<string>();
  for (const l of d.split("\n")) {
    if (l.startsWith("+++ ")) files.add(l.slice(4).replace(/^b\//, ""));
    else if (l.startsWith("+")) add++;
    else if (l.startsWith("-") && !l.startsWith("---")) del++;
  }
  return { files: files.size, add, del };
}

export const time = (t: number) => new Date(t).toLocaleTimeString([], { hour12: false });
