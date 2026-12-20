import { amountText, localizeWindowToken, preferMetric, remainingPercent } from "../display";
import type { UiLang } from "../i18n";
import {
  KEEP_LAST_GOOD_MS,
  type NativeMeta,
  type PrimaryMetric,
  type ProviderEntry,
  type QueryOutcome,
  type SnapshotEntry,
  type UsageData,
} from "../types";

/** 标记当前数据的实际来源；缺失、未知或混合时不按配置猜测。 */
function antigravityExtra(item: UsageData, key: string): unknown {
  return item.extra && typeof item.extra === "object" && !Array.isArray(item.extra)
    ? (item.extra as Record<string, unknown>)[key]
    : null;
}

export function antigravityQuerySource(data: UsageData[]): "cli" | "desktop" | null {
  const source = data.length ? antigravityExtra(data[0], "antigravity_source") : null;
  if (source !== "cli" && source !== "desktop") return null;
  return data.every((item) => antigravityExtra(item, "antigravity_source") === source) ? source : null;
}

/** 只显示该次结果共同携带的可执行路径，不按本机配置推测旧快照。 */
export function antigravityCliPath(data: UsageData[]): string | null {
  const path = data.length ? antigravityExtra(data[0], "antigravity_cli_path") : null;
  if (typeof path !== "string" || !path.trim()) return null;
  return data.every((item) => antigravityExtra(item, "antigravity_cli_path") === path) ? path : null;
}

/** 控制台直达 URL：条目自定义覆盖优先，回退 native 预置默认
 *  （core `provider::resolve_console_url` 的前端镜像——渲染入口共用
 *  同一语义，None/undefined 时不渲染按钮）。 */
export function resolveConsoleUrl(
  entry: Pick<ProviderEntry, "console_url">,
  nativeMeta?: NativeMeta,
): string | null {
  return entry.console_url ?? nativeMeta?.console_url ?? null;
}

/** 编辑表单「控制台地址」输入校验：空（=回退/清除覆盖）或 `http(s)://`
 *  形态（scheme 大小写不敏感，RFC 3986；裸 scheme/单斜杠畸形拒绝）；
 *  与后端 open_console_url 的 Rust 侧白名单同一口径（两侧均先 trim）。 */
export function isValidConsoleUrlInput(url: string): boolean {
  const trimmed = url.trim();
  if (trimmed === "") return true;
  const sep = trimmed.indexOf("://");
  if (sep === -1) return false;
  const scheme = trimmed.slice(0, sep).toLowerCase();
  return scheme === "http" || scheme === "https";
}

export type ProviderCardKind =
  | "normal"
  | "snapshot"
  | "stale"
  | "transient"
  | "deterministic"
  | "invalid"
  | "disabled"
  | "loading"
  | "empty";

export interface ProviderCardState {
  kind: ProviderCardKind;
  data: UsageData[];
  at: number | null;
  source: "live" | "snapshot" | "none";
  errorMessage: string | null;
  /** 查询错误的排查详情（已脱敏响应体等）；invalid 业务失效与无错态为 null。 */
  errorDetail: string | null;
}

interface Input {
  enabled: boolean;
  outcome?: QueryOutcome;
  snapshot?: SnapshotEntry;
  isFetching?: boolean;
  nowMs?: number;
}

/** Rust 的结果表可携带启动快照；数据、时间和选窗 ID 必须来自同一份采样。 */
export function cardSamples(outcome?: QueryOutcome, snapshot?: SnapshotEntry) {
  if (outcome?.from_snapshot === true) {
    return {
      outcome: undefined,
      snapshot: outcome.data && outcome.at != null
        ? { data: outcome.data, at: outcome.at, tray_window_ids: outcome.tray_window_ids }
        : snapshot,
    };
  }
  return { outcome, snapshot };
}

