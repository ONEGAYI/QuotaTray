import { useMutation, useQueryClient } from "@tanstack/react-query";
import {
  ArrowUpRight,
  BookOpen,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  ClipboardCopy,
  Clock3,
  Ellipsis,
  Globe,
  KeyRound,
  Monitor,
  Pause,
  Pencil,
  Play,
  RefreshCw,
  TerminalSquare,
  Trash2,
  WifiOff,
} from "lucide-react";
import { memo, useEffect, useMemo, useState } from "react";
import { api } from "../api";
import {
  exactTime,
  kindLabel,
  relativeTime,
  remainingPercent,
  resetCountdown,
  windowShortLabel,
} from "../display";
import { useLang } from "../i18n";
import { usePeakFlipTick, useProviderQuery } from "../queries";
import type { DragHandleProps } from "../useCardDragSort";
import type { NativeMeta, ProviderEntry, QueryOutcome, SnapshotEntry } from "../types";
import {
  canCopyError,
  cardSamples,
  antigravityCliPath,
  antigravityQuerySource,
  deriveProviderCardState,
  errorCopyText,
  groupUsageByPool,
  hasPooledWindowMeta,
  primaryValue,
  resolveConsoleUrl,
  type UsagePoolItem,
} from "./providerCardView";
import { resolveGuideDoc } from "./guideIndex";
import { ProviderAvatar } from "./ProviderAvatar";
import { MobileQuotaWindow } from "./MobileQuotaWindow";
import {
  pricingModelChoices,
  resolveProviderPricingView,
  withProviderModel,
} from "./providerPricing";
import { formatPrice } from "./pricingDraft";
import { PricingProvenance } from "./PricingProvenance";
import {
  Badge,
  Button,
  ConfirmDialog,
  DropdownMenu,
  IconButton,
  MenuItem,
  SegmentedControl,
  Tooltip,
} from "./ui";

import { GuideDialog } from "./GuideDialog";

interface Props {
  entry: ProviderEntry;
  intervalMinutes: number;
  thresholdPercent: number;
  snapshot?: SnapshotEntry;
  nativeMeta?: NativeMeta;
  /** 是否渲染「访问控制台」直达入口（App 按 runtime 策略下发，两端
   *  启用；验证状态与平台差异见 AGENTS「移动端能力缺口追踪」）。 */
  consoleLink?: boolean;
  /** 移动端形态分流：Android 用 route 行 trailing 文字按钮（所有者
   *  定案），桌面保持名称行内迷你图标钮。 */
  mobile?: boolean;
  backendPolling?: boolean;
  outcome?: QueryOutcome;
  backendFetching?: boolean;
  onEdit: (entry: ProviderEntry, usageCurrency?: string) => void;
  /** 打开头像设置弹窗（头像悬浮齿轮 / Android 长按触发）。 */
  onEditAvatar?: (entry: ProviderEntry) => void;
  /** 拖拽把手事件（列表级排序状态机下发；缺省则不渲染把手）。 */
  dragHandleProps?: DragHandleProps;
  /** 让位偏移（px）：拖拽会话期间由父级下发，undefined = 常态无位移。 */
  dragShift?: number;
  /** 本卡片是拖拽源（跟手/落位中）：视觉浮起强化。 */
  isDragSource?: boolean;
}

/** Material Symbols `open_in_new`（Apache-2.0，fill 变体）：控制台直达
 *  图标，样式定案见 docs/specs/console-link-spec.md §2。 */
function ConsoleOpenIcon() {
  return (
    <svg
      viewBox="0 -960 960 960"
      width="16"
      height="16"
      fill="currentColor"
      aria-hidden="true"
    >
      <path d="M200-120q-33 0-56.5-23.5T120-200v-560q0-33 23.5-56.5T200-840h280v80H200v560h560v-280h80v280q0 33-23.5 56.5T760-120H200Zm188-212-56-56 372-372H560v-80h280v280h-80v-144L388-332Z" />
    </svg>
  );
}

/** memo：拖拽让位重渲染只触达位移变化的卡片——依赖调用方保持
 *  onEdit/dragHandleProps 等引用稳定（App useCallback + hook 内缓存）。 */
