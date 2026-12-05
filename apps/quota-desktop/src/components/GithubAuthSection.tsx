import { Check, Copy, ExternalLink } from "lucide-react";
import { useEffect, useRef, useState, type Ref } from "react";
import { useLang } from "../i18n";
import type { GithubAuthStatus } from "../types";
import { formatDeviceCountdown, formatGithubAccountLabel } from "./settingsView";
import { Badge, Button, GithubMark, SettingRow } from "./ui";

export interface GithubAuthSectionProps {
  /** 当前认证状态（undefined = 尚在加载）。 */
  status: GithubAuthStatus | undefined;
  /** 是否有认证状态变更请求进行中（发起 / 取消 / 退出）。 */
  busy?: boolean;
  /** 是否正在发起设备流授权。 */
  starting?: boolean;
  /** 操作失败的错误文案（就地呈现，不静默吞错）。 */
  error?: string | null;
  /** 顶部更新状态卡是否已占主行动钮（下载/安装）；为 true 时卡片打开钮降为 secondary（T-004）。 */
  hasPrimaryUpdateAction?: boolean;
  /** 容器 ref（匿名 403 限流引导点击后滚入视野）。 */
  sectionRef?: Ref<HTMLDivElement>;
  /** 可选时钟注入（供单测稳定渲染倒计时，缺省跟随实时时钟）。 */
  nowMs?: number;
  onStart: () => void;
  onCancel: () => void;
  onLogout: () => void;
  onOpenDeviceUrl: () => Promise<void> | void;
}

/** 尽力写入系统剪贴板：不可用或权限拒绝时返回 false，绝不抛错阻断后续操作。 */
async function writeClipboardQuietly(text: string): Promise<boolean> {
  if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) return false;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** 设置页「更新」GitHub 账号设备流授权区块（桌面与 Android 共用，T-018）。
 *  纯 props 驱动，便于 renderToStaticMarkup 与交互单测覆盖四种认证状态。 */
