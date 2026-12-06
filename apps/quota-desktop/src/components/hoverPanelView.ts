import { preferMetric, remainingPercent, resetCountdown, trimWindowKey, windowShortLabel } from "../display";
import {
  KEEP_LAST_GOOD_MS,
  type PrimaryMetric,
  type ProviderEntry,
  type QueryOutcome,
  type Settings,
  type SnapshotEntry,
  type UsageData,
} from "../types";
import { cardSamples, deriveProviderCardState, primaryValue, type ProviderCardKind } from "./providerCardView";

export interface HoverRingView {
  fillPercent: number;
  center: string;
}

/** 压缩布局阈值：窗口逻辑高度低于此值视为压缩视口——后端在垂直空间
 * 不足时把窗口缩到压缩高度（hover_panel.rs 的 PANEL_HEIGHT_COMPACT），
 * 前端据此裁掉峰谷/单窗口用量/页脚，多窗口选单仍可滚动到达。 */
export const COMPACT_VIEWPORT_THRESHOLD = 400;

export function isCompactViewport(innerHeight: number): boolean {
  return Number.isFinite(innerHeight) && innerHeight < COMPACT_VIEWPORT_THRESHOLD;
}

type HoverBootQuery<T = unknown> = { data: T | undefined; isPending: boolean; isError: boolean };

/** 快照只为首屏补值；已有可显示的实时结果时不为慢快照遮住它。 */
export function shouldShowHoverSkeleton(
  providers: HoverBootQuery<ProviderEntry[]>, settings: HoverBootQuery, snapshots: HoverBootQuery, hasLiveData = false,
): boolean {
  const pending = (query: HoverBootQuery) => query.isPending && query.data === undefined;
  if (providers.isError || settings.isError) return false;
  if (pending(providers)) return true;
  if (providers.data && !providers.data.some((p) => p.enabled)) return false;
  return pending(settings) || (!hasLiveData && pending(snapshots));
}

export function resolveHoverProvider(
  providers: ProviderEntry[],
  trayIconEntryId: string | null,
): ProviderEntry | null {
  const selected = trayIconEntryId
    ? providers.find((provider) => provider.id === trayIconEntryId && provider.enabled)
    : undefined;
  return selected ?? providers.find((provider) => provider.enabled) ?? null;
}

/** 悬停面板圆环视图（与托盘 ring.rs 圆环语义成对）。
 *  主度量偏好分档经 display.preferMetric 骨架（T-24，#142；PR #146
 *  review 抽取）：amount 档余额环优先（走每圈单位分层机制）、
 *  auto/percent 百分比环优先；指定度量算不出时静默回退另一度量。 */
export function hoverRingView(
  data: UsageData | undefined,
  unitsPerCircle: number,
  metric: PrimaryMetric = "auto",
): HoverRingView | null {
  if (!data || data.is_valid === false) return null;

  // T-22 收敛：百分比剩余换算统一走 display.remainingPercent（与 core
  // remaining_percent 镜像），不再局部做 100−used 反向换算；clamp 保留
  // 圆环视觉防护（越界数据不出界）。
  const percentView = (): HoverRingView | null => {
    const percent = remainingPercent(data);
    if (percent == null || !Number.isFinite(percent)) return null;
    const remaining = Math.max(0, Math.min(100, percent));
    return { fillPercent: remaining, center: `${Math.round(remaining)}%` };
  };

  const balanceView = (): HoverRingView | null => {
    if (data.remaining == null || !Number.isFinite(data.remaining) || data.unit === "%") return null;
    const remaining = Math.max(0, data.remaining);
    const perRing = Number.isFinite(unitsPerCircle) && unitsPerCircle > 0 ? unitsPerCircle : 100;
    const full = Math.floor(remaining / perRing);
    const fraction = (remaining % perRing) / perRing;
    const layerCount = full + (fraction > 0 ? 1 : 0);
    const fillPercent = layerCount > 4 ? 100 : fraction > 0 ? fraction * 100 : remaining > 0 ? 100 : 0;
    return { fillPercent, center: compactAmount(remaining) };
  };

  return preferMetric(metric, percentView, balanceView);
}

function compactAmount(value: number): string {
  const rounded = Math.round(value);
  if (rounded < 10_000) return String(rounded);
  if (rounded < 1_000_000) {
    const thousands = value / 1_000;
    return thousands >= 10 ? `${Math.round(thousands)}k` : `${Math.floor(thousands * 10) / 10}k`;
  }
  if (rounded < 1_000_000_000) {
    const millions = value / 1_000_000;
    return millions >= 10 ? `${Math.round(millions)}M` : `${Math.floor(millions * 10) / 10}M`;
  }
  const billions = value / 1_000_000_000;
  return billions >= 10 ? `${Math.round(billions)}B` : `${Math.floor(billions * 10) / 10}B`;
}

/** 悬停面板内容模式（规格 #151）：`multi` 全部账户列表 + 详情抽屉，
 *  `single` 单账户视图（升级前的行为）。未知值回退 multi，与后端
 *  settings.sanitize 同向。 */
