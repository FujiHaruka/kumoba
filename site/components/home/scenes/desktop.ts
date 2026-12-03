import { alpha, box, dot, glowDefs, iso, label, line, mix, type Op, type Point, polygon, type Scene } from "./iso";

const plates = [
  { x: -3.6, y: -1.5, W: 3.4, D: 3.0, z: 0.4 },
  { x: 0.9, y: -0.9, W: 2.2, D: 1.9, z: 0 },
];

const wide = { class: "k-scene-wide" };

export const desktop: Scene = {
  width: 560,
  height: 350,
  staticTime: 1700,
  defs: glowDefs,
  frame(t, _id, labels) {
    const w = this.width;
    const h = this.height;
    const s = Math.min(w / 11.5, h / 7.2);
    const ox = w * 0.5;
    const oy = h * 0.5;
    const drag = 0.5 - 0.5 * Math.cos(t / 1700);
    const wins = [
      { u: 0.08, v: 0.1, uw: 0.5, vh: 0.42 },
      { u: 0.38 + drag * 0.12, v: 0.48 - drag * 0.12, uw: 0.45, vh: 0.38 },
      { u: 0.12, v: 0.62, uw: 0.28, vh: 0.28 },
    ];
    const cur = { u: wins[1].u + 0.2, v: wins[1].v + 0.04 };
    const c1 = iso(plates[0].x + plates[0].W, plates[0].y + plates[0].D / 2, plates[0].z + 0.14, s, ox, oy);
    const c2 = iso(plates[1].x, plates[1].y + plates[1].D / 2, plates[1].z + 0.14, s, ox, oy);
    const tt = (t / 900) % 1;
    const ops: Op[] = [
      line(c1, c2, alpha("muted", 0.6), 1, { "stroke-dasharray": "3 5", ...wide }),
      { ...dot(c1[0] + (c2[0] - c1[0]) * tt, c1[1] + (c2[1] - c1[1]) * tt, 2.5, "var(--k-glow)") },
    ];
    ops[1].attrs.class = "k-scene-wide";
    plates.forEach((pl, k) => {
      const extra = k === 1 ? wide : {};
      const faces = { top: k === 0 ? "var(--k-top)" : mix("top", "accent", 0.08), left: "var(--k-left)", right: "var(--k-right)" };
      for (const op of box(pl.x, pl.y, pl.z, pl.W, pl.D, 0.14, s, ox, oy, faces, k === 1 ? alpha("accent", 0.6) : alpha("line", 1))) ops.push({ ...op, attrs: { ...op.attrs, ...extra } });
      const Z = pl.z + 0.14;
      const q = (u: number, v: number): Point => iso(pl.x + u * pl.W, pl.y + v * pl.D, Z, s, ox, oy);
      wins.forEach((wn, j) => {
        ops.push(polygon([q(wn.u, wn.v), q(wn.u + wn.uw, wn.v), q(wn.u + wn.uw, wn.v + wn.vh), q(wn.u, wn.v + wn.vh)], j === 1 ? alpha("accent", 0.35) : alpha("muted", 0.18), j === 1 ? alpha("accent", 0.8) : alpha("muted", 0.35), extra));
        ops.push(polygon([q(wn.u, wn.v), q(wn.u + wn.uw, wn.v), q(wn.u + wn.uw, wn.v + 0.06), q(wn.u, wn.v + 0.06)], j === 1 ? alpha("accent", 0.8) : alpha("muted", 0.35), "none", extra));
      });
      const [cx, cy] = q(cur.u, cur.v);
      const cursor = dot(cx, cy, k === 0 ? 3.2 : 2.4, "var(--k-glow)");
      if (k === 1) cursor.attrs.class = "k-scene-wide";
      ops.push(cursor);
    });
    const [l1x, l1y] = iso(plates[0].x + plates[0].W / 2, plates[0].y + plates[0].D + 0.5, plates[0].z, s, ox, oy);
    const [l2x, l2y] = iso(plates[1].x + plates[1].W / 2, plates[1].y + plates[1].D + 0.5, plates[1].z, s, ox, oy);
    const second = label(l2x, l2y + 10, labels.browser ?? "your browser", "middle");
    second.attrs.class = "k-scene-label k-scene-wide";
    ops.push(label(l1x, l1y + 10, labels.desktop ?? "sandbox desktop", "middle"), second);
    return ops;
  },
};
