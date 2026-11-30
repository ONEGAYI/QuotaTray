// 展示工具：相对时间与用量文案（纯函数，双语参数化）。
// 语义与 Rust 侧 tray.rs / i18n.rs 纯函数成对——分档边界、剩余/已用措辞
// 两端保持一致，修改任一侧须同步另一侧。
import type { UiLang } from "./i18n/zh";
import type { PrimaryMetric, ProviderEntry, UsageData } from "./types";

/** 条目类型标签（平台副标题）：native 用平台名，模板/脚本各归各
 *  （与 CLI render.rs kind_label 成对，script 不得落入模板文案）。 */
export function kindLabel(
  kind: ProviderEntry["kind"],
  nativeName: string | undefined,
  lang: UiLang,
): string {
  switch (kind.type) {
    case "native":
      return nativeName ?? kind.provider;
    case "template":
      return lang === "zh" ? "模板" : "template";
    case "script":
      return lang === "zh" ? "脚本" : "script";
  }
}

/** 相对时间："刚刚 / N 秒前 / …"（分档与 tray.rs relative_time 一致）。
 *  nowMs 可选注入时钟（契约测试可控，缺省取当前时间）。 */
export function relativeTime(
  atMs: number | null | undefined,
  lang: UiLang,
  nowMs: number = Date.now(),
): string {
  if (!atMs) return "—";
  const secs = Math.floor((nowMs - atMs) / 1000);
  const zh = lang === "zh";
  if (secs < 10) return zh ? "刚刚" : "just now";
  if (secs < 60) return zh ? `${secs} 秒前` : `${secs}s ago`;
  if (secs < 3600) {
    const n = Math.floor(secs / 60);
    return zh ? `${n} 分钟前` : `${n}m ago`;
  }
  if (secs < 86_400) {
    const n = Math.floor(secs / 3600);
    return zh ? `${n} 小时前` : `${n}h ago`;
  }
  const n = Math.floor(secs / 86_400);
  return zh ? `${n} 天前` : `${n}d ago`;
}

/** 最后成功时刻的精确本地时间（Tooltip 使用）。 */
export function exactTime(atMs: number, lang: UiLang): string {
  return new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  }).format(new Date(atMs));
}

/** 已用百分比（0-100）：unit="%" 优先直读 used（缺 used 有 remaining 时按 100−remaining），
 *  否则 used/total 换算；数据不足返回 null。 */
export function usedPercent(d: UsageData): number | null {
  if (d.unit === "%") {
    if (d.used != null && Number.isFinite(d.used)) return d.used;
    if (d.remaining != null && Number.isFinite(d.remaining)) return 100 - d.remaining;
    return null;
  }
  if (
    d.used != null &&
    d.total != null &&
    d.total > 0 &&
    Number.isFinite(d.used) &&
    Number.isFinite(d.total)
  ) {
    return (d.used / d.total) * 100;
  }
  return null;
}

/** 剩余百分比（0-100，展示口径）：100−已用百分比（unit="%" 且仅填 remaining 时直读 remaining）；
 *  数据不足返回 null。与 core model.rs 的 remaining_percent 互为镜像——两口径之和恒为 100，
 *  消费方不得各自局部反向换算。 */
export function remainingPercent(d: UsageData): number | null {
  if (d.unit === "%") {
    if (d.used != null && Number.isFinite(d.used)) return 100 - d.used;
    if (d.remaining != null && Number.isFinite(d.remaining)) return d.remaining;
    return null;
  }
  const used = usedPercent(d);
  return used == null ? null : 100 - used;
}

/** 余额文案："62.97 CNY" / "62.97"。 */
export function amountText(v: number): string {
  return v.toFixed(2);
}

/** 主度量偏好分档骨架（spec #137 T-24，PR #146 review 抽取）：amount 档
 *  金额件优先、auto/percent 百分比件优先；指定度量算不出（件返回 null）时
 *  静默回退另一件。四个消费面（dataSummary、ProviderCard/HoverPanel 的
 *  primaryValue、hoverPanelView 的 hoverRingView）共用本骨架，不得再各自
 *  手写分档。与 Rust 侧 ring.rs 的 prefer_metric 镜像成对（tray.rs 消费
 *  同一 Rust 骨架）——两端分档与回退次序保持一致。 */
export function preferMetric<T>(
  metric: PrimaryMetric,
  percentPart: () => T | null,
  amountPart: () => T | null,
): T | null {
  if (metric === "amount") return amountPart() ?? percentPart();
  return percentPart() ?? amountPart();
}

/** 单窗口数据的主文案（与 tray.rs 行体措辞成对：剩余/剩余/已获取——
 *  T-22 起百分比行体为 remaining_percent_text 的「剩余 N%」，金额为
 *  remaining_text 的「剩余 X 币」，两分支统一剩余口径）。
 *  主度量偏好分档经 preferMetric 骨架（T-24，#142）——多窗口条目每
 *  窗口独立调用本函数，回退天然逐窗口。 */