export type HoverPanelMode = "multi" | "single";

export function hoverPanelMode(mode: string | null | undefined): HoverPanelMode {
  return mode === "single" ? "single" : "multi";
}

/** 保留有效窗口的原序数作展示标签；选窗用同一份采样自带的 ID。 */
export interface ValidWindowItem {
  item: UsageData;
  index: number;
  name: string;
  windowId: string | null;
  renderKey: string;
}

/** 保留主窗口卡片的状态与错误口径，但托盘按单窗口有效性展示。
 *  保留原数组和失效项序号；旧值只在托盘的保鲜窗口内参与显示。 */
export function deriveHoverCardState(
  input: Parameters<typeof deriveProviderCardState>[0],
) {
  const { outcome, snapshot } = cardSamples(input.outcome, input.snapshot);
  const { nowMs = Date.now() } = input;
  let view = deriveProviderCardState({ ...input, outcome, snapshot });
  if (view.kind === "invalid") {
    if (!outcome && snapshot) {
      view = { ...view, data: snapshot.data, source: "snapshot" };
    } else if (outcome?.data && (outcome.ok || (
      outcome.error?.kind === "transient"
      && outcome.at != null && nowMs - outcome.at <= KEEP_LAST_GOOD_MS
    ))) {
      view = { ...view, data: outcome.data, source: "live" };
    }
  }
  const trayWindowIds = view.source === "live" ? outcome?.tray_window_ids
    : view.source === "snapshot" ? snapshot?.tray_window_ids
    : undefined;
  return { ...view, trayWindowIds };
}

export function resolveValidWindows(raw: UsageData[], ids?: readonly string[]): ValidWindowItem[] {
  const out: ValidWindowItem[] = [];
  for (let index = 0; index < raw.length; index += 1) {
    const item = raw[index];
    if (item.is_valid === false) continue;
    const windowId = ids?.[index] ?? null;
    out.push({
      item, index, name: trimWindowKey(item.plan_name), windowId,
      renderKey: windowId == null ? `row:${index}` : `id:${windowId}`,
    });
  }
  return out;
}

/** 有显式选择时只按 ID 匹配；未选才自动取首个可展示窗口，与 Rust 圆环成对。 */
export function resolveTrayWindow(
  windows: ValidWindowItem[],
  trayWindow: string | null | undefined,
  unitsPerCircle: number,
  metric: PrimaryMetric = "auto",
): ValidWindowItem | null {
  if (windows.length === 0) return null;
  const target = trimWindowKey(trayWindow);
  if (target) {
    const hit = windows.find((w) => w.windowId === target);
    return hit && hoverRingView(hit.item, unitsPerCircle, metric) != null ? hit : null;
  }
  return windows.find((w) => hoverRingView(w.item, unitsPerCircle, metric) != null) ?? null;
}

/** 列表行的单个额度窗口指标（label 已含「剩余」族措辞）。 */
export interface HoverRowMetric {
  key: string;
  label: string;
  value: string;
  unit: string;
  reset: string | null;
  /** 剩余百分比 ≤ 低余额阈值时为真（警示色）。 */
  alert: boolean;
  /** 该窗口是否为本条目当前用于托盘圆环 / Hero 的默认显示窗口。 */
  isTrayWindow: boolean;
}

/** 多条目列表的一行：账户身份 + 全部窗口指标 + 显示目标标记。 */
export interface HoverRow {
  id: string;
  entry: ProviderEntry;
  kind: ProviderCardKind;
  windows: ValidWindowItem[];
  selectedWindow: ValidWindowItem | null;
  at: number | null;
  errorMessage: string | null;
  metrics: HoverRowMetric[];
  /** 该行是否为托盘圆环的显示目标（tray_icon_entry_id 或回退项）。 */
  isTarget: boolean;
  /** 目标环弧长：与托盘圆环同一派生规则；无数据为 null。 */
  ringFill: number | null;
}

export interface HoverRowsInput {
  providers: ProviderEntry[];
  querying?: ReadonlySet<string>;
  states: Record<string, QueryOutcome> | undefined;
  snapshots: Record<string, SnapshotEntry> | undefined;
  settings: Settings | undefined;
  lang: "zh" | "en";
  nowMs?: number;
}

/** 多条目列表行派生（纯函数）：仅启用条目、保持存储顺序；每个窗口一行
 *  指标；显示目标按 resolveHoverProvider 的同一语义判定。
 *  状态派生与主页卡片同源（deriveProviderCardState），未查询过的条目
 *  回退到启动快照。 */
