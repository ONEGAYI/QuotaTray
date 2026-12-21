// IPC 封装：全部后端交互收敛于此，组件不直接触碰 invoke。
import { Channel, invoke } from "@tauri-apps/api/core";
import type { MainPanel } from "./mainPanelView";
import type { CenterMessage } from "./components/messageCenterView";
import type {
  BootStateDto,
  ExportOptions,
  ExportOutcome,
  GithubAuthStatus,
  HistoryPoint,
  ImportOptions,
  ImportOutcome,
  NativeMeta,
  ProviderEntry,
  QueryOutcome,
  RecoveryNotice,
  Settings,
  SettingsPatch,
  SnapshotEntry,
  CatalogStatus,
  CatalogUpdateResult,
  DownloadProgress,
  TransferContainerInfo,
  UpdateStateDto,
} from "./types";

export type BalanceNotice = RecoveryNotice & {
  kind: "low-balance" | "balance-recovered";
  /** 本进程的边沿顺序；跨重启恢复消息无序号。 */
  seq?: number;
};

export interface MessageCenterSnapshot {
  messages: CenterMessage[];
  seen: string[];
}

export interface WebDavPair { base: string; user: string; password: string; secret: string }
type WebDavStep = "base" | "folder" | "read" | "create" | "upload";
export type WebDavFault = string | { http: { step: WebDavStep; status: number; property?: number } }
  | { connection: { step: WebDavStep } };
export interface WebDavView {
  enabled: boolean;
  error: WebDavFault | null;
  rows: {
    provider: string;
    name?: string;
    slot?: string;
    at: number;
    windows: {
      label: string;
      remaining: number | null;
      unit?: string;
      used?: number;
      total?: number;
      valid?: boolean;
      reset_at: number | null;
    }[];
  }[];
}

