import type { Metadata } from "next";
import Link from "next/link";
import { Code } from "@/components/home/code";
import { InlineCode } from "@/components/home/inline-code";
import { SceneFigure } from "@/components/home/scene";
import { SceneMotion } from "@/components/home/scene-motion";
import { homeCopy, installCommand, macosInstall, quickstart, sdkSample } from "@/lib/home-copy";
import { i18n, type Lang, localePath } from "@/lib/i18n";
import { alternates } from "@/lib/metadata";
import { release, repoUrl } from "@/lib/repo";

const projectLinks = [
  { label: "Install", items: [{ text: "install.sh", url: `${repoUrl}/blob/main/scripts/install.sh`, code: true }, { text: "Releases", url: `${repoUrl}/releases` }] },
  { label: "TypeScript", items: [{ text: "npm install kumoba", url: "https://www.npmjs.com/package/kumoba", code: true }] },
  {
    label: "Rust",
    items: [
      { text: "cargo install kumobad", url: "https://crates.io/crates/kumobad", code: true },
      { text: "cargo add kumoba", url: "https://crates.io/crates/kumoba", code: true },
      { text: "docs.rs", url: "https://docs.rs/kumoba" },
    ],
  },
  { label: "Project", items: [{ text: "GitHub", url: repoUrl }, { text: "Changelog", url: "/changelog" }, { text: "Security", url: "/security" }] },
];

export function homeMetadata(lang: Lang): Metadata {
  const copy = homeCopy[lang];
  return {
    title: { absolute: copy.title },
    description: copy.description,
    alternates: { canonical: localePath(lang, "/"), ...alternates("/", i18n.languages) },
    openGraph: { title: copy.title, description: copy.description, url: localePath(lang, "/"), locale: lang === "ja" ? "ja_JP" : "en_US" },
    twitter: { title: copy.title, description: copy.description },
  };
}

