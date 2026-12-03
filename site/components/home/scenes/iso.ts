export type Tone = "top" | "left" | "right" | "line" | "muted" | "accent" | "glow" | "fg";

export type Op = {
  tag: "polygon" | "circle" | "line" | "path" | "text" | "rect";
  attrs: Record<string, string | number>;
  text?: string;
};

export type Scene = {
  width: number;
  height: number;
  staticTime: number;
  defs?: (id: string) => string;
  frame: (t: number, id: string, labels: Record<string, string>) => Op[];
};

export const C30 = Math.cos(Math.PI / 6);
export const S30 = 0.5;

export type Point = [number, number];

export function iso(x: number, y: number, z: number, s: number, ox: number, oy: number): Point {
  return [ox + (x - y) * C30 * s, oy + (x + y) * S30 * s - z * s];
}

function r(n: number): number {
  return Math.round(n * 10) / 10;
}

export function points(list: Point[]): string {
  return list.map(([x, y]) => `${r(x)},${r(y)}`).join(" ");
}

export function ease(t: number): number {
  const v = Math.max(0, Math.min(1, t));
  return v < 0.5 ? 4 * v * v * v : 1 - (-2 * v + 2) ** 3 / 2;
}

export function rand(seed: number): number {
  const x = Math.sin(seed * 127.1 + 311.7) * 43758.5453;
  return x - Math.floor(x);
}

export function tone(name: Tone): string {
  return `var(--k-${name})`;
}

export function mix(a: Tone, b: Tone, amount: number): string {
  const pct = Math.round(Math.max(0, Math.min(1, amount)) * 100);
  if (pct === 0) return tone(a);
  if (pct === 100) return tone(b);
  return `color-mix(in oklab,${tone(a)},${tone(b)} ${pct}%)`;
}

export function alpha(a: Tone, amount: number): string {
  const pct = Math.round(Math.max(0, Math.min(1, amount)) * 100);
  if (pct === 100) return tone(a);
  return `color-mix(in oklab,${tone(a)} ${pct}%,transparent)`;
}

export type Faces = { top: string; left: string; right: string };

export function polygon(list: Point[], fill: string, stroke = "none", extra: Record<string, string | number> = {}): Op {
  return { tag: "polygon", attrs: { points: points(list), style: `fill:${fill};stroke:${stroke}`, ...extra } };
}

export function box(
  x: number,
  y: number,
  z: number,
  w: number,
  d: number,
  h: number,
  s: number,
  ox: number,
  oy: number,
  faces: Faces,
  edge: string,
  opacity = 1,
): Op[] {
  const P = (a: number, b: number, c: number) => iso(a, b, c, s, ox, oy);
  const extra = { opacity: r(opacity) };
  return [
    polygon([P(x, y + d, z), P(x + w, y + d, z), P(x + w, y + d, z + h), P(x, y + d, z + h)], faces.left, edge, extra),
    polygon([P(x + w, y, z), P(x + w, y + d, z), P(x + w, y + d, z + h), P(x + w, y, z + h)], faces.right, edge, extra),
    polygon([P(x, y, z + h), P(x + w, y, z + h), P(x + w, y + d, z + h), P(x, y + d, z + h)], faces.top, edge, extra),
  ];
}

export function glow(x: number, y: number, radius: number, amount: number, id: string): Op {
  return { tag: "circle", attrs: { cx: r(x), cy: r(y), r: r(radius), fill: `url(#${id}-glow)`, opacity: r(Math.max(0, amount)) } };
}

export function dot(x: number, y: number, radius: number, fill: string, opacity = 1): Op {
  return { tag: "circle", attrs: { cx: r(x), cy: r(y), r: r(radius), style: `fill:${fill}`, opacity: r(opacity) } };
}

export function line(a: Point, b: Point, stroke: string, width = 1, extra: Record<string, string | number> = {}): Op {
  return { tag: "line", attrs: { x1: r(a[0]), y1: r(a[1]), x2: r(b[0]), y2: r(b[1]), style: `stroke:${stroke};stroke-width:${width}`, ...extra } };
}

export function label(x: number, y: number, text: string, anchor: "start" | "middle" | "end" = "start"): Op {
  return { tag: "text", attrs: { x: r(x), y: r(y), "text-anchor": anchor, class: "k-scene-label" }, text };
}

export function glowDefs(id: string): string {
  return `<radialGradient id="${id}-glow"><stop offset="0" style="stop-color:var(--k-glow);stop-opacity:0.35"/><stop offset="1" style="stop-color:var(--k-glow);stop-opacity:0"/></radialGradient>`;
}

function escape(value: string | number): string {
  return String(value).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/"/g, "&quot;");
}

export function renderOp(op: Op): string {
  const attrs = Object.entries(op.attrs)
    .map(([key, value]) => `${key}="${escape(value)}"`)
    .join(" ");
  return op.text === undefined ? `<${op.tag} ${attrs}/>` : `<${op.tag} ${attrs}>${escape(op.text)}</${op.tag}>`;
}
