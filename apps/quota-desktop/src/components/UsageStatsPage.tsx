import { ArrowDown, ArrowUp, ChartSpline, Check, ChevronRight, Clock, Info, Layers, LocateFixed, Minus, Plus, RotateCcw, Ruler, Trash2, X, ZoomIn } from "lucide-react";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import "../usage.css";
import type { TrendWindow } from "./homeContext";
import { ProviderAvatar } from "./ProviderAvatar";
import { api } from "../api";
import { markerNetText, markerRateText, markerSpanText, markerUnobservedText } from "../display";
import { useLang } from "../i18n";
import { useHistories, useProviderStates, useSettings } from "../queries";
import type { HistoryPoint, ProviderEntry, QueryOutcome, Settings, UsageComparisonSeries } from "../types";
import { UsageComparisonDialog, type UsageComparisonCandidate } from "./UsageComparisonDialog";
import { initialUsageComparisons, partitionCompatibleUsageScopes, removeUsageComparison, resolveUsageComparisonMetrics, shouldShowFocusedGap, usageComparisonId, usageTooltipDock } from "./usageComparisonView";
import { Button, DialogShell, IconButton, SegmentedControl, Tooltip } from "./ui";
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

interface CursorState { timestamp: number; dock: "top" | "bottom"; }
interface MarkerDragState { pointerId: number; offsetX: number; timestamp: number; list: number[]; dirty: boolean; }
interface Props { providers: ProviderEntry[]; providersLoading: boolean; providersError?: unknown; mobile?: boolean; onAddProvider?: () => void; initialProviderId?: string; initialWindow?: TrendWindow; }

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

// 点集随 React Query 回执替换。每个账户每档最多缓存一份，候选和曲线共用。
function prepareHistory(points: HistoryPoint[] | undefined) {
  const newest = points?.reduce((max, point) => Math.max(max, point.sampled_at), 0) ?? 0;
  const cache = new Map<UsageRange, { asOf: number; through: number; series: HistorySeries[] }>();
  function seriesFor(range: UsageRange, now: number) {
    const previous = cache.get(range);
    if (previous && previous.asOf <= now && now <= previous.through) return previous.series;

    // 时间窗两端都含边界。仅当有点离开、进入或时钟回拨时才需要重新裁剪。
    const { spanMs, bucketMs } = USAGE_RANGES[range];
    let through = Infinity;
    const visible = (points ?? []).filter(({ sampled_at: at }) => {
      if (at < now - spanMs) return false;
      if (at > now) {
        through = Math.min(through, at - 1);
        return false;
      }
      through = Math.min(through, at + spanMs);
      return true;
    });
    const series = buildHistorySeries(visible, bucketMs);
    cache.set(range, { asOf: now, through, series });
    return series;
  }
  return { points, newest, seriesFor };
}

