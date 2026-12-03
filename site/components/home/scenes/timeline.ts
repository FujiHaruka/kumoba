import { alpha, box, ease, glow, glowDefs, iso, label, mix, type Op, type Scene } from "./iso";

const names = ["create", "boot", "first command"];
const L = 1.5;
const gap = 0.18;
const total = names.length * L + (names.length - 1) * gap;
const cycle = 3600;

export const timeline: Scene = {
  width: 560,
  height: 350,
  staticTime: 2500,
  defs: glowDefs,
  frame(t, id, labels) {
    const w = this.width;
    const h = this.height;
    const s = Math.min(w / 11, h / 7.5);
    const ox = w * 0.5;
    const oy = h * 0.46;
    const ph = Math.min(1, (t % cycle) / 2400);
    const ops: Op[] = [];
    const text: Op[] = [];
    for (let i = 0; i < names.length; i++) {
      const x0 = -total / 2 + i * (L + gap);
      const f = ease(Math.max(0, Math.min(1, ph * names.length - i)));
      ops.push(...box(x0, -0.35, 0, L, 0.7, 0.16, s, ox, oy, { top: "var(--k-top)", left: "var(--k-left)", right: "var(--k-right)" }, alpha("line", 1)));
      const shown = f > 0.01;
      const [gx, gy] = iso(x0 + L * Math.max(f, 0.01), 0, 0.3, s, ox, oy);
      ops.push(glow(gx, gy, s * 1.2, shown ? (f < 1 ? 1 : 0.5) * 0.72 : 0, id));
      ops.push(
        ...box(x0, -0.35, 0.16, L * Math.max(f, 0.01), 0.7, 0.1, s, ox, oy, { top: "var(--k-accent)", left: mix("left", "accent", 0.7), right: mix("right", "accent", 0.5) }, "none", shown ? 1 : 0),
      );
      const [lx, ly] = iso(x0 + L / 2, 0.95, 0, s, ox, oy);
      const name = label(lx, ly + 8, names[i], "middle");
      name.attrs.style = `fill:${f >= 1 ? "var(--k-fg)" : "var(--k-muted)"}`;
      text.push(name);
    }
    const [tx, ty] = iso(total / 2, -1.4, 0, s, ox, oy);
    const x = Math.min(w - 16, tx + s * 1.5);
    const y = Math.max(24, ty - s * 1.2);
    const first = label(x, y, labels.fastTime ?? "", "end");
    first.attrs.class = "k-scene-label k-scene-strong";
    text.push(first, label(x, y + 16, labels.fastWhere ?? "", "end"));
    return [...ops, ...text];
  },
};