export function HomePage({ lang }: { lang: Lang }) {
  const copy = homeCopy[lang];
  return (
    <main className="k-home mx-auto w-full max-w-(--fd-layout-width) px-4 sm:px-8 lg:px-12">
      <section className="k-hero relative grid gap-8 pt-10 pb-14 lg:grid-cols-[minmax(0,1fr)_minmax(0,1.1fr)] lg:items-center lg:gap-12 lg:pt-20 lg:pb-24">
        <div className="min-w-0">
          <Link
            href="/changelog"
            className="inline-flex min-h-8 items-center gap-2 rounded-full border bg-fd-background px-3 font-mono text-[13px] text-fd-muted-foreground transition-colors hover:border-fd-primary hover:text-fd-foreground"
          >
            <span aria-hidden="true" className="size-1.5 rounded-full bg-fd-primary shadow-[0_0_0_3px_color-mix(in_oklab,var(--color-fd-primary)_20%,transparent)]" />
            {release} · {copy.badge}
          </Link>
          <h1 className="k-title mt-5 text-[clamp(2.4rem,1.5rem+4vw,4.25rem)] leading-[1.04] font-bold tracking-[-0.04em] text-balance">{copy.heading}</h1>
          <p className="mt-5 max-w-xl text-lg leading-relaxed text-pretty text-fd-muted-foreground">{copy.tagline}</p>
          <div className="mt-7 max-w-xl">
            <Code code={installCommand} lang="sh" />
          </div>
          <div className="mt-6 flex flex-wrap gap-3">
            <Link href={copy.primary.url} className="k-button inline-flex min-h-11 items-center rounded-xl bg-fd-primary px-5 text-[15px] font-semibold text-fd-primary-foreground">
              {copy.primary.text}
            </Link>
            <Link href={copy.secondary.url} className="k-button inline-flex min-h-11 items-center rounded-xl border bg-fd-background px-5 text-[15px] font-semibold">
              {copy.secondary.text}
            </Link>
            <a href={repoUrl} className="k-button inline-flex min-h-11 items-center rounded-xl border bg-fd-background px-5 text-[15px] font-semibold">
              GitHub
            </a>
          </div>
        </div>
        <SceneFigure name="lattice" label={copy.heroAlt} className="k-hero-figure" pad={40} />
      </section>

      <section aria-labelledby="demo" className="border-t py-10 lg:py-14">
        <h2 id="demo" className="text-2xl font-bold tracking-tight lg:text-3xl">{copy.demoTitle}</h2>
        <p className="mt-3 max-w-2xl text-[17px] leading-relaxed text-pretty text-fd-muted-foreground">{copy.demoBody}</p>
        <video
          className="mt-6 aspect-[16/10] w-full max-w-4xl rounded-xl border bg-fd-muted"
          src="/demo.mp4"
          aria-label={copy.demoLabel}
          autoPlay
          muted
          loop
          playsInline
          preload="metadata"
        />
      </section>

      {copy.sections.map((section, index) => (
        <section
          key={section.scene}
          aria-labelledby={`feature-${section.scene}`}
          className="grid items-center gap-6 border-t py-10 md:grid-cols-2 md:gap-12 lg:py-12"
        >
          <div className={`min-w-0 ${index % 2 === 1 ? "md:order-2" : ""}`}>
            <h2 id={`feature-${section.scene}`} className="text-2xl font-bold tracking-tight lg:text-3xl">
              {section.title}
            </h2>
            <p className="mt-3 max-w-md text-[17px] leading-relaxed text-pretty text-fd-muted-foreground">{section.body}</p>
          </div>
          <div className={`min-w-0 ${index % 2 === 1 ? "md:order-1" : ""}`}>
            <SceneFigure name={section.scene} label={section.alt} labels={copy.sceneLabels} />
          </div>
        </section>
      ))}

      <section aria-labelledby="code" className="grid gap-6 border-t py-14 lg:grid-cols-[minmax(0,0.8fr)_minmax(0,1.2fr)] lg:items-start lg:gap-14 lg:py-20">
        <div className="min-w-0">
          <h2 id="code" className="mb-4 text-2xl font-bold tracking-tight lg:text-3xl">{copy.codeTitle}</h2>
          <p className="leading-relaxed text-fd-muted-foreground">
            <InlineCode text={copy.codeBody} />
          </p>
          <p className="mt-4 flex flex-wrap gap-x-4 gap-y-1">
            {copy.codeLinks.map((link) => (
              <Link key={link.url} href={link.url} className="font-medium text-fd-primary underline underline-offset-4">
                {link.text}
              </Link>
            ))}
          </p>
        </div>
        <div className="min-w-0">
          <Code code={sdkSample} lang="ts" title="sandbox.ts" />
        </div>
      </section>

      <section aria-labelledby="quickstart" className="border-t py-14 lg:py-20">
        <h2 id="quickstart" className="mb-6 text-2xl font-bold tracking-tight lg:text-3xl">{copy.quickstartTitle}</h2>
        <div className="max-w-3xl">
          <Code code={quickstart} lang="sh" title="Terminal" />
          <p className="mt-5 leading-relaxed text-fd-muted-foreground">
            {copy.macos} <code className="rounded-md border bg-fd-muted px-1.5 py-0.5 font-mono text-[0.875em] break-words text-fd-foreground">{macosInstall}</code>
          </p>
          <p className="mt-2 leading-relaxed text-fd-muted-foreground">
            {copy.guide.before}
            <Link href={copy.guide.url} className="font-medium text-fd-primary underline underline-offset-4">
              {copy.guide.link}
            </Link>
            {copy.guide.after}
          </p>
          <dl className="mt-8 divide-y rounded-xl border text-[15px]">
            {projectLinks.map((row) => (
              <div key={row.label} className="grid grid-cols-[7rem_1fr] gap-3 px-4 py-3">
                <dt className="font-medium">{row.label}</dt>
                <dd className="flex flex-wrap gap-x-3 gap-y-1">
                  {row.items.map((item) => (
                    <a key={item.url} href={item.url} className={item.code ? "font-mono text-[13px] text-fd-primary underline underline-offset-4" : "text-fd-primary underline underline-offset-4"}>
                      {item.text}
                    </a>
                  ))}
                </dd>
              </div>
            ))}
          </dl>
        </div>
      </section>

      <footer className="border-t py-10 text-center text-sm text-fd-muted-foreground">
        <p>{copy.footer}</p>
        <p className="mt-1">kumoba contributors</p>
      </footer>
      <SceneMotion />
    </main>
  );
}
