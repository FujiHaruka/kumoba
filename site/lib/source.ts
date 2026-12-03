import { loader } from "fumadocs-core/source";
import { llms } from "fumadocs-core/source/llms";
import { docs } from "@/.source/server";
import { i18n } from "./i18n";
import { siteUrl } from "./repo";

export const source = loader({
  baseUrl: "/",
  i18n,
  source: docs.toFumadocsSource(),
});

export const docsLlms = llms(source, {
  renderPage: async (page) => `# ${page.data.title} (${siteUrl}${page.url})\n\n${await page.data.getText("processed")}`,
});
