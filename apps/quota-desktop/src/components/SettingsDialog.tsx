import { PrismSelect } from "./PrismSelect";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import {
  confirm as confirmDialog,
  save as saveDialog,
} from "@tauri-apps/plugin-dialog";
import {
  AlertCircle,
  AlertTriangle,
  Bell,
  BookOpen,
  ChevronRight,
  Monitor,
  Palette,
  RefreshCw,
  Check,
  Database,
  ExternalLink,
  FileDown,
  FileUp,
  FolderOpen,
  Globe,
  PackageCheck,
  SlidersHorizontal,
  Trash2,
} from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { api } from "../api";
import { WebDavSettings } from "./WebDavSettings";
import { relativeTime } from "../display";
import { useLang } from "../i18n";
import type { TextKey } from "../i18n";
import { useCatalogStatus, useGithubAuthStatus, useSettings, useUpdateState } from "../queries";
import type {
  CatalogStatus,
  DownloadProgress,
  ExportOptions,
  ImportOptions,
  ImportOutcome,
  ImportStrategyPayload,
  Settings,
} from "../types";
import {
  backgroundIntervalOptions,
  CATALOG_SCHEDULE_HINT_KEYS,
  catalogDescription,
  downloadPercent,
  formatDownloadProgress,
  resolveCatalogScheduleHint,
  resolveNotificationPermissionAction,
  resolveTabOnOpen,
  resolveUpdateAction,
  resolveUpdateError,
  resolveUpdateErrorDetail,
  resolveErrorDetailExpanded,
  resolveUpdateStatus,
  proxyHostFromInput,
  proxyPortFromInput,
  runtimeLabel,
  savedApkIsCurrent,
  shouldShowRateLimitLoginCta,
  SETTINGS_TAB_ORDER,
  type SettingsPage,
  type SettingsTab,
  thresholdCombinationValid,
} from "./settingsView";
import {
  defaultTransferFileName,
  ensureTransferExtension,
  transferErrorMessage,
} from "./configTransferView";
import { ClearConfigDialog } from "./ClearConfigDialog";
import { GithubAuthSection } from "./GithubAuthSection";
import { TransferExportDialog } from "./TransferExportDialog";
import { TransferImportDialog } from "./TransferImportDialog";
import { Button, DialogBody, DialogFrame, SettingRow, Switch } from "./ui";
import { AppearanceSettings } from "./SettingsDialogAppearance";
import { GuideDialog } from "./GuideDialog";
import { resolveGuideDoc } from "./guideIndex";
import { resolveSetting } from "../theme";
import { applyThemeTransition, originFromRect } from "../themeTransition";
import "../preferences.css";

interface Props {
  open: boolean;
  onClose: () => void;
  mobile?: boolean;
  /** 打开时定位到的页签（消息卡片「查看更新」直达更新页）；默认 general，
   * 每次打开消费一次。 */
  initialTab?: SettingsTab;
  initialAction?: "pair" | "import";
}

type TransferFeedback = {
  kind: "success" | "error";
  text: string;
  /** 降级明细文案（#130）：设置时已按场景解析好的双语句子。 */
  degradedTexts?: string[];
};

/** 导入成功反馈组装（#130，纯函数供测试）：计数口径 + 降级文案。
 *  比较组合写失败时成功文案改用 providers-only 变体——未落盘的计数
 *  不出现在「已生效」陈述里（由紧随的降级条说明），避免同一反馈区
 *  先报数再否认的自相矛盾。 */
export function resolveImportFeedback(
  outcome: ImportOutcome,
  strategy: ImportStrategyPayload,
  t: (key: TextKey, params?: Record<string, string | number>) => string,
): { text: string; degradedTexts: string[] } {
  const c = outcome.counts;
  const seriesDegraded = outcome.degraded.some((d) => d.kind === "usage_comparison");
  const text =
    strategy === "Overwrite"
      ? seriesDegraded
        ? t("settings.importSuccessOverwriteProviders", {
            providersAdded: String(c.providers_added),
          })
        : t("settings.importSuccessOverwrite", {
            providersAdded: String(c.providers_added),
            seriesAdded: String(c.series_added),
          })
      : seriesDegraded
        ? t("settings.importSuccessMergeProviders", {
            providersAdded: String(c.providers_added),
            providersSkipped: String(c.providers_skipped),
          })
        : t("settings.importSuccessMerge", {
            providersAdded: String(c.providers_added),
            providersSkipped: String(c.providers_skipped),
            seriesAdded: String(c.series_added),
            seriesSkipped: String(c.series_skipped),
          });
  const degradedTexts = outcome.degraded.map((d) =>
    d.kind === "history"
      ? t("settings.importDegradedHistory", { reason: d.reason })
      : t("settings.importDegradedUsageComparison", { reason: d.reason }),
  );
  return { text, degradedTexts };
}

/** 迁移反馈区（#130）：成功/错误文案 + 降级明细 warning 块（复用统计页
 *  部分失败的 qt-inline-warning 先例）。纯 props 展示，导出供
 *  renderToStaticMarkup 内容检查。 */
export function TransferFeedbackView({ feedback }: { feedback: TransferFeedback }) {
  return (
    <>
      <p className={feedback.kind === "success" ? "qt-settings-success" : "qt-inline-error"}>
        {feedback.text}
      </p>
      {feedback.degradedTexts && feedback.degradedTexts.length > 0 && (
        <div className="qt-inline-warning" style={{ display: "grid", gap: 4 }}>
          {feedback.degradedTexts.map((text) => (
            <p key={text}>{text}</p>
          ))}
        </div>
      )}
    </>
  );
}

/** 目录设置区块（#134）：自动更新开关行 + 目录状态行 + 跟随开关状态的
 *  周期口径小字。开关值与保存仍由父级 draft 管理（行为不变）；「立即
 *  更新」的 busy/结果反馈自持于此。导出为纯 props 子组件，供渲染
 *  内容检查（SettingsDialog.test.tsx，renderToStaticMarkup 直渲染）。 */
