import type { UiLang } from "../i18n";

/** 卡片只需要文件名来决定是否显示入口；正文随 GuideViewer 加载。 */
const paths = new Set(Object.keys(import.meta.glob("../../../../docs/guide/{zh,en}/*.md")));

export const GUIDE_FOR_PROVIDER: Readonly<Record<string, string>> = {
  aliyun_bss: "aliyun-balance-setup-guide.md",
  antigravity: "antigravity-setup-guide.md",
  webdav: "webdav-setup-guide.md",
};

export function resolveGuideDoc(
  providerId: string,
  lang: UiLang,
  docs?: Readonly<Record<UiLang, Readonly<Record<string, string>>>>,
): { lang: UiLang; key: string } | null {
  const key = GUIDE_FOR_PROVIDER[providerId];
  if (!key) return null;
  const has = (language: UiLang) =>
    docs ? Boolean(docs[language][key]) : paths.has(`../../../../docs/guide/${language}/${key}`);
  if (has(lang)) return { lang, key };
  const other = lang === "zh" ? "en" : "zh";
  return has(other) ? { lang: other, key } : null;
}
