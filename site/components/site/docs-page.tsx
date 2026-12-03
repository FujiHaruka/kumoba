import type { Metadata } from "next";
import { notFound } from "next/navigation";
import {
  DocsBody,
  DocsPage,
  DocsTitle,
  MarkdownCopyButton,
  ViewOptionsPopover,
} from "fumadocs-ui/layouts/docs/page";
import { createRelativeLink } from "fumadocs-ui/mdx";
import { getMDXComponents } from "@/components/mdx";
import { i18n, type Lang, localePath } from "@/lib/i18n";
import { alternates, summarize } from "@/lib/metadata";
import { repoUrl } from "@/lib/repo";
import { source } from "@/lib/source";

function load(lang: Lang, slug: string[]) {
  const page = source.getPage(slug, lang);
  if (!page) notFound();
  return page;
}

function formatDate(date: Date, lang: Lang): string {
  return new Intl.DateTimeFormat(lang === "ja" ? "ja-JP" : "en-US", { dateStyle: "long", timeZone: "UTC" }).format(date);
}

function markdownUrl(url: string): string {
  return `${url}.md`;
}

export function DocsPageView({ lang, slug }: { lang: Lang; slug: string[] }) {
  const page = load(lang, slug);
  const MDX = page.data.body;
  return (
    <DocsPage toc={page.data.toc} full={page.data.full}>
      <DocsTitle>{page.data.title}</DocsTitle>
      <div className="flex flex-row flex-wrap items-center gap-2 border-b pb-5">
        <MarkdownCopyButton markdownUrl={markdownUrl(page.url)} />
        <ViewOptionsPopover
          markdownUrl={markdownUrl(page.url)}
          githubUrl={`${repoUrl}/blob/main/site/content/docs/${page.path}`}
        />
      </div>
      <DocsBody>
        <MDX components={getMDXComponents({ a: createRelativeLink(source, page) })} />
      </DocsBody>
      {page.data.lastModified ? (
        <p className="text-sm text-fd-muted-foreground">
          {lang === "ja" ? "最終更新: " : "Last updated on "}
          <time dateTime={page.data.lastModified.toISOString()}>{formatDate(page.data.lastModified, lang)}</time>
        </p>
      ) : null}
    </DocsPage>
  );
}

export function docsParams(lang: Lang) {
  return source
    .getPages(lang)
    .map((page) => ({ slug: page.slugs }))
    .filter((params) => params.slug.length > 0);
}

export function docsMetadata(lang: Lang, slug: string[]): Metadata {
  const page = load(lang, slug);
  const path = `/${slug.join("/")}`;
  const langs = i18n.languages.filter((other): other is Lang => other === lang || source.getPage(slug, other) !== undefined);
  const fallback = lang === "ja" ? "AIエージェントのための高速サンドボックス、kumobaのドキュメントです。" : "Documentation for kumoba, fast sandboxes for AI agents.";
  const description = summarize(page.data.description ?? page.data.structuredData.contents[0]?.content, fallback);
  return {
    title: `${page.data.title} | kumoba`,
    description,
    alternates: { canonical: localePath(lang, path), ...alternates(path, langs) },
    openGraph: { title: page.data.title, description, url: localePath(lang, path), locale: lang === "ja" ? "ja_JP" : "en_US" },
    twitter: { title: page.data.title, description },
  };
}