export function dataSummary(
  d: UsageData,
  lang: UiLang,
  metric: PrimaryMetric = "auto",
): string {
  const zh = lang === "zh";
  const percentLine = () => {
    const pct = remainingPercent(d);
    if (pct == null) return null;
    const p = `${Math.round(pct)}%`;
    return zh ? `剩余 ${p}` : `Left ${p}`;
  };
  const amountLine = () => {
    if (d.remaining == null || d.unit === "%") return null;
    const amount = amountText(d.remaining) + (d.unit ? ` ${d.unit}` : "");
    return zh ? `剩余 ${amount}` : `Left ${amount}`;
  };
  const fallback = zh ? "已获取" : "Fetched";
  return preferMetric(metric, percentLine, amountLine) ?? fallback;
}

/** 额度重置倒计时（语言中性缩写，与 CLI fmt_reset_countdown 成对）：
 *  "21m" / "3h21m" / "4d17h"；缺省或已到期返回 null（无展示意义）。
 *  跨入天级后丢弃分钟粒度（周/月窗口小时精度已足够）。 */
export function resetCountdown(resetAtMs: number | null | undefined, nowMs: number = Date.now()): string | null {
  if (resetAtMs == null) return null;
  const totalMin = Math.floor((resetAtMs - nowMs) / 60_000);
  if (totalMin <= 0) return null;
  if (totalMin < 60) return `${totalMin}m`;
  const hours = Math.floor(totalMin / 60);
  if (hours < 24) {
    return totalMin % 60 === 0 ? `${hours}h` : `${hours}h${totalMin % 60}m`;
  }
  const days = Math.floor(hours / 24);
  return hours % 24 === 0 ? `${days}d` : `${days}d${hours % 24}h`;
}

/** 定位线时间差（"2天3小时15分" / "2d 3h 15m"）：分钟向下取整且至少
 *  1 分钟（毫秒级差异对测量无意义）；天/时为 0 的段省略，分钟恒显。
 *  与 resetCountdown 的缩写风格不同——定位线差值是主读数，用完整词。 */
export function markerSpanText(diffMs: number, lang: UiLang): string {
  const totalMin = Math.max(1, Math.floor(diffMs / 60_000));
  const days = Math.floor(totalMin / 1_440);
  const hours = Math.floor((totalMin % 1_440) / 60);
  const minutes = totalMin % 60;
  if (lang === "zh") {
    return `${days > 0 ? `${days}天` : ""}${hours > 0 ? `${hours}小时` : ""}${minutes}分`;
  }
  return [days > 0 ? `${days}d` : "", hours > 0 ? `${hours}h` : "", `${minutes}m`]
    .filter(Boolean)
    .join(" ");
}

/** 定位线平均消耗速率（"15%/h" / "3.5 CNY/h"）：最多 2 位小数并去尾零；
 *  正值表示区间消耗（已按曲线值方向——剩余量下降 / 已用量上升——换算为
 *  消耗方向，见 usageChartView 的 consumptionDelta），负值表示区间内
 *  回升（额度重置/充值），舍入到 0 的微弱回升不显示负号。 */
export function markerRateText(
  ratePerHour: number,
  metric: "absolute" | "percent",
  unit: string,
): string {
  const rounded = parseFloat(ratePerHour.toFixed(2));
  // -0 显式归零，对齐 usageChartView formatCoordinate 先例
  const value = Object.is(rounded, -0) ? "0" : String(rounded);
  const suffix = metric === "percent" ? "%" : unit ? ` ${unit}` : "";
  return `${value}${suffix}/h`;
}

/** 定位线区间净消耗（"30%" / "11.25 CNY"，issue #135）：最多 2 位小数
 *  去尾零，负值表示净恢复，舍入到 0 的微弱净值显示 0（不得出现 "-0"）。
 *  单位沿用聚焦曲线；与 markerRateText 同格式风格、无 /h 后缀。 */
export function markerNetText(
  value: number,
  metric: "absolute" | "percent",
  unit: string,
): string {
  const rounded = parseFloat(value.toFixed(2));
  const normalized = Object.is(rounded, -0) || rounded === 0 ? "0" : String(rounded);
  const suffix = metric === "percent" ? "%" : unit ? ` ${unit}` : "";
  return `${normalized}${suffix}`;
}

/** 未观测净变化（"+18%" / "-29.75 CNY"）：断档上的带符号净值，非零值
 *  恒带显式符号（正负都有方向含义），零值无符号（舍入到 0 同样归零）。 */
export function markerUnobservedText(
  value: number,
  metric: "absolute" | "percent",
  unit: string,
): string {
  const rounded = parseFloat(value.toFixed(2));
  const sign = rounded > 0 ? "+" : rounded < 0 ? "" : "";
  const suffix = metric === "percent" ? "%" : unit ? ` ${unit}` : "";
  return `${sign}${rounded}${suffix}`;
}