export const api = {
  webdavStatus: (): Promise<WebDavView> => invoke("webdav_status"),
  webdavConfigure: (pair: WebDavPair, test: boolean): Promise<WebDavView> => invoke("webdav_configure", { pair, test }),
  webdavSync: (): Promise<WebDavView> => invoke("webdav_sync"),
  webdavDisable: (): Promise<void> => invoke("webdav_disable"),
  /** 启动状态：pendingPortableInit=true 时前端渲染便携首启确认页。 */
  getBootState: (): Promise<BootStateDto> => invoke("get_boot_state"),
  setMainWindowTab: (tab: MainPanel): Promise<void> => invoke("set_main_window_tab", { tab }),
  /** 便携首启确认：创建主密钥并补齐后端启动（用户已显式确认）。 */
  confirmPortableInit: (): Promise<void> => invoke("confirm_portable_init"),
  /** 便携首启取消：清理 Data（仅 WebView2 缓存）并退出应用。 */
  cancelPortableInit: (): Promise<void> => invoke("cancel_portable_init"),
  /** 打开更新下载目录（便携形态手动覆盖引导）。 */
  openUpdateDir: (): Promise<void> => invoke("open_update_dir"),
  /** 在资源管理器打开当前运行模式的数据目录（桌面专属，Android 端拒绝）。 */
  openDataDir: (): Promise<void> => invoke("open_data_dir"),
  /** 在资源管理器打开滚动日志目录（桌面专属，Android 端拒绝）。 */
  openLogsDir: (): Promise<void> => invoke("open_logs_dir"),
  /** 打开控制台直达 URL（scheme 白名单在 Rust 侧收口，仅 http/https）。 */
  openConsoleUrl: (url: string): Promise<void> => invoke("open_console_url", { url }),
  listProviders: (): Promise<ProviderEntry[]> => invoke("list_providers"),
  /** 将用户预览过的无凭据 AI 诊断包写入指定路径。 */
  writeAssistPackage: (path: string, contents: string): Promise<void> =>
    invoke("write_assist_package", { path, contents }),
  /** 返回开发版或安装包内真实存在的 quota CLI 绝对路径。 */
  resolveQuotaCliPath: (): Promise<string> => invoke("resolve_quota_cli_path"),
  upsertProvider: (
    entry: ProviderEntry,
    newApiKey: string | null,
    newApiKey2: string | null = null,
  ): Promise<void> =>
    invoke("upsert_provider", {
      entry,
      newApiKey: newApiKey ?? undefined,
      newApiKey2: newApiKey2 ?? undefined,
    }),
  removeProvider: (id: string): Promise<void> => invoke("remove_provider", { id }),
  /** 设置条目头像（`brand:<slug>` 或 data URL；空串 = 恢复平台默认）。
   *  独立于 upsertProvider：编辑弹窗不组装头像字段，头像改动不触发整条覆盖。 */
  setProviderAvatar: (id: string, avatar: string): Promise<void> =>
    invoke("set_provider_avatar", { id, avatar }),
  /** 设置条目默认托盘显示窗口（传 null 清空偏好、回退首个可用窗口）。
   *  独立于 upsertProvider：仅更新展示元数据，不触发查询重查。 */
  setProviderTrayWindow: (id: string, windowKey: string | null): Promise<void> =>
    invoke("set_provider_tray_window", { id, windowKey }),
  /** 读取用户选中的图片并规整成可落盘的 data URL（桌面路径 / Android SAF URI）。
   *  只读取与规整，不落盘——调用方确认预览后再走 setProviderAvatar。 */
  prepareProviderAvatar: (path: string): Promise<string> =>
    invoke("prepare_provider_avatar", { path }),
  /** 清空全部用户数据（条目/凭据密文/定价/查询历史；应用偏好与主密钥
   *  保留）。调用方须已通过二级确认弹窗取得显式确认。 */
  clearAllData: (): Promise<void> => invoke("clear_all_data"),
  /** 按完整 id 顺序重排条目（卡片拖拽排序落库；集合不一致时后端拒绝）。 */
  reorderProviders: (ids: string[]): Promise<void> => invoke("reorder_providers", { ids }),
  takePendingInstanceNotice: (): Promise<boolean> => invoke("take_pending_instance_notice"),
  /** 同步送入 Rust 队列，Promise 等待实际落盘；关窗不依赖 JS 继续运行。 */
  scheduleReorderProviders: (ids: string[], baseIds?: string[]): Promise<void> =>
    new Promise((resolve, reject) => {
      const receipt = new Channel<boolean>(saved => saved ? resolve() : reject(new Error("reorder-not-saved")));
      void invoke("schedule_reorder_providers", { ids, baseIds, receipt }).catch(reject);
    }),
  listNativeMetas: (): Promise<NativeMeta[]> => invoke("list_native_metas"),
  catalogStatus: (): Promise<CatalogStatus> => invoke("catalog_status"),
  catalogUpdate: (): Promise<CatalogUpdateResult> => invoke("catalog_update"),
  validateTemplate: (configJson: string): Promise<void> =>
    invoke("validate_template", { configJson }),
  testTemplate: (
    configJson: string,
    apiKey: string | null,
    baseUrl: string | null,
    apiKey2: string | null = null,
  ): Promise<QueryOutcome> =>
    invoke("test_template", {
      configJson,
      apiKey: apiKey ?? undefined,
      baseUrl: baseUrl ?? undefined,
      apiKey2: apiKey2 ?? undefined,
    }),
  validateScript: (configJson: string): Promise<void> =>
    invoke("validate_script", { configJson }),
  testScript: (
    configJson: string,
    apiKey: string | null,
    baseUrl: string | null,
    apiKey2: string | null = null,
  ): Promise<QueryOutcome> =>
    invoke("test_script", {
      configJson,
      apiKey: apiKey ?? undefined,
      baseUrl: baseUrl ?? undefined,
      apiKey2: apiKey2 ?? undefined,
    }),
  queryProvider: (id: string): Promise<QueryOutcome> => invoke("query_provider", { id }),
  getQueryingProviders: (): Promise<string[]> => invoke("get_querying_providers"),
  getMessageCenterState: (): Promise<MessageCenterSnapshot> => invoke("get_message_center_state"),
  markMessageCenterSeen: (): Promise<MessageCenterSnapshot> => invoke("mark_message_center_seen"),
  dismissMessageCenterItem: (id: string): Promise<MessageCenterSnapshot> => invoke("dismiss_message_center_item", { id }),
  /** 一次读取结果表全部条目（多条目列表消费，避免 N 次 IPC；
   *  单条 `get_provider_state` 命令保留在后端，前端不再各自轮询）。 */
  getProviderStates: (): Promise<Record<string, QueryOutcome>> => invoke("get_provider_states"),
  /** 读取本地 SQLite 历史，不触发平台网络请求。 */
  getHistory: (id: string, fromMs: number): Promise<HistoryPoint[]> =>
    invoke("get_history", { id, fromMs }),
  getSettings: (): Promise<Settings> => invoke("get_settings"),
  saveSettings: (settings: Settings): Promise<void> => invoke("save_settings", { settings }),
  /** 局部更新设置：后端读现值合并 patch，避免前端缓存全量回写。 */
  patchSettings: (patch: SettingsPatch): Promise<void> =>
    invoke("patch_settings", { patch }),
  /** 将完整配置按指定档位导出到系统保存对话框选定的路径（默认便捷档）；
   *  返回降级明细（#130，空 = 历史数据也完整包含）。 */
  exportConfiguration: (path: string, options: ExportOptions = "Convenient"): Promise<ExportOutcome> =>
    invoke("export_configuration", { path, options }),
  /** 导入迁移包并按策略（合并/覆盖）应用到本机，返回生效计数与降级
   *  明细（#130：历史/比较组合写失败不阻断导入，明细供反馈区提示）。 */
  importConfiguration: (path: string, options: ImportOptions): Promise<ImportOutcome> =>
    invoke("import_configuration", { path, options }),
  /** 只读识别迁移容器（版本 + 档位），不解密、不验证密码（导入模态
   *  文件信息卡数据源）。 */
  inspectTransferPackage: (path: string): Promise<TransferContainerInfo> =>
    invoke("inspect_transfer_package", { path }),
  /** 推送解析后的实际主题（ThemeProvider 调用，托盘圆环图标配色取用）。 */
  setResolvedTheme: (theme: "light" | "dark", hoverColors?: ReturnType<typeof import("./themePreferences").hoverSurfaceColors>): Promise<void> =>
    invoke("set_resolved_theme", { theme, hoverColors }),
  getSnapshots: (): Promise<Record<string, SnapshotEntry>> => invoke("get_snapshots"),
  getUpdateState: (): Promise<UpdateStateDto> => invoke("get_update_state"),
  checkUpdateNow: (): Promise<UpdateStateDto> => invoke("check_update_now"),
  /** 获取 GitHub 更新认证状态（设备流 OAuth，仅公开只读权限）。 */
  getGithubAuthStatus: (): Promise<GithubAuthStatus> => invoke("get_github_auth_status"),
  /** 启动 GitHub 设备流授权并返回验证码与过期时间。 */
  startGithubOauth: (): Promise<GithubAuthStatus> => invoke("start_github_oauth"),
  /** 取消进行中的 GitHub 设备流授权轮询。 */
  cancelGithubOauth: (): Promise<GithubAuthStatus> => invoke("cancel_github_oauth"),
  /** 退出并清除本机保存的 GitHub 更新登录授权。 */
  logoutGithubOauth: (): Promise<GithubAuthStatus> => invoke("logout_github_oauth"),
  /** 在系统浏览器中打开 GitHub 设备授权验证页面。 */
  openGithubDeviceUrl: (): Promise<void> => invoke("open_github_device_url"),
  /** 下载或加入同一安装包的后台任务；进度仅推给本次调用。 */
  downloadUpdate: async (onProgress: (snapshot: DownloadProgress) => void): Promise<string> => {
    const progress = new Channel<DownloadProgress>(onProgress);
    try {
      return await invoke("download_update", { progress });
    } finally {
      progress.onmessage = () => {};
    }
  },
  /** Android：下载 APK 写入系统文档选择器（SAF）返回的 content:// 位置。 */
  downloadUpdateToUri: (path: string): Promise<void> =>
    invoke("download_update_to_uri", { path }),
  /** Android：以系统安装器打开已保存的 APK；false = 系统无安装器。 */
  openDownloadedApk: (path: string): Promise<boolean> =>
    invoke("open_downloaded_apk", { path }),
  /** Android：打开「允许安装未知应用」授权页；false = 系统无该页面（API<26）。 */
  openInstallConsent: (): Promise<boolean> => invoke("open_install_consent"),
  /** 通知权限状态（Android 13+ 运行时权限；桌面恒 "granted"）。 */
  getNotificationPermission: (): Promise<string> => invoke("get_notification_permission"),
  /** 请求通知运行时权限（Android 弹系统对话框；拒绝过则直接返回 denied）。 */
  requestNotificationPermission: (): Promise<string> =>
    invoke("request_notification_permission"),
  /** Android：跳系统「应用通知设置」页；false = 系统无该页面（API<26）。 */
  openNotificationSettings: (): Promise<boolean> => invoke("open_notification_settings"),
  /** 同步前后台；回到前台时接管尚待入列的余额消息。 */
  setAppForeground: (foreground: boolean): Promise<BalanceNotice[]> =>
    invoke("set_app_foreground", { foreground }),
  /** 运行已下载的安装包（应用随后自动退出，NSIS 向导接管）。 */
  installUpdate: (): Promise<void> => invoke("install_update"),
  setHoverPanelPointerInside: (inside: boolean): Promise<void> =>
    invoke("set_hover_panel_pointer_inside", { inside }),
  setHoverPanelBusy: (busy: boolean): Promise<void> => invoke("set_hover_panel_busy", { busy }),
  hideHoverPanel: (): Promise<void> => invoke("hide_hover_panel"),
  openMainWindow: (): Promise<void> => invoke("open_main_window"),
};

/** 生成 6 位 base32 短 id（新增条目用，CLI 同款约定）。 */
export function newEntryId(): string {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const bytes = new Uint8Array(6);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => alphabet[b % 32]).join("");
}
