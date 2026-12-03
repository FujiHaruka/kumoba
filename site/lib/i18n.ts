import { defineI18n } from "fumadocs-core/i18n";

export const i18n = defineI18n({
  defaultLanguage: "en",
  languages: ["en", "ja"],
  hideLocale: "default-locale",
  parser: "dot",
  fallbackLanguage: null,
});

export type Lang = (typeof i18n.languages)[number];

export function isLang(value: string): value is Lang {
  return (i18n.languages as readonly string[]).includes(value);
}

export function localePath(lang: Lang, path: string): string {
  if (lang === i18n.defaultLanguage) return path;
  return path === "/" ? `/${lang}` : `/${lang}${path}`;
}
