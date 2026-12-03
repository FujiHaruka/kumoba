import { renderOp } from "./scenes/iso";
import { scenes, type SceneName } from "./scenes/registry";

export function SceneFigure({ name, label, labels = {}, className = "" }: { name: SceneName; label: string; labels?: Record<string, string>; className?: string }) {
  const scene = scenes[name];
  const ops = scene.frame(scene.staticTime, name, labels);
  const html = `<defs>${scene.defs?.(name) ?? ""}</defs><g data-ops="">${ops.map(renderOp).join("")}</g>`;
  return (
    <svg
      className={`k-scene ${className}`}
      viewBox={`0 0 ${scene.width} ${scene.height}`}
      width={scene.width}
      height={scene.height}
      role="img"
      aria-label={label}
      data-scene={name}
      data-labels={JSON.stringify(labels)}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}
