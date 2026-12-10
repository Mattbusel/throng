// Small SVG chart pieces. Colour comes from CSS classes so both themes work.

/** Keep at most n points, taking the max of each bucket so spikes survive. */
export function downsample(xs: number[], n: number): number[] {
  if (xs.length <= n) return xs;
  const out: number[] = [];
  const step = xs.length / n;
  for (let i = 0; i < n; i++) {
    let m = -Infinity;
    for (let j = Math.floor(i * step); j < Math.floor((i + 1) * step); j++) m = Math.max(m, xs[j]);
    out.push(m);
  }
  return out;
}

interface SparkOpts {
  cls?: string;
  area?: boolean;
  min?: number;
  max?: number;
  /** A horizontal reference line (budget, total). */
  ref?: number;
  dot?: boolean;
}

export function sparkline(values: number[], w: number, h: number, o: SparkOpts = {}): string {
  const xs = downsample(values, Math.max(2, Math.floor(w / 2)));
  if (xs.length < 2) return `<svg class="spark ${o.cls ?? ""}" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}"></svg>`;
  const lo = o.min ?? Math.min(...xs);
  let hi = o.max ?? Math.max(...xs);
  if (o.ref !== undefined) hi = Math.max(hi, o.ref);
  if (hi - lo < 1e-9) hi = lo + 1;
  const X = (i: number) => (i / (xs.length - 1)) * (w - 2) + 1;
  const Y = (v: number) => h - 1.5 - ((v - lo) / (hi - lo)) * (h - 3);
  let d = "";
  xs.forEach((v, i) => (d += `${i ? "L" : "M"}${X(i).toFixed(1)},${Y(v).toFixed(1)}`));
  const area = o.area ? `<path class="a" d="${d}L${X(xs.length - 1).toFixed(1)},${h}L${X(0).toFixed(1)},${h}Z"/>` : "";
  const ref = o.ref !== undefined ? `<line class="ref" x1="0" x2="${w}" y1="${Y(o.ref).toFixed(1)}" y2="${Y(o.ref).toFixed(1)}"/>` : "";
  const dot = o.dot ? `<circle class="d" cx="${X(xs.length - 1).toFixed(1)}" cy="${Y(xs[xs.length - 1]).toFixed(1)}" r="2.4"/>` : "";
  return `<svg class="spark ${o.cls ?? ""}" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none">${area}${ref}<path class="l" d="${d}"/>${dot}</svg>`;
}

/** Stacked horizontal bar from parts that sum to at most `total`. */
export function stackBar(parts: { v: number; cls: string; title?: string }[], total: number): string {
  const t = Math.max(total, parts.reduce((a, p) => a + p.v, 0), 1e-9);
  return `<div class="stack">${parts.map((p) => (p.v > 0 ? `<i class="${p.cls}" style="width:${((100 * p.v) / t).toFixed(2)}%"${p.title ? ` title="${p.title}"` : ""}></i>` : "")).join("")}</div>`;
}

/** Nice round step for axes. */
export function niceStep(raw: number): number {
  const p = Math.pow(10, Math.floor(Math.log10(Math.max(raw, 1e-9))));
  const f = raw / p;
  return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * p;
}

/** Time axis steps in ms. */
export function niceTime(raw: number): number {
  const steps = [1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000];
  return steps.find((s) => s >= raw) ?? 7_200_000;
}

export function fmtT(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m${s % 60 ? ` ${s % 60}s` : ""}`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}