/** `is_valid: false` 哨兵统一映射为 `invalid`（优先于 snapshot/stale/transient）。 */
function findInvalidCardState(
  data: UsageData[] | null | undefined,
  at: number | null,
): ProviderCardState | null {
  const invalid = data?.find((item) => item.is_valid === false);
  if (!invalid) return null;
  return {
    kind: "invalid",
    data: [],
    at,
    source: "none",
    errorMessage: invalid.invalid_message ?? null,
    errorDetail: null,
  };
}

/** QueryOutcome + 启动快照 → 卡片展示状态，保持与 tray/keep-last-good 契约一致。 */
export function deriveProviderCardState({
  enabled,
  outcome,
  snapshot,
  isFetching = false,
  nowMs = Date.now(),
}: Input): ProviderCardState {
  const fallbackData = outcome?.data ?? snapshot?.data ?? [];
  const fallbackAt = outcome?.at ?? snapshot?.at ?? null;
  const source = outcome?.data != null ? "live" : snapshot ? "snapshot" : "none";

  if (!enabled) {
    return {
      kind: "disabled",
      data: fallbackData,
      at: fallbackAt,
      source,
      errorMessage: null,
      errorDetail: null,
    };
  }

  if (!outcome) {
    if (snapshot) {
      return (
        findInvalidCardState(snapshot.data, snapshot.at) ?? {
          kind: "snapshot",
          data: snapshot.data,
          at: snapshot.at,
          source: "snapshot",
          errorMessage: null,
          errorDetail: null,
        }
      );
    }
    return {
      kind: isFetching ? "loading" : "empty",
      data: [],
      at: null,
      source: "none",
      errorMessage: null,
      errorDetail: null,
    };
  }

  if (!outcome.ok && outcome.error) {
    if (outcome.error.kind === "deterministic") {
      return {
        kind: "deterministic",
        data: [],
        at: outcome.at,
        source: "none",
        errorMessage: outcome.error.message,
        errorDetail: outcome.error.detail ?? null,
      };
    }
    const invalidState = findInvalidCardState(outcome.data, outcome.at);
    if (invalidState) return invalidState;
    const keepGood =
      outcome.error.kind === "transient" &&
      outcome.data != null &&
      outcome.at != null &&
      nowMs - outcome.at <= KEEP_LAST_GOOD_MS;
    if (keepGood) {
      return {
        kind: "stale",
        data: outcome.data ?? [],
        at: outcome.at,
        source: "live",
        errorMessage: outcome.error.message,
        errorDetail: outcome.error.detail ?? null,
      };
    }
    return {
      kind: "transient",
      data: [],
      at: outcome.at,
      source: "none",
      errorMessage: outcome.error.message,
      errorDetail: outcome.error.detail ?? null,
    };
  }

  const invalidState = findInvalidCardState(outcome.data, outcome.at);
  if (invalidState) return invalidState;

  return {
    kind: "normal",
    data: outcome.data ?? [],
    at: outcome.at,
    source: "live",
    errorMessage: null,
    errorDetail: null,
  };
}

/** 查询错误是否有可复制的排查内容（invalid 业务失效不是查询错误）。 */
export function canCopyError(state: ProviderCardState): boolean {
  return state.errorMessage != null && state.kind !== "invalid";
}

/** 复制到剪贴板的报错全文：headline（kind + message）+ 空行 + 脱敏详情；
 * 无 detail 时回退纯 headline（与卡片展示文案一致的纯函数，供组件调用）。 */
export function errorCopyText(state: ProviderCardState): string {
  const kind = state.kind === "deterministic" ? "deterministic" : "transient";
  const headline = `[${kind}] ${state.errorMessage ?? ""}`;
  return state.errorDetail ? `${headline}\n\n${state.errorDetail}` : headline;
}

