import type { ReactNode } from "react";
import { SiteDocsLayout } from "@/components/site/docs-layout";

export default function Layout({ children }: { children: ReactNode }) {
  return <SiteDocsLayout lang="en">{children}</SiteDocsLayout>;
}
