import { Focus, LocateFixed, Maximize2, MousePointer2, Plus, RotateCcw, Trash2, X } from "lucide-react";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type WheelEvent } from "react";
import { api } from "../api";
import { markerNetText, markerRateText, markerSpanText, markerUnobservedText } from "../display";
import { useLang } from "../i18n";
import { useHistories, useProviderStates, useSettings } from "../queries";
import type { ProviderEntry, QueryOutcome, Settings, UsageComparisonSeries } from "../types";
import { UsageComparisonDialog, type UsageComparisonCandidate } from "./UsageComparisonDialog";
import { detailComparisonIds, initialUsageComparisons, partitionCompatibleUsageScopes, removeUsageComparison, resolveUsageComparisonMetrics, shouldShowFocusedGap, usageComparisonId, usageTooltipDock } from "./usageComparisonView";
import { Button, DialogShell, SegmentedControl, Tooltip } from "./ui";
import { addUsageMarker, advanceUsageViewDomain, buildHistorySeries, buildLineGeometry, isolatedUsageSamples, moveUsageMarker, nearestUsageSample, niceAbsoluteScale, pressUsageMarkerToggle, shouldZoomUsageChart, snapUsageMarkerTimestamp, splitUsageSeries, usageMarkerBurnRate, usageMarkerNet, usageMarkerNetBreakdown, usageMarkerPeakBurn, USAGE_MARKER_LIMIT, USAGE_RANGES, usageSmoothingRadius, type HistorySeries, type UsageDomain, type UsageNetBreakdown, type UsageRange, type UsageSample } from "./usageChartView";
import { createLegendHoverController, focusPlatformInfo, legendTriggerVisible, buildLegendItems, pressLegendRemove, toggleSeriesFocus, type LegendHoverController, type LegendItem } from "./usageLegendView";

interface UsageScope extends HistorySeries {
  id: string;
  providerId: string;
  providerName: string;
  name: string;
  colorSlot: number;
  bucketMs: number;
}

interface CursorState { timestamp: number; x: number; dock: "top" | "bottom"; }
interface MarkerDragState { pointerId: number; timestamp: number; list: number[]; dirty: boolean; }
interface Props { providers: ProviderEntry[]; providersLoading: boolean; providersError?: unknown; mobile?: boolean; }

const HISTORY_FETCH_SPAN_MS = Math.max(...Object.values(USAGE_RANGES).map((item) => item.spanMs));
const SERIES_COLORS = ["var(--qt-series-1)", "var(--qt-series-2)", "var(--qt-series-3)", "var(--qt-series-4)"];

export interface SnapshotWindowLabelEntry {
  poolName: string | null;
  window: string | null;
  planName: string | null;
}

function localizeWindowToken(raw: string, lang: "zh" | "en"): string {
  const label = raw.trim().toLowerCase();
  if (label === "week" || label === "weekly") return lang === "zh" ? "周限" : "Weekly";
  if (label === "month" || label === "monthly") return lang === "zh" ? "月限" : "Monthly";
  if (label === "daily" || label === "day") return lang === "zh" ? "日限" : "Daily";
  return raw.trim();
}

/** 历史窗口键 → 图例显示名。窗口键是冻结的 `plan_name` 文本（见 core
 *  `history::window_key`），本地化只发生在展示层；新平台引入新窗口标注
 *  时须在此与 `display.windowShortLabel` 同步补映射，否则图例会中英混杂。 */
