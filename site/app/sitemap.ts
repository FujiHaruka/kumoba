import type { MetadataRoute } from "next";
import { localePath } from "@/lib/i18n";
import { siteUrl } from "@/lib/repo";
import { source } from "@/lib/source";

export const dynamic = "force-static";

export default function sitemap(): MetadataRoute.Sitemap {
  const home = [`${siteUrl}/`, `${siteUrl}${localePath("ja", "/")}`].map((url) => ({ url }));
  const pages = source.getLanguages().flatMap(({ pages }) =>
    pages.map((page) => ({ url: `${siteUrl}${page.url}`, lastModified: page.data.lastModified })),
  );
  return [...home, ...pages];
}
