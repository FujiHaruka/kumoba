import type { Metadata } from "next";
import { DocsPageView, docsMetadata, docsParams } from "@/components/site/docs-page";

export const dynamicParams = false;

export function generateStaticParams() {
  return docsParams("ja");
}

export async function generateMetadata({ params }: PageProps<"/ja/[...slug]">): Promise<Metadata> {
  const { slug } = await params;
  return docsMetadata("ja", slug);
}

export default async function Page({ params }: PageProps<"/ja/[...slug]">) {
  const { slug } = await params;
  return <DocsPageView lang="ja" slug={slug} />;
}
