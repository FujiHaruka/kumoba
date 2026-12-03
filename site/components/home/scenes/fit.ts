import type { Op, Scene } from "./iso";

export type View = { x: number; y: number; width: number; height: number };

function textWidth(text: string): number {
  let width = 0;
  for (const char of text) width += char.charCodeAt(0) > 0x2e80 ? 11 : 6.7;
  return width;
}

function extend(op: Op, add: (x: number, y: number) => void) {
  const a = op.attrs;
  const n = (key: string) => Number(a[key]);
  if (op.tag === "polygon") {
    for (const pair of String(a.points).split(" ")) {
      const [x, y] = pair.split(",").map(Number);
      add(x, y);
    }
  } else if (op.tag === "line") {
    add(n("x1"), n("y1"));
    add(n("x2"), n("y2"));
  } else if (op.tag === "rect") {
    add(n("x"), n("y"));
    add(n("x") + n("width"), n("y") + n("height"));
  } else if (op.tag === "circle" && !String(a.fill ?? "").startsWith("url(")) {
    add(n("cx") - n("r"), n("cy") - n("r"));
    add(n("cx") + n("r"), n("cy") + n("r"));
  } else if (op.tag === "text") {
    const width = textWidth(op.text ?? "");
    const anchor = a["text-anchor"];
    const left = anchor === "end" ? n("x") - width : anchor === "middle" ? n("x") - width / 2 : n("x");
    add(left, n("y") - 11);
    add(left + width, n("y") + 3);
  }
}

export function fitView(scene: Scene, id: string, labels: Record<string, string>, aspect: number, pad: number): View {
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  const add = (x: number, y: number) => {
    x0 = Math.min(x0, x);
    y0 = Math.min(y0, y);
    x1 = Math.max(x1, x);
    y1 = Math.max(y1, y);
  };
  for (let t = 0; t <= 12000; t += 100) for (const op of scene.frame(t, id, labels)) extend(op, add);
  const width = Math.ceil(Math.max(x1 - x0 + pad * 2, (y1 - y0 + pad * 2) * aspect));
  const height = Math.ceil(width / aspect);
  return { x: Math.round((x0 + x1) / 2 - width / 2), y: Math.round((y0 + y1) / 2 - height / 2), width, height };
}
