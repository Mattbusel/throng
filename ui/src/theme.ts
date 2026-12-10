// Light and dark. Inside VS Code the webview follows the editor theme (body
// classes and --vscode-* variables); in a browser or the desktop app it follows
// the OS until the user picks one. Canvas views read their colours from here.

import type { AgentState } from "./types";

export type Mode = "dark" | "light";
type RGB = [number, number, number];

const probe = document.createElement("canvas").getContext("2d")!;

/** Any CSS colour string to 0..1 RGB. */
export function toRgb(css: string, fallback: RGB = [0.5, 0.5, 0.5]): RGB {
  const s = css.trim();
  if (!s) return fallback;
  probe.fillStyle = "#000";
  probe.fillStyle = s;
  const v = String(probe.fillStyle);
  if (v.startsWith("#")) {
    const n = parseInt(v.slice(1), 16);
    return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
  }
  const m = v.match(/[\d.]+/g);
  return m ? [Number(m[0]) / 255, Number(m[1]) / 255, Number(m[2]) / 255] : fallback;
}

export const css = (c: RGB, a = 1) => `rgba(${Math.round(c[0] * 255)},${Math.round(c[1] * 255)},${Math.round(c[2] * 255)},${a})`;

const STATES: AgentState[] = ["queued", "thinking", "tool", "checking", "verified", "failed", "blocked", "done", "stopped"];

class Theme {
  mode: Mode = "dark";
  vscode = false;
  private vars = new Map<string, string>();
  private stateRgb = new Map<AgentState, RGB>();
  private fns: (() => void)[] = [];
  version = 0;

  init() {
    this.vscode = document.body.classList.contains("vscode-light") || document.body.classList.contains("vscode-dark") || document.body.classList.contains("vscode-high-contrast") || "acquireVsCodeApi" in window;
    if (!this.vscode) {
      let saved: string | null = null;
      try {
        saved = localStorage.getItem("throng.theme");
      } catch {
        /* private mode */
      }
      const os = matchMedia("(prefers-color-scheme: light)");
      this.apply((saved as Mode) ?? (os.matches ? "light" : "dark"));
      os.addEventListener("change", (e) => {
        if (!localStorage.getItem("throng.theme")) this.apply(e.matches ? "light" : "dark");
      });
    } else {
      this.fromVscode();
      new MutationObserver(() => this.fromVscode()).observe(document.body, { attributes: true, attributeFilter: ["class"] });
    }
  }

  private fromVscode() {
    const c = document.body.classList;
    this.apply(c.contains("vscode-light") || c.contains("vscode-high-contrast-light") ? "light" : "dark");
  }

  apply(mode: Mode) {
    this.mode = mode;
    document.documentElement.dataset.theme = mode;
    // Let the cascade settle before reading the variables back.
    requestAnimationFrame(() => this.refresh());
    this.refresh();
  }

  toggle() {
    const next: Mode = this.mode === "dark" ? "light" : "dark";
    try {
      localStorage.setItem("throng.theme", next);
    } catch {
      /* private mode */
    }
    this.apply(next);
  }

  refresh() {
    const cs = getComputedStyle(document.documentElement);
    this.vars.clear();
    for (const name of ["--bg", "--bg-2", "--panel", "--text", "--muted", "--faint", "--line", "--line-2", "--accent", "--ok", "--bad", "--warm", "--cool", "--violet", "--grid"]) {
      this.vars.set(name, cs.getPropertyValue(name).trim());
    }
    for (const s of STATES) this.stateRgb.set(s, toRgb(cs.getPropertyValue(`--s-${s}`), [0.5, 0.5, 0.5]));
    this.version++;
    for (const f of this.fns) f();
  }

  onChange(fn: () => void) {
    this.fns.push(fn);
  }

  get light() {
    return this.mode === "light";
  }

  v(name: string): string {
    return this.vars.get(name) ?? "";
  }

  rgb(name: string): RGB {
    return toRgb(this.v(name));
  }

  state(s: AgentState): RGB {
    return this.stateRgb.get(s) ?? [0.5, 0.5, 0.5];
  }

  stateCss(s: AgentState, a = 1): string {
    return css(this.state(s), a);
  }
}

export const theme = new Theme();
