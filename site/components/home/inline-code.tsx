export function InlineCode({ text }: { text: string }) {
  return (
    <>
      {text.split("`").map((part, index) =>
        index % 2 === 1 ? (
          <code key={part} className="rounded-md border bg-fd-muted px-1.5 py-0.5 font-mono text-[0.875em] text-fd-foreground">
            {part}
          </code>
        ) : (
          part
        ),
      )}
    </>
  );
}