/** 主数值区取值（T-22 剩余口径；卡片与悬停面板共用）：百分比优先
 *  （剩余百分比），否则剩余额度。多窗口时 label 带窗口短标签。金额分支
 *  label 保留「可用余额」——其值本就是 remaining 绝对值、无方向可翻，
 *  与百分比分支的「剩余」族语义等价（双语契约见 ProviderCard.test）。
 *  主度量偏好分档经 display.preferMetric 骨架（T-24，#142）：amount 档
 *  金额优先、auto/percent 维持百分比优先推断基线；指定度量某窗口算不出
 *  时静默回退另一度量（逐窗口独立）。
 *  英文措辞族与 Rust i18n.rs 成对（PR #146 review）：百分比 label 用
 *  「Left」（remaining_percent_text 同词），不混用 Remaining。 */
export function primaryValue(
  data: UsageData | undefined,
  lang: "zh" | "en",
  windowLabel?: string,
  metric: PrimaryMetric = "auto",
) {
  if (!data) return { value: "—", unit: "", label: lang === "zh" ? "暂无数据" : "No data" };
  const zh = lang === "zh";
  const percentPart = () => {
    const percent = remainingPercent(data);
    if (percent == null) return null;
    return {
      value: `${Math.round(percent)}%`,
      unit: "",
      label: windowLabel
        ? zh
          ? `剩余 ${windowLabel}`
          : `Left ${windowLabel}`
        : zh
          ? "剩余额度"
          : "Left",
    };
  };
  const amountPart = () => {
    if (data.remaining == null || data.unit === "%") return null;
    return {
      value: amountText(data.remaining),
      unit: data.unit ?? "",
      label: windowLabel ?? (zh ? "可用余额" : "Available"),
    };
  };
  const fallback = { value: "—", unit: data.unit ?? "", label: zh ? "已获取" : "Fetched" };
  return preferMetric(metric, percentPart, amountPart) ?? fallback;
}

export interface UsagePoolItem {
  data: UsageData;
  /** 原数组索引，用于保持 thresholdStates 对齐。 */
  index: number;
  /** 池内窗口短标签（如 "5h" / "周限"）；多池模式下省去池名前缀。 */
  windowLabel?: string;
}

export interface UsagePoolGroup {
  poolId: string;
  poolName: string;
  items: UsagePoolItem[];
}

/** 统一两端分池字段空白裁剪口径（覆盖 ECMAScript WhiteSpace + Next Line `U+0085` + BOM `U+FEFF`，与 Rust tray.rs 对齐）（#12）。 */
function trimPoolField(value: string): string {
  return value.replace(/^[\s\u0085\uFEFF]+|[\s\u0085\uFEFF]+$/g, "");
}

function parseAntigravityPlanFallback(
  planName: string | undefined,
): { poolName: string; rawWindow: string } | null {
  // 严格匹配 `Antigravity（<池名> · <周期>）`，双侧均禁止嵌套全角括号或多余 `·`，与 Rust tray.rs 保持一致（#12）
  const match = planName
    ?.replace(/[\s\u0085\uFEFF]+$/g, "")
    .match(/^Antigravity（([^（）·]+)·([^（）·]+)）$/);
  if (!match) return null;
  const poolName = trimPoolField(match[1]);
  const rawWindow = trimPoolField(match[2]);
  return poolName && rawWindow ? { poolName, rawWindow } : null;
}

function parsePoolMeta(
  item: UsageData,
): { poolId: string; poolName: string; rawWindow: string } | null {
  const extra = item.extra;
  if (extra && typeof extra === "object" && !Array.isArray(extra)) {
    const rec = extra as Record<string, unknown>;
    const hasAnyPoolKey =
      "pool_id" in rec || "pool_name" in rec || "window" in rec;
    if (hasAnyPoolKey) {
      const poolId =
        typeof rec.pool_id === "string" ? trimPoolField(rec.pool_id) : "";
      const poolName =
        typeof rec.pool_name === "string" ? trimPoolField(rec.pool_name) : "";
      const rawWindow =
        typeof rec.window === "string" ? trimPoolField(rec.window) : "";
      if (poolId && poolName && rawWindow) {
        return { poolId, poolName, rawWindow };
      }
      // 存在任一分池字段但三字段不全或为空时直接拒绝，禁止用 plan_name 补齐残缺元数据（#12）
      return null;
    }
  }
  const planFallback = parseAntigravityPlanFallback(item.plan_name);
  if (planFallback) {
    return {
      poolId: planFallback.poolName.toLowerCase(),
      poolName: planFallback.poolName,
      rawWindow: planFallback.rawWindow,
    };
  }
  return null;
}

