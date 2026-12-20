// 主窗口：供应商列表 + 添加/设置入口。
// 桌面主窗关闭即销毁，后台会话由 Rust 托管。
import { QueryClient, QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { Plus, Settings as SettingsIcon } from "lucide-react";
import { type ReactNode, Suspense, useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import { api } from "./api";
import { kindLabel } from "./display";
import { PortableInitGate } from "./components/PortableInitGate";
import { AccountCardsSkeleton, MainWindowSkeleton, parseBootSurfaceHints, PanelPage, type PanelReveals, UsageChartSkeleton } from "./components/Skeleton";
import { MainPanelTabs } from "./components/MainPanelTabs";
import { MobileBottomNavigation, MobileTopBar } from "./components/MobileChrome";
import { FirstRun } from "./components/FirstRun";
import type { TrendWindow } from "./components/homeContext";
import { HomeDeck } from "./components/HomeDeck";
import { ProviderCard } from "./components/ProviderCard";
import { DesktopQuotas, useWebDav } from "./components/DesktopQuotas";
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
import { Button, DialogBody, DialogFrame } from "./components/ui";
import { lazyChunk } from "./components/ChunkErrorBoundary";
import { initialMainPanelState, reduceMainPanelTransition, type MainPanel } from "./mainPanelView";
import { useCardDragSort } from "./useCardDragSort";
import { runtimeUiPolicy, type RuntimePlatform } from "./runtimeView";

const queryClient = new QueryClient();
const UsageStatsPage = lazyChunk(async () => (await import("./components/UsageStatsPage")).UsageStatsPage);
const EditDialog = lazyChunk(async () => (await import("./components/EditDialog")).EditDialog);
const SettingsDialog = lazyChunk(async () => (await import("./components/SettingsDialog")).SettingsDialog);
const AvatarDialog = lazyChunk(async () => (await import("./components/AvatarDialog")).AvatarDialog);

function inOrder(rows: ProviderEntry[] | undefined, ids: string[] | null): ProviderEntry[] | undefined {
  if (!rows || !ids || rows.length !== ids.length) return rows;
  const byId = new Map(rows.map(p => [p.id, p]));
  const sorted = ids.map(id => byId.get(id));
  return sorted.every((p): p is ProviderEntry => p !== undefined) ? sorted : rows;
}

function AppInner({ platform, initialTab, reveals }: {
  platform: RuntimePlatform; initialTab: MainPanel; reveals: PanelReveals;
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
  const [instanceToast, setInstanceToast] = useState(0);
  useEffect(() => {
    if (runtime.mobile) return;
    let active = true;
    // 启动状态只读。监听注册后的补取与事件共用一枚原生读清标志。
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
  const order = useRef({ submitted: 0, confirmed: 0, dragging: false, reread: false, failed: false });
  const invalidateList = useCallback(() => {
    if (order.current.dragging) order.current.reread = true;
    else void qc.invalidateQueries({ queryKey: ["providers"] });
  }, [qc]);
  const providers = useProviders(invalidateList);
  const settings = useSettings();
  const desktopQuotas = useWebDav(runtime.mobile);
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
  const [avatarBusy, setAvatarBusy] = useState(false);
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
  const editGuard = useRef<(() => void | false) | null>(null);
  const [startAction, setStartAction] = useState<"pair" | "import">();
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
  const [trend, setTrend] = useState<{ id: string; target?: TrendWindow }>();
  const selectPanel = (panel: MainPanel, id?: string, target?: TrendWindow) => {
    if (panel === mainPanel.target) return;
    if (panel === "usage") setTrend(id ? { id, target } : undefined);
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
  const displayed = useMemo(() => inOrder(providers.data, previewOrder), [providers.data, previewOrder]);
  const providerIds = useMemo(() => displayed?.map(p => p.id) ?? [], [displayed]);
  const commitDragOrder = useCallback((orderedIds: string[], baseIds: string[]) => {
    const seq = ++order.current.submitted;
    order.current.failed = false;
    // 新提交接管乐观序；之前失败触发的在途读取不再有权覆盖其回执。
    void qc.cancelQueries({ queryKey: ["providers"] });
    setReorderFailed(false);
    setPreviewOrder(orderedIds);
    const save = runtime.mobile ? api.reorderProviders(orderedIds) : api.scheduleReorderProviders(orderedIds, baseIds);
    void save.then(() => {
      if (seq > order.current.confirmed) {
        order.current.confirmed = seq;
        qc.setQueryData<ProviderEntry[]>(["providers"], rows => inOrder(rows, orderedIds));
      }
      if (seq === order.current.submitted) setPreviewOrder(null);
    }, () => {
      if (seq !== order.current.submitted) return;
      if (order.current.dragging) order.current.failed = true;
      else {
        setPreviewOrder(null);
        setReorderFailed(true);
      }
      invalidateList();
    });
  }, [qc, runtime.mobile, invalidateList]);
  const dragSort = useCardDragSort({
    containerRef: listRef,
    ids: providerIds,
    onCommit: commitDragOrder,
    onDragChange: (active) => {
      order.current.dragging = active;
      if (active && qc.isFetching({ queryKey: ["providers"] })) {
        order.current.reread = true;
        void qc.cancelQueries({ queryKey: ["providers"] });
      } else if (!active) {
        if (order.current.failed) {
          order.current.failed = false;
          setPreviewOrder(null);
          setReorderFailed(true);
        }
        if (order.current.reread) {
          order.current.reread = false;
          invalidateList();
        }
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

  const loadingDialog = <DialogBody><p role="status" aria-busy="true">{t("app.loading")}</p></DialogBody>;
  const dialogError = (feedback: ReactNode) => <DialogBody>{feedback}</DialogBody>;
  const closeEdit = () => setEditOpen(false);
  const closeAvatar = () => setAvatarTarget(null);
  const closeSettings = () => { setStartAction(undefined); setSettingsOpen(false); setSettingsTab("general"); };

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
        {!runtime.mobile && <header className="qt-page-heading">
          <MainPanelTabs
            selected={mainPanel.target}
            accountsLabel={t("app.accounts")}
            usageLabel={t("app.usageStats")}
            ariaLabel={t("app.viewTabs")}
            onSelect={selectPanel}
          />
          <div className="qt-page-actions">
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
          </div>
        </header>}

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
          <PanelPage panel="accounts" reveals={reveals} loading={loadingAccounts} visible={mainPanel.visible === "accounts"}>
            {loadingAccounts && (
              <div role="status" aria-label={t("app.loading")} aria-busy="true">
                {waitingForSamples && <p>{t("app.accountCount", { count: providers.data?.length ?? 0 })}</p>}
                <AccountCardsSkeleton />
              </div>
            )}
            {reorderFailed && <p className="qt-inline-error" role="alert">{t("app.reorderFailed")}</p>}
            {providers.isError && (
              <div role="alert" className="qt-inline-error">
                {t("app.configError", { msg: String(providers.error) })}
                <Button disabled={providers.isFetching} onClick={() => void providers.refetch()}>{t("card.retry")}</Button>
              </div>
            )}
            {runtime.mobile && desktopQuotas.isError && !desktopQuotas.data && (
              <div role="alert" className="qt-inline-error">
                {lang === "zh" ? "无法读取电脑快照状态" : "Could not load desktop sync status"}
                <Button disabled={desktopQuotas.isFetching} onClick={() => void desktopQuotas.refetch()}>{t("card.retry")}</Button>
              </div>
            )}
            {runtime.mobile && <DesktopQuotas localCount={providers.data?.length ?? 0} />}
            {!loadingAccounts && !providers.isError && (!runtime.mobile || (desktopQuotas.isSuccess && desktopQuotas.data.enabled === false)) && providers.data?.length === 0 && (
              <FirstRun mobile={runtime.mobile} onAdd={openAdd} onSettings={() => {
                setStartAction(runtime.mobile ? "pair" : "import");
                openSettingsAt(runtime.mobile ? "network" : "data");
              }} />
            )}
            <HomeDeck visible={mainPanel.target === "accounts"} entries={waitingForSamples ? [] : displayed ?? []} onUsage={(id, target) => selectPanel("usage", id, target)}>
              <div
                ref={listRef}
                className={`qt-provider-list${dragSort.active ? " is-drag-active" : ""}`}
              >
                {!waitingForSamples && (inOrder(displayed, dragSort.settlingOrder) ?? []).map((entry) => {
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
            </HomeDeck>
          </PanelPage>
          {mainPanel.visible === "usage" && (runtime.mobile || isPageVisible) && (
            <Suspense fallback={<PanelPage panel="usage" reveals={reveals} loading>
              <div role="status" aria-label={t("app.loading")} aria-busy="true"><UsageChartSkeleton /></div>
            </PanelPage>}>
              <PanelPage panel="usage" reveals={reveals}>
                <UsageStatsPage
                  initialProviderId={trend?.id}
                  initialWindow={trend?.target}
                  onAddProvider={openAdd}
                  providers={providers.data ?? []}
                  providersLoading={providers.isLoading}
                  providersError={providers.error}
                  mobile={runtime.mobile}
                />
              </PanelPage>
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
        <DialogFrame key={`${editing?.id ?? "new"}-${dialogSeq}`} title={editing ? t("edit.titleEdit") : t("edit.titleAdd")}
          description={editing?.name ?? t("edit.descriptionAdd")} onClose={() => editGuard.current ? editGuard.current() : closeEdit()} closeLabel={t("titlebar.close")}
          size="lg" className="qt-dialog-edit">
          <Suspense fallback={loadingDialog}>
            <EditDialog chunkErrorFrame={dialogError} open initial={editing} usageCurrency={editingCurrency}
              mobile={runtime.mobile} closeGuard={editGuard} onClose={closeEdit} />
          </Suspense>
        </DialogFrame>
      )}
      {avatarTarget !== null && (
        <DialogFrame key={avatarTarget.id} title={t("avatar.title")} description={t("avatar.description", { name: avatarTarget.name })}
          onClose={() => { if (!avatarBusy) closeAvatar(); }} closeLabel={t("common.cancel")} className="qt-dialog-avatar">
          <Suspense fallback={loadingDialog}>
            <AvatarDialog chunkErrorFrame={dialogError} open entryId={avatarTarget.id} entryName={avatarTarget.name}
              platformName={avatarPlatformName} nativeId={avatarNativeId} currentAvatar={avatarTarget.avatar}
              mobile={runtime.mobile} busy={avatarBusy} setBusy={setAvatarBusy} onClose={closeAvatar} />
          </Suspense>
        </DialogFrame>
      )}
      {settingsOpen && (
        <DialogFrame title={t("settings.title")} description={t("settings.description")} onClose={closeSettings}
          closeLabel={t("titlebar.close")} className="qt-dialog-settings">
          <Suspense fallback={loadingDialog}>
            <SettingsDialog chunkErrorFrame={dialogError} open mobile={runtime.mobile} onClose={closeSettings} initialTab={settingsTab} initialAction={startAction} />
          </Suspense>
        </DialogFrame>
      )}
    </div>
  );
}

/** 启动分支层：便携首启（portable.key 缺失）先渲染安全确认页，
 * 确认补齐后端后再挂载主界面（期间主界面 hooks 依赖 AppState，
 * 提前挂载只会得到整屏错误）。 */
function BootLayer({ reveals }: { reveals: PanelReveals }) {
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
  if (boot.isLoading) return <MainWindowSkeleton tab={bootHints.tab} platform={bootHints.platform} reveals={reveals} />;
  if (waiting) {
    return <PortableInitGate inProgress={Boolean(boot.data?.portableInitInProgress)} onDone={() => void refetch()} />;
  }
  return <AppInner platform={boot.data?.platform ?? bootHints.platform} initialTab={bootHints.tab} reveals={reveals} />;
}

export default function App({ reveals: initial }: { reveals?: PanelReveals }) {
  const [reveals] = useState<PanelReveals>(() => initial ?? {});
  return (
    <QueryClientProvider client={queryClient}>
      <LangProvider>
        <ThemeProvider>
          <BootLayer reveals={reveals} />
        </ThemeProvider>
      </LangProvider>
    </QueryClientProvider>
  );
}
