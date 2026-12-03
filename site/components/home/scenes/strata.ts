import { alpha, box, glowDefs, iso, label, line, mix, type Op, type Point, polygon, dot, type Scene } from "./iso";

const size = 3.2;
const th = 0.16;
const names = ["kernel", "guest", "desktop"];

export const strata: Scene = {
  width: 560,
  height: 360,
  staticTime: 2850,
  defs: (id) =>
    `${glowDefs(id)}<linearGradient id="${id}-beam" x1="0" y1="1" x2="0" y2="0"><stop offset="0" style="stop-color:var(--k-glow);stop-opacity:0"/><stop offset="0.5" style="stop-color:var(--k-glow);stop-opacity:0.8"/><stop offset="1" style="stop-color:var(--k-glow);stop-opacity:0"/></linearGradient>`,
  frame(t, id) {
    const w = this.width;
    const h = this.height;
    const s = Math.min(w, h) / 7.2;
    const ox = w * 0.46;
    const oy = h * 0.66;
    const P = (x: number, y: number, z: number) => iso(x, y, z, s, ox, oy);
    const breathe = 0.5 - 0.5 * Math.cos(t / 1900);
    const sep = 0.55 + breathe * 0.75;
    const ops: Op[] = [];
    for (let i = 0; i < 3; i++) {
      const z = i * sep;
      const top = i === 2;
      ops.push(
        ...box(
          -size / 2,
          -size / 2,
          z,
          size,
          size,
          th,
          s,
          ox,
          oy,
          { top: top ? mix("top", "accent", 0.18) : alpha("top", 0.92), left: alpha("left", 0.95), right: alpha("right", 0.95) },
          top ? alpha("accent", 0.7) : alpha("line", 1),
        ),
      );
      if (i === 0) {
        for (let k = 0; k < 5; k++) {
          const yy = -size / 2 + 0.4 + k * 0.6;
          ops.push(line(P(-size / 2 + 0.3, yy, z + th), P(size / 2 - 0.3, yy, z + th), alpha("muted", 0.35)));
        }
      }
      if (i === 1) {
        for (let m = 0; m < 3; m++) {
          for (let q = 0; q < 3; q++) {
            const cx = -size / 2 + 0.45 + m * 0.95;
            const cy = -size / 2 + 0.45 + q * 0.95;
            const on = Math.floor(t / 600 + m * 3 + q) % 9 === 0;
            const corners: Point[] = [P(cx, cy, z + th), P(cx + 0.6, cy, z + th), P(cx + 0.6, cy + 0.6, z + th), P(cx, cy + 0.6, z + th)];
            ops.push(polygon(corners, on ? alpha("accent", 0.8) : alpha("muted", 0.18)));
          }
        }
      }
      if (top) {
        const x0 = -size / 2 + 0.35;
        const y0 = -size / 2 + 0.35;
        const sw = size - 0.7;
        ops.push(polygon([P(x0, y0, z + th), P(x0 + sw, y0, z + th), P(x0 + sw, y0 + sw, z + th), P(x0, y0 + sw, z + th)], alpha("accent", 0.12), alpha("accent", 0.5)));
        const cur = (t / 2400) % 1;
        const [px, py] = P(x0 + 0.3 + cur * (sw - 0.6), y0 + sw * 0.5 + Math.sin(cur * Math.PI * 2) * 0.5, z + th);
        ops.push(dot(px, py, 3, "var(--k-glow)"));
      }
      const [lx, ly] = P(size / 2, -size / 2, z + th / 2);
      ops.push(line([lx + 3, ly], [lx + 10, ly], alpha("muted", 0.6)));
      ops.push(label(lx + 14, ly + 4, names[i]));
    }
    const [bx, by] = P(0, 0, 0);
    const [, ty] = P(0, 0, 2 * sep + th + 0.6);
    ops.push({ tag: "rect", attrs: { x: Math.round((bx - 0.75) * 10) / 10, y: Math.round(ty * 10) / 10, width: 1.5, height: Math.round((by - ty) * 10) / 10, fill: `url(#${id}-beam)` } });
    return ops;
  },
};