export const ProviderCard = memo(function ProviderCard({
  entry,
  intervalMinutes,
  thresholdPercent,
  snapshot,
  nativeMeta,
  consoleLink,
  mobile,
  backendPolling = !mobile,
  outcome,
  backendFetching = false,
  onEdit,
  onEditAvatar,
  dragHandleProps,
  dragShift,
  isDragSource,
}: Props) {
  const qc = useQueryClient();
  const { t, lang } = useLang();
  // 控制台直达 URL（自定义覆盖优先回退 native 预置）；策略关闭或无
  // URL 时为 null——卡片不渲染按钮（issue #59：不出无效链接）。
  const consoleUrl = consoleLink ? resolveConsoleUrl(entry, nativeMeta) : null;
  const openConsole = () => {
    // 打开失败可达（config.json 手工写入非法 URL 等）——走卡片
    // feedback 通道而非静默吞错
    if (consoleUrl) {
      void api.openConsoleUrl(consoleUrl).catch(() => setFeedback(t("card.consoleOpenFailed")));
    }
  };
  const query = useProviderQuery(entry.id, !backendPolling && entry.enabled, intervalMinutes);
  // 峰谷标签锚点：主窗开着跨过翻转点时以翻转事件驱动重算（#15）
  const peakTick = usePeakFlipTick();
  const [expanded, setExpanded] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [guideOpen, setGuideOpen] = useState(false);
  const [selectedPoolId, setSelectedPoolId] = useState("");
  const [feedback, setFeedback] = useState<string | null>(null);
  const refresh = useMutation({
    mutationFn: () => api.queryProvider(entry.id),
    onError: (error) => setFeedback(String(error)),
  });
  const fetching = backendPolling ? backendFetching || refresh.isPending : query.isFetching;
  useEffect(() => {
    if (!feedback) return;
    const timer = window.setTimeout(() => setFeedback(null), 4_000);
    return () => window.clearTimeout(timer);
  }, [feedback]);
  const view = deriveProviderCardState({
    enabled: entry.enabled,
    ...cardSamples(backendPolling ? outcome : query.data, snapshot),
    isFetching: fetching,
  });
  const configured = Boolean(entry.api_key_enc);
  const isAntigravity =
    entry.kind.type === "native" && entry.kind.provider === "antigravity";
  const antigravitySource = isAntigravity ? antigravityQuerySource(view.data) : null;
  const cliPath = antigravitySource === "cli" ? antigravityCliPath(view.data) : null;
  const isLastSource = view.kind === "snapshot" || view.kind === "stale" || view.kind === "disabled";
  const sourceTooltip = antigravitySource === "cli"
    ? cliPath
      ? t(isLastSource ? "card.sourceCliPathLast" : "card.sourceCliPath", { path: cliPath })
      : t(isLastSource ? "card.sourceCliLast" : "card.sourceCli")
    : antigravitySource === "desktop"
      ? t(isLastSource ? "card.sourceDesktopLast" : "card.sourceDesktop")
      : "";
  // CLI 凭据型 / 本机客户端型（订阅类）：凭据来自本机 CLI 或客户端，不存在「配置 key」概念
  const cliCredential =
    entry.kind.type === "native" && nativeMeta?.uses_cli_credentials === true;
  const guideDoc =
    entry.kind.type === "native" ? resolveGuideDoc(entry.kind.provider, lang) : null;
  const poolGroups = useMemo(
    () => groupUsageByPool(view.data, lang, isAntigravity),
    [view.data, lang, isAntigravity],
  );
  const hasPoolTabs = poolGroups.length > 1;
  const activePool =
    poolGroups.find((group) => group.poolId === selectedPoolId) ?? poolGroups[0];
  const activeItems = activePool?.items ?? [];
  const mainData = activeItems[0]?.data ?? view.data[0];
  const multiWindow = activeItems.length > 1;
  // 迁移的本机 AGY 条目保留原有池选择与单池布局；手机上的 AGY 查询走电脑快照。
  const mobileWindows = mobile && !isAntigravity && activeItems.length > 0;
  // 即使选中的池或单池返回只剩 1 个窗口，仍保留其周期（或池·周期）标签，不退化成笼统「剩余额度」
  const hasPoolMeta = isAntigravity && Boolean(mainData && hasPooledWindowMeta(mainData));
  const singleWindowLabel = hasPoolTabs
    ? (activeItems[0]?.windowLabel ??
      (mainData ? windowShortLabel(mainData.plan_name, 0, lang) : undefined))
    : hasPoolMeta && mainData
      ? windowShortLabel(mainData.plan_name, 0, lang)
      : undefined;
  const primary = primaryValue(mainData, lang, singleWindowLabel, entry.primary_metric);
  const mainReset = resetCountdown(mainData?.reset_at);
  const pricingView = resolveProviderPricingView(entry, nativeMeta, peakTick, mainData?.unit);
  const modelChoices = pricingModelChoices(
    nativeMeta?.pricing ?? null,
    nativeMeta?.custom_models ?? [],
    entry.pricing?.model,
  );
  const platformName = kindLabel(entry.kind, nativeMeta?.name, lang);
  // 头像解析收敛在 ProviderAvatar 组件内（条目覆盖 → 平台品牌图 → 首字母），
  // 这里只提供 native 维度
  const avatarNativeId = entry.kind.type === "native" ? entry.kind.provider : null;
  const explicitModelChoice = entry.pricing?.model
    ? modelChoices.find(
        (choice) => choice.modelId?.toLowerCase() === entry.pricing?.model?.toLowerCase(),
      )
    : undefined;
  const modelSelectValue = entry.pricing?.model
    ? explicitModelChoice?.value ?? `model:${entry.pricing.model}`
    : "default";
  const optionText = (choice: (typeof modelChoices)[number]) =>
    `${platformName} · ${choice.label}` +
    (choice.value === "default" ? t("pricing.presetDefault") : "") +
    (choice.source === "custom" ? ` · ${t("pricing.libraryModel")}` : "") +
    (choice.plan === "subscription" ? ` · ${t("pricing.subscriptionShort")}` : "") +
    (choice.status === "retired" ? ` · ${t("pricing.retiredTag")}` : "");
  // 收起态 select 只显示截断文字，悬停以选中项全文作 title
  const selectedTitle = explicitModelChoice
    ? optionText(explicitModelChoice)
    : (entry.pricing?.model ?? undefined);
  const hasImplicitDefaultChoice = modelChoices.some((choice) => choice.value === "default");
  const showModelSelect = modelChoices.length > (hasImplicitDefaultChoice ? 1 : 0);
  // 红色高亮（T-22 方向翻转）：剩余 ≤ 阈值触发，与后端 low_balance_breach
  // 同时机；算不出剩余百分比（null）视为永不触发（Infinity 占位）。
  const thresholdStates = view.data.map(
    (data) => (remainingPercent(data) ?? Infinity) <= thresholdPercent,
  );
  const overThreshold = thresholdStates[activeItems[0]?.index ?? 0] ?? false;
  const anyOverThreshold = thresholdStates.some(Boolean);

  const renderBalanceItems = (items: UsagePoolItem[]) =>
    items.map(({ data: item, index, windowLabel }) => {
      const itemValue = primaryValue(
        item,
        lang,
        windowLabel ?? windowShortLabel(item.plan_name, index, lang),
        entry.primary_metric,
      );
      const itemReset = resetCountdown(item.reset_at);
      return (
        <div className="qt-balance-item" key={item.plan_name ?? index}>
          <span>{itemValue.label}</span>
          <strong className={thresholdStates[index] ? "is-alert" : ""}>
            {itemReset && (
              <small
                className="qt-balance-reset"
                data-tooltip={t("card.resetIn", { time: itemReset })}
              >
                {itemReset}
              </small>
            )}
            {itemValue.unit && <small>{itemValue.unit}</small>}
            {itemValue.value}
          </strong>
        </div>
      );
    });

  const invalidate = () => {
    setFeedback(null);
    if (backendPolling) refresh.mutate();
    else void qc.invalidateQueries({ queryKey: ["provider", entry.id] });
  };

  const toggleEnabled = useMutation({
    networkMode: "always",
    mutationFn: () => api.upsertProvider({ ...entry, enabled: !entry.enabled }, null),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["providers"] });
      setFeedback(entry.enabled ? t("card.disabled") : t("card.enable"));
    },
    onError: (error) => setFeedback(String(error)),
  });

  // 条目级查询代理开关（chatgpt.com 等被墙站点用；端口在设置中统一配置）
  const toggleProxy = useMutation({
    networkMode: "always",
    mutationFn: () => api.upsertProvider({ ...entry, use_proxy: !entry.use_proxy }, null),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["providers"] });
      setFeedback(entry.use_proxy ? t("card.proxyOffFeedback") : t("card.proxyOnFeedback"));
    },
    onError: (error) => setFeedback(String(error)),
  });

  const refreshBusy = !entry.enabled || toggleEnabled.isPending || toggleProxy.isPending || fetching;
  const switchModel = useMutation({
    networkMode: "always",
    mutationFn: (choiceValue: string) => {
      const choice = modelChoices.find((item) => item.value === choiceValue);
      const modelId = choiceValue === "default"
        ? null
        : choice?.modelId ?? choiceValue.replace(/^model:/, "");
      return api.upsertProvider(withProviderModel(entry, modelId), null);
    },
    onSuccess: (_, choiceValue) => {
      void qc.invalidateQueries({ queryKey: ["providers"] });
      const choice = modelChoices.find((item) => item.value === choiceValue);
      setFeedback(t("card.modelChanged", { model: choice?.label ?? choiceValue }));
    },
    onError: (error) => setFeedback(t("card.modelChangeError", { msg: String(error) })),
  });

  const remove = useMutation({
    networkMode: "always",
    mutationFn: () => api.removeProvider(entry.id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["providers"] });
      setConfirmOpen(false);
    },
  });

  const statusBadge = (() => {
    switch (view.kind) {
      case "normal":
        return <Badge tone="success" dot>{t("card.normal")}</Badge>;
      case "snapshot":
        return <Badge tone="neutral" dot>{t("card.snapshot")}</Badge>;
      case "stale":
        return <Badge tone="warning" dot>{t("card.staleKeep")}</Badge>;
      case "transient":
        return <Badge tone="warning" dot>{t("card.network")}</Badge>;
      case "deterministic":
        return <Badge tone="danger" dot>{t("card.deterministic")}</Badge>;
      case "invalid":
        return <Badge tone="danger" dot>{t("card.invalid")}</Badge>;
      case "disabled":
        return <Badge tone="neutral" dot>{t("card.disabled")}</Badge>;
      case "loading":
        return <Badge tone="neutral" dot>{t("card.querying")}</Badge>;
      default:
        return <Badge tone="neutral">{t("card.noData")}</Badge>;
    }
  })();

  const timestamp = view.at ? relativeTime(view.at, lang) : null;
  const timestampLabel = view.kind === "stale" || view.kind === "snapshot"
    ? t("card.lastSuccess", { time: timestamp ?? "—" })
    : timestamp ?? t("card.neverSucceeded");
  const displayedError = view.kind === "invalid"
    ? `${t("card.invalidPrefix")}${view.errorMessage ?? t("card.noReason")}`
    : view.errorMessage;
  const copyable = canCopyError(view);
  const copyErrorInfo = () => {
    // clipboard 在异常环境（非安全上下文）可能为 undefined，显式给出失败反馈
    const clipboard = navigator.clipboard;
    if (!clipboard) {
      setFeedback(t("card.copyFailed"));
      return;
    }
    clipboard
      .writeText(errorCopyText(view))
      .then(() => setFeedback(t("card.copied")))
      .catch(() => setFeedback(t("card.copyFailed")));
  };

  return (
    <article
      data-card-id={entry.id}
      className={`qt-provider-card ${expanded ? "is-expanded" : ""} ${
        !entry.enabled ? "is-disabled" : ""
      } ${view.kind === "stale" || view.kind === "transient" ? "is-warning" : ""} ${
        anyOverThreshold ? "has-balance-alert" : ""
      } ${isDragSource ? "is-drag-source" : ""}`}
      style={dragShift !== undefined ? { transform: `translateY(${dragShift}px)` } : undefined}
    >
      {dragHandleProps && (
        <button
          type="button"
          className="qt-drag-handle"
          aria-label={t("card.dragHandle")}
          data-tooltip={t("card.dragHandleHint")}
          disabled={dragHandleProps.disabled}
          onPointerDown={dragHandleProps.onPointerDown}
          onKeyDown={dragHandleProps.onKeyDown}
        />
      )}
      <div className={mobileWindows ? "qt-provider-primary has-mobile-windows" : "qt-provider-primary"}>
        <div className="qt-provider-identity">
          <ProviderAvatar
            avatar={entry.avatar}
            nativeId={avatarNativeId}
            entryName={entry.name}
            platformName={platformName}
            className="qt-provider-avatar"
            mobile={mobile}
            onEdit={onEditAvatar ? () => onEditAvatar(entry) : undefined}
          />
          <div className="qt-provider-heading">
            <div className="qt-provider-name-row">
              <h2>{entry.name}</h2>
              {statusBadge}
              {antigravitySource && (
                <span
                  className="qt-provider-source is-multiline"
                  data-antigravity-source={antigravitySource}
                  data-tooltip={sourceTooltip}
                  aria-label={sourceTooltip}
                  tabIndex={0}
                >
                  {antigravitySource === "cli"
                    ? <TerminalSquare size={14} aria-hidden="true" />
                    : <Monitor size={14} aria-hidden="true" />}
                  {t(antigravitySource === "cli" ? "card.sourceCliShort" : "card.sourceDesktopShort")}
                </span>
              )}
              {/* 桌面：名称行内迷你图标钮；Android 改走 route 行 trailing
                  文字按钮（所有者定案，语义优先于纯图标），见下 */}
              {consoleUrl && !mobile && (
                <IconButton className="qt-console-btn" label={t("card.console")} onClick={openConsole}>
                  <ConsoleOpenIcon />
                </IconButton>
              )}
            </div>
            <div className="qt-provider-route">
              <span
                className="qt-provider-route-label is-multiline"
                data-tooltip={pricingView?.modelLabel ? `${platformName} · ${pricingView.modelLabel}` : platformName}
              >
                {platformName}
                {pricingView?.modelLabel ? ` · ${pricingView.modelLabel}` : ""}
              </span>
              {showModelSelect && (
                <Tooltip text={selectedTitle ?? ""} multiline>
                  <select
                    aria-label={t("card.switchModel")}
                    value={modelSelectValue}
                    disabled={switchModel.isPending}
                    onChange={(event) => {
                      setFeedback(null);
                      switchModel.mutate(event.target.value);
                    }}
                    className="qt-select qt-provider-model-select"
                  >
                    {!explicitModelChoice && entry.pricing?.model && (
                      <option value={`model:${entry.pricing.model}`}>{entry.pricing.model}</option>
                    )}
                    {!hasImplicitDefaultChoice && (
                      <option value="default">{t("pricing.noModel")}</option>
                    )}
                    {modelChoices.map((choice) => (
                      // option 悬停提示走原生 title：下拉列表项由 OS 渲染，CSS 气泡无法作用
                      <option key={choice.value} value={choice.value} title={optionText(choice)}>
                        {optionText(choice)}
                      </option>
                    ))}
                  </select>
                </Tooltip>
              )}
              {consoleUrl && mobile && (
                <button
                  type="button"
                  className="qt-console-text-btn"
                  aria-label={t("card.console")}
                  onClick={openConsole}
                >
                  {t("card.consoleShort")}
                  <ArrowUpRight size={16} aria-hidden="true" />
                </button>
              )}
            </div>
          </div>
        </div>

        {mobileWindows ? (
          <div className="qt-mobile-quota-windows">
            {activeItems.map(({ data, index }) =>
              <MobileQuotaWindow key={index} data={data} index={index} single={!multiWindow}
                metric={entry.primary_metric ?? "auto"} alert={thresholdStates[index]} />)}
          </div>
        ) : hasPoolTabs ? (
          <div className="qt-provider-balance-col">
            {poolGroups.length <= 5 ? (
              <SegmentedControl
                className="qt-provider-pool-tabs"
                compact
                ariaLabel={t("card.poolTabs")}
                value={activePool.poolId}
                options={poolGroups.map((group) => ({
                  value: group.poolId,
                  label: group.poolName,
                }))}
                onChange={setSelectedPoolId}
              />
            ) : (
              <select
                className="qt-select qt-provider-pool-select"
                aria-label={t("card.poolTabs")}
                value={activePool.poolId}
                onChange={(event) => setSelectedPoolId(event.target.value)}
              >
                {poolGroups.map((group) => (
                  <option key={group.poolId} value={group.poolId}>
                    {group.poolName}
                  </option>
                ))}
              </select>
            )}
            <div className={`qt-provider-balance ${multiWindow ? "is-multi" : ""}`}>
              {multiWindow ? (
                renderBalanceItems(activeItems)
              ) : (
                <>
                  <span>{primary.label}</span>
                  <strong className={overThreshold ? "is-alert" : ""}>
                    {mainReset && (
                      <small className="qt-balance-reset" data-tooltip={t("card.resetIn", { time: mainReset })}>
                        {mainReset}
                      </small>
                    )}
                    {primary.unit && <small>{primary.unit}</small>}
                    {primary.value}
                  </strong>
                </>
              )}
            </div>
          </div>
        ) : (
          <div className={`qt-provider-balance ${multiWindow ? "is-multi" : ""}`}>
            {multiWindow ? (
              renderBalanceItems(activeItems)
            ) : (
              <>
                <span>{primary.label}</span>
                <strong className={overThreshold ? "is-alert" : ""}>
                  {mainReset && (
                    <small className="qt-balance-reset" data-tooltip={t("card.resetIn", { time: mainReset })}>
                      {mainReset}
                    </small>
                  )}
                  {primary.unit && <small>{primary.unit}</small>}
                  {primary.value}
                </strong>
              </>
            )}
          </div>
        )}

        <div className="qt-provider-meta">
          <Tooltip text={view.at ? exactTime(view.at, lang) : timestampLabel}>
            <span className={view.kind === "stale" || view.kind === "transient" ? "is-warning" : ""}>
              {view.kind === "stale" || view.kind === "transient" ? (
                <WifiOff size={15} aria-hidden="true" />
              ) : timestamp ? (
                <CheckCircle2 size={15} aria-hidden="true" />
              ) : (
                <Clock3 size={15} aria-hidden="true" />
              )}
              {timestampLabel}
            </span>
          </Tooltip>
          {displayedError && guideDoc && !(mobile && isAntigravity) && (
            <button
              type="button"
              className="qt-guide-link qt-card-guide-btn"
              onClick={() => setGuideOpen(true)}
            >
              <BookOpen size={13} aria-hidden="true" />
              {t("card.setupGuideShort")}
            </button>
          )}
          <button
            type="button"
            className="qt-details-toggle"
            aria-expanded={expanded}
            onClick={() => setExpanded((value) => !value)}
          >
            {expanded ? t("card.collapse") : t("card.details")}
            {expanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
          </button>
        </div>
      </div>

      <div className="qt-provider-secondary">
        <div className="qt-provider-secondary-info">
          {!entry.enabled ? (
            <div className="qt-provider-security">
              <Pause size={15} aria-hidden="true" />
              {t("card.disabledNote")}
            </div>
          ) : pricingView ? (
            <>
              {pricingView.modelStatus === "retired" && (
                <Badge tone="warning">{t("pricing.retiredNote")}</Badge>
              )}
              <div className="qt-pricing-context">
                <span className={`qt-period-dot ${pricingView.period === "peak" ? "is-peak" : "is-offpeak"}`} />
                <span className={`qt-period-text ${pricingView.period === "peak" ? "is-peak" : "is-offpeak"}`}>
                  {pricingView.plan === "subscription"
                    ? pricingView.period === "peak"
                      ? t("card.subscriptionPeak")
                      : t("card.subscriptionOffPeak")
                    : pricingView.period === "peak"
                    ? t("card.periodPeak")
                    : t("card.periodOffPeak")}
                </span>
                {pricingView.plan === "pay_as_you_go" && pricingView.currency && (
                  <span>· {pricingView.currency} / {t("pricing.unitShort")}</span>
                )}
              </div>
              {pricingView.plan === "subscription" ? (
                <div className="qt-subscription-note">
                  <Badge tone="accent">{t("pricing.subscriptionShort")}</Badge>
                  <span>{t("pricing.subscriptionHint")}</span>
                </div>
              ) : pricingView.tier ? (
                <dl className="qt-provider-prices">
                  <div><dt>{t("pricing.hit")}</dt><dd>{formatPrice(pricingView.tier.cache_hit_input)}</dd></div>
                  <div><dt>{t("pricing.miss")}</dt><dd>{formatPrice(pricingView.tier.cache_miss_input)}</dd></div>
                  <div><dt>{t("pricing.out")}</dt><dd>{formatPrice(pricingView.tier.output)}</dd></div>
                </dl>
              ) : (
                <span>{t("pricing.unknownPrice")}</span>
              )}
              {(pricingView.modelStatus === "active" || pricingView.modelStatus === "retired") && (
                <PricingProvenance sourceUrls={pricingView.sourceUrls} verifiedAt={pricingView.verifiedAt} />
              )}
            </>
          ) : (
            <div className="qt-provider-security">
              <KeyRound size={15} aria-hidden="true" />
              {isAntigravity
                ? t(antigravitySource === "cli"
                    ? "card.antigravityCliMethod"
                    : antigravitySource === "desktop"
                      ? "card.clientCredential"
                      : "card.antigravityUnknownMethod")
                : cliCredential
                  ? t("card.cliCredential")
                  : configured
                    ? t("card.keyConfigured")
                    : t("card.keyMissing")}
              <span>·</span>
              {t("card.refreshEvery", { minutes: intervalMinutes })}
            </div>
          )}
          {view.data.length === 1 && mainData?.total != null && remainingPercent(mainData) == null && (
            <p className="qt-provider-total">
              {t("card.totalQuota", { total: mainData.total })}
            </p>
          )}
          {displayedError && (
            <>
              <p
                className={`qt-provider-error is-multiline ${
                  view.kind === "deterministic" || view.kind === "invalid" ? "is-danger" : ""
                }`}
                // 悬停显示完整报错（headline + 已脱敏 detail），与复制内容一致；
                // invalid 业务失效无 detail，文案已完整展示，不挂气泡
                data-tooltip={copyable ? errorCopyText(view) : undefined}
              >
                {displayedError}
                {copyable && (
                  <IconButton
                    icon={ClipboardCopy}
                    label={t("card.copyError")}
                    className="qt-provider-error-copy"
                    onClick={copyErrorInfo}
                  />
                )}
              </p>
              {guideDoc && !(mobile && isAntigravity) && (
                <div className="qt-provider-error-guide">
                  <Button
                    variant="secondary"
                    icon={BookOpen}
                    onClick={() => setGuideOpen(true)}
                  >
                    {t("card.viewSetupGuide")}
                  </Button>
                </div>
              )}
            </>
          )}
        </div>

        <div className="qt-provider-actions">
          <Button
            variant="ghost"
            icon={RefreshCw}
            aria-disabled={refreshBusy}
            onClick={() => { if (!refreshBusy) invalidate(); }}
          >
            {view.kind === "transient" ? t("card.retry") : t("card.refresh")}
          </Button>
          <Button
            variant="ghost"
            icon={entry.enabled ? Pause : Play}
            disabled={toggleEnabled.isPending || toggleProxy.isPending}
            onClick={() => {
              setFeedback(null);
              toggleEnabled.mutate();
            }}
          >
            {entry.enabled ? t("card.disable") : t("card.enable")}
          </Button>
          {!isAntigravity && (
            <Button
              variant="ghost"
              icon={Globe}
              className={entry.use_proxy ? "is-active" : undefined}
              disabled={toggleProxy.isPending || toggleEnabled.isPending}
              onClick={() => {
                setFeedback(null);
                toggleProxy.mutate();
              }}
            >
              {entry.use_proxy ? t("card.proxyOn") : t("card.proxyOff")}
            </Button>
          )}
          <Button variant="ghost" icon={Pencil} onClick={() => onEdit(entry, mainData?.unit)}>
            {t("card.edit")}
          </Button>
          <div className="qt-provider-menu-anchor">
            <IconButton
              icon={Ellipsis}
              label={t("card.more")}
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen((value) => !value)}
            />
            <DropdownMenu open={menuOpen} onClose={() => setMenuOpen(false)}>
              <MenuItem
                icon={Trash2}
                onClick={() => {
                  setFeedback(null);
                  setMenuOpen(false);
                  setConfirmOpen(true);
                }}
              >
                {t("card.remove")}
              </MenuItem>
            </DropdownMenu>
          </div>
        </div>
      </div>

      {(feedback || switchModel.isPending || fetching) && (
        <div className="qt-provider-feedback" role="status" aria-live="polite">
          {switchModel.isPending
            ? t("card.modelChanging")
            : fetching
              ? t("card.refreshing")
              : feedback}
        </div>
      )}

      <ConfirmDialog
        open={confirmOpen}
        title={t("card.removeTitle")}
        message={t("card.confirmRemove", { name: entry.name })}
        confirmLabel={t("card.remove")}
        cancelLabel={t("common.cancel")}
        pending={remove.isPending}
        onClose={() => setConfirmOpen(false)}
        onConfirm={() => remove.mutate()}
      />
      {guideOpen && guideDoc && (
        <GuideDialog lang={guideDoc.lang} docKey={guideDoc.key} onClose={() => setGuideOpen(false)} />
      )}
    </article>
  );
});
