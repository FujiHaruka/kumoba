import type { Blockquote, Paragraph, Root, RootContent } from "mdast";
import type { MdxJsxFlowElement } from "mdast-util-mdx-jsx";
import { visit } from "unist-util-visit";

const types: Record<string, string> = {
  NOTE: "info",
  TIP: "info",
  IMPORTANT: "info",
  WARNING: "warn",
  CAUTION: "error",
};

function alertType(node: Blockquote): string | undefined {
  const first = node.children[0];
  if (first?.type !== "paragraph") return;
  const lead = first.children[0];
  if (lead?.type !== "text") return;
  const match = /^\[!(\w+)\]\s*/.exec(lead.value);
  const type = match && types[match[1].toUpperCase()];
  if (!type || !match) return;
  lead.value = lead.value.slice(match[0].length);
  if (!lead.value) first.children.shift();
  return type;
}

export function remarkAlerts() {
  return (tree: Root) => {
    visit(tree, "blockquote", (node: Blockquote, index, parent) => {
      if (!parent || index === undefined) return;
      const type = alertType(node);
      if (!type) return;
      const children = node.children.filter((child) => child.type !== "paragraph" || (child as Paragraph).children.length > 0);
      const callout: MdxJsxFlowElement = {
        type: "mdxJsxFlowElement",
        name: "Callout",
        attributes: [{ type: "mdxJsxAttribute", name: "type", value: type }],
        children: children as MdxJsxFlowElement["children"],
      };
      parent.children.splice(index, 1, callout as RootContent);
    });
  };
}
