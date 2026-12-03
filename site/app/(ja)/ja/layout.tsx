import type { ReactNode } from "react";
import { RootLayout, rootMetadata, rootViewport } from "@/components/site/root-layout";
import "@/app/global.css";

export const metadata = rootMetadata;
export const viewport = rootViewport;

export default function Layout({ children }: { children: ReactNode }) {
  return <RootLayout lang="ja">{children}</RootLayout>;
}
