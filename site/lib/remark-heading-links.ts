import type { Heading, PhrasingContent, Root } from "mdast";
import { visit } from "unist-util-visit";

function unwrap(nodes: PhrasingContent[]): PhrasingContent[] {
  return nodes.flatMap((node) => {
    if (node.type !== "link" && node.type !== "linkReference") return [node];
    const children = unwrap(node.children);
    const first = children[0];
    const last = children.at(-1);
    if (node.position && first?.position && last?.position) {
      first.position = { ...first.position, start: node.position.start };
      last.position = { ...last.position, end: node.position.end };
    }
    return children;
  });
}

export function remarkHeadingLinks() {
  return (tree: Root) => {
    visit(tree, "heading", (node: Heading) => {
      node.children = unwrap(node.children);
    });
  };
}
