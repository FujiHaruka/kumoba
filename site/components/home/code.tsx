import { highlight } from "fumadocs-core/highlight";
import { CodeBlock, Pre } from "fumadocs-ui/components/codeblock";

export async function Code({ code, lang, title }: { code: string; lang: string; title?: string }) {
  const rendered = await highlight(code, {
    lang,
    themes: { light: "github-light-default", dark: "github-dark-default" },
    defaultColor: false,
    components: {
      pre: (props) => <Pre {...props} />,
    },
  });
  return (
    <CodeBlock title={title} className="my-0">
      {rendered}
    </CodeBlock>
  );
}