export function hoverRows({
  providers,
  querying,
  states,
  snapshots,
  settings,
  lang,
  nowMs,
}: HoverRowsInput): HoverRow[] {
  const target = resolveHoverProvider(providers, settings?.tray_icon_entry_id ?? null);
  const unitsPerCircle = settings?.ring_units_per_circle ?? 100;
  const threshold = settings?.low_balance_remaining_percent ?? 20;

  return providers
    .filter((provider) => provider.enabled)
    .map((entry) => {
      const view = deriveHoverCardState({
        enabled: true,
        isFetching: querying?.has(entry.id),
        outcome: states?.[entry.id],
        snapshot: snapshots?.[entry.id],
        nowMs,
      });
      const validWindows = resolveValidWindows(view.data, view.trayWindowIds);
      const selectedWindow = resolveTrayWindow(
        validWindows,
        entry.tray_window,
        unitsPerCircle,
        entry.primary_metric,
      );
      const ring = selectedWindow
        ? hoverRingView(selectedWindow.item, unitsPerCircle, entry.primary_metric)
        : null;
      const ringFill = ring?.fillPercent ?? null;
      const metrics: HoverRowMetric[] = validWindows.map((w) => {
        const windowLabel =
          validWindows.length > 1
            ? windowShortLabel(w.name, w.index, lang)
            : undefined;
        const value = primaryValue(w.item, lang, windowLabel, entry.primary_metric);
        const percent = remainingPercent(w.item);
        return {
          key: w.renderKey,
          label: value.label,
          value: value.value,
          unit: value.unit,
          reset: resetCountdown(w.item.reset_at, nowMs),
          alert: (percent ?? Number.POSITIVE_INFINITY) <= threshold,
          isTrayWindow: selectedWindow === w,
        };
      });
      return {
        id: entry.id,
        entry,
        kind: view.kind,
        windows: validWindows,
        selectedWindow,
        at: view.at,
        errorMessage: view.errorMessage,
        metrics,
        isTarget: target?.id === entry.id,
        ringFill,
      };
    });
}

/** on/off 环的悬停提示文案键（按目标状态区分）。 */
export function hoverTargetHintKey(isTarget: boolean): "hover.targetOn" | "hover.targetOff" {
  return isTarget ? "hover.targetOn" : "hover.targetOff";
}

/** 窗口选择器迷你圆环的悬停提示文案键（区分当前激活 / 账户预设 / 未选中）。 */
export function hoverWindowHintKey(
  selected: boolean,
  isTarget: boolean,
): "hover.windowActive" | "hover.windowDefault" | "hover.windowSelect" {
  if (!selected) return "hover.windowSelect";
  return isTarget ? "hover.windowActive" : "hover.windowDefault";
}

/** 全量刷新失败汇总。
 *  `message` 是列表横幅的聚合文案；`byId` 保存逐账户原文，抽屉按 id 取用——
 *  不能靠解析聚合字符串恢复身份：甲乙同时失败时，聚合文本里两行都在，
 *  单看 `ids.includes(rowId)` 会把别家账户的错误一起塞进当前详情。
 *  `global` 是无归属的整批失败（IPC 异常），对所有账户可见。 */
export interface HoverBatchFailure {
  message: string;
  byId: Record<string, string>;
  global: string | null;
}

/** 批次失败中属于该行的文案；不属于该行时为 null——别家账户的错误不该
 *  出现在当前账户的详情里。全局失败（无归属）对所有行都算相关。 */
export function batchFailureForRow(
  failure: HoverBatchFailure | null | undefined,
  rowId: string,
): string | null {
  if (!failure) return null;
  return failure.global ?? failure.byId[rowId] ?? null;
}

/** 单账户 hero 标签档位（升级前语义）：percent →「剩余[ 窗口]」、
 *  amount →「可用余额」、算不出 →「暂无数据」。与 primaryValue 的取值
 *  分档同一 preferMetric 规则，仅用于保持 single 模式文案逐字一致。 */
export function hoverPrimaryLabelKind(
  data: UsageData | undefined,
  metric: PrimaryMetric = "auto",
): "percent" | "amount" | "empty" {
  if (!data) return "empty";
  const kind = preferMetric<"percent" | "amount">(
    metric,
    () => (remainingPercent(data) == null ? null : "percent"),
    () => (data.remaining == null || data.unit === "%" ? null : "amount"),
  );
  return kind ?? "empty";
}

/** 串行刷新一批条目：单条失败不中断后续（平台限流下仍尽量刷新全部），
 *  返回成功与失败清单供调用方汇总报错。
 *  `run` 可能以 QueryOutcome 的 `ok=false` 表达平台失败（命令本身成功），
 *  由调用方通过 `failure` 判定为失败并给出消息。 */
export async function refreshSequentially<T>(
  ids: string[],
  run: (id: string) => Promise<T>,
  failure?: (result: T) => string | null,
): Promise<{ ok: string[]; failed: { id: string; error: string }[] }> {
  const ok: string[] = [];
  const failed: { id: string; error: string }[] = [];
  for (const id of ids) {
    try {
      const result = await run(id);
      const failureMessage = failure?.(result) ?? null;
      // 非 null 即失败：空消息也代表失败，不能被当成成功
      if (failureMessage != null) failed.push({ id, error: failureMessage });
      else ok.push(id);
    } catch (error) {
      failed.push({
        id,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  }
  return { ok, failed };
}
