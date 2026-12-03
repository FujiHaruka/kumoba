import { alpha, box, ease, glow, glowDefs, iso, label, line, mix, type Op, polygon, type Scene } from "./iso";

const items: [string, number][] = [
  ["laptop", -2.1],
  ["servers", 0],
  ["cloud", 2.1],
];

export const anywhere: Scene = {
  width: 560,
  height: 350,
  staticTime: 600,
  defs: glowDefs,
  frame(t, id, labels) {
    const w = this.width;
    const h = this.height;
    const s = Math.min(w / 11.5, h / 7.5);
    const ox = w * 0.5;
    const oy = h * 0.58;
    const P = (x: number, y: number, z: number) => iso(x, y, z, s, ox, oy);
    const active = Math.floor(t / 1500) % 3;
    const local = (t % 1500) / 1500;
    const lit = (k: number) => (k === active ? (local < 0.25 ? ease(local / 0.25) : 1 - ease((local - 0.6) / 0.4)) : 0);
    const faces = (l: number) => ({ top: mix("top", "accent", l), left: mix("left", "accent", l * 0.6), right: mix("right", "accent", l * 0.45) });
    const edge = alpha("line", 1);
    const halo = (x: number, y: number, z: number, l: number) => {
      const [gx, gy] = P(x, y, z);
      return glow(gx, gy, s * 1.6, l < 0.05 ? 0 : l * 0.86, id);
    };
    const l0 = lit(0);
    const l1 = lit(1);
    const l2 = lit(2);
    const Z = 0.12;
    const ops: Op[] = [...box(-3.4, -1.3, 0, 6.8, 2.6, 0.12, s, ox, oy, { top: "var(--k-top)", left: "var(--k-left)", right: "var(--k-right)" }, edge)];
    ops.push(halo(-2.1, 0, 0.6, l0));
    ops.push(...box(-2.8, -0.5, Z, 1.4, 1.0, 0.06, s, ox, oy, faces(l0), edge));
    ops.push(polygon([P(-2.8, -0.5, Z + 0.06), P(-1.4, -0.5, Z + 0.06), P(-1.4, -0.5, Z + 1.0), P(-2.8, -0.5, Z + 1.0)], mix("left", "accent", l0 * 0.7), edge));
    ops.push(halo(0, 0, 1.0, l1));
    ops.push(...box(-0.5, -0.5, Z, 1.0, 1.0, 1.6, s, ox, oy, faces(l1), edge));
    for (let k = 0; k < 4; k++) {
      const z = Z + 0.3 + k * 0.32;
      ops.push(line(P(-0.4, 0.5, z), P(0.4, 0.5, z), alpha(l1 > 0.3 ? "glow" : "muted", 0.5)));
    }
    ops.push(halo(2.1, 0, 0.8, l2));
    for (let c = 0; c < 3; c++) ops.push(...box(1.4, -0.5, Z + c * 0.42, 1.4, 1.0, 0.28, s, ox, oy, faces(l2 * (1 - c * 0.15)), edge));
    const levels = [l0, l1, l2];
    items.forEach(([name, x], k) => {
      const [qx, qy] = P(x, 1.75, 0);
      const text = label(qx, qy + 12, labels[name] ?? name, "middle");
      text.attrs.style = `fill:${levels[k] > 0.4 ? "var(--k-fg)" : "var(--k-muted)"}`;
      ops.push(text);
    });
    return ops;
  },
};