export function UsageStatsPage({ providers, providersLoading, providersError, mobile = false, onAddProvider, initialProviderId, initialWindow }: Props) {
  const { lang, t } = useLang();
  const zh = lang === "zh";
  const managerTitle = zh ? "组合管理" : "Manage series";
  const allTitle = zh ? "全部对比" : "Compare all";
  const qc = useQueryClient();
  const settings = useSettings();
  const providerStates = useProviderStates();
  const snapshotWindowLabels = useMemo(
    () => buildSnapshotWindowLabelMap(providerStates.data),
    [providerStates.data],
  );
  const providerIds = useMemo(() => providers.map((provider) => provider.id), [providers]);
  const histories = useHistories(providerIds, HISTORY_FETCH_SPAN_MS);
  // useQueries 的外层数组每次渲染都变化。单个账户刷新时复用其他账户的分桶结果。
  const [historyData, setHistoryData] = useState(() => histories.map((query) => prepareHistory(query.data)));
  if (historyData.length !== histories.length || histories.some((query, index) => historyData[index].points !== query.data)) {
    setHistoryData(histories.map(({ data }, index) => {
      const previous = historyData[index];
      return previous && previous.points === data ? previous : prepareHistory(data);
    }));
  }
  const [rangeNow, setRangeNow] = useState(() => Date.now());
  const [range, setRange] = useState<UsageRange>("7d");
  const [viewDomain, setViewDomain] = useState<UsageDomain>(() => [rangeNow - USAGE_RANGES["7d"].spanMs, rangeNow]);
  const [inspection, setCursor] = useState<CursorState | null>(null);
  const [entryId, setEntryId] = useState(initialProviderId);
  useEffect(() => setEntryId(initialProviderId), [initialProviderId, initialWindow]);
  const [selectedFocus, setSelectedFocus] = useState<string | null>(null);
  const [addDialogOpen, setAddDialogOpen] = useState(false);
  const [legendOpen, setLegendOpen] = useState(false);
  const [armedRemoveId, setArmedRemoveId] = useState<string | null>(null);
  const [legendError, setLegendError] = useState<string | null>(null);
  const [selectionPending, setSelectionPending] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  // 触屏双指窗口期：拖动以起始快照为基线落盘，期间必须封住其余定位线写入口
  // （垃圾桶清空/按钮清空/第二指放置），否则松手落盘会把刚清空的线整字段写回
  const [markerDragActive, setMarkerDragActive] = useState(false);
  const [markerMode, setMarkerMode] = useState(false);
  const [markersOverride, setMarkersOverride] = useState<number[] | null>(null);
  // 净消耗分解展开态：桌面悬停/键盘聚焦（宽限收起）、Android 点击 disclosure 共用
  const [netDetailOpen, setNetDetailOpen] = useState(false);
  const [markerError, setMarkerError] = useState(false);
  const [chartSize, setChartSize] = useState({ width: mobile ? 320 : 720, height: 260 });
  const [plot, setPlot] = useState<HTMLDivElement | null>(null);
  const legendRef = useRef<HTMLDivElement>(null);
  const netDetailId = useId();
  const svgRef = useRef<SVGSVGElement>(null);
  const previousTotalRef = useRef<UsageDomain>(viewDomain);
  const autoInitRef = useRef(false);
  const dragRef = useRef<{ pointerId: number; startX: number; domain: UsageDomain } | null>(null);
  const markerDragRef = useRef<MarkerDragState | null>(null);
  const rangeConfig = USAGE_RANGES[range];
  const totalDomain = useMemo<UsageDomain>(() => [rangeNow - rangeConfig.spanMs, rangeNow], [rangeNow, rangeConfig.spanMs]);
  useEffect(() => {
    if (!plot || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([{ contentRect }]) => {
      if (contentRect.width && contentRect.height) {
        setChartSize({ width: contentRect.width, height: contentRect.height });
      }
    });
    observer.observe(plot);
    return () => observer.disconnect();
  }, [plot]);

  useEffect(() => { const timer = window.setInterval(() => setRangeNow(Date.now()), 60_000); return () => window.clearInterval(timer); }, []);
  useEffect(() => {
    const newest = historyData.reduce((max, history) => Math.max(max, history.newest), 0);
    if (newest > rangeNow) setRangeNow(newest);
  }, [historyData, rangeNow]);
  useEffect(() => {
    const previous = previousTotalRef.current;
    if (previous[0] !== totalDomain[0] || previous[1] !== totalDomain[1]) {
      setViewDomain((view) => advanceUsageViewDomain(view, previous, totalDomain));
      previousTotalRef.current = totalDomain;
    }
  }, [totalDomain]);

  const candidates = useMemo<UsageComparisonCandidate[]>(() => providers.flatMap((provider, providerIndex) => {
    const providerCandidates = (historyData[providerIndex]?.seriesFor("7d", rangeNow) ?? []).map((series, index) => ({
      id: usageComparisonId(provider.id, series.windowKey, series.metric), providerId: provider.id, providerName: provider.name,
      provider, latest: series.samples[series.samples.length - 1]?.value, quantity: series.quantity,
      windowKey: series.windowKey, windowName: resolveHistoryWindowName(provider.id, series.windowKey, index, lang, snapshotWindowLabels), metric: series.metric, unit: series.unit,
    }));
    return provider.kind.type === "native" && provider.kind.provider === "antigravity"
      ? disambiguateAntigravityWindows(providerCandidates)
      : providerCandidates;
  }), [historyData, lang, providers, rangeNow, snapshotWindowLabels]);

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
    setSelectionPending(true);
    try {
      await api.patchSettings({ usage_comparison_series: next });
      qc.setQueryData<Settings | undefined>(["settings"], (current) => current ? { ...current, usage_comparison_series: next } : current);
    } finally {
      setSelectionPending(false);
    }
  }, [qc]);
  const markers = markersOverride ?? settings.data?.usage_marker_lines ?? [];
  // 按操作顺序写盘，不让慢到的旧结果覆盖后续拖动；失败时回退最后一次成功值。
  const writes = useRef(Promise.resolve());
  const saveMarkers = useCallback((next: number[]) => {
    setMarkersOverride(next);
    setMarkerError(false);
    writes.current = writes.current.then(async () => {
      try {
        await api.patchSettings({ usage_marker_lines: next });
        qc.setQueryData<Settings | undefined>(["settings"], (current) => current ? { ...current, usage_marker_lines: next } : current);
        setMarkerError(false);
      } catch {
        setMarkerError(true);
        setMarkerMode(false);
      }
      setMarkersOverride((current) => current === next ? null : current);
    });
  }, [qc]);
  const closeLegend = useCallback(() => {
    setLegendOpen(false);
    setArmedRemoveId(null);
    setLegendError(null);
  }, []);
  useEffect(() => {
    if (mobile || !legendOpen) return;
    const onDocMouseDown = (event: MouseEvent) => {
      if (!legendRef.current?.contains(event.target as Node)) closeLegend();
    };
    document.addEventListener("mousedown", onDocMouseDown);
    return () => document.removeEventListener("mousedown", onDocMouseDown);
  }, [closeLegend, legendOpen, mobile]);
  // 净消耗分解浮层（桌面）：悬停宽限收起复用聚焦浮层同款控制器——鼠标穿越
  // 净消耗文本与上方分解卡片之间的空隙时先挂起 240ms，回到任一侧即取消；
  // Android 不绑定悬停（分解走点击 disclosure），控制器实例无害空转
  const netDetailHoverRef = useRef<LegendHoverController | null>(null);
  const netPinned = useRef(false);
  const closeNetDetail = useCallback(() => {
    netDetailHoverRef.current?.cancelClose();
    netPinned.current = false;
    setNetDetailOpen(false);
  }, []);
  const openNetDetail = useCallback(() => { netDetailHoverRef.current?.cancelClose(); setNetDetailOpen(true); }, []);
  useEffect(() => {
    const controller = createLegendHoverController(() => {
      if (!netPinned.current) closeNetDetail();
    });
    netDetailHoverRef.current = controller;
    return () => { controller.dispose(); netDetailHoverRef.current = null; };
  }, [closeNetDetail]);
  const toggleNetDetail = () => {
    if (netPinned.current) closeNetDetail();
    else {
      netPinned.current = true;
      openNetDetail();
    }
  };
  // 单一 Esc 监听按层级收起：先收净消耗分解，再收读数 popover，最后退定位线模式，
  // 避免一次按键双退出
  useEffect(() => {
    if (!markerMode && !legendOpen && !netDetailOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.key !== "Escape" || addDialogOpen) return;
      if (netDetailOpen) closeNetDetail();
      else if (legendOpen) { closeLegend(); legendRef.current?.querySelector("button")?.focus(); }
      else setMarkerMode(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [addDialogOpen, closeLegend, closeNetDetail, legendOpen, markerMode, netDetailOpen]);
  useEffect(() => {
    if (entryId || settings.data?.usage_comparison_series !== null) {
      autoInitRef.current = false;
      return;
    }
    if (candidates.length === 0 || autoInitRef.current) return;
    autoInitRef.current = true;
    // 配置仍为 null 时仅保留内存默认值，避免失败后循环写入。
    void saveSelection([{ provider_id: candidates[0].providerId, window_key: candidates[0].windowKey, metric: candidates[0].metric, color_slot: 0 }])
      .catch((err) => setLegendError(t("usage.saveFailed", { msg: String(err) })));
  }, [candidates, entryId, saveSelection, settings.data?.usage_comparison_series, t]);

  const scopePartition = useMemo(() => {
    const buildScope = (selection: UsageComparisonSeries): UsageScope[] => {
      const providerIndex = providers.findIndex((provider) => provider.id === selection.provider_id);
      const history = historyData[providerIndex];
      if (!history?.points) return [];
      const provider = providers[providerIndex];
      const built = history.seriesFor(range, rangeNow);
      // 度量维度参与匹配（issue #143 双产）：同窗口的金额与百分比是两条
      // 独立曲线，selection 各自锚定自己度量的那条
      const seriesIndex = built.findIndex((item) => item.windowKey === selection.window_key && item.metric === selection.metric);
      if (seriesIndex < 0) return [];
      const series = built[seriesIndex];
      const stableName = candidates.find((candidate) => candidate.id === usageComparisonId(provider.id, series.windowKey, series.metric))?.windowName;
      return [{ ...series, id: usageComparisonId(provider.id, series.windowKey, series.metric), providerId: provider.id, providerName: provider.name, name: stableName ?? resolveHistoryWindowName(provider.id, series.windowKey, seriesIndex, lang, snapshotWindowLabels), colorSlot: selection.color_slot, bucketMs: rangeConfig.bucketMs }];
    };
    const partition = partitionCompatibleUsageScopes(effectiveSelection.flatMap(buildScope));
    // 账户页直达优先使用已有组合；临时曲线不占用四个已存色槽，也不参与组合编辑。
    // 有指定窗口时不回退到其它池或另一度量；缺测时展示空态。
    const matches = (item: Pick<UsageScope, "providerId" | "windowKey" | "metric">) =>
      item.providerId === entryId && (!initialWindow ||
        (item.windowKey === initialWindow.windowKey && item.metric === initialWindow.metric));
    const entry = candidates.find(matches);
    const direct = partition.visible.find(matches)
      ?? (entry ? buildScope({ provider_id: entry.providerId, window_key: entry.windowKey, metric: entry.metric, color_slot: 0 })[0] : null);
    return { ...partition, direct };
  }, [candidates, effectiveSelection, entryId, initialWindow, historyData, lang, providers, range, rangeConfig.bucketMs, rangeNow, snapshotWindowLabels]);
  const scopes = scopePartition.visible;
  const focusedScope = entryId ? scopePartition.direct : scopes.find((scope) => scope.id === selectedFocus);
  const focusedId = focusedScope?.id ?? null;
  const detailScopes = useMemo(() => focusedScope ? [focusedScope] : entryId ? [] : scopes, [entryId, focusedScope, scopes]);
  useEffect(() => {
    if (selectedFocus && !focusedId) setSelectedFocus(null);
    closeNetDetail();
  }, [selectedFocus, focusedId, closeNetDetail]);
  const focus = (id: string | null) => {
    if (legendOpen && !mobile) legendRef.current?.querySelector("button")?.focus();
    setEntryId(undefined);
    setSelectedFocus(id);
    setCursor(null);
    setMarkerMode(false);
    closeNetDetail();
    closeLegend();
  };
  const legendItems = useMemo(() => buildLegendItems(
    effectiveSelection,
    new Set(scopes.map((scope) => scope.id)),
    new Map(candidates.map((candidate) => [candidate.id, `${candidate.providerName} · ${candidate.windowName}`])),
  ), [candidates, effectiveSelection, scopes]);
  // 删光组合后自动收起：桌面药丸随 0 组合整体消失，移动端模态窗同样不应空开
  useEffect(() => {
    if (legendOpen && legendItems.length === 0) closeLegend();
  }, [closeLegend, legendItems.length, legendOpen]);
  const focusPlatform = focusPlatformInfo(focusedId, legendItems, scopes);
  const updateSelection = (next: UsageComparisonSeries[]) => {
    setLegendError(null);
    setArmedRemoveId(null);
    void saveSelection(next).catch((err) => setLegendError(t("usage.saveFailed", { msg: String(err) })));
  };
  const moveScope = (index: number, offset: number) => {
    const next = [...effectiveSelection];
    const target = index + offset;
    if (!next[target] || selectionPending) return;
    [next[index], next[target]] = [next[target], next[index]];
    updateSelection(next);
  };
  const removeScope = (item: LegendItem) => {
    const outcome = pressLegendRemove(armedRemoveId, item.id);
    if (outcome.kind === "armed") { setArmedRemoveId(outcome.id); return; }
    if (entryId && focusedId === item.id) setEntryId(undefined);
    updateSelection(removeUsageComparison(effectiveSelection, item.providerId, item.windowKey, item.metric));
  };

  const absoluteScale = useMemo(() => niceAbsoluteScale(detailScopes
    .filter((scope) => scope.metric === "absolute")
    .flatMap((scope) => scope.samples.map((sample) => sample.value))), [detailScopes]);
  const percentPresent = detailScopes.some((scope) => scope.metric === "percent");
  const absolutePresent = detailScopes.some((scope) => scope.metric === "absolute");
  const chart = { ...chartSize, left: absolutePresent ? 50 : 24, right: chartSize.width - (percentPresent ? 46 : 24), top: 39, bottom: chartSize.height - 31 };
  const plotWidth = Math.max(1, chart.right - chart.left);
  const plotHeight = chart.bottom - chart.top;
  const xOf = useCallback((timestamp: number) => chart.left + ((timestamp - viewDomain[0]) / (viewDomain[1] - viewDomain[0])) * plotWidth, [chart.left, viewDomain, plotWidth]);
  const cursor = inspection && inspection.timestamp >= viewDomain[0] && inspection.timestamp <= viewDomain[1]
    ? { ...inspection, x: xOf(inspection.timestamp) } : null;
  const yOf = useCallback((scope: UsageScope, value: number) => chart.bottom - (value / (scope.metric === "percent" ? 100 : absoluteScale.max)) * plotHeight, [chart.bottom, absoluteScale.max, plotHeight]);
  const xTickCount = Math.max(2, Math.min(7, Math.floor(plotWidth / 112)));
  const xTicks = Array.from({ length: xTickCount }, (_, index) => viewDomain[0] + ((viewDomain[1] - viewDomain[0]) * index) / (xTickCount - 1));
  const yTicks = [0, 25, 50, 75, 100];
  const smoothingRadius = usageSmoothingRadius(rangeConfig.bucketMs);
  const splitScopes = useMemo(() => detailScopes.map((scope) => ({
    scope,
    split: splitUsageSeries(scope.samples, scope.bucketMs),
  })), [detailScopes]);
  // 游标和定位线只影响叠加层，不改变曲线。仅保留路径字符串，不缓存几何中间点。
  const plottedScopes = useMemo(() => splitScopes.map(({ scope, split }) => ({
    scope, split,
    paths: split.segments.map((segment) => {
      const { path } = buildLineGeometry(segment, xOf, (value) => yOf(scope, value), { smoothingRadius });
      const start = segment[0].timestamp;
      const end = segment[segment.length - 1].timestamp;
      return { start, path, shade: `${path} L ${xOf(end)} ${chart.bottom} L ${xOf(start)} ${chart.bottom} Z` };
    }),
  })), [splitScopes, xOf, yOf, smoothingRadius, chart.bottom]);
  const focusedHasLongGap = splitScopes.some(({ scope, split }) => (
    shouldShowFocusedGap(focusedId, scope.id) && split.gaps.length > 0
  ));
  const dateFormatter = useMemo(() => new Intl.DateTimeFormat(zh ? "zh-CN" : "en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }), [zh]);
  const axisFormatter = useMemo(() => new Intl.DateTimeFormat(zh ? "zh-CN" : "en-US", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }), [zh]);

  const svgPoint = (clientX: number, clientY: number) => { const bounds = svgRef.current?.getBoundingClientRect(); return bounds ? { x: ((clientX - bounds.left) / bounds.width) * chart.width, y: ((clientY - bounds.top) / bounds.height) * chart.height } : { x: 0, y: 0 }; };
  const timestampAt = (x: number) => viewDomain[0] + ((x - chart.left) / plotWidth) * (viewDomain[1] - viewDomain[0]);
  // 吸附候选限定当前视图内：吸附到视图外样本的定位线会被渲染过滤而不显示。
  const inViewMarkerSamples = useMemo(() => detailScopes.flatMap((scope) => scope.samples)
    .filter((sample) => sample.timestamp >= viewDomain[0] && sample.timestamp <= viewDomain[1]), [detailScopes, viewDomain]);
  const placeMarker = (point: { x: number; y: number }) => {
    if (markerDragRef.current || markers.length >= USAGE_MARKER_LIMIT) return;
    const snapped = snapUsageMarkerTimestamp(timestampAt(point.x), inViewMarkerSamples, rangeConfig.bucketMs);
    const next = addUsageMarker(markers, snapped);
    if (next === markers) return;
    saveMarkers(next);
    if (next.length >= USAGE_MARKER_LIMIT) { setMarkerMode(false); setCursor(null); }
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
    const clampedX = Math.min(chart.right, Math.max(chart.left, point.x - drag.offsetX));
    const snapped = snapUsageMarkerTimestamp(timestampAt(clampedX), inViewMarkerSamples, rangeConfig.bucketMs);
    const next = moveUsageMarker(drag.list, drag.timestamp, snapped);
    markerDragRef.current = next === drag.list ? drag : { ...drag, timestamp: snapped, list: next, dirty: true };
    if (next !== drag.list) { setMarkersOverride(next); setCursor(null); }
  };
  const startMarkerDrag = (event: ReactPointerEvent<SVGGElement>, timestamp: number) => {
    event.stopPropagation();
    if (markerDragRef.current || event.isPrimary === false || event.button !== 0) return;
    // 紧邻定位线的把手会错开；以实际按下位置相对真实时间线的偏差跟手。
    const offsetX = svgPoint(event.clientX, event.clientY).x - xOf(timestamp);
    markerDragRef.current = { pointerId: event.pointerId, offsetX, timestamp, list: markers, dirty: false };
    setMarkerDragActive(true);
    svgRef.current?.setPointerCapture(event.pointerId);
  };
  const updateCursor = (point: { x: number; y: number }) => {
    if (point.x < chart.left || point.x > chart.right || point.y < chart.top || point.y > chart.bottom) return;
    setCursor({ timestamp: timestampAt(point.x), dock: usageTooltipDock(point.y, chart.height) });
  };
  const onPointerDown = (event: ReactPointerEvent<SVGSVGElement>) => {
    if (event.isPrimary === false || event.button !== 0 || markerDragRef.current) return;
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
    if (event.isPrimary === false) return;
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
      if (event.type !== "pointerup") setMarkersOverride(null);
      else if (markerDrag.dirty) saveMarkers(markerDrag.list);
    }
    if (dragRef.current?.pointerId === event.pointerId) {
      dragRef.current = null;
      setIsDragging(false);
    }
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  };
  const totalSpan = totalDomain[1] - totalDomain[0];
  const currentSpan = viewDomain[1] - viewDomain[0];
  const minSpan = Math.max(rangeConfig.bucketMs * 4, totalSpan * .08);
  const zoom = useCallback((factor: number, ratio = .5) => {
    const nextSpan = Math.min(totalSpan, Math.max(minSpan, currentSpan * factor));
    const nextMin = viewDomain[0] + (currentSpan - nextSpan) * ratio;
    setViewDomain(clampDomain(nextMin, nextMin + nextSpan, totalDomain[0], totalDomain[1]));
    setCursor(null);
  }, [currentSpan, minSpan, totalDomain, totalSpan, viewDomain]);
  // React 的 wheel 委托默认为 passive，Ctrl 滚轮需要本地非被动监听避免 WebView 同时缩放。
  useEffect(() => {
    if (mobile || !plot) return;
    const onWheel = (event: WheelEvent) => {
      const box = plot.getBoundingClientRect();
      const x = event.clientX - box.left;
      const y = event.clientY - box.top;
      if (!shouldZoomUsageChart(event, x >= chart.left && x <= chart.right && y >= chart.top && y <= chart.bottom)) return;
      event.preventDefault();
      zoom(event.deltaY > 0 ? 1.18 : .84, (x - chart.left) / plotWidth);
    };
    plot.addEventListener("wheel", onWheel, { passive: false });
    return () => plot.removeEventListener("wheel", onWheel);
  }, [mobile, plot, chart.left, chart.right, chart.top, chart.bottom, plotWidth, zoom]);
  const resetView = () => { setViewDomain(totalDomain); setCursor(null); };
  const selectRange = (next: UsageRange) => { setRange(next); setViewDomain([rangeNow - USAGE_RANGES[next].spanMs, rangeNow]); setCursor(null); };
  const times = useMemo(() => [...new Set(inViewMarkerSamples.map((sample) => sample.timestamp))].sort((a, b) => a - b), [inViewMarkerSamples]);
  const onChartKey = (event: ReactKeyboardEvent, marker?: number) => {
    if (markerDragActive || !times.length) return;
    const now = marker ?? cursor?.timestamp ?? times[times.length - 1];
    const available = marker == null ? times : times.filter((time) => !markers.includes(time) || time === marker);
    let next: number | undefined;
    switch (event.key) {
      case "Home": next = available[0]; break;
      case "End": next = available[available.length - 1]; break;
      case "ArrowLeft": case "ArrowDown": next = available.slice().reverse().find((time) => time < now); break;
      case "ArrowRight": case "ArrowUp": next = available.find((time) => time > now); break;
      case "Enter": case " ":
        if (marker == null && markers.length < USAGE_MARKER_LIMIT) {
          setMarkerMode(true);
          placeMarker({ x: xOf(now), y: chart.top });
        }
        break;
      default: return;
    }
    event.preventDefault();
    if (next == null) return;
    if (marker == null) setCursor({ timestamp: next, dock: "top" });
    else if (next !== marker) saveMarkers(moveUsageMarker(markers, marker, next));
  };
  const pageState = providersLoading || settings.isLoading ? { kind: "loading", message: t("usage.loadingProviders") }
    : providersError ? { kind: "error", message: t("usage.providersError", { msg: String(providersError) }) }
    : settings.isError ? { kind: "error", message: t("usage.settingsError", { msg: String(settings.error) }) }
    : !providers.length ? { kind: "empty", message: t("usage.noProviders") }
    : !detailScopes.length && histories.some((query) => query.isLoading) ? { kind: "loading", message: t("usage.loadingHistory") }
    : !detailScopes.length && (entryId || effectiveSelection.length) ? { kind: "empty", message: t("usage.emptyHistory") }
    : !detailScopes.length ? { kind: "empty", message: t("usage.emptySelection") } : null;
  const partialErrors = histories.filter((query) => query.isError).length;
  const cursorRows = detailScopes.map((scope) => ({ scope, sample: cursor ? nearestSample(scope, cursor.timestamp) : scope.samples[scope.samples.length - 1] }));
  const seriesStyle = (slot: number) => ({ "--qt-series-color": SERIES_COLORS[slot] } as CSSProperties);
  const seriesLabel = (scope: UsageScope) => `${scope.providerName} · ${scope.name} · ${scope.unit}`;
  const valueText = (scope: UsageScope, sample?: UsageSample | null) => sample ? markerNetText(sample.value, scope.metric, scope.unit) : "—";
  const count = effectiveSelection.length;
  const unavailable = histories.some((query) => query.isLoading) ? 0 : count - scopes.length;
  const manage = () => {
    setAddDialogOpen(false);
    setLegendOpen(true);
    if (!mobile) legendRef.current?.querySelector("button")?.focus();
  };
  const sorted = [...markers].sort((a, b) => a - b);
  const paired = sorted.length === 2;
  const net = focusedScope && usageMarkerNet(focusedScope, sorted);
  const breakdown = focusedScope && usageMarkerNetBreakdown(focusedScope, sorted);
  const rate = focusedScope && usageMarkerBurnRate(focusedScope, sorted);
  const peak = focusedScope && usageMarkerPeakBurn(focusedScope, sorted);
  const markerLabel = (ts: number) => markers[0] === ts ? "A" : "B";
  const trendTitle = focusedScope ? `${focusedScope.providerName} · ${focusedScope.name}` :
    mobile ? (zh ? "本机用量走势" : "Local usage") : (zh ? "用量走势" : "Usage trends");

  // 净消耗分解行（桌面悬停浮层与 Android 点击展开块共用同一内容）
  const renderNetDetailRows = (rows: UsageNetBreakdown, metric: HistorySeries["metric"], unit: string) => <>
    <b>{zh ? "净消耗分解" : "Net breakdown"}</b>
    <span>{t("usage.markerNetObservedBurn", { value: markerNetText(rows.observedBurn, metric, unit) })}</span>
    <span>{t("usage.markerNetObservedRecovery", { value: markerNetText(rows.observedRecovery, metric, unit) })}</span>
    <span>{t("usage.markerNetUnobserved", { value: markerUnobservedText(rows.unobservedNet, metric, unit) })}</span>
    {net != null && <b>{t("usage.markerNet", { value: markerNetText(net, metric, unit) })}</b>}
    <span className="qt-usage-marker-net-hint">{t("usage.markerNetHint")}{zh ? "。负值表示净恢复。" : ". Negative values mean net recovery."}</span>
  </>;

  const legendRows = <>
    <Button variant="ghost" icon={Layers} className="qt-usage-all" aria-pressed={!focusedId} onClick={() => focus(null)}>
      {allTitle} <span>{count} / 4</span>{!focusedId && <Check size={15} />}
    </Button>
    {legendItems.map((item, index) => {
      const armed = armedRemoveId === item.id;
      const scope = scopes.find((entry) => entry.id === item.id);
      const conflict = scopePartition.hidden.some((entry) => entry.id === item.id);
      return <div key={item.id} className="qt-usage-legend-row" style={seriesStyle(item.colorSlot)}>
        <button type="button" className="qt-usage-legend-focus" aria-pressed={focusedId === item.id}
          disabled={!item.available || armed}
          onClick={() => focus(toggleSeriesFocus(focusedId, item.id))}>
          <i data-slot={item.colorSlot} />
          <span><b>{item.name}</b><small>{scope ? valueText(scope, scope.samples[scope.samples.length - 1])
            : conflict ? (zh ? "单位冲突 · 未显示" : "Unit conflict") : t("usage.unavailable")}</small></span>
          {focusedId === item.id && <Check size={16} />}
        </button>
        <div className="qt-usage-row-actions">
          {armed ? <>
            <Button autoFocus variant="ghost" onClick={() => setArmedRemoveId(null)}>{t("common.cancel")}</Button>
            <Button variant="danger" onClick={() => removeScope(item)} disabled={selectionPending}>{zh ? "确认移除" : "Remove"}</Button>
          </> : <>
            <IconButton icon={ArrowUp} label={zh ? "上移" : "Move up"} disabled={!index || selectionPending} onClick={() => moveScope(index, -1)} />
            <IconButton icon={ArrowDown} label={zh ? "下移" : "Move down"} disabled={index === count - 1 || selectionPending} onClick={() => moveScope(index, 1)} />
            <IconButton icon={Trash2} danger label={zh ? "移除组合" : "Remove series"} disabled={selectionPending} onClick={() => removeScope(item)} />
          </>}
        </div>
      </div>;
    })}
    {legendError && <span className="qt-inline-error" role="alert">{legendError}</span>}
  </>;
  const disabled = providersLoading || !settings.data || !!providersError || selectionPending || markerDragActive;
  const openAdd = () => providers.length || !onAddProvider ? setAddDialogOpen(true) : onAddProvider();
  const markerAction = markerMode ? (zh ? "结束定位" : "Done") : t("usage.markerMode");
  const plotTime = cursor?.timestamp ?? times[times.length - 1] ?? viewDomain[1];
  const axes = [absolutePresent && (focusedScope?.quantity === "used" ? (zh ? "已用" : "Used") : (zh ? "额度值" : "Value")) + " " + detailScopes.find((scope) => scope.metric === "absolute")?.unit,
    percentPresent && t("usage.remainingPercent")].filter(Boolean).join(" · ");

  return <section className="qt-usage-page" aria-label={t("usage.title")}>
    <div className="qt-usage-toolbar">
      <div className="qt-usage-comparison-actions">
        <Button variant="primary" icon={Plus} disabled={disabled} onClick={openAdd}>{t("usage.addCombination")}</Button>
        {legendTriggerVisible(legendItems.length) && <div className="qt-usage-legend" ref={legendRef}
          onBlur={mobile ? undefined : (event) => {
            if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) closeLegend();
          }}>
          <Button icon={Layers} className="qt-usage-legend-trigger" aria-haspopup="dialog" aria-expanded={legendOpen}
            disabled={markerDragActive} onClick={() => legendOpen ? closeLegend() : setLegendOpen(true)}>
            {managerTitle}
            <span className="qt-usage-focus-platform" aria-hidden="true" style={focusedScope ? seriesStyle(focusedScope.colorSlot) : undefined}>
              <span className="qt-usage-focus-kicker">{t("usage.focusKicker")}</span>
              <span className="qt-usage-focus-main">
                <span className="qt-usage-focus-name">{focusPlatform?.name ?? (focusedScope ? trendTitle : allTitle)}</span>
                <strong className="qt-usage-focus-value">{focusedScope
                  ? valueText(focusedScope, focusedScope.samples[focusedScope.samples.length - 1]) : `${count} / 4`}</strong>
              </span>
            </span>
          </Button>
          {legendOpen && !mobile && <div className="qt-usage-legend-popover" role="dialog" aria-label={managerTitle}>
            {legendRows}
          </div>}
        </div>}
      </div>
      <div className="qt-usage-range-switch">
        <SegmentedControl value={range} ariaLabel={zh ? "时间范围" : "Time range"} onChange={selectRange} compact
          options={[{ value: "24h", label: t("usage.range24h") }, { value: "7d", label: t("usage.range7d") }]} />
      </div>
    </div>
    {partialErrors > 0 && <div className="qt-inline-warning qt-usage-partial-warning" role="alert">{t("usage.historyError", { msg: String(partialErrors) })}</div>}
    {markerError && <div className="qt-inline-error qt-usage-partial-warning" role="alert">{zh ? "定位线保存失败，已恢复上次保存的位置。" : "Could not save markers. Restored saved positions."}</div>}
    {legendError && !legendOpen && <div className="qt-inline-error qt-usage-partial-warning" role="alert">{legendError}</div>}
    {scopePartition.hidden.length > 0 && <div className="qt-inline-warning qt-usage-partial-warning">
      {zh ? `${scopePartition.hidden.length} 个组合与当前单位 ${scopePartition.absoluteUnit} 不兼容，暂未显示。可在组合管理中调整顺序。`
        : `${scopePartition.hidden.length} hidden: units differ from ${scopePartition.absoluteUnit}. Reorder in Manage series.`}
    </div>}
    {mobile && legendOpen && <DialogShell title={managerTitle} onClose={closeLegend} closeLabel={t("common.close")}
      size="sm" className="qt-dialog-usage-legend" backdropClassName="qt-usage-dialog-backdrop" closeOnBackdrop
      footer={<Button onClick={closeLegend}>{t("common.close")}</Button>}>{legendRows}</DialogShell>}
    {pageState ? <div className={`qt-usage-state is-${pageState.kind}`} role={pageState.kind === "error" ? "alert" : "status"}>
      <ChartSpline size={42} aria-hidden="true" />
      <strong>{pageState.kind === "empty" ? t("usage.emptyTitle") : t("usage.statusTitle")}</strong>
      <span>{pageState.message}</span>
      {pageState.kind === "empty" && (entryId
        ? <Button onClick={() => focus(null)}>{allTitle}</Button>
        : !providers.length && onAddProvider
          ? <Button icon={Plus} onClick={onAddProvider}>{zh ? "添加本机账户" : "Add local account"}</Button>
          : count ? <Button onClick={manage}>{zh ? "管理组合" : "Edit series"}</Button>
          : candidates.length ? <Button icon={Plus} disabled={disabled} onClick={openAdd}>{zh ? "选择账户和窗口" : "Choose account and window"}</Button>
          : <span>{t("usage.emptyHistory")}</span>)}
    </div> : <article className="qt-usage-chart-card">
      <header className="qt-usage-chart-head">
        <div className="qt-usage-title">
          <h2>{trendTitle}</h2>
          {unavailable > 0 && <Button variant="ghost" className="qt-usage-stale" disabled={markerDragActive} onClick={manage}>
            {zh ? `${unavailable} 个组合未显示` : `${unavailable} hidden`}
          </Button>}
          <div>{axes}{focusedHasLongGap ? ` · ${t("usage.gapLegend")}` : splitScopes.some(({split}) => split.bridges.length) ? ` · ${t("usage.shortGap")}` : ""}</div>
        </div>
        <div className="qt-usage-head-actions">
          <Tooltip text={t("usage.markerPlaceHint")} multiline>
            <Button icon={LocateFixed} variant="ghost" className="qt-usage-marker-toggle" aria-pressed={markerMode}
              aria-label={`${markerAction} · ${markers.length}/2`} disabled={markerDragActive} onClick={pressMarkerToggle}>{markerAction}</Button>
          </Tooltip>
          <IconButton icon={Trash2} label={t("usage.markerClearAll")} disabled={!markers.length || markerDragActive}
            onClick={() => { setMarkerMode(false); saveMarkers([]); }} />
          {!mobile && <div className="qt-usage-zoom">
            <IconButton icon={Minus} label={zh ? "缩小" : "Zoom out"} disabled={currentSpan >= totalSpan} onClick={() => zoom(1.5)} />
            <IconButton icon={Plus} label={zh ? "放大" : "Zoom in"} disabled={currentSpan <= minSpan} onClick={() => zoom(2/3)} />
          </div>}
          <Button icon={RotateCcw} className="qt-usage-reset" variant="ghost" aria-label={focusedId ? t("usage.resetFocus") : t("usage.resetView")}
            onClick={() => focusedId ? focus(null) : resetView()}>{zh ? "重置" : "Reset"}</Button>
        </div>
      </header>

      <div ref={setPlot} className={`qt-usage-chart-wrap ${isDragging ? "is-dragging" : ""}`}>
        <svg ref={svgRef} className="qt-usage-chart" viewBox={`0 0 ${chart.width} ${chart.height}`} role="group"
          aria-label={t("usage.comparisonChartLabel", { count: detailScopes.length })}
          onPointerLeave={() => { if (!mobile && !isDragging) setCursor(null); }}
          onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={endPointer} onPointerCancel={endPointer} onLostPointerCapture={endPointer}
          onDoubleClick={() => { if (!mobile && !markerMode) resetView(); }}>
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
            {detailScopes.map((scope) => <linearGradient key={scope.id} id={`qt-usage-shade-${scope.colorSlot}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0" stopColor={SERIES_COLORS[scope.colorSlot]} stopOpacity={focusedScope ? .22 : .11} />
              <stop offset="1" stopColor={SERIES_COLORS[scope.colorSlot]} stopOpacity="0" />
            </linearGradient>)}
          </defs>
          {yTicks.map((tick) => <line key={tick} className="qt-usage-grid-line" x1={chart.left} x2={chart.right} y1={chart.bottom - tick / 100 * plotHeight} y2={chart.bottom - tick / 100 * plotHeight} />)}{xTicks.map((tick) => <line key={tick} className="qt-usage-grid-line" x1={xOf(tick)} x2={xOf(tick)} y1={chart.top} y2={chart.bottom} />)}
          <g className={`qt-usage-axis qt-usage-axis-left ${absolutePresent ? "is-active" : ""}`}>{absolutePresent && yTicks.map((tick) => { const y = chart.bottom - tick / 100 * plotHeight; return <g key={tick}><line x1={chart.left - 7} x2={chart.left} y1={y} y2={y} /><text x={chart.left - 11} y={y + 4} textAnchor="end">{formatAxisNumber(absoluteScale.max * tick / 100)}</text></g>; })}</g>
          <g className={`qt-usage-axis qt-usage-axis-right ${percentPresent ? "is-active" : ""}`}>{percentPresent && yTicks.map((tick) => { const y = chart.bottom - tick / 100 * plotHeight; return <g key={tick}><line x1={chart.right} x2={chart.right + 7} y1={y} y2={y} /><text x={chart.right + 11} y={y + 4}>{tick}%</text></g>; })}</g>
          <g className="qt-usage-axis qt-usage-axis-bottom is-active">{xTicks.map((tick, index) => <text key={tick} x={xOf(tick)} y={chart.bottom + 24} textAnchor={index === 0 ? "start" : index === xTicks.length - 1 ? "end" : "middle"}>{axisFormatter.format(tick)}</text>)}</g>
          <g role="slider" className="qt-usage-inspect" tabIndex={0} aria-label={zh ? "移动图表游标，按回车放置定位线" : "Inspect time; Enter to set marker"}
            aria-valuemin={viewDomain[0]} aria-valuemax={viewDomain[1]} aria-valuenow={plotTime}
            aria-valuetext={dateFormatter.format(plotTime)}
            onFocus={() => { if (times.length && !cursor) setCursor({ timestamp: plotTime, dock: "top" }); }}
            onBlur={() => { if (!mobile) setCursor(null); }}
            onKeyDown={(event) => onChartKey(event)}>
            <rect x={chart.left} y={chart.top} width={plotWidth} height={plotHeight} fill="transparent" />
          </g>
          <g clipPath="url(#qt-usage-plot-clip)">
            {paired && <rect className="qt-usage-interval-shade" x={xOf(sorted[0])} y={chart.top} width={xOf(sorted[1]) - xOf(sorted[0])} height={plotHeight} />}
            {plottedScopes.map(({ scope, split, paths }) => {
              const showLongGaps = shouldShowFocusedGap(focusedId, scope.id);
              return <g key={scope.id} style={seriesStyle(scope.colorSlot)} className={focusedId === scope.id ? "is-focused" : ""}>
                {showLongGaps && split.gaps.map((gap) => {
                  const from = xOf(gap.from.timestamp);
                  const to = xOf(gap.to.timestamp);
                  return <g key={gap.from.timestamp}>
                    <rect x={from} y={chart.top} width={to - from} height={plotHeight} fill="url(#qt-usage-gap-fade)" />
                    <rect x={from} y={chart.top} width={to - from} height={plotHeight} fill="url(#qt-usage-gap-pattern)" opacity=".34" />
                    {[gap.from, gap.to].map((sample) => <circle key={sample.timestamp} className="qt-usage-gap-edge" cx={xOf(sample.timestamp)} cy={yOf(scope, sample.value)} r="4" />)}
                  </g>;
                })}
                {split.bridges.map(({from, to}) => <line key={from.timestamp} className="qt-usage-bridge"
                  x1={xOf(from.timestamp)} y1={yOf(scope, from.value)} x2={xOf(to.timestamp)} y2={yOf(scope, to.value)} />)}
                {paths.map(({ start, path, shade }) => {
                  if (!path) return null;
                  return <g key={start}>
                    <path fill={`url(#qt-usage-shade-${scope.colorSlot})`} d={shade} />
                    <path className="qt-usage-series" d={path} />
                  </g>;
                })}
                {isolatedUsageSamples(split).map((sample) => <circle key={sample.timestamp} className="qt-usage-endpoint" cx={xOf(sample.timestamp)} cy={yOf(scope, sample.value)} r="4" />)}
                {cursor && (() => {
                  const sample = nearestSample(scope, cursor.timestamp);
                  return sample && <circle className="qt-usage-hover-dot" cx={cursor.x} cy={yOf(scope, sample.value)} r="4" />;
                })()}
              </g>;
            })}
            {cursor && <line className="qt-usage-crosshair" x1={cursor.x} x2={cursor.x} y1={chart.top} y2={chart.bottom} />}
          </g>
          {markers.map((ts, index) => {
            if (ts < viewDomain[0] || ts > viewDomain[1]) return null;
            const x = xOf(ts);
            const center = paired ? Math.min(chart.width - 44, Math.max(44, (xOf(sorted[0]) + xOf(sorted[1])) / 2)) : x;
            const tight = paired && xOf(sorted[1]) - xOf(sorted[0]) < 44;
            const handleX = tight ? center + (ts === sorted[0] ? -22 : 22) : x;
            const name = markerLabel(ts);
            return <g key={index} className="qt-usage-marker">
              <path className="qt-usage-marker-line" d={`M ${handleX} 25 L ${x} ${chart.top} V ${chart.bottom}`} fill="none" />
              <g className="qt-usage-marker-handle" role="slider" tabIndex={0} aria-label={(zh ? "拖动定位线 " : "Move marker ") + name}
                aria-valuemin={viewDomain[0]} aria-valuemax={viewDomain[1]} aria-valuenow={ts} aria-valuetext={dateFormatter.format(ts)}
                onKeyDown={(event) => onChartKey(event, ts)} onPointerDown={(event) => startMarkerDrag(event, ts)}>
                <circle className="qt-usage-marker-hit" cx={handleX} cy={22} r={mobile ? 22 : 18} />
                <circle className="qt-usage-marker-dot" cx={handleX} cy={22} r={12} />
                <text x={handleX} y={26} textAnchor="middle">{name}</text>
              </g>
            </g>;
          })}
        </svg>
        {!mobile && cursor && <div className={`qt-usage-tooltip is-docked-${cursor.dock}`}
          style={{ left: `clamp(145px, ${cursor.x}px, 100% - 145px)` }}>
          <span className="qt-usage-tooltip-time">{dateFormatter.format(cursor.timestamp)}</span>
          {cursorRows.map(({ scope, sample }) => <div key={scope.id} className="qt-usage-tooltip-row" style={seriesStyle(scope.colorSlot)}>
            <i data-slot={scope.colorSlot} /><span>{scope.providerName} · {scope.name}</span><strong>{valueText(scope, sample)}</strong>
          </div>)}
        </div>}
      </div>
      <div className="qt-usage-readbar">
        {cursor ? dateFormatter.format(cursor.timestamp) : zh ? "各组合最新样本" : "Latest samples"}
        {focusedScope ? <Button variant="ghost" icon={X} onClick={() => focus(null)}>{zh ? "取消聚焦" : "Show all"}</Button>
          : !mobile && <span><ZoomIn size={14} />{currentSpan < totalSpan ? t("usage.dragHint") : t("usage.zoomHint")}</span>}
      </div>
      <div className={`qt-usage-cards ${mobile ? "qt-usage-mobile-readout" : ""}`} aria-live="polite">
        {cursorRows.map(({scope, sample}) => <button type="button" key={scope.id} className="qt-usage-reading"
          style={seriesStyle(scope.colorSlot)} aria-pressed={focusedId === scope.id}
          aria-label={`${focusedId ? (zh ? "取消聚焦" : "Clear focus") : (zh ? "聚焦" : "Focus")} ${seriesLabel(scope)}`}
          data-tooltip={seriesLabel(scope)} onClick={() => focus(toggleSeriesFocus(focusedId, scope.id))}>
          <span><i data-slot={scope.colorSlot} />{scope.providerName}</span>
          <small>{scope.name}</small>
          <strong>{valueText(scope, sample)}</strong>
        </button>)}
      </div>

      <section className="qt-usage-marker-readout">
        <div className="qt-usage-interval">
          <h3><Ruler size={18} />{zh ? "区间分析" : "Interval"}</h3>
          {paired && <span><Clock size={14} />{markerSpanText(sorted[1] - sorted[0], lang)}</span>}
          {sorted.map((ts) => {
            const offscreen = ts < viewDomain[0] || ts > viewDomain[1];
            return <span key={markerLabel(ts)} className={`qt-usage-marker-item ${offscreen ? "is-offscreen" : ""}`}
              data-tooltip={offscreen ? t("usage.markerOffscreen") : undefined} style={focusedScope ? seriesStyle(focusedScope.colorSlot) : undefined}>
              <b>{markerLabel(ts)}</b>
              <time dateTime={new Date(ts).toISOString()}>{dateFormatter.format(ts)}</time>
              {focusedScope && <strong className="qt-usage-marker-value">{valueText(focusedScope, nearestSample(focusedScope, ts))}</strong>}
              <button type="button" className="qt-usage-marker-remove" aria-label={`${t("usage.markerRemoveOne")} ${markerLabel(ts)}`}
                disabled={markerDragActive} onClick={() => saveMarkers(markers.filter((marker) => marker !== ts))}>
                <X size={14} aria-hidden="true" />
              </button>
            </span>;
          })}
          {!paired && <span>{markers.length ? (zh ? "再选一个时间点" : "Pick one more time") :
            markerMode ? (zh ? "在图中选择两个时间点" : "Choose two points") : (zh ? "用两条定位线测量消耗" : "Place two markers to measure usage")}</span>}
        </div>
        {sorted.some((ts) => ts < viewDomain[0] || ts > viewDomain[1]) && <span>{zh ? "定位线在视图外" : "Markers outside the view"}</span>}
        {!paired ? <div className="qt-usage-help"><LocateFixed size={17} />
          {markerMode ? (zh ? "吸附到附近样本，拖动 A、B 可微调。" : "Drag handles to adjust the snapped times.")
            : (zh ? "点击「定位线」，再在曲线上选取起点和终点。" : "Select Markers, then choose a start and end time.")}
        </div> : sorted[1] - sorted[0] < 60_000 ? <div className="qt-usage-help">{zh ? "请让两条定位线至少相隔 1 分钟。" : "Place the markers at least one minute apart."}</div>
        : !focusedScope ? <div className="qt-usage-cards">
          {detailScopes.map((scope) => {
            const [from, to] = sorted.map((ts) => nearestSample(scope, ts));
            const provider = providers.find((item) => item.id === scope.providerId);
            return <button type="button" key={scope.id} className="qt-usage-compare"
              aria-label={`${zh ? "分析" : "Analyze"} ${seriesLabel(scope)}`} onClick={() => focus(scope.id)}>
              <ProviderAvatar avatar={provider?.avatar} nativeId={provider?.kind.type === "native" ? provider.kind.provider : null} entryName={scope.providerName} />
              <span><small>{scope.providerName} · {scope.name}</small><b>
                {from && to ? `${valueText(scope, from)} → ${valueText(scope, to)}` : (zh ? "缺少端点" : "No samples")}
              </b></span>
              <ChevronRight size={14} />
            </button>;
          })}
        </div>
        : net == null || !breakdown || rate == null ? <div className="qt-usage-help">
          {zh ? "定位线附近没有可用样本，请移至有数据的时段。" : "No endpoint sample. Move the markers onto observed data."}
        </div> : <div className="qt-usage-results">
          <span className="qt-usage-marker-net-wrap"
            onMouseEnter={mobile ? undefined : openNetDetail}
            onMouseLeave={mobile ? undefined : () => netDetailHoverRef.current?.scheduleClose()}>
            {!mobile ? <span className="qt-usage-marker-net"
              tabIndex={0} role="button" aria-expanded={netDetailOpen}
              aria-describedby={netDetailOpen ? netDetailId : undefined}
              onFocus={openNetDetail} onBlur={closeNetDetail} onClick={toggleNetDetail}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") { event.preventDefault(); toggleNetDetail(); }
              }}>
              <small>{zh ? "净消耗" : "Net usage"}<Info size={14} /></small>
              <b>{markerNetText(net, focusedScope.metric, focusedScope.unit)}</b>
            </span> : <button type="button" className="qt-usage-marker-net qt-usage-marker-net-toggle qt-touch-inline"
              aria-expanded={netDetailOpen} aria-controls={netDetailId} aria-label={t("usage.markerNetDetailToggle")}
              onClick={() => setNetDetailOpen((value) => !value)}>
              <small>{zh ? "净消耗" : "Net usage"}<Info size={14} /></small>
              <b>{markerNetText(net, focusedScope.metric, focusedScope.unit)}</b>
            </button>}
            {netDetailOpen && !mobile && <span className="qt-usage-marker-net-detail is-popover" id={netDetailId} role="tooltip">
              {renderNetDetailRows(breakdown, focusedScope.metric, focusedScope.unit)}
            </span>}
          </span>
          <span><small>{zh ? "平均速率" : "Avg. rate"}</small><b>{markerRateText(rate, focusedScope.metric, focusedScope.unit)}</b></span>
          <span><small>{zh ? "峰值速率" : "Peak rate"}</small>
            <b>{peak ? markerRateText(peak.ratePerHour, focusedScope.metric, focusedScope.unit) : "—"}</b>
            {peak && <small>
              {Math.round((peak.to.timestamp - peak.from.timestamp) / focusedScope.bucketMs) > 2 && (zh ? "跨缺口 · " : "Gap · ")}
              {dateFormatter.formatRange(peak.from.timestamp, peak.to.timestamp)}
            </small>}
          </span>
          {netDetailOpen && mobile && <div className="qt-usage-marker-net-detail is-expanded" id={netDetailId}>
            {renderNetDetailRows(breakdown, focusedScope.metric, focusedScope.unit)}
          </div>}
        </div>}
      </section>
    </article>}
    {addDialogOpen && <UsageComparisonDialog candidates={candidates} selected={effectiveSelection}
      onClose={() => setAddDialogOpen(false)} onManage={manage}
      onSave={async (next) => { await saveSelection(next); focus(null); }} />}
  </section>;
}