export function scopeName(windowKey: string, index: number, lang: "zh" | "en"): string {
  const bracketed = windowKey.match(/（([^）]+)）|\(([^)]+)\)/)?.slice(1).find(Boolean);
  if (bracketed) {
    const dotIdx = bracketed.lastIndexOf("·");
    if (dotIdx !== -1) {
      const prefix = bracketed.slice(0, dotIdx).trim();
      const suffix = bracketed.slice(dotIdx + 1).trim();
      return `${prefix} · ${localizeWindowToken(suffix, lang)}`;
    }
    return localizeWindowToken(bracketed, lang);
  }
  // 持久化稳态历史键 `Antigravity::<pool_id>::<win>`（#10/#9）：实时状态缺失时按互斥命名空间回退语义展示名
  const agStable = windowKey.match(/^Antigravity::(.+?)::([^:]+)$/);
  if (agStable) {
    const rawPoolId = agStable[1].trim();
    const poolLabel =
      rawPoolId === "gemini" || rawPoolId === "exp-gemini" || rawPoolId === "inferred-gemini"
        ? "Gemini"
        : rawPoolId === "claude" || rawPoolId === "exp-claude" || rawPoolId === "inferred-claude"
          ? "Claude / GPT"
          : rawPoolId === "gemini-argon" ||
              rawPoolId === "exp-gemini-argon" ||
              rawPoolId === "inferred-gemini-argon"
            ? "Gemini (Argon)"
            : rawPoolId.startsWith("inferred-stem-")
              ? rawPoolId.slice("inferred-stem-".length)
              : rawPoolId.startsWith("exp-")
                ? rawPoolId.slice(4)
                : rawPoolId;
    return `${poolLabel} · ${localizeWindowToken(agStable[2], lang)}`;
  }
  if (/^w\d+(?:#\d+)?$/.test(windowKey)) return lang === "zh" ? `窗口 ${index + 1}` : `Window ${index + 1}`;
  return windowKey;
}

/** 从单一权威查询状态（`providerStates`，启动已灌入快照且每次提交串行更新）提取结构化池名/周期，不以墙钟时间戳竞胜（#12/L2/L3）。 */
export function buildSnapshotWindowLabelMap(
  providerStates: Record<string, QueryOutcome> | undefined,
): Map<string, SnapshotWindowLabelEntry> {
  const map = new Map<string, SnapshotWindowLabelEntry>();
  if (!providerStates) return map;
  for (const [providerId, outcome] of Object.entries(providerStates)) {
    for (const row of outcome?.data ?? []) {
      if (row.ephemeral_identity === true) continue;
      const extra = row.extra;
      if (!extra || typeof extra !== "object" || Array.isArray(extra)) continue;
      const rec = extra as Record<string, unknown>;
      if (rec.window_key_contract !== "quota-core/v1") continue;
      const winKeyRaw = rec.window_key;
      if (typeof winKeyRaw !== "string" || !winKeyRaw.trim()) continue;
      const poolName =
        typeof rec.pool_name === "string" && rec.pool_name.trim() ? rec.pool_name.trim() : null;
      const winToken =
        typeof rec.window === "string" && rec.window.trim() ? rec.window.trim() : null;
      const planName =
        typeof row.plan_name === "string" && row.plan_name.trim() ? row.plan_name.trim() : null;
      if (!(poolName && winToken) && !planName) continue;

      const fullKey = `${providerId}\0${winKeyRaw.trim()}`;
      if (!map.has(fullKey)) {
        map.set(fullKey, { poolName, window: winToken, planName });
      }
    }
  }
  return map;
}

export function resolveHistoryWindowName(
  providerId: string,
  windowKey: string,
  index: number,
  lang: "zh" | "en",
  snapshotWindowLabels: Map<string, SnapshotWindowLabelEntry>,
): string {
  const mapped = snapshotWindowLabels.get(`${providerId}\0${windowKey}`);
  if (mapped?.poolName && mapped.window) {
    return `${mapped.poolName} · ${localizeWindowToken(mapped.window, lang)}`;
  }
  return scopeName(mapped?.planName ?? windowKey, index, lang);
}

/** 两个不同的池键可能回退成同一图例。按原窗口键区分显示名，
 *  同一窗口的不同度量共用名称；组合身份和色槽不变。 */
function disambiguateAntigravityWindows(candidates: UsageComparisonCandidate[]): UsageComparisonCandidate[] {
  const grouped = new Map<string, Set<string>>();
  for (const { windowKey, windowName } of candidates) {
    const keys = grouped.get(windowName) ?? new Set<string>();
    keys.add(windowKey);
    grouped.set(windowName, keys);
  }
  const used = new Set(grouped.keys());
  const overrides = new Map<string, string>();
  for (const [name, keys] of grouped) {
    if (keys.size < 2) continue;
    let number = 1;
    for (const key of [...keys].sort()) {
      let label: string;
      do { label = `${name} (${number++})`; } while (used.has(label));
      used.add(label);
      overrides.set(key, label);
    }
  }
  if (overrides.size === 0) return candidates;
  return candidates.map((item) => ({
    ...item, windowName: overrides.get(item.windowKey) ?? item.windowName,
  }));
}

function formatNumber(value: number, metric: HistorySeries["metric"]): string {
  return metric === "percent" ? `${Math.round(value)}%` : value.toLocaleString(undefined, { maximumFractionDigits: 1 });
}

function formatAxisNumber(value: number): string {
  if (Math.abs(value) >= 1_000) return `${Math.round(value / 1_000)}k`;
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

function nearestSample(scope: UsageScope, timestamp: number): UsageSample | null {
  return nearestUsageSample(scope.samples, timestamp, scope.bucketMs);
}

function clampDomain(min: number, max: number, totalMin: number, totalMax: number): UsageDomain {
  const span = max - min;
  if (min < totalMin) return [totalMin, totalMin + span];
  if (max > totalMax) return [totalMax - span, totalMax];
  return [min, max];
}

export function UsageStatsPage({ providers, providersLoading, providersError, mobile = false }: Props) {
  const { lang, t } = useLang();
  const qc = useQueryClient();
  const settings = useSettings();
  const providerStates = useProviderStates();
  const snapshotWindowLabels = useMemo(
    () => buildSnapshotWindowLabelMap(providerStates.data),
    [providerStates.data],
  );
  const providerIds = useMemo(() => providers.map((provider) => provider.id), [providers]);
  const histories = useHistories(providerIds, HISTORY_FETCH_SPAN_MS);
  const [rangeNow, setRangeNow] = useState(() => Date.now());
  const [range, setRange] = useState<UsageRange>("7d");
  const [viewDomain, setViewDomain] = useState<UsageDomain>(() => [rangeNow - USAGE_RANGES["7d"].spanMs, rangeNow]);
  const [cursor, setCursor] = useState<CursorState | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [addDialogOpen, setAddDialogOpen] = useState(false);
  const [legendOpen, setLegendOpen] = useState(false);
  const [armedRemoveId, setArmedRemoveId] = useState<string | null>(null);
  const [legendError, setLegendError] = useState<string | null>(null);
  const [removePending, setRemovePending] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  // 触屏双指窗口期：拖动以起始快照为基线落盘，期间必须封住其余定位线写入口
  // （垃圾桶清空/按钮清空/第二指放置），否则松手落盘会把刚清空的线整字段写回
  const [markerDragActive, setMarkerDragActive] = useState(false);
  const [markerMode, setMarkerMode] = useState(false);
  const [markersOverride, setMarkersOverride] = useState<number[] | null>(null);
  // 净消耗分解展开态：桌面悬停/键盘聚焦（宽限收起）、Android 点击 disclosure 共用
  const [netDetailOpen, setNetDetailOpen] = useState(false);
  const netDetailId = useId();
  const svgRef = useRef<SVGSVGElement>(null);
  const previousTotalRef = useRef<UsageDomain>(viewDomain);
  const autoInitRef = useRef(false);
  const dragRef = useRef<{ pointerId: number; startX: number; domain: UsageDomain } | null>(null);
  const markerDragRef = useRef<MarkerDragState | null>(null);
  const rangeConfig = USAGE_RANGES[range];
  const totalDomain = useMemo<UsageDomain>(() => [rangeNow - rangeConfig.spanMs, rangeNow], [rangeNow, rangeConfig.spanMs]);
  const chart = mobile ? { width: 360, height: 300, left: 42, right: 326, top: 28, bottom: 258 } : { width: 840, height: 410, left: 74, right: 766, top: 42, bottom: 338 };
  const plotWidth = chart.right - chart.left;
  const plotHeight = chart.bottom - chart.top;

  useEffect(() => { const timer = window.setInterval(() => setRangeNow(Date.now()), 60_000); return () => window.clearInterval(timer); }, []);
  useEffect(() => {
    const newest = histories.flatMap((query) => query.data ?? []).reduce((max, point) => Math.max(max, point.sampled_at), 0);
    if (newest > rangeNow) setRangeNow(newest);
  }, [histories, rangeNow]);
  useEffect(() => {
    const previous = previousTotalRef.current;
    if (previous[0] !== totalDomain[0] || previous[1] !== totalDomain[1]) {
      setViewDomain((view) => advanceUsageViewDomain(view, previous, totalDomain));
      previousTotalRef.current = totalDomain;
    }
  }, [totalDomain]);

  const candidates = useMemo<UsageComparisonCandidate[]>(() => providers.flatMap((provider, providerIndex) => {
    const points = histories[providerIndex]?.data ?? [];
    const providerCandidates = buildHistorySeries(points, USAGE_RANGES["7d"].bucketMs).map((series, index) => ({
      id: usageComparisonId(provider.id, series.windowKey, series.metric), providerId: provider.id, providerName: provider.name,
      windowKey: series.windowKey, windowName: resolveHistoryWindowName(provider.id, series.windowKey, index, lang, snapshotWindowLabels), metric: series.metric, unit: series.unit,
    }));
    return provider.kind.type === "native" && provider.kind.provider === "antigravity"
      ? disambiguateAntigravityWindows(providerCandidates)
      : providerCandidates;
  }), [histories, lang, providers, snapshotWindowLabels]);

  const storedSelection = settings.data?.usage_comparison_series;
  const effectiveSelection = useMemo<UsageComparisonSeries[]>(() => {
    // 存量无 metric 的组合按现有派生回填度量（percent 优先），用于本轮
    // 匹配与展示（增删组合保存时随选区显式化落盘，惰性迁移）；窗口无
    // 候选（失效条目）保持缺省
    return initialUsageComparisons(
      storedSelection == null ? null : resolveUsageComparisonMetrics(storedSelection, candidates),
      candidates,
    );
  }, [candidates, storedSelection]);
  const saveSelection = useCallback(async (next: UsageComparisonSeries[]) => {
    await api.patchSettings({ usage_comparison_series: next });
    qc.setQueryData<Settings | undefined>(["settings"], (current) => current ? { ...current, usage_comparison_series: next } : current);
  }, [qc]);
  const markers = markersOverride ?? settings.data?.usage_marker_lines ?? [];
  const saveMarkers = useCallback(async (next: number[]) => {
    setMarkersOverride(next);
    try {
      await api.patchSettings({ usage_marker_lines: next });
      qc.setQueryData<Settings | undefined>(["settings"], (current) => current ? { ...current, usage_marker_lines: next } : current);
    } catch {
      // 写盘失败回退到已存值（磁盘未变、settings 缓存未动）；仅当期间没有
      // 新的本地修改才回退，避免晚到的失败抹掉后续已生效的放置
      setMarkersOverride((current) => current === next ? null : current);
    }
  }, [qc]);
  // 收起聚焦浮层并复位 armed 删除态与陈旧错误：桌面经悬停宽限到期/失焦/Esc 触发（触发钮
  // 的键盘 Enter/Space 也走 toggle 收起），移动端经再次点击药丸或模态遮罩/返回键
  const legendHoverRef = useRef<LegendHoverController | null>(null);
  const closeLegend = useCallback(() => { legendHoverRef.current?.cancelClose(); setLegendOpen(false); setArmedRemoveId(null); setLegendError(null); }, []);
  // 打开浮层统一入口：显式打开意图应作废挂起的宽限收起——否则鼠标移出后的
  // 240ms 内经键盘 Tab/Enter 展开的浮层会被旧倒计时误关
  const openLegend = useCallback(() => { legendHoverRef.current?.cancelClose(); setLegendOpen(true); }, []);
  // 悬停收起宽限：移出触发区不立即收起，给鼠标穿越触发钮与浮层之间空隙留时间；
  // 宽限内回到区域（含浮层本体）即取消。控制器随 effect 创建/销毁成对——
  // StrictMode 开发模式会演练"挂载→卸载→重挂"，渲染期建一次的实例会被演练
  // 卸载的 cleanup 永久 dispose 且不再重建，宽限收起从此失效（浮层关不上）
  useEffect(() => {
    const controller = createLegendHoverController(closeLegend);
    legendHoverRef.current = controller;
    return () => { controller.dispose(); legendHoverRef.current = null; };
  }, [closeLegend]);
  // 净消耗分解浮层（桌面）：悬停宽限收起复用聚焦浮层同款控制器——鼠标穿越
  // 净消耗文本与上方分解卡片之间的空隙时先挂起 240ms，回到任一侧即取消；
  // Android 不绑定悬停（分解走点击 disclosure），控制器实例无害空转
  const netDetailHoverRef = useRef<LegendHoverController | null>(null);
  const closeNetDetail = useCallback(() => { netDetailHoverRef.current?.cancelClose(); setNetDetailOpen(false); }, []);
  const openNetDetail = useCallback(() => { netDetailHoverRef.current?.cancelClose(); setNetDetailOpen(true); }, []);
  useEffect(() => {
    const controller = createLegendHoverController(closeNetDetail);
    netDetailHoverRef.current = controller;
    return () => { controller.dispose(); netDetailHoverRef.current = null; };
  }, [closeNetDetail]);
  // 单一 Esc 监听按层级收起：先收净消耗分解，再收读数 popover，最后退定位线模式，
  // 避免一次按键双退出
  useEffect(() => {
    if (!markerMode && !legendOpen && !netDetailOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (netDetailOpen) closeNetDetail();
      else if (legendOpen) closeLegend();
      else setMarkerMode(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [closeLegend, closeNetDetail, legendOpen, markerMode, netDetailOpen]);
  useEffect(() => {
    if (settings.data?.usage_comparison_series !== null) {
      autoInitRef.current = false;
      return;
    }
    if (candidates.length === 0 || autoInitRef.current) return;
    autoInitRef.current = true;
    void saveSelection([{ provider_id: candidates[0].providerId, window_key: candidates[0].windowKey, metric: candidates[0].metric, color_slot: 0 }]).catch(() => { autoInitRef.current = false; });
  }, [candidates, saveSelection, settings.data?.usage_comparison_series]);

  const scopePartition = useMemo(() => {
    const builtScopes = effectiveSelection.flatMap((selection) => {
      const providerIndex = providers.findIndex((provider) => provider.id === selection.provider_id);
      if (providerIndex < 0) return [];
      const provider = providers[providerIndex];
      const points = (histories[providerIndex]?.data ?? []).filter((point) => point.sampled_at >= totalDomain[0] && point.sampled_at <= totalDomain[1]);
      const built = buildHistorySeries(points, rangeConfig.bucketMs);
      // 度量维度参与匹配（issue #143 双产）：同窗口的金额与百分比是两条
      // 独立曲线，selection 各自锚定自己度量的那条
      const seriesIndex = built.findIndex((item) => item.windowKey === selection.window_key && item.metric === selection.metric);
      if (seriesIndex < 0) return [];
      const series = built[seriesIndex];
      const stableName = candidates.find((candidate) => candidate.id === usageComparisonId(provider.id, series.windowKey, series.metric))?.windowName;
      return [{ ...series, id: usageComparisonId(provider.id, series.windowKey, series.metric), providerId: provider.id, providerName: provider.name, name: stableName ?? resolveHistoryWindowName(provider.id, series.windowKey, seriesIndex, lang, snapshotWindowLabels), colorSlot: selection.color_slot, bucketMs: rangeConfig.bucketMs }];
    });
    return partitionCompatibleUsageScopes(builtScopes);
  }, [candidates, effectiveSelection, histories, lang, providers, rangeConfig.bucketMs, snapshotWindowLabels, totalDomain]);
  const scopes: UsageScope[] = scopePartition.visible;
  useEffect(() => { if (focusedId && !scopes.some((scope) => scope.id === focusedId)) setFocusedId(null); }, [focusedId, scopes]);
  const legendItems = useMemo(() => buildLegendItems(
    effectiveSelection,
    new Set(scopes.map((scope) => scope.id)),
    new Map(candidates.map((candidate) => [candidate.id, `${candidate.providerName} · ${candidate.windowName}`])),
  ), [candidates, effectiveSelection, scopes]);
  // 删光组合后自动收起：桌面药丸随 0 组合整体消失，移动端模态窗同样不应空开
  useEffect(() => {
    if (legendOpen && legendItems.length === 0) closeLegend();
  }, [closeLegend, legendItems.length, legendOpen]);
  // 卡头药丸内嵌平台的显示取数：聚焦名 + 最新值，未聚焦展示「无聚焦组合」
  const focusPlatform = useMemo(() => focusPlatformInfo(focusedId, legendItems, scopes), [focusedId, legendItems, scopes]);
  // 行尾删除两段确认：首击进入 armed（图标变垃圾桶），再击才落盘；保存在途时禁用删除钮，
  // 防止连删用陈旧闭包数据把刚删的组合写回
  const removeScope = (item: LegendItem) => {
    const outcome = pressLegendRemove(armedRemoveId, item.id);
    if (outcome.kind === "armed") { setArmedRemoveId(outcome.id); return; }
    setArmedRemoveId(null);
    setLegendError(null);
    setRemovePending(true);
    void saveSelection(removeUsageComparison(effectiveSelection, item.providerId, item.windowKey, item.metric)).catch((err) => { setLegendError(t("usage.saveFailed", { msg: String(err) })); }).finally(() => setRemovePending(false));
  };

  const absoluteScale = niceAbsoluteScale(scopes.filter((scope) => scope.metric === "absolute").flatMap((scope) => scope.samples.map((sample) => sample.value)));
  const percentPresent = scopes.some((scope) => scope.metric === "percent");
  const absolutePresent = scopes.some((scope) => scope.metric === "absolute");
  const xOf = (timestamp: number) => chart.left + ((timestamp - viewDomain[0]) / (viewDomain[1] - viewDomain[0])) * plotWidth;
  const yOf = (scope: UsageScope, value: number) => chart.bottom - (value / (scope.metric === "percent" ? 100 : absoluteScale.max)) * plotHeight;
  const xTickCount = mobile ? 3 : 7;
  const xTicks = Array.from({ length: xTickCount }, (_, index) => viewDomain[0] + ((viewDomain[1] - viewDomain[0]) * index) / (xTickCount - 1));
  const yTicks = [0, 25, 50, 75, 100];
  const detailIds = detailComparisonIds(scopes.map((scope) => scope.id), focusedId);
  const detailScopes = scopes.filter((scope) => detailIds.includes(scope.id));
  const smoothingRadius = usageSmoothingRadius(rangeConfig.bucketMs);
  const splitScopes = useMemo(() => scopes.map((scope) => ({
    scope,
    split: splitUsageSeries(scope.samples, scope.bucketMs),
  })), [scopes]);
  const focusedHasLongGap = splitScopes.some(({ scope, split }) => (
    shouldShowFocusedGap(focusedId, scope.id) && split.gaps.length > 0
  ));
  const dateFormatter = new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  const axisFormatter = new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", { month: "numeric", day: "numeric", hour: "2-digit" });

  const svgPoint = (clientX: number, clientY: number) => { const bounds = svgRef.current?.getBoundingClientRect(); return bounds ? { x: ((clientX - bounds.left) / bounds.width) * chart.width, y: ((clientY - bounds.top) / bounds.height) * chart.height } : { x: 0, y: 0 }; };
  const timestampAt = (x: number) => viewDomain[0] + ((x - chart.left) / plotWidth) * (viewDomain[1] - viewDomain[0]);
  const markerSamples = useMemo(() => scopes.flatMap((scope) => scope.samples), [scopes]);
  // 吸附候选限定当前视图内：吸附到视图外样本的定位线会被渲染层过滤而不显示
  const inViewMarkerSamples = () => markerSamples.filter((sample) => sample.timestamp >= viewDomain[0] && sample.timestamp <= viewDomain[1]);
  const placeMarker = (point: { x: number; y: number }) => {
    if (markerDragRef.current) return;
    const snapped = snapUsageMarkerTimestamp(timestampAt(point.x), inViewMarkerSamples(), rangeConfig.bucketMs);
    const next = addUsageMarker(markers, snapped);
    if (next === markers) return;
    setCursor(null);
    void saveMarkers(next);
    if (next.length >= USAGE_MARKER_LIMIT) setMarkerMode(false);
  };
  // 卡头按钮三态语义（裁决在 pressUsageMarkerToggle 纯函数）：清空需落盘，进入/退出放置只动本地状态
  const pressMarkerToggle = () => {
    const outcome = pressUsageMarkerToggle(markerMode, markers);
    if (outcome.cleared) void saveMarkers(outcome.markers);
    setMarkerMode(outcome.mode);
  };
  const dragMarker = (point: { x: number }) => {
    const drag = markerDragRef.current;
    if (!drag) return;
    const clampedX = Math.min(chart.right, Math.max(chart.left, point.x));
    const snapped = snapUsageMarkerTimestamp(timestampAt(clampedX), inViewMarkerSamples(), rangeConfig.bucketMs);
    const next = moveUsageMarker(drag.list, drag.timestamp, snapped);
    markerDragRef.current = next === drag.list ? drag : { pointerId: drag.pointerId, timestamp: snapped, list: next, dirty: true };
    if (next !== drag.list) { setMarkersOverride(next); setCursor(null); }
  };
  const startMarkerDrag = (event: ReactPointerEvent<SVGGElement>, timestamp: number) => {
    event.stopPropagation();
    markerDragRef.current = { pointerId: event.pointerId, timestamp, list: markers, dirty: false };
    setMarkerDragActive(true);
    svgRef.current?.setPointerCapture(event.pointerId);
  };
  const updateCursor = (point: { x: number; y: number }) => {
    if (point.x < chart.left || point.x > chart.right || point.y < chart.top || point.y > chart.bottom) return;
    setCursor({ timestamp: timestampAt(point.x), x: point.x, dock: usageTooltipDock(point.y, chart.height) });
  };
  const onPointerDown = (event: ReactPointerEvent<SVGSVGElement>) => {
    const point = svgPoint(event.clientX, event.clientY);
    const inside = point.x >= chart.left && point.x <= chart.right && point.y >= chart.top && point.y <= chart.bottom;
    if (markerMode) {
      if (inside) placeMarker(point);
      else if (mobile) setCursor(null);
    } else if (mobile) {
      if (inside) updateCursor(point);
      else setCursor(null);
    } else { dragRef.current = { pointerId: event.pointerId, startX: point.x, domain: viewDomain }; setIsDragging(true); }
    event.currentTarget.setPointerCapture(event.pointerId);
  };
  const onPointerMove = (event: ReactPointerEvent<SVGSVGElement>) => {
    const point = svgPoint(event.clientX, event.clientY); const drag = dragRef.current;
    if (markerDragRef.current?.pointerId === event.pointerId) { dragMarker(point); return; }
    if (!mobile && drag?.pointerId === event.pointerId) { const span = drag.domain[1] - drag.domain[0]; const shift = -((point.x - drag.startX) / plotWidth) * span; setViewDomain(clampDomain(drag.domain[0] + shift, drag.domain[1] + shift, totalDomain[0], totalDomain[1])); setCursor(null); }
    else if (!mobile || event.buttons > 0) updateCursor(point);
  };
  const endPointer = (event: ReactPointerEvent<SVGSVGElement>) => {
    // 仅本指针收尾 marker 拖动：触屏第二指的 up/cancel 不得打断进行中的拖动
    const markerDrag = markerDragRef.current;
    if (markerDrag?.pointerId === event.pointerId) {
      markerDragRef.current = null;
      setMarkerDragActive(false);
      if (markerDrag.dirty) void saveMarkers(markerDrag.list);
    }
    dragRef.current = null;
    setIsDragging(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  };
  const onWheel = (event: WheelEvent<HTMLDivElement>) => {
    if (mobile || scopes.length === 0) return; const point = svgPoint(event.clientX, event.clientY); const inside = point.x >= chart.left && point.x <= chart.right && point.y >= chart.top && point.y <= chart.bottom;
    if (!shouldZoomUsageChart(event, inside)) return; event.preventDefault(); const totalSpan = totalDomain[1] - totalDomain[0]; const currentSpan = viewDomain[1] - viewDomain[0]; const minSpan = Math.max(rangeConfig.bucketMs * 4, totalSpan * .08); const nextSpan = Math.min(totalSpan, Math.max(minSpan, currentSpan * (event.deltaY > 0 ? 1.18 : .84))); const ratio = (point.x - chart.left) / plotWidth; const anchor = viewDomain[0] + currentSpan * ratio; const nextMin = anchor - nextSpan * ratio; setViewDomain(clampDomain(nextMin, nextMin + nextSpan, totalDomain[0], totalDomain[1])); setCursor(null);
  };
  const resetView = () => { setViewDomain(totalDomain); setCursor(null); };
  const selectRange = (next: UsageRange) => { setRange(next); setViewDomain([rangeNow - USAGE_RANGES[next].spanMs, rangeNow]); setCursor(null); };
  const pageState = providersLoading || settings.isLoading ? { kind: "loading", message: t("usage.loadingProviders") } : providersError ? { kind: "error", message: t("usage.providersError", { msg: String(providersError) }) } : settings.isError ? { kind: "error", message: t("usage.settingsError", { msg: String(settings.error) }) } : providers.length === 0 ? { kind: "empty", message: t("usage.noProviders") } : effectiveSelection.length === 0 ? { kind: "empty", message: t("usage.emptySelection") } : scopes.length === 0 && histories.some((query) => query.isLoading) ? { kind: "loading", message: t("usage.loadingHistory") } : scopes.length === 0 ? { kind: "empty", message: t("usage.emptyHistory") } : null;
  const partialErrors = histories.filter((query) => query.isError).length;
  const cursorRows = cursor ? detailScopes.map((scope) => ({ scope, sample: nearestSample(scope, cursor.timestamp) })) : [];
  // 净消耗分解行（桌面悬停浮层与 Android 点击展开块共用同一内容）
  const renderNetDetailRows = (rows: UsageNetBreakdown, metric: HistorySeries["metric"], unit: string) => <>
    <span>{t("usage.markerNetObservedBurn", { value: markerNetText(rows.observedBurn, metric, unit) })}</span>
    <span>{t("usage.markerNetObservedRecovery", { value: markerNetText(rows.observedRecovery, metric, unit) })}</span>
    <span>{t("usage.markerNetUnobserved", { value: markerUnobservedText(rows.unobservedNet, metric, unit) })}</span>
    <span className="qt-usage-marker-net-hint">{t("usage.markerNetHint")}</span>
  </>;
  // 聚焦组合行列表为桌面浮层与移动端模态窗共用：同一组件、同一样式、同一删除流程
  const legendRows = legendItems.map((item) => { const armed = armedRemoveId === item.id; const scope = item.available ? scopes.find((entry) => entry.id === item.id) ?? null : null; const current = scope ? scope.samples[scope.samples.length - 1] : null; return <div key={item.id} className="qt-usage-legend-row" style={{ "--qt-series-color": SERIES_COLORS[item.colorSlot] } as CSSProperties}>{scope ? <button type="button" className="qt-usage-legend-focus" aria-pressed={focusedId === item.id} onClick={() => setFocusedId((value) => toggleSeriesFocus(value, item.id))}><i /><span>{item.name}</span><strong>{current ? formatNumber(current.value, scope.metric) : "—"}</strong></button> : <span className="qt-usage-legend-offline" data-tooltip={t("usage.unavailable")}><i /><span>{item.name}</span><strong>—</strong></span>}<button type="button" className={`qt-usage-legend-remove ${armed ? "is-armed" : ""}`} aria-label={armed ? t("usage.legendRemoveArmed") : t("usage.remove")} data-tooltip={armed ? t("usage.legendRemoveArmed") : ""} disabled={removePending} onClick={() => removeScope(item)}>{armed ? <Trash2 size={13} aria-hidden="true" /> : <X size={13} aria-hidden="true" />}</button></div>; });

  return <section className="qt-usage-page" aria-label={t("usage.title")}>
    <div className="qt-usage-toolbar"><div className="qt-usage-comparison-actions"><Button icon={Plus} disabled={removePending} onClick={() => setAddDialogOpen(true)}>{t("usage.addCombination")} <span>{t("usage.combinationCount", { count: effectiveSelection.length })}</span></Button>{legendTriggerVisible(legendItems.length) && <div className="qt-usage-legend" onMouseEnter={mobile ? undefined : () => legendHoverRef.current?.cancelClose()} onMouseLeave={mobile ? undefined : (event) => { const active = document.activeElement; if (event.currentTarget.contains(active) && active instanceof Element && active.matches(":focus-visible")) return; legendHoverRef.current?.scheduleClose(); }} onBlur={mobile ? undefined : (event) => { if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) closeLegend(); }}><Button icon={Focus} variant="secondary" className="qt-usage-legend-trigger" aria-haspopup="dialog" aria-expanded={legendOpen} onMouseEnter={mobile ? undefined : openLegend} onFocus={mobile ? undefined : openLegend} onClick={(event) => { if (mobile) { if (legendOpen) closeLegend(); else openLegend(); return; } if (event.detail === 0) { if (legendOpen) setLegendOpen(false); else openLegend(); } }}>{t("usage.legendTrigger")}<span className={`qt-usage-focus-platform ${focusPlatform ? "" : "is-empty"}`} aria-hidden="true" style={focusPlatform ? { "--qt-series-color": SERIES_COLORS[focusPlatform.colorSlot] } as CSSProperties : undefined}><span className="qt-usage-focus-kicker">{t("usage.focusKicker")}</span><span className="qt-usage-focus-main">{focusPlatform ? <><span className="qt-usage-focus-name">{focusPlatform.name}</span><strong className="qt-usage-focus-value">{focusPlatform.value != null ? formatNumber(focusPlatform.value, focusPlatform.metric) : "—"}</strong></> : t("usage.focusEmpty")}</span></span></Button>{legendOpen && !mobile && <div className="qt-usage-legend-popover" role="dialog" aria-label={t("usage.legendTrigger")}>{legendRows}{legendError && <span className="qt-usage-legend-error" role="alert">{legendError}</span>}<span className="qt-usage-legend-hint">{t("usage.legendHint")}</span></div>}</div>}</div><div className="qt-usage-range-switch"><SegmentedControl value={range} onChange={selectRange} compact options={[{ value: "24h", label: t("usage.range24h") }, { value: "7d", label: t("usage.range7d") }]} /></div></div>
    {partialErrors > 0 && <div className="qt-inline-warning qt-usage-partial-warning">{t("usage.historyError", { msg: String(partialErrors) })}</div>}
    {scopePartition.hidden.length > 0 && <div className="qt-inline-warning qt-usage-partial-warning">{t("usage.unitConflictHidden", { count: scopePartition.hidden.length, unit: scopePartition.absoluteUnit ?? "—" })}</div>}
    {/* 聚焦组合模态窗（移动端）：DialogShell 自带返回键分层关闭、Esc、遮罩点击与焦点圈 */}
    {mobile && legendOpen && <DialogShell title={t("usage.legendTrigger")} onClose={closeLegend} closeLabel={t("common.close")} size="sm" className="qt-dialog-usage-legend" backdropClassName="qt-usage-dialog-backdrop" closeOnBackdrop footer={<span className="qt-usage-legend-hint">{t("usage.legendHint")}</span>}>{legendError && <span className="qt-usage-legend-error" role="alert">{legendError}</span>}{legendRows}</DialogShell>}
    {pageState ? <div className={`qt-usage-state is-${pageState.kind}`}><strong>{pageState.kind === "empty" ? t("usage.emptyTitle") : t("usage.statusTitle")}</strong><span>{pageState.message}</span></div> : <article className="qt-usage-chart-card">
      <header className="qt-usage-chart-head"><div><p className="qt-usage-eyebrow">{t("usage.title")}</p><p className="qt-usage-updated">{t("usage.comparisonChartLabel", { count: scopes.length })}</p></div><div className="qt-usage-head-actions"><Tooltip text={t("usage.markerPlaceHint")} multiline><Button icon={LocateFixed} variant="ghost" className="qt-usage-marker-toggle" aria-pressed={markerMode} disabled={markerDragActive} onClick={pressMarkerToggle}>{t("usage.markerMode")}</Button></Tooltip><Tooltip text={t("usage.markerClearAll")}><Button icon={Trash2} variant="ghost" aria-label={t("usage.markerClearAll")} disabled={markers.length === 0 || markerDragActive} onClick={() => void saveMarkers([])} /></Tooltip><Button icon={RotateCcw} className="qt-usage-reset" onClick={() => { if (focusedId) setFocusedId(null); else resetView(); }}>{focusedId ? t("usage.resetFocus") : t("usage.resetView")}</Button></div></header>
      <div className="qt-usage-marker-readout">{(() => {
        if (markers.length === 0) return <span className="qt-usage-marker-empty">{t("usage.markerEmpty")}</span>;
        const sorted = [...markers].sort((a, b) => a - b);
        const focusedScope = scopes.find((scope) => scope.id === focusedId) ?? null;
        return <>
          <span className="qt-usage-marker-label"><LocateFixed size={13} aria-hidden="true" />{t("usage.markerMode")}</span>
          {sorted.map((ts) => { const sample = focusedScope ? nearestSample(focusedScope, ts) : null; const offscreen = ts < viewDomain[0] || ts > viewDomain[1]; return <span key={ts} className={`qt-usage-marker-item ${offscreen ? "is-offscreen" : ""}`} title={offscreen ? t("usage.markerOffscreen") : undefined} style={focusedScope ? { "--qt-series-color": SERIES_COLORS[focusedScope.colorSlot] } as CSSProperties : undefined}><time dateTime={new Date(ts).toISOString()}>{dateFormatter.format(ts)}</time>{focusedScope && <strong className="qt-usage-marker-value">{sample ? formatNumber(sample.value, focusedScope.metric) : "—"}</strong>}<button type="button" className="qt-usage-marker-remove qt-touch-inline" aria-label={t("usage.markerRemoveOne")} onClick={() => { if (markerDragRef.current) return; void saveMarkers(markers.filter((marker) => marker !== ts)); }}><X size={13} aria-hidden="true" /></button></span>; })}
          {sorted.length === 2 && <span className="qt-usage-marker-delta">{t("usage.markerDelta", { span: markerSpanText(Math.abs(sorted[1] - sorted[0]), lang) })}{focusedScope && (() => {
            const rate = usageMarkerBurnRate(focusedScope, sorted);
            const peak = usageMarkerPeakBurn(focusedScope, sorted);
            const net = usageMarkerNet(focusedScope, sorted);
            const breakdown = usageMarkerNetBreakdown(focusedScope, sorted);
            return <>
              {net != null && breakdown && <span
                className="qt-usage-marker-net-wrap"
                onMouseEnter={mobile ? undefined : openNetDetail}
                onMouseLeave={mobile ? undefined : () => netDetailHoverRef.current?.scheduleClose()}
              >
                {!mobile ? <span
                  className="qt-usage-marker-net"
                  tabIndex={0}
                  aria-describedby={netDetailOpen ? netDetailId : undefined}
                  onFocus={openNetDetail}
                  onBlur={closeNetDetail}
                >{t("usage.markerNet", { value: markerNetText(net, focusedScope.metric, focusedScope.unit) })}</span> : <button
                  type="button"
                  className="qt-usage-marker-net qt-usage-marker-net-toggle qt-touch-inline"
                  aria-expanded={netDetailOpen}
                  aria-controls={netDetailId}
                  aria-label={t("usage.markerNetDetailToggle")}
                  onClick={() => setNetDetailOpen((value) => !value)}
                >{t("usage.markerNet", { value: markerNetText(net, focusedScope.metric, focusedScope.unit) })}</button>}
                {netDetailOpen && !mobile && <span className="qt-usage-marker-net-detail is-popover" id={netDetailId} role="tooltip">{renderNetDetailRows(breakdown, focusedScope.metric, focusedScope.unit)}</span>}
              </span>}
              {rate != null && <span className="qt-usage-marker-rate">{t("usage.markerRate", { rate: markerRateText(rate, focusedScope.metric, focusedScope.unit) })}</span>}
              {peak && <span className="qt-usage-marker-rate">{t("usage.markerPeakBurn", { rate: markerRateText(peak.ratePerHour, focusedScope.metric, focusedScope.unit), at: dateFormatter.format(peak.from.timestamp) })}</span>}
            </>;
          })()}</span>}
          {mobile && sorted.length === 2 && focusedScope && netDetailOpen && (() => {
            const breakdown = usageMarkerNetBreakdown(focusedScope, sorted);
            return breakdown ? <div className="qt-usage-marker-net-detail is-expanded" id={netDetailId}>{renderNetDetailRows(breakdown, focusedScope.metric, focusedScope.unit)}</div> : null;
          })()}
        </>;
      })()}</div>
      <div className={`qt-usage-chart-wrap ${isDragging ? "is-dragging" : ""}`} onWheelCapture={onWheel}>
        <svg ref={svgRef} className="qt-usage-chart" viewBox={`0 0 ${chart.width} ${chart.height}`} role="img" aria-label={t("usage.comparisonChartLabel", { count: scopes.length })} onPointerLeave={() => { if (!mobile && !isDragging) setCursor(null); }} onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={endPointer} onPointerCancel={endPointer} onDoubleClick={() => { if (!mobile && !markerMode) resetView(); }}>
          <defs>
            <clipPath id="qt-usage-plot-clip"><rect x={chart.left} y={chart.top} width={plotWidth} height={plotHeight} rx="2" /></clipPath>
            <linearGradient id="qt-usage-gap-fade" x1="0" x2="1">
              <stop offset="0" stopColor="var(--qt-surface-soft)" stopOpacity="0" />
              <stop offset=".16" stopColor="var(--qt-surface-soft)" stopOpacity=".72" />
              <stop offset=".84" stopColor="var(--qt-surface-soft)" stopOpacity=".72" />
              <stop offset="1" stopColor="var(--qt-surface-soft)" stopOpacity="0" />
            </linearGradient>
            <pattern id="qt-usage-gap-pattern" width="8" height="8" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <line x1="0" y1="0" x2="0" y2="8" className="qt-usage-gap-stripe" />
            </pattern>
          </defs>
          {yTicks.map((tick) => <line key={tick} className="qt-usage-grid-line" x1={chart.left} x2={chart.right} y1={chart.bottom - tick / 100 * plotHeight} y2={chart.bottom - tick / 100 * plotHeight} />)}{xTicks.map((tick) => <line key={tick} className="qt-usage-grid-line" x1={xOf(tick)} x2={xOf(tick)} y1={chart.top} y2={chart.bottom} />)}
          <g className={`qt-usage-axis qt-usage-axis-left ${absolutePresent ? "is-active" : ""}`}>{absolutePresent && yTicks.map((tick) => { const y = chart.bottom - tick / 100 * plotHeight; return <g key={tick}><line x1={chart.left - 7} x2={chart.left} y1={y} y2={y} /><text x={chart.left - 11} y={y + 4} textAnchor="end">{formatAxisNumber(absoluteScale.max * tick / 100)}</text></g>; })}</g>
          <g className={`qt-usage-axis qt-usage-axis-right ${percentPresent ? "is-active" : ""}`}>{percentPresent && yTicks.map((tick) => { const y = chart.bottom - tick / 100 * plotHeight; return <g key={tick}><line x1={chart.right} x2={chart.right + 7} y1={y} y2={y} /><text x={chart.right + 11} y={y + 4}>{tick}%</text></g>; })}</g>
          <g className="qt-usage-axis qt-usage-axis-bottom is-active">{xTicks.map((tick, index) => <text key={tick} x={xOf(tick)} y={chart.bottom + 24} textAnchor={index === 0 ? "start" : index === xTicks.length - 1 ? "end" : "middle"}>{axisFormatter.format(tick)}</text>)}</g>
          <g clipPath="url(#qt-usage-plot-clip)">{splitScopes.map(({ scope, split }) => { const muted = focusedId && focusedId !== scope.id; const showLongGaps = shouldShowFocusedGap(focusedId, scope.id); return <g key={scope.id} style={{ "--qt-series-color": SERIES_COLORS[scope.colorSlot] } as CSSProperties} className={muted ? "is-muted" : focusedId === scope.id ? "is-focused" : ""}>{showLongGaps && split.gaps.map((gap) => { const from = xOf(gap.from.timestamp); const to = xOf(gap.to.timestamp); return <g key={`gap-${gap.from.timestamp}`}><rect className="qt-usage-gap-fill" x={from} y={chart.top} width={to - from} height={plotHeight} fill="url(#qt-usage-gap-fade)" /><rect x={from} y={chart.top} width={to - from} height={plotHeight} fill="url(#qt-usage-gap-pattern)" opacity=".34" /><circle className="qt-usage-gap-edge" cx={from} cy={yOf(scope, gap.from.value)} r="4.5" /><circle className="qt-usage-gap-edge" cx={to} cy={yOf(scope, gap.to.value)} r="4.5" /></g>; })}{split.bridges.map((bridge) => <line key={bridge.from.timestamp} className="qt-usage-bridge" x1={xOf(bridge.from.timestamp)} y1={yOf(scope, bridge.from.value)} x2={xOf(bridge.to.timestamp)} y2={yOf(scope, bridge.to.value)} />)}{split.segments.map((segment, index) => { const geometry = buildLineGeometry(segment, xOf, (value) => yOf(scope, value), { smoothingRadius }); return geometry.path ? <path key={index} className="qt-usage-series" d={geometry.path} /> : null; })}{isolatedUsageSamples(split).map((sample) => <circle key={`solo-${sample.timestamp}`} className="qt-usage-endpoint" cx={xOf(sample.timestamp)} cy={yOf(scope, sample.value)} r="4" />)}{cursor && (() => { const sample = nearestSample(scope, cursor.timestamp); return sample && detailIds.includes(scope.id) ? <circle className="qt-usage-hover-dot" cx={cursor.x} cy={yOf(scope, sample.value)} r="4" /> : null; })()}</g>; })}{cursor && <line className="qt-usage-crosshair" x1={cursor.x} x2={cursor.x} y1={chart.top} y2={chart.bottom} />}</g>
          {markers.filter((ts) => ts >= viewDomain[0] && ts <= viewDomain[1]).map((ts) => { const x = xOf(ts); return <g key={ts} className="qt-usage-marker"><line className="qt-usage-marker-line" x1={x} x2={x} y1={chart.top} y2={chart.bottom} /><g className="qt-usage-marker-handle" onPointerDown={(event) => startMarkerDrag(event, ts)}><circle className="qt-usage-marker-hit" cx={x} cy={chart.top + 9} r={mobile ? 22 : 18} /><circle className="qt-usage-marker-dot" cx={x} cy={chart.top + 9} r={5} /></g></g>; })}
        </svg>
        {!mobile && cursor && <div className={`qt-usage-tooltip is-docked-${cursor.dock}`} style={{ left: `${Math.min(82, Math.max(12, cursor.x / chart.width * 100))}%` }}><span className="qt-usage-tooltip-time">{dateFormatter.format(cursor.timestamp)}</span>{cursorRows.map(({ scope, sample }) => <div key={scope.id} className="qt-usage-tooltip-row" style={{ "--qt-series-color": SERIES_COLORS[scope.colorSlot] } as CSSProperties}><i /><span>{scope.providerName} · {scope.name}</span><strong>{sample ? formatNumber(sample.value, scope.metric) : "—"}</strong></div>)}</div>}
      </div>
      {mobile && cursor && <div className="qt-usage-mobile-readout" aria-live="polite"><span>{dateFormatter.format(cursor.timestamp)}</span>{cursorRows.map(({ scope, sample }) => <div key={scope.id} style={{ "--qt-series-color": SERIES_COLORS[scope.colorSlot] } as CSSProperties}><i /><span>{scope.providerName} · {scope.name}</span><strong>{sample ? formatNumber(sample.value, scope.metric) : "—"}</strong></div>)}</div>}
      {!mobile && <footer className="qt-usage-chart-footer"><span><MousePointer2 size={14} aria-hidden="true" />{t("usage.dragHint")}</span><span><Maximize2 size={14} aria-hidden="true" />{t("usage.zoomHint")}</span><span>{t("usage.focusHint")}</span>{focusedHasLongGap && <span className="qt-usage-legend-gap"><i />{t("usage.gapLegend")}</span>}</footer>}
    </article>}
    {addDialogOpen && <UsageComparisonDialog candidates={candidates} selected={effectiveSelection} onClose={() => setAddDialogOpen(false)} onSave={saveSelection} />}
  </section>;
}