export function CatalogSettingsSection({
  mobile,
  autoUpdate,
  onAutoUpdateChange,
  catalogStatus,
}: {
  mobile: boolean;
  autoUpdate: boolean;
  onAutoUpdateChange: (value: boolean) => void;
  catalogStatus: CatalogStatus | undefined;
}) {
  const { t, lang } = useLang();
  const [catalogBusy, setCatalogBusy] = useState(false);
  const [catalogMessage, setCatalogMessage] = useState<string | null>(null);
  const hint = resolveCatalogScheduleHint({ enabled: autoUpdate, mobile });
  return (
    <>
      <SettingRow title={t("settings.catalogAutoUpdateTitle")} description={t("settings.catalogAutoUpdateHint")}>
        <Switch
          label={t("settings.catalogAutoUpdateTitle")}
          checked={autoUpdate}
          onChange={onAutoUpdateChange}
        />
      </SettingRow>
      <SettingRow
        title={t("settings.catalogTitle")}
        description={catalogDescription(catalogStatus, { lang, autoUpdate })}
      >
        <div style={{ display: "flex", flexDirection: "column", gap: 6, alignItems: "flex-end" }}>
          <Button
            type="button"
            variant="secondary"
            disabled={catalogBusy}
            onClick={() => {
              setCatalogBusy(true);
              setCatalogMessage(null);
              void api
                .catalogUpdate()
                .then((result) => {
                  if (result.result === "updated") {
                    setCatalogMessage(t("settings.catalogResultUpdated", { revision: String(result.revision) }));
                  } else if (result.result === "unchanged") {
                    setCatalogMessage(t("settings.catalogResultUnchanged", { revision: String(result.revision) }));
                  } else if (result.result === "busy") {
                    setCatalogMessage(t("settings.catalogResultBusy"));
                  } else {
                    setCatalogMessage(t("settings.catalogResultFailed", { msg: result.error ?? "" }));
                  }
                })
                .catch((e: unknown) => {
                  setCatalogMessage(t("settings.catalogResultFailed", { msg: String(e) }));
                })
                .finally(() => setCatalogBusy(false));
            }}
          >
            {catalogBusy ? t("settings.catalogUpdating") : t("settings.catalogUpdateNow")}
          </Button>
          {catalogMessage && <span className="qt-hint">{catalogMessage}</span>}
        </div>
      </SettingRow>
      {/* 周期口径小字（#134）：跟随开关状态二选一，紧跟目录状态行；
          复用设置页行间小字样式（qt-settings-manual-hint），不新增样式约定 */}
      <p className="qt-settings-manual-hint">{t(CATALOG_SCHEDULE_HINT_KEYS[hint])}</p>
    </>
  );
}

/** 更新错误提示条：承载后端错误文案、桌面悬停/移动点击详情，以及匿名 403 限流直达登录引导。
 *  纯 props 导出供渲染与交互契约测试。 */
export function UpdateErrorBanner({
  operationError,
  operationErrorDetail,
  mobile,
  errorDetailOpen,
  errorDetailBodyId,
  onToggleErrorDetail,
  showRateLimitLoginCta,
  rateLimitLoginPending = false,
  onRateLimitSignIn,
}: {
  operationError: string;
  operationErrorDetail: string | null;
  mobile: boolean;
  errorDetailOpen: boolean;
  errorDetailBodyId: string;
  onToggleErrorDetail: () => void;
  showRateLimitLoginCta: boolean;
  rateLimitLoginPending?: boolean;
  onRateLimitSignIn: () => void;
}) {
  const { t } = useLang();
  return (
    <p className="qt-inline-error">
      {operationError}
      {operationErrorDetail && !mobile && (
        <span
          className="qt-error-detail-icon is-multiline"
          data-tooltip={operationErrorDetail}
          aria-label={operationErrorDetail}
        >
          <AlertCircle size={13} aria-hidden="true" />
        </span>
      )}
      {operationErrorDetail && mobile && (
        <>
          <button
            type="button"
            className="qt-error-detail-toggle"
            aria-expanded={errorDetailOpen}
            aria-controls={errorDetailBodyId}
            aria-label={t("settings.errorDetail")}
            onClick={onToggleErrorDetail}
          >
            <AlertCircle size={13} aria-hidden="true" />
          </button>
          {errorDetailOpen && (
            <span id={errorDetailBodyId} className="qt-error-detail-body">
              {operationErrorDetail}
            </span>
          )}
        </>
      )}
      {showRateLimitLoginCta && (
        <span className="qt-rate-limit-cta">
          {" "}
          <button
            type="button"
            className="qt-inline-link"
            disabled={rateLimitLoginPending}
            onClick={onRateLimitSignIn}
          >
            {t("settings.githubAuthRateLimitCta")}
          </button>
        </span>
      )}
    </p>
  );
}

