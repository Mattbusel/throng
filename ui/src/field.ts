// The Swarm Field: every agent is a point of light on a sunflower spiral, so
// eight agents and five thousand fill the same disc. Colour is state, glow is
// token traffic, and checks travel inward to the engine at the centre. Cache
// hits and coalesced results travel back out. One instanced WebGL2 draw call.

import { STATE_BY_CODE, type AgentState } from "./types";

export const STATE_RGB: Record<AgentState, [number, number, number]> = {
  queued: [0.23, 0.26, 0.31],
  thinking: [0.42, 0.66, 1.0],
  tool: [1.0, 0.71, 0.33],
  checking: [0.71, 0.55, 1.0],
  verified: [0.31, 0.88, 0.63],
  failed: [1.0, 0.36, 0.42],
  blocked: [1.0, 0.48, 0.24],
  done: [0.5, 0.66, 0.6],
  stopped: [0.33, 0.35, 0.39],
};

export type FlightKind = "check" | "hit" | "coalesced" | "fail" | "pass" | "learn";

const FLIGHT_RGB: Record<FlightKind, [number, number, number]> = {
  check: [0.71, 0.55, 1.0],
  hit: [0.31, 0.88, 0.63],
  coalesced: [0.45, 0.85, 1.0],
  fail: [1.0, 0.36, 0.42],
  pass: [0.31, 0.88, 0.63],
  learn: [0.78, 0.6, 1.0],
};

interface Flight {
  from: number; // agent index, or -1 for the core
  to: number; // agent index, -1 for the core, -2 for the memory ring
  kind: FlightKind;
  t0: number;
  dur: number;
}

