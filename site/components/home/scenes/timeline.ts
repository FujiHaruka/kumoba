import { alpha, box, C30, dot, ease, glow, glowDefs, iso, label, mix, type Op, S30, type Scene } from "./iso";

const steps = ["create", "boot", "run", "delete"];
const cycle = 4200;
const length = 1.15;
const pitch = 1.3;

export const timeline: Scene = {
  width: 560,
  height: 300,
  staticTime: 2600,
  defs: glowDefs,
  frame(t, id, labels) {
    const w = this.width;
    const h = this.height;
    const s = 56;
    const ox = w * 0.5 - 2.15 * C30 * s;
    const oy = h * 0.5 - 2.6 * S30 * s + 6;
    const P = (x: number, y: number, z: number) => iso(x, y, z, s, ox, oy);
    const tc = (t % cycle) / cycle;
    const fade = tc > 0.82 ? 1 - ease((tc - 0.82) / 0.18) : 1;
    const ops: Op[] = [];
    const caption: Op[] = [];
    let lead: [number, number, number] | undefined;
    steps.forEach((step, i) => {
      const start = 0.06 + i * 0.15;
      const p = ease((tc - start) / 0.15) * fade;
      const x = i * pitch;
      const height = 0.16 + 0.1 * p;
      const [gx, gy] = P(x + length / 2, 0.45, height);
      ops.push(glow(gx, gy, s * 0.9, p * 0.9, id));
      ops.push(
        ...box(x, 0, 0, length, 0.9, height, s, ox, oy, { top: mix("top", "accent", p), left: mix("left", "accent", p * 0.55), right: mix("right", "accent", p * 0.4) }, alpha("line", 0.9)),
      );
      const filling = tc >= start && tc < start + 0.15;
      if (filling) {
        const u = ease((tc - start) / 0.15);
        lead = [x + u * length, 0.45, height];
      }
      const [lx, ly] = P(x + length / 2, 0.9, 0);
      caption.push(label(lx - 10, ly + 16, step, "end"));
    });
    const [dx, dy] = lead ? P(...lead) : P(0, 0.45, 0.16);
    ops.push(dot(dx, dy, 3, "var(--k-glow)", lead ? 1 : 0));
    caption.push({ ...label(w - 20, 34, labels.fast ?? "", "end"), attrs: { ...label(w - 20, 34, "", "end").attrs, class: "k-scene-label k-scene-caption" } });
    return [...ops, ...caption];
  },
};
