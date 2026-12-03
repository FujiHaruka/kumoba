import { alpha, dot, ease, glow, glowDefs, label, mix, type Op, type Scene } from "./iso";

const cols = 4;
const rows = 3;
const cycle = 4200;

function r(n: number): number {
  return Math.round(n * 10) / 10;
}

export const fanout: Scene = {
  width: 560,
  height: 340,
  staticTime: 1900,
  defs: glowDefs,
  frame(t, id) {
    const w = this.width;
    const h = this.height;
    const ax = w * 0.17;
    const ay = h * 0.5;
    const tw = Math.min(w * 0.09, h * 0.14);
    const gx = tw * 1.45;
    const gy = tw * 1.45;
    const startX = w * 0.5;
    const startY = h / 2 - ((rows - 1) * gy) / 2;
    const tc = t % cycle;
    const curves: Op[] = [];
    const pulses: Op[] = [];
    const tiles: Op[] = [];
    for (let row = 0; row < rows; row++) {
      for (let c = 0; c < cols; c++) {
        const idx = row * cols + c;
        const tx = startX + c * gx;
        const ty = startY + row * gy;
        const launch = idx * 140;
        const travel = 520 + c * 90;
        const prog = (tc - launch) / travel;
        const arrived = tc - launch - travel;
        const lit = arrived > 0 ? Math.max(0, 1 - arrived / 2200) : 0;
        const c1x = ax + (tx - ax) * 0.45;
        const c2x = ax + (tx - ax) * 0.55;
        const ex = tx - tw / 2;
        curves.push({
          tag: "path",
          attrs: { d: `M${r(ax)} ${r(ay)}C${r(c1x)} ${r(ay)} ${r(c2x)} ${r(ty)} ${r(ex)} ${r(ty)}`, style: `fill:none;stroke:${alpha("muted", 0.22 + lit * 0.4)};stroke-width:1` },
        });
        let bx = ax;
        let by = ay;
        const moving = prog > 0 && prog < 1;
        if (moving) {
          const u = ease(prog);
          const v = 1 - u;
          bx = v * v * v * ax + 3 * v * v * u * c1x + 3 * v * u * u * c2x + u * u * u * ex;
          by = v * v * v * ay + 3 * v * v * u * ay + 3 * v * u * u * ty + u * u * u * ty;
        }
        pulses.push(dot(bx, by, 2.6, "var(--k-glow)", moving ? 1 : 0));
        tiles.push(glow(tx, ty, tw * 1.1, lit, id));
        tiles.push({
          tag: "rect",
          attrs: {
            x: r(tx - tw / 2),
            y: r(ty - tw / 2),
            width: r(tw),
            height: r(tw),
            rx: 6,
            style: `fill:${mix("top", "accent", lit * 0.85)};stroke:${lit > 0.05 ? alpha("accent", 0.6 + 0.4 * lit) : "var(--k-line)"};stroke-width:1`,
          },
        });
      }
    }
    const pulse = 0.5 + 0.5 * Math.sin(t / 520);
    const agent: Op[] = [
      glow(ax, ay, tw * 1.6, 0.7 + 0.3 * pulse, id),
      dot(ax, ay, tw * 0.42, "var(--k-accent)"),
      { tag: "circle", attrs: { cx: r(ax), cy: r(ay), r: r(tw * 0.62), style: `fill:none;stroke:${alpha("accent", 0.5)};stroke-width:1` } },
      label(ax, ay + tw * 1.05, "agent", "middle"),
    ];
    return [...curves, ...tiles, ...pulses, ...agent];
  },
};
