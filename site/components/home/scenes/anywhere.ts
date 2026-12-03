import { alpha, box, C30, ease, glow, glowDefs, iso, label, line, mix, type Op, S30, type Scene } from "./iso";

const cycle = 4500;
const names = ["laptop", "server", "cloud"];
const spots = [0.1, 1.9, 3.7];

function level(t: number, k: number): number {
  const tc = (t % cycle) / cycle;
  const age = (tc - k / 3 + 1) % 1;
  if (age < 0.12) return ease(age / 0.12);
  if (age < 0.33) return 1;
  if (age < 0.5) return 1 - ease((age - 0.33) / 0.17);
  return 0;
}

export const anywhere: Scene = {
  width: 560,
  height: 320,
  staticTime: 600,
  defs: glowDefs,
  frame(t, id, labels) {
    const w = this.width;
    const s = 48;
    const ox = w * 0.5 - 2.0 * C30 * s;
    const oy = 150 - 2.6 * S30 * s;
    const P = (x: number, y: number, z: number) => iso(x, y, z, s, ox, oy);
    const edge = alpha("line", 1);
    const lit = names.map((_, k) => level(t, k));
    const faces = (v: number) => ({ top: mix("top", "accent", v), left: mix("left", "accent", v * 0.55), right: mix("right", "accent", v * 0.4) });
    const ops: Op[] = [];
    ops.push(...box(-0.4, -0.3, -0.18, 5.5, 1.9, 0.18, s, ox, oy, { top: "var(--k-top)", left: "var(--k-left)", right: "var(--k-right)" }, edge));
    const lx = spots[0];
    const [g0x, g0y] = P(lx + 0.6, 0.45, 0.5);
    ops.push(glow(g0x, g0y, s * 1.5, lit[0], id));
    ops.push(...box(lx, 0, 0, 1.2, 0.9, 0.08, s, ox, oy, faces(lit[0]), edge));
    ops.push(...box(lx, 0, 0.08, 1.2, 0.08, 0.75, s, ox, oy, faces(lit[0]), edge));
    const sx = spots[1];
    const [g1x, g1y] = P(sx + 0.45, 0.45, 0.9);
    ops.push(glow(g1x, g1y, s * 1.5, lit[1], id));
    ops.push(...box(sx, 0, 0, 0.9, 0.9, 1.35, s, ox, oy, faces(lit[1]), edge));
    for (let k = 0; k < 3; k++) {
      const z = 0.35 + k * 0.33;
      ops.push(line(P(sx, 0.9, z), P(sx + 0.9, 0.9, z), alpha("muted", 0.5 + lit[1] * 0.4)));
    }
    const cx = spots[2];
    const [g2x, g2y] = P(cx + 0.55, 0.55, 0.8);
    ops.push(glow(g2x, g2y, s * 1.5, lit[2], id));
    for (let k = 0; k < 3; k++) {
      const inset = k * 0.12;
      ops.push(...box(cx + inset, inset, k * 0.42, 1.1 - inset * 2, 1.1 - inset * 2, 0.24, s, ox, oy, faces(lit[2] * (1 - k * 0.15)), edge));
    }
    spots.forEach((x, k) => {
      const [tx, ty] = P(x + 0.5, 1.6, -0.18);
      ops.push(label(tx - 8, ty + 16, names[k], "end"));
    });
    ops.push({ ...label(w - 20, 34, labels.license ?? "Apache-2.0", "end"), attrs: { ...label(w - 20, 34, "", "end").attrs, class: "k-scene-label k-scene-caption" } });
    return ops;
  },
};
