import type { UiLang, TextKey } from "../i18n/zh";
import { relativeTime } from "../display";
import type { CatalogStatus, DownloadProgress, GithubAuthStatus } from "../types";

export type UpdateViewStatus = "checking" | "available" | "error" | "current";

export function formatBytes(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"] as const;
  const exponent = Math.min(Math.floor(Math.log(value) / Math.log(1024)), units.length - 1);
  const scaled = value / 1024 ** exponent;
  return exponent === 0 ? `${Math.round(scaled)} B` : `${scaled.toFixed(1)} ${units[exponent]}`;
}

export function downloadPercent(progress: DownloadProgress): number | null {
  if (progress.total_bytes == null || progress.total_bytes <= 0) return null;
  return Math.min(100, Math.round((progress.downloaded_bytes / progress.total_bytes) * 100));
}

export function formatDownloadProgress(progress: DownloadProgress): string {
  const received = formatBytes(progress.downloaded_bytes);
  const speed = `${formatBytes(progress.bytes_per_second)}/s`;
  const percent = downloadPercent(progress);
  if (progress.total_bytes == null || percent == null) return `${received} · ${speed}`;
  return `${received} / ${formatBytes(progress.total_bytes)} · ${speed} · ${percent}%`;
}

export function resolveUpdateError({
  checkError,
  downloadError,
  installError,
  backendError,
  hasAvailable,
}: {
  checkError: unknown;
  downloadError: unknown;
  /** 运行安装包失败（文件丢失等），可选——后端清记录后前端刷新即恢复。 */
  installError?: unknown;
  backendError: string | null | undefined;
  hasAvailable: boolean;
}): string | null {
  if (checkError != null) return String(checkError);
  if (downloadError != null) return String(downloadError);
  if (installError != null) return String(installError);
  return !hasAvailable ? backendError ?? null : null;
}

/** 错误行悬停详情：仅当主错误文案恰好来自后端 last_error（自动检测
 * 失败）时才有对应 detail（如限流 403 的 GitHub message）；操作错误
 * （手动检测/下载/安装）与无错误时返回 null。 */
export function resolveUpdateErrorDetail({
  operationError,
  backendError,
  backendErrorDetail,
}: {
  operationError: string | null;
  backendError: string | null | undefined;
  backendErrorDetail: string | null | undefined;
}): string | null {
  if (operationError == null) return null;
  return operationError === backendError ? backendErrorDetail ?? null : null;
}

/** 移动端错误详情 disclosure（T-010）的展开态归约：detail 在场时透传
 * 点击态；detail 消失（错误清空/换源后无详情）时强制收起——旧展开态
 * 不得残留到下一次渲染。detail 非空期间切换错误源保持展开，正文即时
 * 跟随新 detail。 */
export function resolveErrorDetailExpanded(clicked: boolean, detail: string | null): boolean {
  return detail != null && clicked;
}

export function resolveUpdateStatus({
  checking,
  hasAvailable,
  error,
}: {
  checking: boolean;
  hasAvailable: boolean;
  error: string | null;
}): UpdateViewStatus {
  // 操作错误优先于"发现新版本"：下载/检测失败要立即以错误态呈现，
  // 不能静默维持可下载徽章（错误详情另由 error 行展示）
  if (checking) return "checking";
  if (error) return "error";
  if (hasAvailable) return "available";
  return "current";
}

/** 设置页更新主按钮的动作分派（决定文案与点击行为）。
 * zip 更新形态：已下载动作是「打开下载目录」引导手动覆盖，
 * 不提供运行安装包入口。
 * Android：APK 已保存到 SAF 位置（会话内存，不经后端状态表）时动作
 * 是「安装」——拉起系统安装器，不出现桌面目录语义。 */
export type UpdateAction =
  | "downloading"
  | "install"
  | "install-mobile"
  | "open-dir"
  | "download"
  | "check";

/** 更新页版本行的运行形态标签：架构 +（便携形态时）便携标记。
 * 后端未返回 platform（异常/旧后端）时返回空串，调用方拼接时跳过该段。 */
export function runtimeLabel(
  platform: string | null | undefined,
  portable: boolean | null | undefined,
  portableText: string,
): string {
  const arch = platform?.trim() || "";
  return portable ? (arch ? `${arch} · ${portableText}` : portableText) : arch;
}

export function resolveUpdateAction({
  downloading,
  canDownload,
  hasDownloaded,
  manualUpdate = false,
  mobileSaved = false,
}: {
  downloading: boolean;
  canDownload: boolean;
  hasDownloaded: boolean;
  /** zip 更新形态（ARM64 Preview / Portable），走手动覆盖引导。 */
  manualUpdate?: boolean;
  /** Android：APK 已保存到 SAF 位置（content URI 留存前端会话）。
   * 优先于桌面 install/open-dir 分流——移动端 downloaded_path 恒空，
   * 「已下载」只能由前端本地状态表达。 */
  mobileSaved?: boolean;
}): UpdateAction {
  if (downloading) return "downloading";
  // 安装态要求仍有可下载的新版本：换版本/检测失败时后端已清记录
  // （移动端 savedApkUri 由重检测一并失效，同语义）
  if (canDownload) {
    if (mobileSaved) return "install-mobile";
    if (hasDownloaded) return manualUpdate ? "open-dir" : "install";
    return "download";
  }
  return "check";
}