export function SettingsDialog({ open, onClose, mobile = false, initialTab = "general", initialAction }: Props) {
  const qc = useQueryClient();
  const { t, lang } = useLang();
  const settings = useSettings();
  const updateState = useUpdateState();
  const githubAuth = useGithubAuthStatus();
  const catalog = useCatalogStatus();
  const githubAuthRef = useRef<HTMLDivElement>(null);
  const [tab, setTab] = useState<SettingsPage>(initialTab);
  const [detail, setDetail] = useState(initialTab !== "general");
  const [guide, setGuide] = useState(false);
  const [pairOpen, setPairOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [draft, setDraft] = useState<Settings | null>(null);
  const ready = draft != null;
  useEffect(() => {
    setTab(current => resolveTabOnOpen<SettingsPage>(open, initialTab, current));
    setDetail(initialTab !== "general");
    setPairOpen(open && initialTab === "network" && initialAction === "pair");
  }, [open, initialTab, initialAction]);
  // 先挂载设置详情层，再打开导入层，保证 Android 返回栈顺序。
  useEffect(() => {
    setImportOpen(open && ready && initialTab === "data" && initialAction === "import");
  }, [open, ready, initialTab, initialAction]);
  const [downloadProgress, setDownloadProgress] = useState<DownloadProgress | null>(null);
  const [transferFeedback, setTransferFeedback] = useState<TransferFeedback | null>(null);
  /** 导出模态（T-16）：档位选择与口令校验在模态内完成，确认后才弹保存框。 */
  const [exportOpen, setExportOpen] = useState(false);
  /** 目录入口打开失败的就地反馈（成功时资源管理器弹出即反馈，无需文案）。 */
  const [dirOpenError, setDirOpenError] = useState<string | null>(null);
  /** 在资源管理器打开数据/日志目录（桌面专属入口，Android 不渲染）。 */
  const openDir = (which: "data" | "logs") => {
    setDirOpenError(null);
    const opening = which === "data" ? api.openDataDir() : api.openLogsDir();
    opening.catch((e: unknown) => {
      console.error("打开目录失败", e);
      setDirOpenError(t("settings.openDirFailed", { error: String(e) }));
    });
  };
  const [clearOpen, setClearOpen] = useState(false);
  /** Android：SAF 保存的 APK 位置（content:// URI，会话内存——后端状态表
   * 不记录，离开页面丢失后重下即可）。附带下载时的可用版本快照：
   * 版本不一致（重检测后发现新版本）时自动失效，同版本重复检测不清空，
   * 避免 18MB 白重下（2026-08-29 审查修复）。 */
  const [savedApk, setSavedApk] = useState<{ uri: string; version: string | null } | null>(null);
  /** Android：open_downloaded_apk 返回 false（系统无安装器）后的降级引导。 */
  const [installFallback, setInstallFallback] = useState(false);
  /** Android：授权页入口反馈——"unsupported" = API 26 以下无该设置页；
   * "error" = 桥故障（JNI/类加载失败等），两者的用户出路一致。 */
  const [consentFeedback, setConsentFeedback] = useState<"unsupported" | "error" | null>(null);
  /** Android：更新错误详情 disclosure（T-010）——悬停气泡在触摸端被全局
   * 禁用，详情经图标点击展开/收起；对话框关闭时回收获落态。 */
  const [errorDetailClicked, setErrorDetailClicked] = useState(false);
  const errorDetailBodyId = useId();
  useEffect(() => {
    if (!open) setErrorDetailClicked(false);
  }, [open]);

  const portableRun = updateState.data?.portable ?? false;
  const manualUpdateRun = updateState.data?.manual_update ?? portableRun;
  const baseline = useRef<Settings | null>(null);
  useEffect(() => {
    if (!open) baseline.current = null;
    if (open && settings.data) {
      // 便携形态钳制自启动为关：后端硬门禁拒绝开启，draft 与 UI/持久值
      // 保持一致（settings.json 手改为 true 的存量也在此归位）
      const next = { ...settings.data, autostart: portableRun ? false : settings.data.autostart };
      // 明暗即时保存、窗口恢复等会刷新缓存；仅带回真正改过的草稿字段。
      const previous = baseline.current;
      baseline.current = next;
      setDraft(current => {
        if (!current || !previous) return next;
        const edits = Object.entries(current).filter(([key, value]) =>
          key !== "theme" && !(portableRun && key === "autostart") && value !== previous[key as keyof Settings]);
        return { ...next, ...Object.fromEntries(edits) };
      });
    }
  }, [open, settings.data, portableRun]);

  useEffect(() => {
    if (open) {
      void qc.invalidateQueries({ queryKey: ["update-state"] });
      void qc.invalidateQueries({ queryKey: ["github-auth-status"] });
    }
  }, [open, qc]);

  useEffect(() => {
    if (!mobile) return;
    const unlisten = listen<DownloadProgress>("update-download-progress", (event) => {
      setDownloadProgress(event.payload);
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [mobile]);

  function closePage() {
    if (!mobile) return onClose();
    setDetail(false);
    setTab("general");
  }

  const save = useMutation({
    networkMode: "always",
    mutationFn: (value: Settings) => api.saveSettings(value),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["settings"] });
      void qc.invalidateQueries({ queryKey: ["provider"] });
      closePage();
    },
  });

  const mode = useMutation({
    networkMode: "always",
    mutationFn: (theme: string) => api.patchSettings({ theme }),
    onSuccess: (_, theme) => {
      qc.setQueryData<Settings>(["settings"], value => value && { ...value, theme });
    },
    onError: () => {
      const saved = qc.getQueryData<Settings>(["settings"]);
      if (saved) document.documentElement.classList.toggle("dark", resolveSetting(saved.theme) === "dark");
    },
  });

  const checkNow = useMutation({
    mutationFn: api.checkUpdateNow,
    onSuccess: () => {
      // 已保存 APK 的失效由版本快照对比自动处理（见 savedApk 注释），
      // 无条件清空会在同版本重检测时误伤 18MB 已下载产物
      setInstallFallback(false);
      void qc.invalidateQueries({ queryKey: ["update-state"] });
    },
  });

  const download = useMutation({
    mutationFn: () => api.downloadUpdate(setDownloadProgress),
    // 已下载路径由后端状态表记录，失效缓存即刷新出「立即安装」入口
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["update-state"] }),
  });

  /** Android：下载 APK 写入 SAF 位置（先经 saveDialog 拿 content:// URI）。 */
  const downloadToUri = useMutation({
    mutationFn: api.downloadUpdateToUri,
    onSuccess: (_data, path) => {
      setSavedApk({ uri: path, version: updateState.data?.available?.version ?? null });
      setInstallFallback(false);
    },
  });

  /** Android：以系统安装器打开已保存的 APK；false = 无安装器降级引导。 */
  const openApk = useMutation({
    networkMode: "always",
    mutationFn: api.openDownloadedApk,
    onSuccess: (dispatched) => {
      if (!dispatched) setInstallFallback(true);
    },
  });

  const install = useMutation({
    networkMode: "always",
    mutationFn: api.installUpdate,
    // 文件丢失等失败场景后端已清记录：刷新状态让按钮回到「下载安装包」
    onError: () => void qc.invalidateQueries({ queryKey: ["update-state"] }),
  });

  const startGithubOauth = useMutation({
    mutationFn: api.startGithubOauth,
    onSuccess: (next) => {
      qc.setQueryData(["github-auth-status"], next);
    },
  });

  const cancelGithubOauth = useMutation({
    networkMode: "always",
    mutationFn: api.cancelGithubOauth,
    onSuccess: (next) => {
      qc.setQueryData(["github-auth-status"], next);
    },
  });

  const logoutGithubOauth = useMutation({
    networkMode: "always",
    mutationFn: api.logoutGithubOauth,
    onSuccess: (next) => {
      qc.setQueryData(["github-auth-status"], next);
      void qc.invalidateQueries({ queryKey: ["update-state"] });
    },
  });

  const handleStartGithubOauth = () => {
    cancelGithubOauth.reset();
    logoutGithubOauth.reset();
    startGithubOauth.mutate();
  };

  const handleCancelGithubOauth = () => {
    startGithubOauth.reset();
    logoutGithubOauth.reset();
    cancelGithubOauth.mutate();
  };

  const handleLogoutGithubOauth = () => {
    startGithubOauth.reset();
    cancelGithubOauth.reset();
    logoutGithubOauth.mutate();
  };

  const handleRateLimitSignIn = () => {
    handleStartGithubOauth();
    githubAuthRef.current?.scrollIntoView?.({ behavior: "smooth", block: "nearest" });
  };

  /** Android 通知权限状态（消息中心二阶）：仅在移动端设置页打开时查询。
   * 不设 staleTime——用户可能经「去系统设置」手动改权限，返回应用后
   * （visibilitychange invalidate + 对话框重开）必须能取到新值。 */
  const notificationPermission = useQuery({
    networkMode: "always",
    queryKey: ["notification-permission"],
    queryFn: api.getNotificationPermission,
    enabled: mobile && open,
  });
  /** 请求通知运行时权限（弹系统对话框；结果即最新权限状态）。 */
  const requestNotification = useMutation({
    networkMode: "always",
    mutationFn: api.requestNotificationPermission,
    onSuccess: (permission) => {
      qc.setQueryData(["notification-permission"], permission);
    },
  });
  /** 跳系统「应用通知设置」页；false = 系统无该页面（API<26 文案引导）。 */
  const [openNotificationSettingsFailed, setOpenNotificationSettingsFailed] = useState(false);
  const openNotificationSettings = useMutation({
    networkMode: "always",
    mutationFn: api.openNotificationSettings,
    onSuccess: (dispatched) => {
      if (!dispatched) setOpenNotificationSettingsFailed(true);
    },
  });

  const exportConfiguration = useMutation({
    networkMode: "always",
    mutationFn: (vars: { path: string; options: ExportOptions }) =>
      api.exportConfiguration(vars.path, vars.options),
    onSuccess: (outcome, vars) => {
      // 历史读取失败不阻断导出（#130）：成功反馈照常，降级条补充说明
      setTransferFeedback({
        kind: "success",
        text: t("settings.exportSuccess", { path: vars.path }),
        degradedTexts: outcome.degraded.map((d) =>
          t("settings.exportDegradedHistory", { reason: d.reason }),
        ),
      });
    },
    onError: (error) => {
      setTransferFeedback({ kind: "error", text: transferErrorMessage(error) });
    },
  });

  const importConfiguration = useMutation({
    networkMode: "always",
    mutationFn: (vars: { path: string; options: ImportOptions }) =>
      api.importConfiguration(vars.path, vars.options),
    // 成功反馈按策略带新增/跳过计数（覆盖模无跳过概念，单独文案）；
    // 失败不落 transferFeedback——导入模态保持打开，错误由模态就地展示
    onSuccess: (outcome, vars) => {
      const { text, degradedTexts } = resolveImportFeedback(
        outcome,
        vars.options.strategy,
        t,
      );
      setTransferFeedback(
        degradedTexts.length > 0
          ? { kind: "success", text, degradedTexts }
          : { kind: "success", text },
      );
      void qc.invalidateQueries({ queryKey: ["providers"] });
      void qc.invalidateQueries({ queryKey: ["snapshots"] });
      void qc.invalidateQueries({ queryKey: ["native-metas"] });
    },
  });

  /** 导出模态确认后的执行段：弹系统保存框（取消即回到模态）→ 执行导出。
   *  档位选择与口令校验由 TransferExportDialog 完成，这里只拿最终 options。 */
  const runExport = async (options: ExportOptions): Promise<"saved" | "cancelled"> => {
    setTransferFeedback(null);
    // Android 的系统文档选择器按 MIME 类型过滤；tauri-plugin-dialog 仍复用
    // extensions 字段传递该值。桌面端继续使用真实扩展名。
    const path = await saveDialog({
      title: t("settings.exportDialogTitle"),
      defaultPath: defaultTransferFileName(new Date()),
      filters: [{
        name: t("settings.transferDialogFilter"),
        extensions: mobile ? ["application/octet-stream"] : ["qtray-export"],
      }],
    });
    if (!path) return "cancelled";
    const resolved = mobile ? path : ensureTransferExtension(path);
    await exportConfiguration.mutateAsync({ path: resolved, options });
    return "saved";
  };

  /** 导入模态确认后的执行段：模态只交付最终 path + options，成功反馈
   *  （新增/跳过计数）落在数据页 transferFeedback；失败 reject 由模态
   *  就地展示（弹窗不关）。 */
  const runImport = (path: string, options: ImportOptions): Promise<ImportOutcome> =>
    importConfiguration.mutateAsync({ path, options });

  // 安装会退出应用（NSIS 覆盖安装需先解锁自身文件），确认后再触发
  const beginInstall = async () => {
    const confirmed = await confirmDialog(t("settings.installConfirm"), {
      title: t("settings.installConfirmTitle"),
      kind: "info",
      okLabel: t("settings.installConfirmButton"),
      cancelLabel: t("common.cancel"),
    });
    if (confirmed) install.mutate();
  };

  /** Android 下载入口：SAF 保存对话框拿 content:// 位置，再交给后端
   * 下载写入（MIME 过滤与配置导出同模式；桌面不渲染此入口）。 */
  const beginDownloadApk = async () => {
    setInstallFallback(false);
    const uri = await saveDialog({
      title: t("settings.apkDialogTitle"),
      defaultPath: available?.asset_name ?? undefined,
      filters: [{
        name: t("settings.apkDialogFilter"),
        extensions: ["application/vnd.android.package-archive"],
      }],
    });
    if (uri) downloadToUri.mutate(uri);
  };

  // 手动检测口径的「进页自动检一次」：进入更新页且距上次检测超过
  // 5 分钟（core POLL_INTERVAL_MS 同款节流）时触发。仅移动端：移动端
  // 无调度器，这是更新信息的唯一自动刷新来源；桌面有轮询调度器，
  // 用户关闭「自动检测」开关的意图不能被进页检测违背（2026-08-29
  // 审查修复：此前无平台守卫，桌面关开关后 last_check 停更导致每次
  // 进页仍联网检测）
  useEffect(() => {
    if (!mobile || tab !== "update" || checkNow.isPending || downloadToUri.isPending) return;
    const last = updateState.data?.last_check ?? null;
    const elapsed = last ? Date.now() - last : Number.POSITIVE_INFINITY;
    if (elapsed >= 5 * 60 * 1000) checkNow.mutate();
    // updateState.data 变化会重触发；节流窗口内 last_check 已更新即停
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, updateState.data?.last_check]);

  if (!open) return null;
  if (!draft && settings.isError) return <DialogBody>
    <div role="alert" className="qt-inline-error">
      {lang === "zh" ? "无法读取设置" : "Could not load settings"}
      <Button disabled={settings.isFetching} onClick={() => void settings.refetch()}>{t("card.retry")}</Button>
    </div>
  </DialogBody>;
  if (!draft) return <DialogBody><p role="status" aria-busy="true">{t("app.loading")}</p></DialogBody>;
  const update = updateState.data;
  const available = update?.available ?? null;
  // 版本快照一致的已保存 APK 才可用（重检测出新版本自动失效）
  const savedApkUri = savedApkIsCurrent(savedApk, available?.version ?? null)
    ? savedApk.uri
    : null;
  const downloadedPath = update?.downloaded_path ?? null;
  const operationError = resolveUpdateError({
    checkError: checkNow.isError ? checkNow.error : null,
    downloadError: download.isError
      ? download.error
      : downloadToUri.isError
        ? downloadToUri.error
        : null,
    installError: install.isError
      ? install.error
      : openApk.isError
        ? openApk.error
        : null,
    backendError: update?.last_error,
    hasAvailable: Boolean(available),
  });
  const operationErrorDetail = resolveUpdateErrorDetail({
    operationError,
    backendError: update?.last_error,
    backendErrorDetail: update?.last_error_detail,
  });
  const errorDetailOpen = resolveErrorDetailExpanded(errorDetailClicked, operationErrorDetail);
  const showRateLimitLoginCta = shouldShowRateLimitLoginCta({
    operationError,
    lastErrorRateLimited: update?.last_error_rate_limited,
    authStatus: githubAuth.data,
  });
  const githubAuthError = startGithubOauth.isError
    ? String(startGithubOauth.error)
    : cancelGithubOauth.isError
      ? String(cancelGithubOauth.error)
      : logoutGithubOauth.isError
        ? String(logoutGithubOauth.error)
        : null;
  const githubAuthBusy =
    startGithubOauth.isPending || cancelGithubOauth.isPending || logoutGithubOauth.isPending;
  const updateStatus = resolveUpdateStatus({
    checking: checkNow.isPending,
    hasAvailable: Boolean(available),
    error: operationError,
  });
  const canDownload = Boolean(available?.downloadable);
  const downloading = download.isPending || downloadToUri.isPending;
  const updateAction = resolveUpdateAction({
    downloading,
    canDownload,
    hasDownloaded: downloadedPath != null,
    manualUpdate: manualUpdateRun,
    mobileSaved: mobile && savedApkUri != null,
  });
  const hasPrimaryUpdateAction =
    updateAction === "install" ||
    updateAction === "install-mobile" ||
    updateAction === "download";
  const percent = downloadProgress ? downloadPercent(downloadProgress) : null;

  const zh = lang === "zh";
  const sections = {
    general: [SlidersHorizontal, t("settings.tabGeneral"), zh ? "语言与自动刷新" : "Language and refresh"],
    appearance: [Palette, zh ? "外观" : "Appearance", zh ? "色谱、明暗与动效" : "Colors, mode and motion"],
    alerts: [Bell, zh ? "提醒" : "Alerts", zh ? "余额阈值与通知" : "Thresholds and notifications"],
    tray: [Monitor, zh ? "托盘" : "Tray", ""],
    network: [Globe, zh ? "网络与同步" : "Network & sync", zh ? "电脑配对与代理" : "Pairing and proxy"],
    data: [Database, t("settings.tabData"), zh ? "导入、导出与清空" : "Import, export and clear"],
    update: [PackageCheck, zh ? "更新与关于" : "Updates & about", "QuotaTray " + (update?.current_version ?? "")],
  } as const;
  const guideDoc = guide && resolveGuideDoc("webdav", lang);
  const nav = <nav className="qt-settings-nav qt-pref-nav" aria-label={t("settings.title")}>
    {mobile && <div className="qt-pref-hero">
      <div><h3>QuotaTray</h3><p>Android Preview</p></div>
      <span className="qt-pref-lens" aria-hidden="true" />
    </div>}
    {SETTINGS_TAB_ORDER.filter(id => !mobile || id !== "tray").map(id => {
      const [Icon, label, hint] = sections[id];
      return <button type="button" key={id} aria-label={label}
        aria-current={!mobile && tab === id ? "page" : undefined}
        onClick={() => { setTab(id); setDetail(true); }}>
        <Icon size={18} aria-hidden="true" />
        <span>{label}{mobile && <small>{hint}</small>}</span>
        {mobile && <ChevronRight size={16} aria-hidden="true" />}
      </button>;
    })}
    <button type="button" className="qt-pref-guides" onClick={() => setGuide(true)}>
      <BookOpen size={18} aria-hidden="true" />{zh ? "配置教程" : "Setup guides"}
    </button>
    {guideDoc && <GuideDialog lang={guideDoc.lang} docKey={guideDoc.key} onClose={() => setGuide(false)} />}
  </nav>;
  if (mobile && !detail) return <DialogBody>
    <div className="qt-pref-index">{nav}</div>
  </DialogBody>;

  const body = (
    <DialogBody
      footer={
        tab === "data" ? (
          <Button onClick={closePage}>{t("titlebar.close")}</Button>
        ) : tab === "appearance" ? (
          <Button disabled={mode.isPending} onClick={closePage}>{t("common.close")}</Button>
        ) : (
          <>
            <Button disabled={save.isPending} onClick={() => {
              if (mobile) setDraft(baseline.current);
              closePage();
            }}>{t("common.cancel")}</Button>
            <Button
              variant="primary"
              disabled={
                save.isPending || mode.isPending ||
                !thresholdCombinationValid(
                  draft.low_balance_remaining_percent,
                  draft.balance_recovery_threshold_percent,
                )
              }
              onClick={() => save.mutate({ ...draft, theme: settings.data?.theme ?? draft.theme })}
            >
              {save.isPending ? t("common.saving") : t("settings.save")}
            </Button>
          </>
        )
      }
    >
      <div className={mobile ? "qt-pref-detail" : "qt-settings-layout qt-pref-layout"}>
        {!mobile && nav}
        <div key={tab} className="qt-settings-content qt-pref-content">
          {!mobile && <h2>{sections[tab][1]}</h2>}
          {tab !== "alerts" && !thresholdCombinationValid(
            draft.low_balance_remaining_percent, draft.balance_recovery_threshold_percent,
          ) && <button type="button" className="qt-inline-error" onClick={() => setTab("alerts")}>
            {t("settings.recoveryThresholdConflict")} →
          </button>}
          {tab === "general" ? (
            <>
              <SettingRow title={t("settings.intervalTitle")} description={t("settings.intervalHint")}>
                <div className="qt-number-control">
                  <input
                    className="qt-input"
                    type="number"
                    min={1}
                    max={1440}
                    step={1}
                    aria-label={t("settings.intervalTitle")}
                    value={draft.refresh_interval_minutes}
                    onChange={(event) =>
                      setDraft({ ...draft, refresh_interval_minutes: Number(event.target.value) })
                    }
                  />
                  <span>{t("settings.minuteUnit")}</span>
                </div>
              </SettingRow>
              <SettingRow title={t("titlebar.language")} description={mobile ? t("settings.mobileLanguageHint") : ""}>
                <PrismSelect
                  className="qt-select"
                  aria-label={t("titlebar.language")}
                  value={draft.language}
                  onChange={(event) => setDraft({ ...draft, language: event.target.value })}
                >
                  <option value="zh">{t("settings.langZh")}</option>
                  <option value="en">{t("settings.langEn")}</option>
                  <option value="system">{t("settings.langSystem")}</option>
                </PrismSelect>
              </SettingRow>
              {!mobile && <SettingRow
                title={t("settings.autostart")}
                description={portableRun ? t("settings.autostartPortableHint") : t("settings.autostartHint")}
              >
                <Switch
                  label={t("settings.autostart")}
                  checked={portableRun ? false : draft.autostart}
                  disabled={portableRun}
                  onChange={(autostart) => setDraft({ ...draft, autostart })}
                />
              </SettingRow>}
              {mobile && (
                <SettingRow
                  title={t("settings.backgroundRefreshTitle")}
                  description={t("settings.backgroundRefreshHint")}
                >
                  <div className="qt-number-control">
                    <Switch
                      label={t("settings.backgroundRefreshTitle")}
                      checked={draft.background_refresh_enabled}
                      onChange={(background_refresh_enabled) =>
                        setDraft({ ...draft, background_refresh_enabled })
                      }
                    />
                    {draft.background_refresh_enabled && (
                      <PrismSelect
                        className="qt-select"
                        aria-label={t("settings.backgroundIntervalTitle")}
                        value={draft.background_refresh_interval_minutes}
                        onChange={(event) =>
                          setDraft({
                            ...draft,
                            background_refresh_interval_minutes: Number(event.target.value),
                          })
                        }
                      >
                        {backgroundIntervalOptions().map((option) => (
                          <option key={option.minutes} value={option.minutes}>
                            {option.kind === "minutes"
                              ? t("settings.minutes", { minutes: String(option.unit) })
                              : t("settings.backgroundIntervalHours", {
                                  hours: String(option.unit),
                                })}
                          </option>
                        ))}
                        {/* 手改 settings.json 落进区间内非档位值（sanitize 只
                            clamp 不吸附档位）时补显当前值，受控 select 不空白 */}
                        {!backgroundIntervalOptions().some(
                          (option) => option.minutes === draft.background_refresh_interval_minutes,
                        ) && (
                          <option value={draft.background_refresh_interval_minutes}>
                            {t("settings.minutes", {
                              minutes: String(draft.background_refresh_interval_minutes),
                            })}
                          </option>
                        )}
                      </PrismSelect>
                    )}
                  </div>
                </SettingRow>
              )}
            </>
          ) : tab === "appearance" ? (
            <>
              <AppearanceSettings theme={settings.data?.theme ?? draft.theme} busy={mode.isPending}
                onTheme={theme => {
                  if (theme === settings.data?.theme || mode.isPending) return;
                  const rect = document.querySelector(".qt-pref-control button:focus")?.getBoundingClientRect();
                  const origin = originFromRect(rect ?? null, { width: innerWidth, height: innerHeight });
                  applyThemeTransition(resolveSetting(theme), origin, () => mode.mutate(theme));
                }} />
              {mode.isError && <p className="qt-inline-error" role="alert">{String(mode.error)}</p>}
            </>
          ) : tab === "alerts" ? (
            <>
              <SettingRow title={t("settings.thresholdTitle")} description={t("settings.thresholdHint")}>
                <div className="qt-number-control">
                  <input
                    className="qt-input"
                    type="number"
                    min={0}
                    max={100}
                    step={1}
                    aria-label={t("settings.thresholdTitle")}
                    value={draft.low_balance_remaining_percent}
                    onChange={(event) =>
                      setDraft({ ...draft, low_balance_remaining_percent: Number(event.target.value) })
                    }
                  />
                  <span>%</span>
                </div>
              </SettingRow>
              <SettingRow
                title={t("settings.recoveryThresholdTitle")}
                description={t("settings.recoveryThresholdHint")}
              >
                <div className="qt-number-control">
                  <input
                    className="qt-input"
                    type="number"
                    min={0}
                    max={100}
                    step={1}
                    aria-label={t("settings.recoveryThresholdTitle")}
                    value={draft.balance_recovery_threshold_percent}
                    onChange={(event) =>
                      setDraft({
                        ...draft,
                        balance_recovery_threshold_percent: Number(event.target.value),
                      })
                    }
                  />
                  <span>%</span>
                </div>
              </SettingRow>
              {!thresholdCombinationValid(
                draft.low_balance_remaining_percent,
                draft.balance_recovery_threshold_percent,
              ) && (
                <p className="qt-inline-error" role="alert">
                  {t("settings.recoveryThresholdConflict")}
                </p>
              )}
              <SettingRow
                title={t("settings.notificationsTitle")}
                description={t("settings.notificationsHint")}
              >
                <Switch
                  label={t("settings.notificationsTitle")}
                  checked={draft.notifications_enabled}
                  onChange={(notifications_enabled) =>
                    setDraft({ ...draft, notifications_enabled })
                  }
                />
              </SettingRow>
              {mobile && draft.notifications_enabled && (
                <SettingRow
                  title={t("settings.notificationPermissionTitle")}
                  description={
                    notificationPermission.data === "granted"
                      ? t("settings.notificationPermissionGranted")
                      : openNotificationSettingsFailed
                        ? t("settings.notificationOpenSettingsFailed")
                        : t("settings.notificationPermissionMissing")
                  }
                >
                  {resolveNotificationPermissionAction({
                    mobile,
                    notificationsEnabled: draft.notifications_enabled,
                    permission: notificationPermission.data ?? null,
                  }) === "request" && (
                    <Button
                      variant="secondary"
                      disabled={requestNotification.isPending}
                      onClick={() => requestNotification.mutate()}
                    >
                      {t("settings.notificationRequest")}
                    </Button>
                  )}
                  {resolveNotificationPermissionAction({
                    mobile,
                    notificationsEnabled: draft.notifications_enabled,
                    permission: notificationPermission.data ?? null,
                  }) === "open-settings" && (
                    <Button
                      variant="secondary"
                      disabled={openNotificationSettings.isPending}
                      onClick={() => {
                        // 先清历史失败标记：上次跳转失败不延续到本次点击
                        setOpenNotificationSettingsFailed(false);
                        openNotificationSettings.mutate();
                      }}
                    >
                      {t("settings.notificationOpenSettings")}
                    </Button>
                  )}
                </SettingRow>
              )}
            </>
          ) : tab === "tray" ? (
            <>
              {!mobile && <SettingRow title={t("settings.ringUnits")} description={t("settings.ringUnitsHint")}>
                <input
                  className="qt-input"
                  type="number"
                  min={1}
                  step="any"
                  aria-label={t("settings.ringUnits")}
                  value={draft.ring_units_per_circle}
                  onChange={(event) =>
                    setDraft({ ...draft, ring_units_per_circle: Number(event.target.value) })
                  }
                />
              </SettingRow>}
              {!mobile && <SettingRow
                title={t("settings.hoverPanelMode")}
                description={t("settings.hoverPanelModeHint")}
              >
                <PrismSelect
                  className="qt-select"
                  // SettingRow 的标题不是 <label>：补可访问名称，读屏能报出设置项
                  aria-label={t("settings.hoverPanelMode")}
                  value={draft.hover_panel_mode}
                  onChange={(event) =>
                    setDraft({
                      ...draft,
                      hover_panel_mode: event.target.value as Settings["hover_panel_mode"],
                    })
                  }
                >
                  <option value="multi">{t("settings.hoverPanelModeMulti")}</option>
                  <option value="single">{t("settings.hoverPanelModeSingle")}</option>
                </PrismSelect>
              </SettingRow>}
            </>
          ) : tab === "update" ? (
            <>
              <div aria-busy={checkNow.isPending} className={`qt-update-status ${
                updateStatus === "error"
                  ? "has-error"
                  : updateStatus === "available"
                    ? "has-update"
                    : "is-current"
              }`}>
                <span className="qt-update-status-icon">
                  {checkNow.isPending
                    ? <RefreshCw size={18} className="qt-pref-spin" aria-hidden="true" />
                    : updateStatus === "error"
                    ? <AlertTriangle size={17} aria-hidden="true" />
                    : <Check size={17} aria-hidden="true" />}
                </span>
                <div>
                  <h3>
                    {updateStatus === "checking"
                      ? t("settings.checking")
                      : updateStatus === "available" && available
                        ? t("settings.updateAvailable", { version: available.version })
                        : updateStatus === "error"
                          ? t("settings.updateCheckFailed")
                          : t("settings.upToDate")}
                  </h3>
                  <p>
                    {[
                      `QuotaTray ${update?.current_version ?? "…"}`,
                      runtimeLabel(update?.platform, update?.portable, t("settings.portableTag")),
                      update?.last_check
                        ? relativeTime(update.last_check, lang)
                        : t("settings.neverChecked"),
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </p>
                </div>
                <Button
                  variant={hasPrimaryUpdateAction ? "primary" : undefined}
                  disabled={checkNow.isPending || downloading || install.isPending || openApk.isPending}
                  onClick={() => {
                    if (updateAction === "install-mobile") {
                      // Android：content URI 留存前端会话，拉起系统安装器
                      // 由用户确认（Ok(false) 时降级手动引导）。清其余槽位
                      // 错误，避免旧失败残留误导本次操作
                      checkNow.reset();
                      downloadToUri.reset();
                      if (savedApkUri) openApk.mutate(savedApkUri);
                      return;
                    }
                    if (updateAction === "open-dir") {
                      // 便携 v1 手动更新引导：打开下载目录，由用户退出
                      // 应用后解压覆盖（zip 不是安装包，不自动运行）
                      void api.openUpdateDir().catch((e) =>
                        console.error("打开下载目录失败", e),
                      );
                      return;
                    }
                    if (updateAction === "install") {
                      download.reset();
                      checkNow.reset();
                      void beginInstall();
                      return;
                    }
                    setDownloadProgress(
                      mobile && updateAction === "download"
                        ? {
                            downloaded_bytes: 0,
                            total_bytes: available?.asset_size ?? null,
                            bytes_per_second: 0,
                          }
                        : null,
                    );
                    if (updateAction === "download") {
                      checkNow.reset();
                      install.reset();
                      // 移动端三槽位（桌面槽位以外的 Android 变体）同批清理
                      downloadToUri.reset();
                      openApk.reset();
                      if (mobile) {
                        void beginDownloadApk();
                      } else {
                        download.mutate();
                      }
                    } else {
                      download.reset();
                      install.reset();
                      downloadToUri.reset();
                      openApk.reset();
                      checkNow.mutate();
                    }
                  }}
                >
                  {updateAction === "downloading"
                    ? t("settings.downloading")
                    : updateAction === "install"
                      ? t("settings.install")
                      : updateAction === "install-mobile"
                        ? t("settings.installApk")
                        : updateAction === "open-dir"
                          ? t("settings.openDownloadDir")
                          : updateAction === "download"
                            ? manualUpdateRun
                              ? t("settings.downloadPackage")
                              : t("settings.download")
                            : t("settings.checkNow")}
                </Button>
              </div>
              {downloading && downloadProgress && (
                <div className="qt-update-download-progress">
                  <div
                    className={`qt-update-progress-track ${percent == null ? "is-indeterminate" : ""}`}
                    role="progressbar"
                    aria-label={t("settings.downloading")}
                    aria-valuemin={percent == null ? undefined : 0}
                    aria-valuemax={percent == null ? undefined : 100}
                    aria-valuenow={percent ?? undefined}
                  >
                    <span style={percent == null ? undefined : { width: `${percent}%` }} />
                  </div>
                  <p>{formatDownloadProgress(downloadProgress)}</p>
                </div>
              )}
              {/* 自动检测/自动下载为桌面调度语义（轮询调度器与自动下载
                  联动不移植移动端）；移动端隐藏，代理端口保留通用 */}
              {!mobile && (
                <SettingRow title={t("settings.updateEnabledTitle")} description={t("settings.updateEnabledHint")}>
                  <Switch
                    label={t("settings.updateEnabledTitle")}
                    checked={draft.update_check_enabled}
                    onChange={(update_check_enabled) => setDraft({ ...draft, update_check_enabled })}
                  />
                </SettingRow>
              )}
              {!mobile && (
                <SettingRow
                  title={t("settings.updateAutoDownloadTitle")}
                  description={t("settings.updateAutoDownloadHint")}
                >
                  <Switch
                    label={t("settings.updateAutoDownloadTitle")}
                    checked={draft.update_auto_download}
                    onChange={(update_auto_download) => setDraft({ ...draft, update_auto_download })}
                  />
                </SettingRow>
              )}
              {/* GitHub 账号更新认证（桌面与 Android 均渲染，T-018）：提升共享 IP
                  60/hr 限额至 5,000/hr 并启用 ETag 缓存 */}
              <GithubAuthSection
                status={githubAuth.data}
                busy={githubAuthBusy}
                starting={startGithubOauth.isPending}
                error={githubAuthError}
                hasPrimaryUpdateAction={hasPrimaryUpdateAction}
                sectionRef={githubAuthRef}
                onStart={handleStartGithubOauth}
                onCancel={handleCancelGithubOauth}
                onLogout={handleLogoutGithubOauth}
                onOpenDeviceUrl={api.openGithubDeviceUrl}
              />
              {/* 模型与价格目录（#134 抽区块子组件）：自动更新开关 + 状态行
                  （revision · 来源 · 上次检查）+ 跟随开关状态的周期口径小字；
                  「立即更新」触摸可达不依赖 hover，Android 同一数据与状态 */}
              <CatalogSettingsSection
                mobile={mobile}
                autoUpdate={draft.auto_update_pricing_catalog}
                onAutoUpdateChange={(auto_update_pricing_catalog) =>
                  setDraft({ ...draft, auto_update_pricing_catalog })
                }
                catalogStatus={catalog.data}
              />
              {/* #133：代理主机/端口迁入「网络环境」页，此处只留指路入口
                  （句中 qt-inline-link，移动端伪元素外扩热区见 T-010） */}
              <p className="qt-settings-manual-hint">
                {t("settings.proxyMovedHint")}{" "}
                <button
                  type="button"
                  className="qt-inline-link"
                  onClick={() => setTab("network")}
                >
                  {t("settings.proxyMovedOpen")}
                </button>
              </p>
              {available && !available.downloadable && (
                <a
                  className="qt-settings-manual-link"
                  href={available.html_url}
                  target="_blank"
                  rel="noreferrer"
                >
                  <ExternalLink size={14} aria-hidden="true" />
                  {t("settings.manualUrl", { url: available.html_url })}
                </a>
              )}
              {mobile && savedApkUri && (
                <p className="qt-settings-success">
                  {t("settings.downloadedApk", { name: available?.asset_name ?? "APK" })}
                </p>
              )}
              {mobile && savedApkUri && (
                <p className="qt-settings-manual-hint">
                  {t("settings.installConsentHint")}{" "}
                  <button
                    type="button"
                    className="qt-inline-link"
                    onClick={() => {
                      setConsentFeedback(null);
                      // false = API 26 以下无该设置页（Kotlin 侧版本门）
                      void api
                        .openInstallConsent()
                        .then((dispatched) => {
                          if (!dispatched) setConsentFeedback("unsupported");
                        })
                        .catch((e) => {
                          console.error("打开安装授权页失败", e);
                          setConsentFeedback("error");
                        });
                    }}
                  >
                    {t("settings.installConsentOpen")}
                  </button>
                </p>
              )}
              {mobile && consentFeedback === "unsupported" && (
                <p className="qt-inline-error">{t("settings.installConsentUnsupported")}</p>
              )}
              {mobile && consentFeedback === "error" && (
                <p className="qt-inline-error">{t("settings.installConsentFailed")}</p>
              )}
              {installFallback && (
                <p className="qt-inline-error">{t("settings.noInstaller")}</p>
              )}
              {downloadedPath && (
                <p className="qt-settings-success">
                  {portableRun
                    ? t("settings.downloadedPortable", { path: downloadedPath })
                    : manualUpdateRun
                      ? t("settings.downloadedArchive", { path: downloadedPath })
                      : t("settings.downloaded", { path: downloadedPath })}
                </p>
              )}
              {operationError && (
                <UpdateErrorBanner
                  operationError={operationError}
                  operationErrorDetail={operationErrorDetail}
                  mobile={mobile}
                  errorDetailOpen={errorDetailOpen}
                  errorDetailBodyId={errorDetailBodyId}
                  onToggleErrorDetail={() => setErrorDetailClicked((v) => !v)}
                  showRateLimitLoginCta={showRateLimitLoginCta}
                  rateLimitLoginPending={startGithubOauth.isPending}
                  onRateLimitSignIn={handleRateLimitSignIn}
                />
              )}
            </>
          ) : tab === "network" ? (
            <>
              <WebDavSettings mobile={mobile} initialPair={pairOpen} onPairOpened={() => setPairOpen(false)} />
              <h3 className="qt-pref-label">{t("settings.tabNetwork")}</h3>
              {/* 代理设置统一入口（#133）：同时服务更新检测、安装包下载
                  及选择走代理的条目查询；桌面与 Android 同渲染 */}
              <SettingRow title={t("settings.updateProxyHostTitle")} description={t("settings.updateProxyHostHint")}>
                <input
                  className="qt-input"
                  type="text"
                  placeholder="127.0.0.1"
                  autoCapitalize="none"
                  autoCorrect="off"
                  aria-label={t("settings.updateProxyHostTitle")}
                  value={draft.update_proxy_host ?? ""}
                  onChange={(event) => {
                    // 编辑变换（空 → null 等）收敛为纯函数，往返一致性
                    // 由 settingsView 契约测试锁定
                    setDraft({
                      ...draft,
                      update_proxy_host: proxyHostFromInput(event.target.value),
                    });
                  }}
                />
              </SettingRow>
              <SettingRow title={t("settings.updateProxyPortTitle")} description={t("settings.updateProxyPortHint")}>
                <input
                  className="qt-input"
                  type="number"
                  min={1}
                  max={65535}
                  step={1}
                  aria-label={t("settings.updateProxyPortTitle")}
                  value={draft.update_proxy_port ?? ""}
                  onChange={(event) => {
                    setDraft({ ...draft, update_proxy_port: proxyPortFromInput(event.target.value) });
                  }}
                />
              </SettingRow>
            </>
          ) : (
            <>
              <div className="qt-transfer-intro">
                <span className="qt-transfer-intro-icon">
                  <AlertTriangle size={18} aria-hidden="true" />
                </span>
                <div>
                  <h3>{t("settings.transferTitle")}</h3>
                  <p>{t("settings.transferDescription")}</p>
                  <p>{t("settings.transferWarning")}</p>
                </div>
              </div>
              <SettingRow
                title={t("settings.exportTitle")}
                description={t("settings.exportHint")}
              >
                <Button
                  disabled={exportConfiguration.isPending || importConfiguration.isPending}
                  onClick={() => setExportOpen(true)}
                >
                  <FileDown size={15} aria-hidden="true" />
                  {exportConfiguration.isPending
                    ? t("settings.exporting")
                    : t("settings.exportButton")}
                </Button>
              </SettingRow>
              <SettingRow
                title={t("settings.importTitle")}
                description={t("settings.importHint")}
              >
                <Button
                  variant="danger"
                  disabled={exportConfiguration.isPending || importConfiguration.isPending}
                  onClick={() => setImportOpen(true)}
                >
                  <FileUp size={15} aria-hidden="true" />
                  {importConfiguration.isPending
                    ? t("settings.importing")
                    : t("settings.importButton")}
                </Button>
              </SettingRow>
              {transferFeedback && <TransferFeedbackView feedback={transferFeedback} />}
              {!mobile && (
                <>
                  <SettingRow
                    title={t("settings.openDataDirTitle")}
                    description={t(
                      portableRun
                        ? "settings.openDataDirPortableHint"
                        : "settings.openDataDirHint",
                    )}
                  >
                    <Button onClick={() => openDir("data")}>
                      <FolderOpen size={15} aria-hidden="true" />
                      {t("settings.openDirButton")}
                    </Button>
                  </SettingRow>
                  <SettingRow
                    title={t("settings.openLogsDirTitle")}
                    description={t("settings.openLogsDirHint")}
                  >
                    <Button onClick={() => openDir("logs")}>
                      <FolderOpen size={15} aria-hidden="true" />
                      {t("settings.openDirButton")}
                    </Button>
                  </SettingRow>
                  {dirOpenError && <p className="qt-inline-error">{dirOpenError}</p>}
                </>
              )}
              <SettingRow
                title={t("settings.clearTitle")}
                description={t("settings.clearHint")}
              >
                <Button
                  variant="danger"
                  icon={Trash2}
                  onClick={() => setClearOpen(true)}
                >
                  {t("settings.clearButton")}
                </Button>
              </SettingRow>
            </>
          )}
          {save.isError && <p className="qt-inline-error">{String(save.error)}</p>}
        </div>
      </div>
      <TransferExportDialog
        open={exportOpen}
        onClose={() => setExportOpen(false)}
        onExport={runExport}
      />
      <TransferImportDialog
        open={importOpen}
        onClose={() => setImportOpen(false)}
        onImport={runImport}
        mobile={mobile}
      />
      <ClearConfigDialog
        open={clearOpen}
        onClose={() => setClearOpen(false)}
        onConfirm={async () => {
          await api.clearAllData();
          // 额度查询由 configuration-imported 事件处理；这里刷新其余数据面（含本机 GitHub 授权状态）。
          await Promise.all([
            qc.invalidateQueries({ predicate: (query) => query.queryKey[0] !== "provider" }),
            qc.invalidateQueries({ queryKey: ["github-auth-status"] }),
          ]);
        }}
      />
    </DialogBody>
  );
  return mobile ? <DialogFrame title={sections[tab][1]} className="qt-dialog-settings"
    closeLabel={zh ? "返回设置" : "Back to settings"}
    onClose={closePage}>
    {body}
  </DialogFrame> : body;
}
