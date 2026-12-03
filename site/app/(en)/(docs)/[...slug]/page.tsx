import type { Metadata } from "next";
import { DocsPageView, docsMetadata, docsParams } from "@/components/site/docs-page";

export const dynamicParams = false;

export function generateStaticParams() {
  return docsParams("en");
}

export async function generateMetadata({ params }: PageProps<"/[...slug]">): Promise<Metadata> {
  const { slug } = await params;
  return docsMetadata("en", slug);
}

export default async function Page({ params }: PageProps<"/[...slug]">) {
  const { slug } = await params;
  return <DocsPageView lang="en" slug={slug} />;
}