/** Android 已保存 APK（SAF content URI）的有效性判定：下载时记录的
 * 可用版本快照与当前可用版本一致才可用——重检测发现新版本时自动
 * 失效（旧包不该再装），同版本重复检测不清空（18MB 产物不白费）。
 * available 为 null（无可用更新/检测失败）时只有 null 快照匹配。 */
export function savedApkIsCurrent(
  saved: { uri: string; version: string | null } | null,
  availableVersion: string | null,
): saved is { uri: string; version: string | null } {
  return saved != null && saved.version === availableVersion;
}

/** Android 通知权限行的动作形态（消息中心二阶）：
 * - none：无需按钮（桌面/开关关闭/未加载/已授权）；
 * - request：未请求过（prompt），点按弹系统运行时权限对话框；
 * - open-settings：拒绝过（denied）——Android 13+ 系统不再弹对话框，
 *   跳「应用通知设置」页由用户手动开启是唯一出路。
 * 开关只管 notifications_enabled（发不发），权限行只管系统授权（能不能
 * 弹出），两者解耦——打开开关不隐式弹权限，请求由按钮显式触发。 */
export type NotificationPermissionAction = "none" | "request" | "open-settings";

export function resolveNotificationPermissionAction({
  mobile,
  notificationsEnabled,
  permission,
}: {
  /** 移动壳层（桌面无运行时权限概念，恒 granted）。 */
  mobile: boolean;
  notificationsEnabled: boolean;
  /** 后端 get_notification_permission 结果；null = 尚未加载。 */
  permission: string | null;
}): NotificationPermissionAction {
  if (!mobile || !notificationsEnabled) return "none";
  if (permission === "denied") return "open-settings";
  if (permission === "prompt" || permission === "prompt-with-rationale") return "request";
  return "none";
}

/** 设置页签的消费时序（纯函数）：对话框打开时消费 initialTab——含
 *  「开着期间 prop 变化」的直达场景（消息卡片「查看更新」在设置页已开
 *  时再次触发也要生效）；关闭/未打开不消费（关闭重置由调用方 onClose
 *  负责，此后自然回退默认页签）。 */
export function resolveTabOnOpen<T extends string>(open: boolean, initialTab: T, current: T): T {
  return open ? initialTab : current;
}

/** 设置对话框的页签联合（#133 新增网络环境页）：SettingsDialog 的
 *  页签 state 与 App 的直达入口（openSettingsAt）此前各持一份字面量、
 *  加页签时常漏同步，收敛为单一事实源。导航顺序见 SETTINGS_TAB_ORDER。 */
export type SettingsTab = "general" | "update" | "network" | "data";

/** 外部直达页之外，设置内另有外观、提醒与桌面托盘。 */
export type SettingsPage = SettingsTab | "appearance" | "alerts" | "tray";
export const SETTINGS_TAB_ORDER: readonly SettingsPage[] = [
  "general", "appearance", "alerts", "tray", "network", "data", "update",
];

/** 后台刷新周期的可选档位（分钟）：与后端 sanitize 收口区间（15..=360）
 * 一致；小于 60 分钟的档位以分钟文案呈现，更长档位以小时呈现（调用方
 * 按 kind 选 i18n 键插值）。 */
export type BackgroundIntervalOption = {
  minutes: number;
  kind: "minutes" | "hours";
  /** hours 档位的插值参数（minutes 档位直接用 minutes 值）。 */
  unit: number;
};

export function backgroundIntervalOptions(): BackgroundIntervalOption[] {
  return [15, 30, 60, 120, 360].map((minutes) =>
    minutes < 60
      ? { minutes, kind: "minutes" as const, unit: minutes }
      : { minutes, kind: "hours" as const, unit: minutes / 60 },
  );
}

/** 目录状态行描述（#134，纯函数、双语）：revision · 来源 · 上次检查。
 *  来源标签本地化（bundled=内置 / cached=已缓存）；最近检查跟随
 *  last_attempt_ms（无论成败）；失败时附重试口径——仅自动更新开启时
 *  承诺「至少 30 分钟后自动重试」（关闭后无自动重试可说）。
 *  nowMs 可选注入时钟（契约测试可控，缺省取当前时间）。 */
