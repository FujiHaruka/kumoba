import { alpha, box, C30, dot, glow, glowDefs, mix, type Op, type Point, polygon, rand, S30, type Scene } from "./iso";

const spokes = 12;
const gaps = new Set([2, 7, 10]);

export const boundary: Scene = {
  width: 560,
  height: 340,
  staticTime: 1500,
  defs: glowDefs,
  frame(t, id) {
    const w = this.width;
    const h = this.height;
    const cx = w / 2;
    const cy = h / 2;
    const R = Math.min(w, h) * 0.56;
    const diamond = (radius: number): Point[] => [
      [cx, cy - radius * S30 * 1.15],
      [cx + radius * C30 * 1.15, cy],
      [cx, cy + radius * S30 * 1.15],
      [cx - radius * C30 * 1.15, cy],
    ];
    const ops: Op[] = [polygon(diamond(R), "none", alpha("muted", 0.55), { "stroke-dasharray": "3 6" })];
    for (let ring = 0; ring < 3; ring++) {
      const ph = (t / 2600 + ring / 3) % 1;
      ops.push(polygon(diamond(R * 0.18 + ph * R * 0.8), "none", alpha("accent", 0.5 * (1 - ph))));
    }
    for (let i = 0; i < spokes; i++) {
      const a = (i / spokes) * Math.PI * 2;
      const dx = Math.cos(a) * C30 * 1.15;
      const dy = Math.sin(a) * S30 * 1.15;
      const edge = 1 / (Math.abs(Math.cos(a)) + Math.abs(Math.sin(a)));
      const passes = gaps.has(i);
      for (let q = 0; q < 2; q++) {
        const ph = (t / 3200 + rand(i * 7 + q)) % 1;
        const lim = passes ? 1.25 : edge * 0.98;
        const d = 0.22 + ph * (lim - 0.22);
        const stopped = !passes && d >= edge * 0.97;
        const x = cx + dx * R * d;
        const y = cy + dy * R * d;
        if (passes) ops.push(dot(x, y, 2.4, "var(--k-glow)", 0.95 * (1 - Math.max(0, (d - edge) / 0.3))));
        else ops.push(dot(x, y, 2, "var(--k-muted)", stopped ? 0.25 : 0.7));
      }
      if (passes) {
        ops.push({
          tag: "circle",
          attrs: { cx: Math.round((cx + dx * R * edge) * 10) / 10, cy: Math.round((cy + dy * R * edge) * 10) / 10, r: 4.5, style: `fill:none;stroke:${alpha("glow", 0.7)};stroke-width:1.2` },
        });
      }
    }
    const s = R * 0.16;
    const pulse = 0.5 + 0.5 * Math.sin(t / 700);
    ops.push(glow(cx, cy, s * 4, 0.8 + 0.2 * pulse, id));
    ops.push(...box(-0.5, -0.5, -0.1, 1, 1, 0.9, s, cx, cy + s * 0.35, { top: "var(--k-accent)", left: mix("left", "accent", 0.7), right: mix("right", "accent", 0.5) }, alpha("line", 0.6)));
    return ops;
  },
};
