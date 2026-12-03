import { terminalLines } from "@/lib/home-copy";

export function Terminal({ label }: { label: string }) {
  return (
    <figure className="k-terminal min-w-0 overflow-hidden rounded-2xl border border-white/10 bg-[#0a0e11] shadow-[0_24px_48px_-16px_rgba(2,12,14,0.45)]">
      <div aria-hidden="true" className="flex gap-2 border-b border-white/10 px-4 py-3.5">
        <span className="size-2.5 rounded-full bg-white/15" />
        <span className="size-2.5 rounded-full bg-white/15" />
        <span className="size-2.5 rounded-full bg-white/15" />
      </div>
      <figcaption className="sr-only">{label}</figcaption>
      <pre tabIndex={0} className="overflow-x-auto px-5 py-4 font-mono text-[12.5px] leading-7 text-[#e6edf3] sm:text-[13.5px]">
        <code>
          {terminalLines.map((line) => (
            <span key={line.text} className={line.kind === "note" ? "block text-[#8b98a5]" : line.kind === "out" ? "block font-semibold" : "block"}>
              {line.kind === "cmd" ? (
                <span aria-hidden="true" className="select-none text-[#2dd4bf]">
                  ${" "}
                </span>
              ) : null}
              {line.text}
            </span>
          ))}
        </code>
      </pre>
    </figure>
  );
}
