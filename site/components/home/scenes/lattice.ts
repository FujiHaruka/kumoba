import { alpha, box, ease, glow, glowDefs, iso, mix, type Op, rand, type Scene } from "./iso";

const n = 7;
const gap = 1.3;
const period = 650;
const life = 2400;

export const lattice: Scene = {
  width: 640,
  height: 400,
  staticTime: 5200,
  defs: glowDefs,
  frame(t, id) {
    const w = this.width;
    const h = this.height;
    const s = Math.min(w, h) / 10.5;
    const ox = w / 2;
    const oy = h * 0.5 + s * 0.3;
    const lit = new Array<number>(n * n).fill(0);
    const now = Math.floor(t / period);
    for (let b = now - 4; b <= now; b++) {
      const k = Math.floor(rand(b) * n * n);
      const age = (t - b * period) / life;
      if (age < 0 || age > 1) continue;
      const v = age < 0.18 ? ease(age / 0.18) : 1 - ease((age - 0.45) / 0.55);
      lit[k] = Math.max(lit[k], Math.max(0, v));
    }
    const order: { i: number; j: number }[] = [];
    for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) order.push({ i, j });
    order.sort((a, b) => a.i + a.j - (b.i + b.j));
    const ops: Op[] = [];
    for (const { i, j } of order) {
      const v = lit[i * n + j];
      const x = i * gap - (n * gap) / 2;
      const y = j * gap - (n * gap) / 2;
      const dist = Math.hypot(i - (n - 1) / 2, j - (n - 1) / 2) / (n / 2);
      const fade = Math.max(0.18, 1 - dist * 0.55);
      const height = 0.32 + v * 0.55;
      const [gx, gy] = iso(x + 0.5, y + 0.5, height, s, ox, oy);
      ops.push(glow(gx, gy, s * 1.6, v > 0.05 ? v * fade : 0, id));
      ops.push(
        ...box(
          x,
          y,
          0,
          1,
          1,
          height,
          s,
          ox,
          oy,
          { top: mix("top", "accent", v), left: mix("left", "accent", v * 0.55), right: mix("right", "accent", v * 0.4) },
          alpha("line", 0.9),
          fade,
        ),
      );
    }
    return ops;
  },
};