export function catalogDescription(
  status: CatalogStatus | undefined,
  opts: { lang: UiLang; autoUpdate: boolean; nowMs?: number },
): string {
  if (!status) return "";
  const zh = opts.lang === "zh";
  const parts = [
    `revision ${status.revision}`,
    zh
      ? status.origin === "bundled"
        ? "内置"
        : "已缓存"
      : status.origin === "bundled"
        ? "bundled"
        : "cached",
  ];
  if (status.last_attempt_ms != null) {
    const time = relativeTime(status.last_attempt_ms, opts.lang, opts.nowMs);
    if (status.last_error) {
      parts.push(
        opts.autoUpdate
          ? zh
            ? `上次检查 ${time}（失败，至少 30 分钟后自动重试）`
            : `last checked ${time} (failed; retries no sooner than 30 minutes later)`
          : zh
            ? `上次检查 ${time}（失败）`
            : `last checked ${time} (failed)`,
      );
    } else {
      parts.push(zh ? `上次检查 ${time}` : `last checked ${time}`);
    }
  }
  return parts.join(" · ");
}

/** 目录自动更新周期小字（#134）的逻辑键：开关状态 × 平台 → i18n 键。
 *  开启态桌面/移动措辞分叉——Android 调度仅前台执行（回前台补检），
 *  文案不得暗示退后台或进程结束后仍定时联网；关闭态两平台统一
 *  （说明仍可手动「立即更新」）。 */
export type CatalogScheduleHint = "on-desktop" | "on-mobile" | "off";

export function resolveCatalogScheduleHint({
  enabled,
  mobile,
}: {
  enabled: boolean;
  mobile: boolean;
}): CatalogScheduleHint {
  if (!enabled) return "off";
  return mobile ? "on-mobile" : "on-desktop";
}

export const CATALOG_SCHEDULE_HINT_KEYS: Record<CatalogScheduleHint, TextKey> = {
  "on-desktop": "settings.catalogScheduleOnDesktop",
  "on-mobile": "settings.catalogScheduleOnMobile",
  off: "settings.catalogScheduleOff",
};

/** 阈值组合校验（#132，与后端 settings.rs threshold_combination_valid
 *  成对镜像；T-21 起两阈值同为剩余语义）：恢复剩余阈值必须严格高于
 *  低余额剩余阈值。非法组合由设置页就地说明并阻止保存（后端
 *  persist_settings 另有硬门禁兜底）。 */
export function thresholdCombinationValid(
  lowRemainingPercent: number,
  recoveryRemainingPercent: number,
): boolean {
  return recoveryRemainingPercent > lowRemainingPercent;
}

/** 代理主机输入 → draft 值（#133 网络环境页，纯函数）：空串归 null
 *  （清空 = 回退本机 127.0.0.1 直连语义由后端处理）；trim/scheme 剥离
 *  由后端 sanitize 收口。与 input 显示侧（`host ?? ""`）互逆——
 *  「打开 → 编辑 → 保存 → 重开」经同一路径往返保持一致。 */
export function proxyHostFromInput(raw: string): string | null {
  return raw || null;
}

/** 代理端口输入 → draft 值（#133 网络环境页，纯函数）：空/非法输入
 *  归 null（直连）；超界收进 1..65535（与后端 sanitize 兜底同语义）。
 *  与 input 显示侧（`port ?? ""`，Number → 字符串）互逆。 */
export function proxyPortFromInput(raw: string): number | null {
  const parsed = Number(raw);
  if (raw === "" || !Number.isFinite(parsed)) return null;
  return Math.min(65535, Math.max(1, Math.round(parsed)));
}

/** GitHub 设备流验证码剩余倒计时格式化为 `MM:SS`（纯函数）：
 *  已过期或非有限时间戳归零为 `00:00`；未满整秒向上取整，避免剩余 <1s 时提前报 00:00。 */
export function formatDeviceCountdown(expiresAtMs: number, nowMs: number = Date.now()): string {
  if (!Number.isFinite(expiresAtMs) || !Number.isFinite(nowMs)) return "00:00";
  const remainingSec = Math.max(0, Math.ceil((expiresAtMs - nowMs) / 1000));
  const minutes = Math.floor(remainingSec / 60);
  const seconds = remainingSec % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

/** GitHub 已登录/失效账号展示名：有 login 时加 `@` 前缀（不重复叠加），缺失回退兜底文案。 */
export function formatGithubAccountLabel(
  login: string | null | undefined,
  fallback: string,
): string {
  const trimmed = login?.trim() ?? "";
  if (!trimmed) return fallback;
  return trimmed.startsWith("@") ? trimmed : `@${trimmed}`;
}

/** 匿名 403 限流直达登录引导：仅当更新错误条展示、后端标记 `last_error_rate_limited`
 *  为 true 且当前处于未登录态（`signed_out` 或失效回退匿名的 `invalid`）时展示。 */
export function shouldShowRateLimitLoginCta({
  operationError,
  lastErrorRateLimited,
  authStatus,
}: {
  operationError: string | null;
  lastErrorRateLimited: boolean | undefined;
  authStatus: GithubAuthStatus | undefined;
}): boolean {
  if (!operationError || !lastErrorRateLimited) return false;
  return authStatus?.state === "signed_out" || authStatus?.state === "invalid";
}