/** 单条用量是否携带完整的 Antigravity 分池与周期窗口元信息（#12）。 */
export function hasPooledWindowMeta(item: UsageData): boolean {
  return parsePoolMeta(item) !== null;
}

/** 按 Antigravity 模型池分组。调用方按预置平台确认字段语义；其余来源
 *  保持默认组，不使用脚本或模板的同名元数据。 */
export function groupUsageByPool(
  data: UsageData[],
  lang: UiLang,
  useAntigravityMetadata: boolean,
): UsagePoolGroup[] {
  const order: string[] = [];
  const groups = new Map<string, UsagePoolGroup>();
  const metas = useAntigravityMetadata ? data.map(parsePoolMeta) : [];
  const distinctPools = new Set(metas.filter((m): m is NonNullable<typeof m> => m != null).map((m) => m.poolId));
  if (distinctPools.size <= 1) {
    return [
      {
        poolId: "default",
        poolName: "",
        items: data.map((item, index) => ({ data: item, index })),
      },
    ];
  }
  data.forEach((item, index) => {
    const meta = metas[index];
    const poolId = meta?.poolId ?? "other";
    const poolName = meta?.poolName ?? (lang === "zh" ? "其他" : "Other");
    const windowLabel = meta?.rawWindow ? localizeWindowToken(meta.rawWindow, lang) : undefined;
    let group = groups.get(poolId);
    if (!group) {
      group = { poolId, poolName, items: [] };
      groups.set(poolId, group);
      order.push(poolId);
    }
    group.items.push({ data: item, index, windowLabel });
  });
  return order.map((id) => groups.get(id)!);
}

/** 与 quota_core::history::window_keys 对齐：按整次响应的原顺序消歧，不能用托盘临时 ID。 */
export function historyWindowKeys(rows: UsageData[]) {
  const used = new Set<string>();
  return rows.map((row, index) => {
    if (row.ephemeral_identity || row.is_valid === false) return null;
    const extra = row.extra as Record<string, unknown> | undefined;
    const stable = extra?.window_key_contract === "quota-core/v1" && typeof extra.window_key === "string"
      ? extra.window_key.trim() : "";
    const base = stable || row.plan_name?.trim() || "w" + index;
    let key = base;
    for (let suffix = 2; used.has(key); suffix++) key = base + "#" + suffix;
    used.add(key);
    return key;
  });
}

/** 稳定的后端窗口 ID 优先。快照临时 ID 每次采样都会变化，脚本等用未本地化的名称和重名序号。 */
export function homeWindows(items: UsagePoolItem[], ids?: string[]) {
  const counts = new Map<string, number>();
  return items.map(item => {
    const id = ids?.[item.index];
    const name = item.data.plan_name ?? "";
    const n = counts.get(name) ?? 0;
    counts.set(name, n + 1);
    const key = id && !id.startsWith("tray:snapshot:") ? "id:" + id : JSON.stringify([name, n]);
    return { ...item, key };
  });
}

export function chosenHomeWindows<T extends { key: string }>(items: T[], pins: string[]): T[] {
  const found = pins.map(key => items.find(x => x.key === key));
  const fallback = items.filter(x => !found.includes(x));
  return [0, 1].map(i => found[i] ?? fallback.shift()).filter((x): x is T => !!x);
}
