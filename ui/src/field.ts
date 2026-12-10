// The Swarm Field: every agent is a point of light on a sunflower spiral, so
// eight agents and five thousand fill the same disc. Colour is state, glow is
// token traffic, and checks travel inward to the engine at the centre. Cache
// hits and coalesced results travel back out with a short comet tail. One
// instanced WebGL2 draw call; additive light on dark, ink on light.

import { STATE_BY_CODE, type AgentState } from "./types";
import { theme } from "./theme";

export type FlightKind = "check" | "hit" | "coalesced" | "fail" | "pass" | "learn";

const FLIGHT: Record<FlightKind, AgentState | "cool"> = {
  check: "checking",
  hit: "verified",
  coalesced: "cool",
  fail: "failed",
  pass: "verified",
  learn: "checking",
};

interface Flight {
  from: number; // agent index, or -1 for the core
  to: number; // agent index, -1 for the core, -2 for the memory ring
  kind: FlightKind;
  t0: number;
  dur: number;
}

const GOLDEN = Math.PI * (3 - Math.sqrt(5));
const STRIDE = 9; // x, y, r, g, b, energy, size, flash, kind
const AMBIENT = 420;
const TAIL = 4;

const VS = `#version 300 es
layout(location=0) in vec2 corner;
layout(location=1) in vec2 pos;
layout(location=2) in vec3 color;
layout(location=3) in float energy;
layout(location=4) in float size;
layout(location=5) in float flash;
layout(location=6) in float kind;
uniform vec2 view;
out vec2 uv;
out vec3 vColor;
out float vEnergy;
out float vFlash;
out float vKind;
void main() {
  // flights and ambient dots carry opacity in the energy slot
  float en = kind > 0.5 ? 0.0 : energy;
  float s = size * (1.0 + 1.6 * en + 2.5 * flash);
  vec2 p = pos + corner * s;
  gl_Position = vec4(p / view * 2.0 - 1.0, 0.0, 1.0);
  gl_Position.y = -gl_Position.y;
  uv = corner;
  vColor = color;
  vEnergy = energy;
  vFlash = flash;
  vKind = kind;
}`;

const FS = `#version 300 es
precision mediump float;
in vec2 uv;
in vec3 vColor;
in float vEnergy;
in float vFlash;
in float vKind;
uniform float light;
out vec4 o;
void main() {
  float d = length(uv);
  if (d > 1.0) discard;
  float a;
  if (vKind > 2.5) {
    a = smoothstep(1.0, 0.25, d) * vEnergy;
  } else if (vKind > 1.5) {
    float ring = smoothstep(0.07, 0.0, abs(d - 0.72)) * 0.9;
    float glow = exp(-d * d * 5.0) * 0.35;
    a = ring + glow;
  } else if (vKind > 0.5) {
    a = exp(-d * d * 6.0) * 1.4 * vEnergy;
  } else {
    float scale = 1.0 + 1.6 * vEnergy + 2.5 * vFlash;
    float rc = d * scale;
    float core = smoothstep(0.55, 0.25, rc);
    float halo = exp(-rc * rc * 2.2) * (0.35 + 0.9 * vEnergy);
    float ring = vFlash * smoothstep(0.06, 0.0, abs(d - 0.8)) * 1.2;
    a = core + halo + ring;
  }
  if (light > 0.5) {
    float al = clamp(a, 0.0, 1.0) * 0.92;
    o = vec4(vColor * al, al);
  } else {
    o = vec4(vColor * a, 1.0);
  }
}`;

function compile(gl: WebGL2RenderingContext, type: number, src: string): WebGLShader {
  const s = gl.createShader(type)!;
  gl.shaderSource(s, src);
  gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s) ?? "shader");
  return s;
}