const GOLDEN = Math.PI * (3 - Math.sqrt(5));
const STRIDE = 9;
const AMBIENT = 420; // x, y, r, g, b, energy, size, flash, kind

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
  float s = size * (1.0 + 1.6 * energy + 2.5 * flash);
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
out vec4 o;
void main() {
  float d = length(uv);
  if (d > 1.0) discard;
  float scale = 1.0 + 1.6 * vEnergy + 2.5 * vFlash;
  float rc = d * scale;
  if (vKind > 1.5) {
    // the engine core: a slow breathing ring
    float ring = smoothstep(0.08, 0.0, abs(d - 0.72)) * 0.9;
    float glow = exp(-d * d * 5.0) * 0.35;
    o = vec4(vColor * (ring + glow), 1.0);
    return;
  }
  float core = smoothstep(0.55, 0.25, rc);
  float halo = exp(-rc * rc * 2.2) * (0.35 + 0.9 * vEnergy);
  float ring = vFlash * smoothstep(0.06, 0.0, abs(d - 0.8)) * 1.2;
  float a = core + halo + ring;
  if (vKind > 0.5) { a = exp(-d * d * 6.0) * 1.4; }
  o = vec4(vColor * a, 1.0);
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
  private dot = 4;
  private hover = -1;
  private selected = -1;
  private coreHeat = 0;
  private memory = 0;
  private memoryGlow = 0;
  private idle = false;
  private last = performance.now();
  onSelect: (id: string | null) => void = () => {};

  constructor(private canvas: HTMLCanvasElement, private overlayCanvas: HTMLCanvasElement) {
    this.gl = canvas.getContext("webgl2", { antialias: false, premultipliedAlpha: false, alpha: false });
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
      this.frame(t);
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  get supported(): boolean {
    return this.gl !== null;
  }

  private init(gl: WebGL2RenderingContext) {
    const p = gl.createProgram()!;
    gl.attachShader(p, compile(gl, gl.VERTEX_SHADER, VS));
    gl.attachShader(p, compile(gl, gl.FRAGMENT_SHADER, FS));
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p) ?? "link");
    gl.useProgram(p);
    this.uView = gl.getUniformLocation(p, "view");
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
    gl.blendFunc(gl.ONE, gl.ONE);
  }

  private resize() {
    const r = this.canvas.parentElement!.getBoundingClientRect();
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
    // Idle, the core sits to the right so it never lands on the welcome text.
    this.cx = this.idle && this.w > 900 ? this.w * 0.74 : this.w / 2;
    this.cy = this.h / 2;
    const radius = Math.min(this.w, this.h) * 0.44;
    const inner = Math.min(radius * 0.18, 70);
    const ringArea = Math.PI * (radius * radius - inner * inner);
    const spacing = n > 0 ? Math.sqrt(ringArea / n) : 20;
    this.dot = Math.max(1.6, Math.min(11, spacing * 0.34));
    for (let i = 0; i < n; i++) {
      const f = (i + 0.5) / Math.max(n, 1);
      const r = Math.sqrt(inner * inner + f * (radius * radius - inner * inner));
      const a = i * GOLDEN;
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
    for (let i = 0; i < n; i++) {
      const j = old.get(ids[i]);
      if (j !== undefined) {
        this.states[i] = oldStates[j];
        this.color.set(oldColor.subarray(j * 3, j * 3 + 3), i * 3);
      } else {
        this.color.set(STATE_RGB.queued, i * 3);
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
    if (i === undefined) return;
    const now = performance.now();
    const inward = kind === "check";
    if (kind === "learn") {
      this.flights.push({ from: i, to: -2, kind, t0: now, dur: 900 + Math.random() * 300 });
      this.memoryGlow = Math.min(1, this.memoryGlow + 0.35);
      return;
    }
    this.flights.push({ from: inward ? i : -1, to: inward ? -1 : i, kind, t0: now, dur: 520 + Math.random() * 260 });
    if (this.flights.length > 1200) this.flights.splice(0, this.flights.length - 1200);
    if (inward) this.coreHeat = Math.min(1, this.coreHeat + 0.12);
  }

  /** Lessons in the project's knowledge base: the outer ring glows with them. */
  setIdle(idle: boolean) {
    if (idle === this.idle) return;
    this.idle = idle;
    this.layout();
  }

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
    const n = this.ids.length;
    const live = this.flights.filter((f) => t - f.t0 < f.dur);
    this.flights = live;
    const ambient = n === 0 ? AMBIENT : 0;
    const count = n + live.length + 1 + ambient;
    const need = count * STRIDE;
    if (this.data.length < need) this.data = new Float32Array(Math.ceil(need * 1.5));
    const d = this.data;
    const ease = 1 - Math.exp(-dt * 7);
    const decay = Math.exp(-dt * 2.2);
    const fdecay = Math.exp(-dt * 2.8);
    this.coreHeat *= Math.exp(-dt * 0.9);
    let k = 0;
    // engine core
    const breathe = 0.5 + 0.5 * Math.sin(t / 900);
    const coreR = Math.min(this.w, this.h) * 0.44 * 0.12;
    d.set([this.cx, this.cy, 0.45 + 0.5 * this.coreHeat, 0.4 + 0.3 * this.coreHeat, 0.95, 0, Math.max(18, coreR) * (0.96 + 0.04 * breathe), 0, 2], k);
    k += STRIDE;
    for (let i = 0; i < n; i++) {
      const target = STATE_RGB[STATE_BY_CODE[this.states[i]] ?? "queued"];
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
      const radius = Math.min(this.w, this.h) * 0.44;
      const inner = Math.min(radius * 0.18, 70);
      for (let i = 0; i < ambient; i++) {
        const f = (i + 0.5) / ambient;
        const r = Math.sqrt(inner * inner + f * (radius * radius - inner * inner));
        const a = i * GOLDEN + t / 60000;
        const tw = 0.5 + 0.5 * Math.sin(t / 1400 + i * 1.7);
        const b = 0.1 + 0.16 * tw * tw;
        d.set([this.cx + Math.cos(a) * r, this.cy + Math.sin(a) * r, 0.42 * b, 0.55 * b, 0.95 * b, 0, 2.2, 0, 0], k);
        k += STRIDE;
      }
    }
    for (const f of live) {
      const p = (t - f.t0) / f.dur;
      const e = p < 0.5 ? 2 * p * p : 1 - (-2 * p + 2) ** 2 / 2;
      const ax = f.from < 0 ? this.cx : this.px[f.from];
      const ay = f.from < 0 ? this.cy : this.py[f.from];
      let bx = f.to < 0 ? this.cx : this.px[f.to];
      let by = f.to < 0 ? this.cy : this.py[f.to];
      if (f.to === -2) {
        const ang = Math.atan2(ay - this.cy, ax - this.cx);
        const rr = Math.min(this.w, this.h) * 0.44 + this.dot * 3;
        bx = this.cx + Math.cos(ang) * rr;
        by = this.cy + Math.sin(ang) * rr;
      }
      // curve slightly so traffic reads as a swirl, not spokes
      const mx = (ax + bx) / 2 + (by - ay) * 0.18;
      const my = (ay + by) / 2 - (bx - ax) * 0.18;
      const x = (1 - e) * (1 - e) * ax + 2 * (1 - e) * e * mx + e * e * bx;
      const y = (1 - e) * (1 - e) * ay + 2 * (1 - e) * e * my + e * e * by;
      const c = FLIGHT_RGB[f.kind];
      const fade = Math.sin(Math.PI * p);
      d.set([x, y, c[0] * fade, c[1] * fade, c[2] * fade, 0, Math.max(2.5, this.dot * 0.7), 0, 1], k);
      k += STRIDE;
    }
    const gl = this.gl;
    if (gl) {
      gl.viewport(0, 0, this.canvas.width, this.canvas.height);
      gl.clearColor(0.043, 0.047, 0.055, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.uniform2f(this.uView, this.w, this.h);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.buf);
      gl.bufferData(gl.ARRAY_BUFFER, d.subarray(0, count * STRIDE), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
    }
    this.drawOverlay();
  }

  private drawOverlay() {
    const g = this.overlay;
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.clearRect(0, 0, this.w, this.h);
    if (!this.gl) {
      g.fillStyle = "#8a8f98";
      g.font = "13px 'Hanken Grotesk Variable', sans-serif";
      g.fillText("WebGL2 is not available; the field is disabled.", 20, 30);
      return;
    }
    const n = this.ids.length;
    if (n === 0) return;
    // outer scale ring with agent count ticks
    const radius = Math.min(this.w, this.h) * 0.44;
    this.memoryGlow *= 0.985;
    const mem = Math.min(1, Math.log10(1 + this.memory) / 2);
    g.strokeStyle = `rgba(${Math.round(160 + 40 * mem)},${Math.round(170 - 20 * mem)},${Math.round(190 + 60 * mem)},${0.07 + 0.18 * mem + 0.4 * this.memoryGlow})`;
    g.lineWidth = 1 + mem + 2 * this.memoryGlow;
    g.beginPath();
    g.arc(this.cx, this.cy, radius + this.dot * 3, 0, Math.PI * 2);
    g.stroke();
    for (let i = 0; i < 72; i++) {
      const a = (i / 72) * Math.PI * 2;
      const r0 = radius + this.dot * 3;
      const r1 = r0 + (i % 6 === 0 ? 7 : 3);
      g.beginPath();
      g.moveTo(this.cx + Math.cos(a) * r0, this.cy + Math.sin(a) * r0);
      g.lineTo(this.cx + Math.cos(a) * r1, this.cy + Math.sin(a) * r1);
      g.stroke();
    }
    if (n <= 30) {
      g.font = "500 9.5px 'Martian Mono Variable', monospace";
      g.textAlign = "center";
      g.fillStyle = "rgba(200,205,215,0.42)";
      for (let i = 0; i < n; i++) g.fillText(this.ids[i], this.px[i], this.py[i] + this.dot * 2.6 + 11);
      g.textAlign = "left";
    }
    for (const i of [this.selected, this.hover]) {
      if (i < 0 || i >= n) continue;
      const x = this.px[i];
      const y = this.py[i];
      g.strokeStyle = i === this.selected ? "rgba(255,255,255,0.85)" : "rgba(255,255,255,0.45)";
      g.lineWidth = 1.2;
      g.beginPath();
      g.arc(x, y, this.dot * 1.9 + 4, 0, Math.PI * 2);
      g.stroke();
    }
    if (this.hover >= 0 && this.hover < n) {
      const i = this.hover;
      const label = `${this.ids[i]}  ${STATE_BY_CODE[this.states[i]]}`;
      g.font = "500 11px 'Martian Mono Variable', monospace";
      const tw = g.measureText(label).width;
      let x = this.px[i] + this.dot * 2 + 10;
      const y = this.py[i] - 10;
      if (x + tw + 16 > this.w) x = this.px[i] - tw - 26 - this.dot * 2;
      g.fillStyle = "rgba(14,15,18,0.92)";
      g.strokeStyle = "rgba(255,255,255,0.12)";
      g.beginPath();
      g.roundRect(x, y - 13, tw + 16, 22, 5);
      g.fill();
      g.stroke();
      g.fillStyle = "#e8e6e1";
      g.fillText(label, x + 8, y + 2);
    }
  }
}
