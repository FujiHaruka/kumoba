import { pageSchema, metaSchema } from "fumadocs-core/source/schema";
import { defineConfig, defineDocs } from "fumadocs-mdx/config";
import { remarkAlerts } from "./lib/remark-alerts";
import { remarkHeadingLinks } from "./lib/remark-heading-links";
import { repoContent } from "./lib/repo-content";

export const docs = defineDocs({
  dir: "content/docs",
  docs: {
    schema: pageSchema,
    lastModified: true,
    postprocess: {
      includeProcessedMarkdown: true,
    },
  },
  meta: {
    schema: metaSchema,
  },
});

export default defineConfig({
  plugins: [repoContent()],
  mdxOptions: {
    remarkPlugins: (plugins) => [remarkAlerts, remarkHeadingLinks, ...plugins],
    rehypeCodeOptions: {
      themes: { light: "github-light-default", dark: "github-dark-default" },
    },
  },
});