export class Field {
  private gl: WebGL2RenderingContext | null;
  private overlay: CanvasRenderingContext2D;
  private buf: WebGLBuffer | null = null;
  private data = new Float32Array(0);
  private uView: WebGLUniformLocation | null = null;
  private uLight: WebGLUniformLocation | null = null;
  private ids: string[] = [];
  private index = new Map<string, number>();
  private states = new Uint8Array(0);
  private color = new Float32Array(0);
  private energy = new Float32Array(0);
  private flash = new Float32Array(0);
  private px = new Float32Array(0);
  private py = new Float32Array(0);
  private flights: Flight[] = [];
  private w = 1;
  private h = 1;
  private dpr = 1;
  private cx = 0;
  private cy = 0;
  private radius = 100;
  private dot = 4;
  private hover = -1;
  private selected = -1;
  private coreHeat = 0;
  private memory = 0;
  private memoryGlow = 0;
  private idle = false;
  private visible = true;
  private last = performance.now();
  /** Jobs in the engine right now, drawn under the core. */
  jobs = 0;
  compact = false;
  onSelect: (id: string | null) => void = () => {};
  describe: (id: string) => string = () => "";
  /** Short line under each agent's id when the swarm is small. */
  label: (id: string) => string = () => "";

  constructor(private canvas: HTMLCanvasElement, private overlayCanvas: HTMLCanvasElement) {
    this.gl = canvas.getContext("webgl2", { antialias: false, premultipliedAlpha: true, alpha: false });
    this.overlay = overlayCanvas.getContext("2d")!;
    if (this.gl) this.init(this.gl);
    new ResizeObserver(() => this.resize()).observe(canvas.parentElement!);
    this.resize();
    overlayCanvas.addEventListener("pointermove", (e) => {
      this.hover = this.pick(e.offsetX, e.offsetY);
      overlayCanvas.style.cursor = this.hover >= 0 ? "pointer" : "default";
    });
    overlayCanvas.addEventListener("pointerleave", () => (this.hover = -1));
    overlayCanvas.addEventListener("click", (e) => {
      const i = this.pick(e.offsetX, e.offsetY);
      this.selected = i;
      this.onSelect(i >= 0 ? this.ids[i] : null);
    });
    const loop = (t: number) => {
      if (this.visible) this.frame(t);
      else this.last = t;
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  get supported(): boolean {
    return this.gl !== null;
  }

  show(on: boolean) {
    this.visible = on;
    if (on) this.resize();
  }

  private init(gl: WebGL2RenderingContext) {
    const p = gl.createProgram()!;
    gl.attachShader(p, compile(gl, gl.VERTEX_SHADER, VS));
    gl.attachShader(p, compile(gl, gl.FRAGMENT_SHADER, FS));
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p) ?? "link");
    gl.useProgram(p);
    this.uView = gl.getUniformLocation(p, "view");
    this.uLight = gl.getUniformLocation(p, "light");
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const quad = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, quad);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    this.buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.buf);
    const F = 4;
    const attrs: [number, number, number][] = [
      [1, 2, 0],
      [2, 3, 2],
      [3, 1, 5],
      [4, 1, 6],
      [5, 1, 7],
      [6, 1, 8],
    ];
    for (const [loc, n, off] of attrs) {
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, n, gl.FLOAT, false, STRIDE * F, off * F);
      gl.vertexAttribDivisor(loc, 1);
    }
    gl.enable(gl.BLEND);
  }

  private resize() {
    const r = this.canvas.parentElement!.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return;
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.w = Math.max(1, r.width);
    this.h = Math.max(1, r.height);
    for (const c of [this.canvas, this.overlayCanvas]) {
      c.width = Math.round(this.w * this.dpr);
      c.height = Math.round(this.h * this.dpr);
      c.style.width = `${this.w}px`;
      c.style.height = `${this.h}px`;
    }
    this.layout();
  }

  /** Sunflower spiral: evenly spaced for any count, densest nowhere. */
  private layout() {
    const n = this.ids.length;
    // Idle, the disc sits to the right so it never lands on the welcome text.
    this.cx = this.idle && this.w > 900 && !this.compact ? this.w * 0.72 : this.w / 2;
    this.cy = this.h / 2;
    this.radius = Math.min(this.w, this.h) * (this.compact ? 0.42 : 0.4);
    const radius = this.radius;
    const inner = Math.min(radius * 0.2, 74);
    const ringArea = Math.PI * (radius * radius - inner * inner);
    const spacing = n > 0 ? Math.sqrt(ringArea / n) : 20;
    this.dot = Math.max(1.6, Math.min(this.compact ? 7 : 11, spacing * 0.34));
    for (let i = 0; i < n; i++) {
      const f = (i + 0.5) / Math.max(n, 1);
      const r = Math.sqrt(inner * inner + f * (radius * radius - inner * inner));
      const a = i * GOLDEN - Math.PI / 2;
      this.px[i] = this.cx + Math.cos(a) * r;
      this.py[i] = this.cy + Math.sin(a) * r;
    }
  }

  setAgents(ids: string[]) {
    if (ids.length === this.ids.length && ids.every((x, i) => x === this.ids[i])) return;
    const old = this.index;
    const oldColor = this.color;
    const oldStates = this.states;
    const n = ids.length;
    this.ids = ids.slice();
    this.index = new Map(ids.map((id, i) => [id, i]));
    this.states = new Uint8Array(n);
    this.color = new Float32Array(n * 3);
    this.energy = new Float32Array(n);
    this.flash = new Float32Array(n);
    this.px = new Float32Array(n);
    this.py = new Float32Array(n);
    const q = theme.state("queued");
    for (let i = 0; i < n; i++) {
      const j = old.get(ids[i]);
      if (j !== undefined) {
        this.states[i] = oldStates[j];
        this.color.set(oldColor.subarray(j * 3, j * 3 + 3), i * 3);
      } else {
        this.color.set(q, i * 3);
        this.flash[i] = 0.6;
      }
    }
    this.hover = -1;
    this.selected = -1;
    this.layout();
  }

  /** `codes` is one digit per agent (AgentState::code), same order as ids. */
  setStates(codes: string) {
    for (let i = 0; i < Math.min(codes.length, this.states.length); i++) {
      const c = codes.charCodeAt(i) - 48;
      if (c !== this.states[i]) {
        this.states[i] = c;
        if (c >= 4) this.flash[i] = 1;
      }
    }
  }

  setActivity(levels: string) {
    for (let i = 0; i < Math.min(levels.length, this.energy.length); i++) {
      const v = (levels.charCodeAt(i) - 48) / 9;
      if (v > this.energy[i]) this.energy[i] = Math.min(1, this.energy[i] + v * 0.7);
    }
  }

  setState(id: string, s: AgentState) {
    const i = this.index.get(id);
    if (i === undefined) return;
    const c = STATE_BY_CODE.indexOf(s);
    if (c >= 0 && c !== this.states[i]) {
      this.states[i] = c;
      if (c >= 4) this.flash[i] = 1;
    }
  }

  fly(agent: string, kind: FlightKind) {
    const i = this.index.get(agent);
    if (i === undefined || !this.visible) return;
    const now = performance.now();
    if (kind === "learn") {
      this.flights.push({ from: i, to: -2, kind, t0: now, dur: 900 + Math.random() * 300 });
      this.memoryGlow = Math.min(1, this.memoryGlow + 0.35);
      return;
    }
    const inward = kind === "check";
    this.flights.push({ from: inward ? i : -1, to: inward ? -1 : i, kind, t0: now, dur: 560 + Math.random() * 280 });
    if (this.flights.length > 1200) this.flights.splice(0, this.flights.length - 1200);
    if (inward) this.coreHeat = Math.min(1, this.coreHeat + 0.14);
  }

  setIdle(idle: boolean) {
    if (idle === this.idle) return;
    this.idle = idle;
    this.layout();
  }

  /** Lessons in the project's knowledge base: the outer ring glows with them. */
  setMemory(lessons: number) {
    this.memory = lessons;
  }

  select(id: string | null) {
    this.selected = id ? (this.index.get(id) ?? -1) : -1;
  }

  private pick(x: number, y: number): number {
    let best = -1;
    let bd = Math.max(14, this.dot * 2.4) ** 2;
    for (let i = 0; i < this.ids.length; i++) {
      const dx = this.px[i] - x;
      const dy = this.py[i] - y;
      const d = dx * dx + dy * dy;
      if (d < bd) {
        bd = d;
        best = i;
      }
    }
    return best;
  }

  private frame(t: number) {
    const dt = Math.min(0.1, (t - this.last) / 1000);
    this.last = t;
    const light = theme.light;
    const n = this.ids.length;
    const live = this.flights.filter((f) => t - f.t0 < f.dur);
    this.flights = live;
    const ambient = n === 0 ? AMBIENT : 0;
    const count = n + live.length * TAIL + 1 + ambient;
    const need = count * STRIDE;
    if (this.data.length < need) this.data = new Float32Array(Math.ceil(need * 1.5));
    const d = this.data;
    const ease = 1 - Math.exp(-dt * 7);
    const decay = Math.exp(-dt * 2.2);
    const fdecay = Math.exp(-dt * 2.8);
    this.coreHeat *= Math.exp(-dt * 0.9);
    let k = 0;
    // the engine core
    const breathe = 0.5 + 0.5 * Math.sin(t / 900);
    const core = theme.state("checking");
    const coreR = Math.max(16, this.radius * 0.13);
    const heat = 0.55 + 0.45 * this.coreHeat;
    d.set([this.cx, this.cy, core[0] * heat, core[1] * heat, core[2] * heat, 0, coreR * (0.96 + 0.04 * breathe), 0, 2], k);
    k += STRIDE;
    for (let i = 0; i < n; i++) {
      const target = theme.state(STATE_BY_CODE[this.states[i]] ?? "queued");
      for (let c = 0; c < 3; c++) this.color[i * 3 + c] += (target[c] - this.color[i * 3 + c]) * ease;
      this.energy[i] *= decay;
      this.flash[i] *= fdecay;
      const sel = i === this.selected || i === this.hover ? 0.35 : 0;
      d[k] = this.px[i];
      d[k + 1] = this.py[i];
      d[k + 2] = this.color[i * 3];
      d[k + 3] = this.color[i * 3 + 1];
      d[k + 4] = this.color[i * 3 + 2];
      d[k + 5] = this.energy[i];
      d[k + 6] = this.dot;
      d[k + 7] = Math.max(this.flash[i], sel);
      d[k + 8] = 0;
      k += STRIDE;
    }
    if (ambient) {
      // No swarm yet: a slow, dim spiral so the field reads as waiting, not empty.
      const radius = this.radius;
      const inner = Math.min(radius * 0.2, 74);
      const tint = theme.state("thinking");
      for (let i = 0; i < ambient; i++) {
        const f = (i + 0.5) / ambient;
        const r = Math.sqrt(inner * inner + f * (radius * radius - inner * inner));
        const a = i * GOLDEN + t / 60000;
        const tw = 0.5 + 0.5 * Math.sin(t / 1400 + i * 1.7);
        const b = 0.1 + 0.16 * tw * tw;
        d.set([this.cx + Math.cos(a) * r, this.cy + Math.sin(a) * r, tint[0], tint[1], tint[2], light ? b * 1.6 : b * 2.2, light ? 2 : 2.4, 0, 3], k);
        k += STRIDE;
      }
    }
    for (const f of live) {
      const c = FLIGHT[f.kind] === "cool" ? theme.rgb("--cool") : theme.state(FLIGHT[f.kind] as AgentState);
      for (let j = 0; j < TAIL; j++) {
        const p = Math.max(0, (t - f.t0) / f.dur - j * 0.035);
        const e = p < 0.5 ? 2 * p * p : 1 - (-2 * p + 2) ** 2 / 2;
        const ax = f.from < 0 ? this.cx : this.px[f.from];
        const ay = f.from < 0 ? this.cy : this.py[f.from];
        let bx = f.to < 0 ? this.cx : this.px[f.to];
        let by = f.to < 0 ? this.cy : this.py[f.to];
        if (f.to === -2) {
          const ang = Math.atan2(ay - this.cy, ax - this.cx);
          const rr = this.radius + this.dot * 3;
          bx = this.cx + Math.cos(ang) * rr;
          by = this.cy + Math.sin(ang) * rr;
        }
        // curve slightly so traffic reads as a swirl, not spokes
        const mx = (ax + bx) / 2 + (by - ay) * 0.18;
        const my = (ay + by) / 2 - (bx - ax) * 0.18;
        const x = (1 - e) * (1 - e) * ax + 2 * (1 - e) * e * mx + e * e * bx;
        const y = (1 - e) * (1 - e) * ay + 2 * (1 - e) * e * my + e * e * by;
        const fade = Math.sin(Math.PI * Math.min(1, p)) * (1 - j / TAIL);
        d.set([x, y, c[0], c[1], c[2], fade, Math.max(2.2, this.dot * 0.7) * (1 - j * 0.16), 0, 1], k);
        k += STRIDE;
      }
    }
    const gl = this.gl;
    if (gl) {
      const bg = theme.rgb("--bg");
      gl.viewport(0, 0, this.canvas.width, this.canvas.height);
      gl.clearColor(bg[0], bg[1], bg[2], 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      if (light) gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      else gl.blendFunc(gl.ONE, gl.ONE);
      gl.uniform2f(this.uView, this.w, this.h);
      gl.uniform1f(this.uLight, light ? 1 : 0);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.buf);
      gl.bufferData(gl.ARRAY_BUFFER, d.subarray(0, k), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, k / STRIDE);
    }
    this.drawOverlay();
  }

  private drawOverlay() {
    const g = this.overlay;
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.clearRect(0, 0, this.w, this.h);
    const muted = theme.v("--muted") || "#8b909a";
    const faint = theme.rgb("--faint");
    if (!this.gl) {
      g.fillStyle = muted;
      g.font = "13px Geist Variable, system-ui, sans-serif";
      g.fillText("WebGL2 is not available, so the field is off. Every other view works.", 20, 30);
      return;
    }
    const n = this.ids.length;
    const r0 = this.radius + this.dot * 3;
    // scope: faint range rings and a bezel of ticks, like an instrument face
    g.lineWidth = 1;
    for (const f of [0.36, 0.68]) {
      g.strokeStyle = `rgba(${faint.map((v) => Math.round(v * 255)).join(",")},${theme.light ? 0.22 : 0.16})`;
      g.setLineDash([2, 5]);
      g.beginPath();
      g.arc(this.cx, this.cy, this.radius * f + 10, 0, Math.PI * 2);
      g.stroke();
    }
    g.setLineDash([]);
    if (n === 0 && this.idle) return;
    this.memoryGlow *= 0.985;
    const mem = Math.min(1, Math.log10(1 + this.memory) / 2);
    const vio = theme.state("checking");
    g.strokeStyle = `rgba(${Math.round(vio[0] * 255)},${Math.round(vio[1] * 255)},${Math.round(vio[2] * 255)},${0.12 + 0.25 * mem + 0.45 * this.memoryGlow})`;
    g.lineWidth = 1 + mem + 2 * this.memoryGlow;
    g.beginPath();
    g.arc(this.cx, this.cy, r0, 0, Math.PI * 2);
    g.stroke();
    g.strokeStyle = `rgba(${faint.map((v) => Math.round(v * 255)).join(",")},0.5)`;
    g.lineWidth = 1;
    for (let i = 0; i < 120; i++) {
      const a = (i / 120) * Math.PI * 2 - Math.PI / 2;
      const r1 = r0 + (i % 10 === 0 ? 8 : 3);
      g.beginPath();
      g.moveTo(this.cx + Math.cos(a) * (r0 + 2), this.cy + Math.sin(a) * (r0 + 2));
      g.lineTo(this.cx + Math.cos(a) * (r1 + 2), this.cy + Math.sin(a) * (r1 + 2));
      g.stroke();
    }
    // the engine readout under the core
    if (!this.compact && n > 0) {
      g.font = "600 9px 'Geist Mono Variable', ui-monospace, monospace";
      g.textAlign = "center";
      g.fillStyle = muted;
      g.fillText("ENGINE", this.cx, this.cy + Math.max(16, this.radius * 0.13) + 16);
      if (this.jobs > 0) {
        g.fillStyle = theme.v("--text");
        g.fillText(`${this.jobs} job${this.jobs === 1 ? "" : "s"}`, this.cx, this.cy + Math.max(16, this.radius * 0.13) + 28);
      }
      g.textAlign = "left";
    }
    // tethers: every working agent is tied to the engine; tool and check work brightens the tie
    if (n <= 400) {
      const coreR = Math.max(16, this.radius * 0.13) + 6;
      for (let i = 0; i < n; i++) {
        const st = STATE_BY_CODE[this.states[i]];
        if (st !== "thinking" && st !== "tool" && st !== "checking") continue;
        const dx = this.px[i] - this.cx;
        const dy = this.py[i] - this.cy;
        const d = Math.hypot(dx, dy) || 1;
        const c = theme.state(st);
        const a = (st === "thinking" ? 0.07 : 0.28) * (n > 120 ? 0.5 : 1) + 0.12 * this.energy[i];
        const grad = g.createLinearGradient(this.cx, this.cy, this.px[i], this.py[i]);
        grad.addColorStop(0, `rgba(${Math.round(c[0] * 255)},${Math.round(c[1] * 255)},${Math.round(c[2] * 255)},${a * 0.2})`);
        grad.addColorStop(1, `rgba(${Math.round(c[0] * 255)},${Math.round(c[1] * 255)},${Math.round(c[2] * 255)},${a})`);
        g.strokeStyle = grad;
        g.lineWidth = st === "thinking" ? 1 : 1.4;
        g.beginPath();
        g.moveTo(this.cx + (dx / d) * coreR, this.cy + (dy / d) * coreR);
        g.lineTo(this.px[i] - (dx / d) * (this.dot * 1.6 + 2), this.py[i] - (dy / d) * (this.dot * 1.6 + 2));
        g.stroke();
      }
    }
    if (n <= 40 && !this.compact) {
      g.textAlign = "center";
      const detail = n <= 24;
      for (let i = 0; i < n; i++) {
        const y = this.py[i] + this.dot * 2.6 + 11;
        g.font = "600 9.5px 'Geist Mono Variable', ui-monospace, monospace";
        g.fillStyle = i === this.selected ? theme.v("--text") : muted;
        g.fillText(this.ids[i], this.px[i], y);
        if (detail) {
          let t = this.label(this.ids[i]).replace(/\s+/g, " ");
          if (t.length > 26) t = `${t.slice(0, 25)}…`;
          if (t) {
            g.font = "500 9px 'Geist Mono Variable', ui-monospace, monospace";
            g.fillStyle = `rgba(${faint.map((v) => Math.round(v * 255)).join(",")},0.95)`;
            g.fillText(t, this.px[i], y + 12);
          }
        }
      }
      g.textAlign = "left";
    }
    const ink = theme.light ? "rgba(20,22,28," : "rgba(255,255,255,";
    for (const i of [this.selected, this.hover]) {
      if (i < 0 || i >= n) continue;
      const x = this.px[i];
      const y = this.py[i];
      g.strokeStyle = `${ink}${i === this.selected ? 0.85 : 0.45})`;
      g.lineWidth = 1.2;
      g.beginPath();
      g.arc(x, y, this.dot * 1.9 + 4, 0, Math.PI * 2);
      g.stroke();
      if (i === this.selected) {
        // a hairline to the core: who you are following
        g.strokeStyle = `${ink}0.18)`;
        g.setLineDash([3, 4]);
        g.beginPath();
        g.moveTo(this.cx, this.cy);
        g.lineTo(x, y);
        g.stroke();
        g.setLineDash([]);
      }
    }
    if (this.hover >= 0 && this.hover < n) {
      const i = this.hover;
      const id = this.ids[i];
      const st = STATE_BY_CODE[this.states[i]];
      const extra = this.describe(id);
      g.font = "600 11px 'Geist Mono Variable', ui-monospace, monospace";
      const line1 = `${id}  ${st}`;
      const w1 = g.measureText(line1).width;
      g.font = "12px 'Geist Variable', system-ui, sans-serif";
      const line2 = extra.length > 64 ? `${extra.slice(0, 63)}…` : extra;
      const w2 = line2 ? g.measureText(line2).width : 0;
      const tw = Math.max(w1, w2);
      let x = this.px[i] + this.dot * 2 + 12;
      const hgt = line2 ? 40 : 24;
      const y = Math.min(this.h - hgt - 4, Math.max(4, this.py[i] - hgt / 2));
      if (x + tw + 20 > this.w) x = this.px[i] - tw - 30 - this.dot * 2;
      g.fillStyle = theme.light ? "rgba(255,255,255,0.97)" : "rgba(16,18,22,0.95)";
      g.strokeStyle = theme.v("--line-2") || "rgba(255,255,255,0.12)";
      g.beginPath();
      g.roundRect(x, y, tw + 20, hgt, 6);
      g.fill();
      g.stroke();
      const sc = theme.state(st);
      g.fillStyle = `rgb(${sc.map((v) => Math.round(v * 255)).join(",")})`;
      g.beginPath();
      g.arc(x + 10, y + 12, 3, 0, Math.PI * 2);
      g.fill();
      g.fillStyle = theme.v("--text");
      g.font = "600 11px 'Geist Mono Variable', ui-monospace, monospace";
      g.textBaseline = "middle";
      g.fillText(line1, x + 18, y + 12.5);
      if (line2) {
        g.fillStyle = muted;
        g.font = "12px 'Geist Variable', system-ui, sans-serif";
        g.fillText(line2, x + 10, y + 29);
      }
      g.textBaseline = "alphabetic";
    }
  }
}
