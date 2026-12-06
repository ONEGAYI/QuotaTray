// 主窗口：供应商列表 + 添加/设置入口。
// 桌面主窗关闭即销毁，后台会话由 Rust 托管。
import { QueryClient, QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { Plus, Settings as SettingsIcon } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import { api } from "./api";
import { kindLabel } from "./display";
import { PortableInitGate } from "./components/PortableInitGate";
import { AccountCardsSkeleton, MainWindowSkeleton, parseBootSurfaceHints, UsageChartSkeleton } from "./components/Skeleton";
import { MainPanelTabs } from "./components/MainPanelTabs";
import { MobileBottomNavigation, MobileTopBar } from "./components/MobileChrome";
import { ProviderCard } from "./components/ProviderCard";
import type { SettingsTab } from "./components/settingsView";
import { TitleBar } from "./components/TitleBar";
import { useSessionMessages } from "./useSessionMessages";
import { LangProvider, useLang } from "./i18n";
import { ThemeProvider } from "./theme";
import {
  useBootState,
  useNativeMetas,
  useProviders,
  useProviderStates,
  useProviderStateEvents,
  useQueryingProviders,
  useRefreshNow,
  useSettings,
  useSnapshots,
} from "./queries";
import type { ProviderEntry } from "./types";
import { Button } from "./components/ui";
import { initialMainPanelState, reduceMainPanelTransition, type MainPanel } from "./mainPanelView";
import { useCardDragSort } from "./useCardDragSort";
import { runtimeUiPolicy, type RuntimePlatform } from "./runtimeView";

const queryClient = new QueryClient();
const UsageStatsPage = lazy(() => import("./components/UsageStatsPage").then((m) => ({ default: m.UsageStatsPage })));
const EditDialog = lazy(() => import("./components/EditDialog").then((m) => ({ default: m.EditDialog })));
const SettingsDialog = lazy(() => import("./components/SettingsDialog").then((m) => ({ default: m.SettingsDialog })));
const AvatarDialog = lazy(() => import("./components/AvatarDialog").then((m) => ({ default: m.AvatarDialog })));

function inOrder(rows: ProviderEntry[] | undefined, ids: string[] | null): ProviderEntry[] | undefined {
  if (!rows || !ids || rows.length !== ids.length) return rows;
  const byId = new Map(rows.map(p => [p.id, p]));
  const sorted = ids.map(id => byId.get(id));
  return sorted.every((p): p is ProviderEntry => p !== undefined) ? sorted : rows;
}

function AppInner({ platform, initialTab, instanceAlreadyRunning }: {
  platform: RuntimePlatform; initialTab: MainPanel; instanceAlreadyRunning?: boolean;
}) {
  const { t, lang } = useLang();
  const runtime = runtimeUiPolicy(platform);
  useRefreshNow(runtime.backendPolling);
  useEffect(() => {
    document.body.classList.toggle("qt-mobile-runtime", runtime.mobile);
    return () => document.body.classList.remove("qt-mobile-runtime");
  }, [runtime.mobile]);
  // 同机互斥提示：第二实例启动被 single-instance 拦截后聚焦本窗，
  // 顶部短暂 toast 让用户明白「为什么新点的没有打开」
  const [instanceToast, setInstanceToast] = useState(instanceAlreadyRunning ? 1 : 0);
  useEffect(() => {
    if (runtime.mobile) return;
    let active = true;
    // 事件只是唤醒信号。补读和事件竞争同一枚读清标志，启动状态已消费的提示不会重播。
    const consume = async () => {
      if (active && await api.takePendingInstanceNotice() && active) setInstanceToast((n) => n + 1);
    };
    const unlisten = listen("instance-already-running", () => { void consume().catch(console.error); });
    void unlisten.then(consume).catch(console.error);
    return () => { active = false; void unlisten.then((off) => off(), () => {}); };
  }, [runtime.mobile]);
  useEffect(() => {
    if (!instanceToast) return;
    const timer = window.setTimeout(() => setInstanceToast(0), 3000);
    return () => window.clearTimeout(timer);
  }, [instanceToast]);
  const qc = useQueryClient();
  const { isPageVisible, messages, messageSeen, onMessagesSeen, dismissMessage } = useSessionMessages(!runtime.mobile);
  const observe = runtime.backendPolling && isPageVisible;
  const subscribed = useProviderStateEvents(observe);
  const states = useProviderStates(subscribed);
  const querying = useQueryingProviders(observe);
  const providers = useProviders();
  const settings = useSettings();
  const hasAccounts = Boolean(providers.data?.length);
  const snapshots = useSnapshots(!runtime.backendPolling || (observe && hasAccounts && states.isPending));
  const waitingForSamples = runtime.backendPolling && hasAccounts
    && states.isPending && states.data == null && snapshots.isPending && snapshots.data == null;
  const loadingAccounts = (providers.isLoading && providers.data == null) || waitingForSamples;
  const nativeMetas = useNativeMetas();
  const [editOpen, setEditOpen] = useState(false);
  const [editing, setEditing] = useState<ProviderEntry | null>(null);
  const [editingCurrency, setEditingCurrency] = useState<string | undefined>();
  // 头像设置弹窗目标：非 null 即打开（与编辑弹窗互相独立，可各自开关）
  const [avatarTarget, setAvatarTarget] = useState<ProviderEntry | null>(null);
  // 头像弹窗的平台文案与品牌 id：一处算好再下发，避免在 JSX 里嵌套窄化
  const avatarNativeId =
    avatarTarget?.kind.type === "native" ? avatarTarget.kind.provider : null;
  const avatarPlatformName = avatarTarget
    ? kindLabel(
        avatarTarget.kind,
        avatarNativeId
          ? nativeMetas.data?.find((meta) => meta.id === avatarNativeId)?.name
          : undefined,
        lang,
      )
    : undefined;
  // 每次打开都递增：新增与编辑共用，取消后重开不残留上次中间态
  // （含 key 输入框——残留会导致"只想改名"的保存把放弃的 key 一并写入）
  const [dialogSeq, setDialogSeq] = useState(0);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // 设置页初始页签：消息卡片「查看更新」等入口需要直达特定页，
  // 每次打开消费一次（关闭后重置回默认 general）
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("general");
  const openSettingsAt = (tab: SettingsTab) => {
    setSettingsTab(tab);
    setSettingsOpen(true);
  };
  const [mainPanel, dispatchMainPanel] = useReducer(
    reduceMainPanelTransition,
    runtime.mobile ? "accounts" : initialTab,
    initialMainPanelState,
  );
  const selectPanel = (panel: MainPanel) => {
    if (panel === mainPanel.target) return;
    dispatchMainPanel({ type: "select", panel });
    if (!runtime.mobile) void api.setMainWindowTab(panel).catch((e) => console.warn("记录主窗口页签失败：", e));
  };

  const intervalMinutes = settings.data?.refresh_interval_minutes ?? 5;
  // T-21 起为剩余语义阈值（默认 20）；高亮方向翻转属 T-22，此处仅同步取值。
  const threshold = settings.data?.low_balance_remaining_percent ?? 20;

  const listRef = useRef<HTMLDivElement>(null);
  // providers 缓存只存已经读盘或写盘确认的顺序；拖动的乐观序是独立叠层。
  const [previewOrder, setPreviewOrder] = useState<string[] | null>(null);
  const [reorderFailed, setReorderFailed] = useState(false);
  const order = useRef({ submitted: 0, confirmed: 0, dragging: false, afterDrag: null as (() => void) | null });
  const displayed = useMemo(() => inOrder(providers.data, previewOrder), [providers.data, previewOrder]);
  const providerIds = useMemo(() => displayed?.map(p => p.id) ?? [], [displayed]);
  const commitDragOrder = useCallback((orderedIds: string[], baseIds: string[]) => {
    const seq = ++order.current.submitted;
    order.current.afterDrag = null;
    setReorderFailed(false);
    setPreviewOrder(orderedIds);
    const whenCurrentAndIdle = (apply: () => void) => {
      if (order.current.submitted !== seq) return;
      if (order.current.dragging) order.current.afterDrag = () => whenCurrentAndIdle(apply);
      else apply();
    };
    const save = runtime.mobile ? api.reorderProviders(orderedIds) : api.scheduleReorderProviders(orderedIds, baseIds);
    void save.then(() => {
      if (seq > order.current.confirmed) {
        order.current.confirmed = seq;
        qc.setQueryData<ProviderEntry[]>(["providers"], rows => inOrder(rows, orderedIds));
      }
      if (seq === order.current.submitted) setPreviewOrder(null);
    }, () => whenCurrentAndIdle(() => {
      setPreviewOrder(null); // 立即恢复最近确认序；CLI 可能在拖动期间另外改过磁盘。
      setReorderFailed(true);
      void api.listProviders().then(rows => whenCurrentAndIdle(() => {
        qc.setQueryData(["providers"], rows);
      }), () => { /* 补读失败时仍展示确认序和操作错误。 */ });
    }));
  }, [qc, runtime.mobile]);
  const dragSort = useCardDragSort({
    containerRef: listRef,
    ids: providerIds,
    onCommit: commitDragOrder,
    onDragChange: (active) => {
      order.current.dragging = active;
      if (!active) {
        const apply = order.current.afterDrag;
        order.current.afterDrag = null;
        apply?.();
      }
    },
  });
  const handleEdit = useCallback((provider: ProviderEntry, usageCurrency?: string) => {
    setEditing(provider);
    setEditingCurrency(usageCurrency);
    setDialogSeq((sequence) => sequence + 1);
    setEditOpen(true);
  }, []);

  // 头像入口（卡片悬浮齿轮 / Android 长按）：独立于编辑弹窗
  const handleEditAvatar = useCallback((provider: ProviderEntry) => {
    setAvatarTarget(provider);
  }, []);

  const openAdd = () => {
    setEditing(null);
    setEditingCurrency(undefined);
    setDialogSeq((sequence) => sequence + 1);
    setEditOpen(true);
  };

  return (
    <div className={`qt-app-shell ${runtime.mobile ? "is-mobile" : "is-desktop"}`}>
      {instanceToast > 0 && (
        <div className="qt-toast" role="status">{t("app.instanceRunning")}</div>
      )}
      {runtime.titleBar ? (
        <TitleBar
          messages={messages}
          messageSeen={messageSeen}
          onMessagesSeen={onMessagesSeen}
          onDismissMessage={dismissMessage}
        />
      ) : (
        <MobileTopBar
          addLabel={t("app.addAccount")}
          settingsLabel={t("app.settings")}
          onAdd={openAdd}
          onSettings={() => openSettingsAt("general")}
          messages={messages}
          messageSeen={messageSeen}
          onMessagesSeen={onMessagesSeen}
          onDismissMessage={dismissMessage}
          onViewUpdates={() => openSettingsAt("update")}
        />
      )}

      <main className="qt-main-content">
        <header className="qt-page-heading">
          <div>
            {!runtime.bottomNavigation && (
              <MainPanelTabs
                selected={mainPanel.target}
                accountsLabel={t("app.accounts")}
                usageLabel={t("app.usageStats")}
                ariaLabel={t("app.viewTabs")}
                onSelect={selectPanel}
              />
            )}
            <p>
              <span className="qt-page-status-dot" />
              {t("app.accountCount", { count: providers.data?.length ?? 0 })}
            </p>
          </div>
          {!runtime.mobile && <div className="qt-page-actions">
            <Button icon={SettingsIcon} onClick={() => setSettingsOpen(true)}>
              {t("app.settings")}
            </Button>
            <Button
              variant="primary"
              icon={Plus}
              onClick={openAdd}
            >
              {t("app.addAccount")}
            </Button>
          </div>}
        </header>

        <div
          id="qt-main-panel"
          className={`qt-main-panel is-${mainPanel.phase}`}
          role="tabpanel"
          aria-labelledby={`qt-tab-${mainPanel.visible}`}
          onAnimationEnd={(event) => {
            if (event.currentTarget === event.target) {
              dispatchMainPanel({ type: "animation-end" });
            }
          }}
        >
          {/* 切页保留卡片展开状态；Android 卡片同时持有前台轮询。 */}
          <div className={`qt-panel-page${!runtime.mobile && !loadingAccounts && providers.data != null ? " qt-skeleton-reveal" : ""}`} hidden={mainPanel.visible !== "accounts"}>
            {loadingAccounts && (
              runtime.mobile ? <div className="qt-loading-card">{t("app.loading")}</div>
                : <div role="status" aria-label={t("app.loading")} aria-busy="true"><AccountCardsSkeleton /></div>
            )}
            {reorderFailed && <p className="qt-inline-error" role="alert">{t("app.reorderFailed")}</p>}
            {providers.isError && (
              <p className="qt-inline-error">
                {t("app.configError", { msg: String(providers.error) })}
              </p>
            )}
            {providers.data != null && providers.data.length === 0 && (
              <div className="qt-empty-state">
                <p>{t("app.emptyTitle")}</p>
                <span>{t("app.emptyHint")}</span>
              </div>
            )}
            <div
              ref={listRef}
              className={`qt-provider-list${dragSort.active ? " is-drag-active" : ""}`}
            >
              {!waitingForSamples && (displayed ?? []).map((entry) => {
                const nativeProviderId =
                  entry.kind.type === "native" ? entry.kind.provider : undefined;
                return (
                  <ProviderCard
                    key={entry.id}
                    entry={entry}
                    intervalMinutes={intervalMinutes}
                    backendPolling={runtime.backendPolling}
                    outcome={states.data?.[entry.id]}
                    backendFetching={querying.has(entry.id)}
                    thresholdPercent={threshold}
                    snapshot={!runtime.backendPolling || states.data == null ? snapshots.data?.[entry.id] : undefined}
                    nativeMeta={
                      nativeProviderId
                        ? nativeMetas.data?.find((meta) => meta.id === nativeProviderId)
                        : undefined
                    }
                    consoleLink={runtime.consoleLink}
                    mobile={runtime.mobile}
                    onEdit={handleEdit}
                    onEditAvatar={handleEditAvatar}
                    dragHandleProps={dragSort.handleProps(entry.id)}
                    dragShift={
                      dragSort.active && entry.id !== dragSort.dragId
                        ? dragSort.shifts[entry.id] ?? 0
                        : undefined
                    }
                    isDragSource={entry.id === dragSort.dragId}
                  />
                );
              })}
            </div>
          </div>
          {mainPanel.visible === "usage" && (runtime.mobile || isPageVisible) && (
            <Suspense fallback={runtime.mobile ? null : <div className="qt-panel-page" role="status" aria-label={t("app.loading")} aria-busy="true"><UsageChartSkeleton /></div>}>
              <div className={`qt-panel-page${runtime.mobile ? "" : " qt-skeleton-reveal"}`}>
                <UsageStatsPage
                  providers={providers.data ?? []}
                  providersLoading={providers.isLoading}
                  providersError={providers.error}
                  mobile={runtime.mobile}
                />
              </div>
            </Suspense>
          )}
        </div>
      </main>

      {runtime.bottomNavigation && (
        <MobileBottomNavigation
          selected={mainPanel.target}
          accountsLabel={t("app.accounts")}
          usageLabel={t("app.usageStats")}
          ariaLabel={t("app.viewTabs")}
          onSelect={selectPanel}
        />
      )}

      {editOpen && (
        <Suspense fallback={null}>
          <EditDialog
            open
            initial={editing}
            usageCurrency={editingCurrency}
            mobile={runtime.mobile}
            onClose={() => setEditOpen(false)}
            key={`${editing?.id ?? "new"}-${dialogSeq}`}
          />
        </Suspense>
      )}
      {avatarTarget !== null && (
        <Suspense fallback={null}>
          <AvatarDialog
            open
            entryId={avatarTarget.id}
            entryName={avatarTarget.name}
            platformName={avatarPlatformName}
            nativeId={avatarNativeId}
            currentAvatar={avatarTarget.avatar}
            mobile={runtime.mobile}
            onClose={() => setAvatarTarget(null)}
            key={avatarTarget.id}
          />
        </Suspense>
      )}
      {settingsOpen && (
        <Suspense fallback={null}>
          <SettingsDialog
            open
            mobile={runtime.mobile}
            onClose={() => {
              setSettingsOpen(false);
              setSettingsTab("general");
            }}
            initialTab={settingsTab}
          />
        </Suspense>
      )}
    </div>
  );
}

/** 启动分支层：便携首启（portable.key 缺失）先渲染安全确认页，
 * 确认补齐后端后再挂载主界面（期间主界面 hooks 依赖 AppState，
 * 提前挂载只会得到整屏错误）。 */
function BootLayer() {
  const [bootHints] = useState(() => parseBootSurfaceHints(window.location.search));
  const boot = useBootState();
  const waiting = Boolean(boot.data?.pendingPortableInit || boot.data?.portableInitInProgress);
  const refetch = boot.refetch;
  useEffect(() => {
    if (!waiting) return;
    let active = true;
    const refresh = () => { if (active) void refetch(); };
    const stop = listen("portable-init-finished", refresh);
    // 补上首次读状态与监听注册之间已结束的初始化。
    void stop.then(refresh).catch(console.error);
    return () => { active = false; void stop.then(off => off(), () => {}); };
  }, [waiting, refetch]);
  if (boot.isLoading) return <MainWindowSkeleton tab={bootHints.tab} platform={bootHints.platform} />;
  if (waiting) {
    return <PortableInitGate inProgress={Boolean(boot.data?.portableInitInProgress)} onDone={() => void refetch()} />;
  }
  return <AppInner platform={boot.data?.platform ?? bootHints.platform} initialTab={bootHints.tab}
    instanceAlreadyRunning={boot.data?.instanceAlreadyRunning} />;
}

export default function App() {
  return (
    <QueryClientProvider client={queryClient}>
      <LangProvider>
        <ThemeProvider>
          <BootLayer />
        </ThemeProvider>
      </LangProvider>
    </QueryClientProvider>
  );
}
