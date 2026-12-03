import type { Metadata, Viewport } from "next";
import type { ReactNode } from "react";
import { RootProvider } from "fumadocs-ui/provider/next";
import { i18nProvider } from "fumadocs-ui/i18n";
import type { Lang } from "@/lib/i18n";
import { translations } from "@/lib/layout.shared";
import { siteUrl } from "@/lib/repo";

export const rootMetadata: Metadata = {
  metadataBase: new URL(siteUrl),
  icons: { icon: { url: "/favicon.svg", type: "image/svg+xml" } },
  openGraph: {
    type: "website",
    siteName: "kumoba",
    images: [{ url: "/og.png", width: 1200, height: 630, alt: "kumoba: fast sandboxes for AI agents" }],
  },
  twitter: { card: "summary_large_image", images: ["/og.png"] },
};

export const rootViewport: Viewport = {
  themeColor: [
    { media: "(prefers-color-scheme: light)", color: "#f5f5f5" },
    { media: "(prefers-color-scheme: dark)", color: "#0b0f12" },
  ],
};

export function RootLayout({ lang, children }: { lang: Lang; children: ReactNode }) {
  return (
    <html lang={lang} suppressHydrationWarning>
      <body className="flex min-h-screen flex-col">
        <RootProvider i18n={i18nProvider(translations, lang)} search={{ options: { api: "/api/search" } }}>
          {children}
        </RootProvider>
      </body>
    </html>
  );
}
