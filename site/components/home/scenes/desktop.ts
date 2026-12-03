import { alpha, box, dot, ease, glow, glowDefs, iso, label, line, mix, type Op, type Point, polygon, type Scene } from "./iso";

function rectOn(x: number, y: number, w: number, d: number, z: number, P: (x: number, y: number, z: number) => Point): Point[] {
  return [P(x, y, z), P(x + w, y, z), P(x + w, y + d, z), P(x, y + d, z)];
}

const windows = [
  { x: 0.3, y: 0.35, w: 1.5, d: 1.0 },
  { x: 1.25, y: 0.9, w: 1.55, d: 1.05 },
];

export const desktop: Scene = {
  width: 560,
  height: 320,
  staticTime: 1700,
  defs: glowDefs,
  frame(t, id) {
    const s = 52;
    const ox = 190;
    const oy = 92;
    const P = (x: number, y: number, z: number) => iso(x, y, z, s, ox, oy);
    const sw = 3.2;
    const sd = 2.3;
    const th = 0.12;
    const ops: Op[] = [];
    ops.push(...box(0, 0, 0, sw, sd, th, s, ox, oy, { top: mix("top", "accent", 0.1), left: "var(--k-left)", right: "var(--k-right)" }, alpha("accent", 0.55)));
    ops.push(polygon(rectOn(0, 0, sw, 0.22, th, P), alpha("muted", 0.25)));
    windows.forEach((win, i) => {
      ops.push(polygon(rectOn(win.x, win.y, win.w, win.d, th, P), i === 1 ? alpha("accent", 0.22) : alpha("muted", 0.2), i === 1 ? alpha("accent", 0.6) : alpha("muted", 0.45)));
      ops.push(polygon(rectOn(win.x, win.y, win.w, 0.16, th, P), i === 1 ? alpha("accent", 0.45) : alpha("muted", 0.35)));
    });
    const cur = (t / 4800) % 1;
    const cx = 0.5 + 2.2 * (0.5 - 0.5 * Math.cos(cur * Math.PI * 2));
    const cy = 0.6 + 1.3 * (0.5 - 0.5 * Math.cos(cur * Math.PI * 4 + 0.6));
    const [px, py] = P(cx, cy, th);
    ops.push(glow(px, py, 18, 0.9, id));
    ops.push(dot(px, py, 3.2, "var(--k-glow)"));
    const bs = 34;
    const box2x = 430;
    const box2y = 150;
    const Q = (x: number, y: number, z: number) => iso(x, y, z, bs, box2x, box2y);
    const bw = 2.4;
    const bd = 1.75;
    ops.push(...box(0, 0, 0, bw, bd, 0.1, bs, box2x, box2y, { top: "var(--k-top)", left: "var(--k-left)", right: "var(--k-right)" }, alpha("line", 1)));
    ops.push(polygon(rectOn(0, 0, bw, 0.28, 0.1, Q), alpha("muted", 0.3)));
    for (let k = 0; k < 3; k++) {
      const [bx, by] = Q(0.18 + k * 0.17, 0.14, 0.1);
      ops.push(dot(bx, by, 1.6, alpha("muted", 0.8)));
    }
    const scale = bw / sw;
    windows.forEach((win, i) => {
      ops.push(polygon(rectOn(win.x * scale, 0.28 + win.y * scale * 0.85, win.w * scale, win.d * scale * 0.85, 0.1, Q), i === 1 ? alpha("accent", 0.25) : alpha("muted", 0.2)));
    });
    const [mx, my] = Q(cx * scale, 0.28 + cy * scale * 0.85, 0.1);
    ops.push(dot(mx, my, 2.2, "var(--k-glow)"));
    const from = P(sw, sd * 0.55, th);
    const to = Q(0, bd * 0.55, 0.1);
    ops.push(line(from, to, alpha("muted", 0.5), 1, { "stroke-dasharray": "2 4" }));
    const travel = ease(((t / 1600) % 1) * 1.1);
    ops.push(dot(from[0] + (to[0] - from[0]) * travel, from[1] + (to[1] - from[1]) * travel, 2.4, "var(--k-glow)", travel < 1 ? 0.9 : 0));
    const [l1x, l1y] = P(sw / 2, sd, 0);
    ops.push(label(l1x - 30, l1y + 26, "sandbox desktop", "middle"));
    const [l2x, l2y] = Q(bw / 2, bd, 0);
    ops.push(label(l2x - 18, l2y + 24, "browser", "middle"));
    return ops;
  },
};
