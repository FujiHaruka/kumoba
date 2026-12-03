import type { Metadata } from "next";
import { i18n, type Lang, localePath } from "./i18n";

export function alternates(path: string, langs: readonly Lang[]): Metadata["alternates"] {
  const languages: Record<string, string> = {};
  for (const lang of langs) languages[lang] = localePath(lang, path);
  if (langs.includes(i18n.defaultLanguage)) languages["x-default"] = localePath(i18n.defaultLanguage, path);
  return langs.length > 1 ? { languages } : undefined;
}

export function summarize(text: string | undefined, fallback: string): string {
  const clean = (text ?? "").replace(/\s+/g, " ").trim();
  if (!clean) return fallback;
  if (clean.length <= 160) return clean;
  const cut = clean.slice(0, 157);
  return `${cut.slice(0, cut.lastIndexOf(" ") > 100 ? cut.lastIndexOf(" ") : 157)}...`;
}
