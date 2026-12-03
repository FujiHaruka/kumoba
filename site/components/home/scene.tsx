import { fitView } from "./scenes/fit";
import { renderOp } from "./scenes/iso";
import { scenes, type SceneName } from "./scenes/registry";

export function SceneFigure({
  name,
  label,
  labels = {},
  className = "",
  pad = 24,
}: {
  name: SceneName;
  label: string;
  labels?: Record<string, string>;
  className?: string;
  pad?: number;
}) {
  const scene = scenes[name];
  const view = fitView(scene, name, labels, 1.6, pad);
  const ops = scene.frame(scene.staticTime, name, labels);
  const html = `<defs>${scene.defs?.(name) ?? ""}</defs><g data-ops="">${ops.map(renderOp).join("")}</g>`;
  return (
    <svg
      className={`k-scene ${className}`}
      viewBox={`${view.x} ${view.y} ${view.width} ${view.height}`}
      width={view.width}
      height={view.height}
      role="img"
      aria-label={label}
      data-scene={name}
      data-labels={JSON.stringify(labels)}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}
