import claudeUrl from "../assets/providers/claude.svg";
import aliyunUrl from "../assets/providers/aliyun.svg";
import antigravityUrl from "../assets/providers/antigravity.svg";
import deepseekUrl from "../assets/providers/deepseek.svg";
import geminiUrl from "../assets/providers/gemini.svg";
import grokUrl from "../assets/providers/grok.svg";
import openaiUrl from "../assets/providers/openai.svg";
import kimiUrl from "../assets/providers/kimi.svg";
import minimaxUrl from "../assets/providers/minimax.svg";
import newapiUrl from "../assets/providers/newapi.svg";
import novitaUrl from "../assets/providers/novita.svg";
import opencodeUrl from "../assets/providers/opencode.svg";
import openrouterUrl from "../assets/providers/openrouter.svg";
import siliconflowUrl from "../assets/providers/siliconflow.svg";
import stepfunUrl from "../assets/providers/stepfun.svg";
import zaiUrl from "../assets/providers/zai.svg";
import zhipuUrl from "../assets/providers/zhipu.svg";

const PROVIDER_ICON_URLS: Readonly<Record<string, string>> = {
  deepseek: deepseekUrl,
  siliconflow: siliconflowUrl,
  siliconflow_global: siliconflowUrl,
  openrouter: openrouterUrl,
  opencode_go: opencodeUrl,
  kimi_cn: kimiUrl,
  kimi_global: kimiUrl,
  kimi_code_cn: kimiUrl,
  kimi_code_global: kimiUrl,
  zhipu: zhipuUrl,
  zhipu_api: zhipuUrl,
  zai: zaiUrl,
  zai_api: zaiUrl,
  stepfun: stepfunUrl,
  novita: novitaUrl,
  minimax: minimaxUrl,
  minimax_global: minimaxUrl,
  aliyun_bss: aliyunUrl,
  claude: claudeUrl,
  codex: openaiUrl,
  gemini: geminiUrl,
  antigravity: antigravityUrl,
  grok: grokUrl,
};

/// 浅色品牌图（如 StepFun 官方纯白图形）：图标容器需切换深底变体
/// （index.css 的 is-light-logo）才能在固定浅底方案下可见。
const LIGHT_LOGO_IDS: ReadonlySet<string> = new Set(["stepfun"]);

/** 品牌 slug → 资产 URL：自定义头像挑选面板的可选项来源。
 *
 * 与 `PROVIDER_ICON_URLS` 同源（一个文件一个 slug，多 id 共用同图），
 * 因此这里去重后列出**文件级**品牌，而不是 22 个 native id——用户挑图时
 * 看到 4 个 Kimi 变体是噪音。新增品牌图只需加 import + 此处一行。 */
const BRAND_ICON_URLS: Readonly<Record<string, string>> = {
  aliyun: aliyunUrl,
  antigravity: antigravityUrl,
  claude: claudeUrl,
  deepseek: deepseekUrl,
  gemini: geminiUrl,
  grok: grokUrl,
  kimi: kimiUrl,
  minimax: minimaxUrl,
  newapi: newapiUrl,
  novita: novitaUrl,
  opencode: opencodeUrl,
  openai: openaiUrl,
  openrouter: openrouterUrl,
  siliconflow: siliconflowUrl,
  stepfun: stepfunUrl,
  zai: zaiUrl,
  zhipu: zhipuUrl,
};

/** 可选内置品牌的 slug 列表（按资产表键序，即字母序）。 */
export const BRAND_SLUGS: readonly string[] = Object.keys(BRAND_ICON_URLS);

/** 按品牌 slug 取资产 URL；未知 slug 返回 null（调用方回退平台默认）。 */
export function brandIconUrl(slug: string): string | null {
  return BRAND_ICON_URLS[slug] ?? null;
}

/** 返回预置 Provider 的官方品牌图；未知 native 由调用方回退为首字母。 */
export function providerIconUrl(nativeId: string): string | null {
  return PROVIDER_ICON_URLS[nativeId] ?? null;
}

/** 该 native 的品牌图是否为浅色图形（容器需深底，见 is-light-logo 变体）。 */
export function isLightLogo(nativeId: string): boolean {
  return LIGHT_LOGO_IDS.has(nativeId);
}

/** 模板/脚本条目按名称启发匹配品牌图：匹配不到返回 null 走首字母
 *  回退。NewAPI 系中转是模板预设的主要覆盖场景，条目名通常含
 *  "newapi"（深色图形，固定浅底容器即可见）。 */
export function templateProviderIconUrl(entryName: string): string | null {
  return entryName.trim().toLowerCase().includes("newapi") ? newapiUrl : null;
}

/** 无品牌图时的首字母回退（卡片与悬停列表共用）。 */
export function providerInitials(name: string): string {
  const capitals = name.match(/[A-Z]/g);
  if (capitals && capitals.length >= 2) return capitals.slice(0, 2).join("");

  const words = name.trim().split(/\s+/).filter(Boolean);
  if (words.length >= 2) return words.slice(0, 2).map((word) => word[0] ?? "").join("").toUpperCase();
  return name.slice(0, 2).toUpperCase();
}
