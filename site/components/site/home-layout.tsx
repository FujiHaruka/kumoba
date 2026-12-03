import type { ReactNode } from "react";
import { HomeLayout } from "fumadocs-ui/layouts/home";
import type { Lang } from "@/lib/i18n";
import { baseOptions } from "@/lib/layout.shared";

export function SiteHomeLayout({ lang, children }: { lang: Lang; children: ReactNode }) {
  return <HomeLayout {...baseOptions(lang)}>{children}</HomeLayout>;
}
