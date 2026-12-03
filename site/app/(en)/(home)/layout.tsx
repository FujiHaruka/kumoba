import type { ReactNode } from "react";
import { SiteHomeLayout } from "@/components/site/home-layout";

export default function Layout({ children }: { children: ReactNode }) {
  return <SiteHomeLayout lang="en">{children}</SiteHomeLayout>;
}