/** 单个窗口 token（week / month）双语本地化，供单窗口与多池拼接后缀复用。 */
export function localizeWindowToken(token: string, lang: UiLang): string {
  const zh = lang === "zh";
  const low = token.toLowerCase();
  if (low === "week" || low === "weekly") return zh ? "周限" : "weekly";
  if (low === "month" || low === "monthly") return zh ? "月限" : "monthly";
  return token;
}

/** 多窗口短标签：取 plan_name 全角括号内的窗口标注
 *  （"GLM Coding Plan（5h）" → "5h"；week/month 映射双语"周限"/"月限"；
 *   "Antigravity（Gemini · week）" → "Gemini · 周限"）。
 *  无括号用全名（template 窗口名），无名回退"窗口 N"。 */
export function windowShortLabel(
  planName: string | undefined,
  index: number,
  lang: UiLang,
): string {
  const zh = lang === "zh";
  // 先匹配最外层全角括号（容许内层含半角括号如 "Gemini (Argon)"），再回退最外层半角括号
  const paren =
    planName?.match(/（([^（）]+)）\s*$/)?.[1] ??
    planName?.match(/\(([^()]+)\)\s*$/)?.[1];
  const raw = paren ?? planName;
  if (!raw) return zh ? `窗口 ${index + 1}` : `window ${index + 1}`;
  const dotIdx = raw.lastIndexOf("·");
  if (dotIdx !== -1) {
    const prefix = raw.slice(0, dotIdx).trim();
    const suffix = raw.slice(dotIdx + 1).trim();
    if (prefix && suffix) return `${prefix} · ${localizeWindowToken(suffix, lang)}`;
  }
  return localizeWindowToken(raw, lang);
}

/** Rust `str::trim` 按 Unicode White_Space 裁剪，不是 JS `trim` 的字符集合。 */
export function trimWindowKey(value: string | null | undefined): string {
  return value?.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "") ?? "";
}

/** 单窗口键推导（与 core `history::window_key` 严格成对）：
 *  优先使用声明 quota-core/v1 的稳定键，否则用非空计划名或原始序号。 */
export function windowKey(data: UsageData, ordinal: number): string {
  const { extra } = data;
  if (extra && typeof extra === "object" && !Array.isArray(extra)) {
    const fields = extra as Record<string, unknown>;
    if (fields.window_key_contract === "quota-core/v1" && typeof fields.window_key === "string") {
      const stable = trimWindowKey(fields.window_key);
      if (stable) return stable;
    }
  }
  const name = trimWindowKey(data.plan_name);
  return name ? name : `w${ordinal}`;
}

/** 窗口键批推导（与 core `history::window_keys` 严格成对）：
 *  - `ordinal` 按完整数组（含失效项）计序；
 *  - 失效与临时匿名窗口用 null 占位，不参与重名消歧；
 *  - 重名的持久键按出现顺序追加 `#2`、`#3` 消歧。 */
export function windowKeys(data: UsageData[]): (string | null)[] {
  const seen = new Set<string>();
  return data.map((item, ordinal) => {
    if (item.is_valid === false || item.ephemeral_identity === true) return null;
    let key = windowKey(item, ordinal);
    if (seen.has(key)) {
      let suffix = 2;
      while (seen.has(`${key}#${suffix}`)) {
        suffix += 1;
      }
      key = `${key}#${suffix}`;
    }
    seen.add(key);
    return key;
  });
}

/** 主度量偏好回退检测（spec #137 T-23，纯函数）：条目偏好与各窗口数据
 *  形态比对，返回需回退的窗口名清单——percent 偏好下无百分比原材料
 *  （remainingPercent 算不出）的窗口回退金额；amount 偏好下无剩余金额
 *  （remaining 缺失）的窗口回退百分比；auto 按数据推断、无回退概念，
 *  恒返回空清单。回退方向由偏好唯一决定（percent→金额 / amount→百分比），
 *  调用方（试查回退 toast 等）直接按偏好取文案，不重复判定。
 *  回退目标可算性校验（PR #146 review 修复）：回退目标也算不出的窗口
 *  （两度量皆缺）不列入——它属于数据不足而非回退，展示层走已获取兜底，
 *  清单不得预告"将按回退度量显示"。
 *  窗口名取 plan_name 全名（toast 要可识别的窗口名，不做括号短化），
 *  无名窗口回退序数（与 windowShortLabel 的无名分支同措辞）。 */
export function metricFallbackWindows(
  preference: PrimaryMetric,
  windows: UsageData[],
  lang: UiLang,
): string[] {
  if (preference !== "percent" && preference !== "amount") return [];
  const zh = lang === "zh";
  const names: string[] = [];
  windows.forEach((d, index) => {
    const missingPreferred =
      preference === "percent"
        ? remainingPercent(d) == null
        : d.remaining == null || d.unit === "%";
    if (!missingPreferred) return;
    const fallbackComputable =
      preference === "percent"
        ? d.remaining != null && d.unit !== "%"
        : remainingPercent(d) != null;
    if (!fallbackComputable) return;
    names.push(d.plan_name ?? (zh ? `窗口 ${index + 1}` : `window ${index + 1}`));
  });
  return names;
}
