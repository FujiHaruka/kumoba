import { scenes, type SceneName } from "./registry";

type Item = {
  name: SceneName;
  group: Element;
  labels: Record<string, string>;
  clock: number;
  drawn: number;
  visible: boolean;
};

const frameGap = 33;

function isScene(name: string | undefined): name is SceneName {
  return name !== undefined && name in scenes;
}

function draw(item: Item) {
  const scene = scenes[item.name];
  const ops = scene.frame(item.clock, item.name, item.labels);
  const nodes = item.group.children;
  const count = Math.min(ops.length, nodes.length);
  for (let i = 0; i < count; i++) {
    const node = nodes[i];
    for (const [key, value] of Object.entries(ops[i].attrs)) {
      const next = String(value);
      if (node.getAttribute(key) !== next) node.setAttribute(key, next);
    }
  }
}

export function startScenes(): () => void {
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return () => {};
  const items: Item[] = [];
  for (const svg of document.querySelectorAll<SVGSVGElement>("svg[data-scene]")) {
    const name = svg.dataset.scene;
    const group = svg.querySelector("[data-ops]");
    if (!isScene(name) || !group) continue;
    items.push({ name, group, labels: JSON.parse(svg.dataset.labels ?? "{}"), clock: scenes[name].staticTime, drawn: 0, visible: false });
  }
  let frame = 0;
  let last = 0;
  const tick = (now: number) => {
    frame = 0;
    const dt = last ? Math.min(now - last, 100) : 0;
    last = now;
    let active = false;
    for (const item of items) {
      if (!item.visible) continue;
      active = true;
      item.clock += dt;
      if (now - item.drawn >= frameGap) {
        item.drawn = now;
        draw(item);
      }
    }
    if (active && !document.hidden) frame = requestAnimationFrame(tick);
    else last = 0;
  };
  const wake = () => {
    if (!frame && !document.hidden && items.some((item) => item.visible)) frame = requestAnimationFrame(tick);
  };
  const observer = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const item = items.find((candidate) => candidate.group.parentElement === entry.target);
      if (item) item.visible = entry.isIntersecting;
    }
    wake();
  });
  for (const item of items) if (item.group.parentElement) observer.observe(item.group.parentElement);
  document.addEventListener("visibilitychange", wake);
  return () => {
    observer.disconnect();
    document.removeEventListener("visibilitychange", wake);
    if (frame) cancelAnimationFrame(frame);
  };
}