export function GithubAuthSection({
  status,
  busy = false,
  starting = false,
  error = null,
  hasPrimaryUpdateAction = false,
  sectionRef,
  nowMs,
  onStart,
  onCancel,
  onLogout,
  onOpenDeviceUrl,
}: GithubAuthSectionProps) {
  const { t } = useLang();
  const [tickNow, setTickNow] = useState(() => nowMs ?? Date.now());
  const [copied, setCopied] = useState(false);
  const [openingUrl, setOpeningUrl] = useState(false);
  const [openError, setOpenError] = useState<string | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  const isAuthorizing = status?.state === "authorizing";
  const expiresAtMs = isAuthorizing ? status.expires_at_ms : null;

  useEffect(() => {
    if (nowMs != null || !isAuthorizing) return;
    setTickNow(Date.now());
    const timer = window.setInterval(() => setTickNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [isAuthorizing, expiresAtMs, nowMs]);

  useEffect(() => {
    if (!isAuthorizing) {
      setCopied(false);
      setOpenError(null);
      if (copyTimerRef.current != null) {
        window.clearTimeout(copyTimerRef.current);
        copyTimerRef.current = null;
      }
    }
  }, [isAuthorizing]);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current != null) window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  const markCopiedBriefly = () => {
    setCopied(true);
    if (copyTimerRef.current != null) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      copyTimerRef.current = null;
    }, 2000);
  };

  const handleCopyOnly = async () => {
    if (!isAuthorizing) return;
    if (await writeClipboardQuietly(status.user_code)) markCopiedBriefly();
  };

  const handleCopyAndOpen = async () => {
    if (!isAuthorizing || openingUrl) return;
    setOpeningUrl(true);
    setOpenError(null);
    try {
      // 剪贴板写入失败不阻断打开验证页
      if (await writeClipboardQuietly(status.user_code)) markCopiedBriefly();
      await onOpenDeviceUrl();
    } catch (e: unknown) {
      setOpenError(String(e));
    } finally {
      setOpeningUrl(false);
    }
  };

  const statusError =
    status?.state === "signed_out" || status?.state === "invalid"
      ? status.last_error?.trim() || null
      : null;
  // 本地即时 invoke 错误优先于后端轮询终态错误，合并展示避免叠出两行同类错误条
  const effectiveError = error || openError || statusError;
  const hasExpandedBody =
    isAuthorizing || status?.state === "invalid" || Boolean(effectiveError);
  const fallbackAccount = t("settings.githubAuthAccountFallback");

  const badge =
    status?.state === "authorizing" ? (
      <Badge tone="accent">{t("settings.githubAuthBadgeAuthorizing")}</Badge>
    ) : status?.state === "signed_in" ? (
      <Badge tone="success">{t("settings.githubAuthBadgeSignedIn")}</Badge>
    ) : status?.state === "invalid" ? (
      <Badge tone="warning">{t("settings.githubAuthBadgeInvalid")}</Badge>
    ) : undefined;

  const description =
    status?.state === "authorizing"
      ? t("settings.githubAuthAuthorizingHint")
      : status?.state === "signed_in"
        ? t("settings.githubAuthSignedInHint", {
            account: formatGithubAccountLabel(status.login, fallbackAccount),
          })
        : status?.state === "invalid"
          ? t("settings.githubAuthInvalidHint", {
              account: formatGithubAccountLabel(status.login, fallbackAccount),
            })
          : t("settings.githubAuthSignedOutHint");

  const countdown = isAuthorizing
    ? formatDeviceCountdown(status.expires_at_ms, nowMs ?? tickNow)
    : null;

  return (
    <div
      ref={sectionRef}
      className={`qt-github-auth ${hasExpandedBody ? "is-expanded" : ""}`.trim()}
    >
      <SettingRow
        className="qt-github-auth-row"
        title={t("settings.githubAuthTitle")}
        badge={badge}
        description={description}
      >
        <div className="qt-github-auth-actions">
          {status?.state === "authorizing" ? (
            <Button type="button" variant="ghost" disabled={busy} onClick={onCancel}>
              {t("common.cancel")}
            </Button>
          ) : status?.state === "signed_in" ? (
            <Button type="button" variant="secondary" disabled={busy} onClick={onLogout}>
              {t("settings.githubAuthSignOut")}
            </Button>
          ) : status?.state === "invalid" ? (
            <>
              <Button type="button" variant="secondary" disabled={busy} onClick={onStart}>
                {starting ? t("settings.githubAuthStarting") : t("settings.githubAuthReSignIn")}
              </Button>
              <Button type="button" variant="ghost" disabled={busy} onClick={onLogout}>
                {t("settings.githubAuthClear")}
              </Button>
            </>
          ) : (
            <Button
              type="button"
              variant="secondary"
              disabled={busy || status === undefined}
              onClick={onStart}
            >
              <GithubMark size={15} />
              {starting ? t("settings.githubAuthStarting") : t("settings.githubAuthSignIn")}
            </Button>
          )}
        </div>
      </SettingRow>

      {isAuthorizing && countdown != null && (
        <div className="qt-github-device-card">
          <div className="qt-github-device-head">
            <span>{t("settings.githubAuthDeviceStep")}</span>
            <span className="qt-github-device-countdown">
              {t("settings.githubAuthExpiresIn", { time: countdown })}
            </span>
          </div>
          <div className="qt-github-device-code-row">
            <code className="qt-github-device-code">{status.user_code}</code>
            <Button
              type="button"
              variant="secondary"
              className="qt-github-copy-btn"
              onClick={() => void handleCopyOnly()}
            >
              {copied ? (
                <Check size={14} aria-hidden="true" />
              ) : (
                <Copy size={14} aria-hidden="true" />
              )}
              {copied ? t("settings.githubAuthCopied") : t("settings.githubAuthCopyOnly")}
            </Button>
          </div>
          <Button
            type="button"
            variant={hasPrimaryUpdateAction ? "secondary" : "primary"}
            className="qt-github-device-open-btn"
            disabled={openingUrl}
            onClick={() => void handleCopyAndOpen()}
          >
            <ExternalLink size={15} aria-hidden="true" />
            {t("settings.githubAuthCopyAndOpen")}
          </Button>
          <div className="qt-github-device-footer">
            <span className="qt-github-polling-indicator">
              <span className="qt-github-polling-dot" aria-hidden="true" />
              {t("settings.githubAuthPolling")}
            </span>
            <span className="qt-github-scope-hint">{t("settings.githubAuthScopeHint")}</span>
          </div>
        </div>
      )}

      {status?.state === "invalid" && (
        <p className="qt-inline-warning">{t("settings.githubAuthInvalidWarning")}</p>
      )}

      {effectiveError && (
        <p className="qt-inline-error qt-github-auth-error" role="alert">
          {effectiveError}
        </p>
      )}
    </div>
  );
}
